//! Frame-by-frame multi-track export over linked libav*
//! (feature `libav`): plan -> composite -> encode, per spec
//! section 5. This is the production exporter the transitional
//! concat subprocess in `lib.rs` stands in for in the default
//! build.
//!
//! Pipeline: for each output frame at the export fps (canvas
//! fps unless overridden; output size follows the resolution
//! tier), every
//! visible track's clip under that time is decoded (originals,
//! never proxies), contain-fitted and alpha-over composited
//! bottom-to-top on the CPU (`strandcut_media::compose`), titles
//! are composited from pre-rendered transparent overlays (below),
//! the RGBA canvas is converted to YUV420P and encoded with the
//! selected codec (H.264 libx264 / HEVC libx265 + hvc1 tag /
//! AV1 libsvtav1 preset 8, CRF from settings mapped per codec)
//! while the audio
//! bus — every unmuted track summed at 48kHz stereo with a soft
//! limiter, gaps silent — is encoded AAC (bitrate from
//! settings, default 160kbps), both muxed to
//! MP4 with interleaved packets. Progress is reported per frame
//! (0.0..=1.0, monotonic, ends at exactly 1.0); cancellation is
//! polled per frame and deletes the partial file. Gaps render
//! black + silence, so output duration equals timeline duration
//! (frame count = ceil(duration * fps)).
//!
//! Titles: the drawtext filter is not available in-process
//! (avfilter is not linked), so each title clip is pre-rendered
//! ONCE to a transparent full-canvas PNG by the ffmpeg subprocess
//! (drawtext `textfile=` exactly as the default-build exporter:
//! CJK, colons, `%`, quotes and newlines all pass verbatim, same
//! font discovery, same explicit FontNotFound error), then
//! decoded via libav and alpha-composited per frame at the
//! title's track position and clip opacity. Behavior therefore
//! matches the subprocess exporter pixel-for-pixel in text
//! rendering; the only difference is timing — titles now also
//! show over gaps (the concat exporter compressed gaps away).
//! If ffmpeg is missing and titles exist, export fails loudly
//! rather than dropping them. (A future avfilter or font
//! rasterizer path can replace the pre-render without changing
//! the compositor.)
//!
//! Subtitles: burn-in reuses the title overlay pre-render with
//! the subtitle style (bottom-centre, outline + dark box);
//! embed writes mov_text packets directly (timeline-time cues,
//! no gap compression — unlike the subprocess exporter).
//! Clip speed retimes video by source-time mapping and audio
//! by WSOLA time-stretch (pitch preserved).
//!
//! Hardware encoders (NVENC/QSV/AMF): probed by name and opened
//! when explicitly selected in settings; any failure is an
//! explicit `EncoderUnavailable` error telling the user to fall
//! back to Software — never a silent substitution. Real hardware
//! encoding is unverified (no GPU in CI/dev VM).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ffmpeg_the_third as ff;
use strandcut_core::{
    effective_transition, Clip, ClipKind, ExportCodec, Project, SubtitleCue, TextStyle, TimelineId,
    Transition, TransitionKind,
};
use strandcut_media::compose::{
    apply_effects, composite, mix_into_with_stereo_gain, pan_gains, soft_clip_in_place, Layer,
};
use strandcut_media::decode::{AudioChunk, RgbaFrame};
use strandcut_media::timestretch::TimeStretcher;
use strandcut_media::LibavDecoder;

use crate::{
    discover_font, drawtext_filter, mapped_crf, ExportError, ExportSettings, ExportTitle, Result,
};

const AUDIO_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u16 = 2;

fn render_err(context: &str, e: impl std::fmt::Display) -> ExportError {
    ExportError::Render(format!("{context}: {e}"))
}

/// One clip placed for rendering, with its decoder state.
struct RenderClip {
    track_index: usize,
    clip: Clip,
    path: PathBuf,
    /// Effective audibility (mute + solo isolation).
    muted: bool,
    /// Track mixer gain/pan (adaptation #10).
    gain: f64,
    pan: f64,
    /// Effective transition into this clip / out into the next
    /// (ghost window past the clip end; see core p1 docs).
    transition_in: Option<Transition>,
    transition_out: Option<Transition>,
    /// Video decoder (opened lazily at first active frame).
    video: Option<LibavDecoder>,
    /// Latest decoded frame at/before the current source time.
    current_frame: Option<RgbaFrame>,
    /// Next decoded frame (pts > current source time).
    next_frame: Option<RgbaFrame>,
    video_ended: bool,
    /// Pre-rendered title overlay (Text clips only).
    title_overlay: Option<RgbaFrame>,
    /// Audio decoder + pending chunks (timeline-timed).
    audio: Option<LibavDecoder>,
    audio_pending: VecDeque<(f64, AudioChunk)>,
    audio_ended: bool,
    audio_started: bool,
    /// Speed path: WSOLA stretcher + stretched pending chunks
    /// (timeline-timed) + bookkeeping to land exactly on the
    /// render duration. Only used when clip speed is active;
    /// unity speed keeps the direct chunk path bit-identical.
    stretcher: Option<TimeStretcher>,
    stretched_pending: VecDeque<(f64, AudioChunk)>,
    stretched_next_start: f64,
    stretched_pulled_frames: u64,
    stretched_flushed: bool,
}

impl RenderClip {
    fn render_end_secs(&self) -> f64 {
        self.clip.end_secs() + self.transition_out.map(|t| t.duration_secs).unwrap_or(0.0)
    }

    fn active_at(&self, t: f64) -> bool {
        t >= self.clip.start_secs && t < self.render_end_secs()
    }

    /// Video transition weight at timeline time `t` (see
    /// TransitionKind::video_weights).
    fn transition_weight_at(&self, t: f64) -> f64 {
        self.transition_weight(t, true)
    }

    fn transition_weight(&self, t: f64, video: bool) -> f64 {
        let pick = |kind: TransitionKind, progress: f64| {
            if video {
                kind.video_weights(progress)
            } else {
                kind.weights(progress)
            }
        };
        if let Some(transition) = self.transition_in {
            if t >= self.clip.start_secs && t < self.clip.start_secs + transition.duration_secs {
                let progress = (t - self.clip.start_secs) / transition.duration_secs;
                return pick(transition.kind, progress).1;
            }
        }
        if let Some(transition) = self.transition_out {
            if t >= self.clip.end_secs() && t < self.render_end_secs() {
                let progress = (t - self.clip.end_secs()) / transition.duration_secs;
                return pick(transition.kind, progress).0;
            }
        }
        1.0
    }

    fn source_time(&self, t: f64) -> f64 {
        // Speed-aware mapping (curve integral); ghost window
        // past the clip end extrapolates at the end speed.
        self.clip.source_time_at(t)
    }

    /// Frame to composite at timeline time `t` (None = nothing
    /// decodable; audio-only clips and failures render nothing
    /// but do not abort the export — the error is returned once
    /// via `Err` only for open failures of video clips... in
    /// practice open failure is an export error: silently
    /// dropping a clip would corrupt the result).
    fn frame_at(&mut self, t: f64, canvas: (u32, u32)) -> Result<Option<&RgbaFrame>> {
        if self.clip.kind == ClipKind::Text || self.clip.kind == ClipKind::Subtitle {
            return Ok(self.title_overlay.as_ref());
        }
        if self.clip.kind == ClipKind::Audio {
            return Ok(None);
        }
        if self.video.is_none() {
            let mut decoder = LibavDecoder::open(&self.path)
                .map_err(|e| render_err(&format!("open {}", self.path.display()), e))?;
            decoder.set_want_audio(false);
            decoder.set_video_max_box(canvas.0, canvas.1);
            if self.clip.kind == ClipKind::Image {
                // Still image: one frame, held for the clip.
                let frame = decoder
                    .frame_at(0.0)
                    .map_err(|e| render_err("decode image", e))?;
                self.current_frame = frame;
                self.video_ended = true;
            } else {
                decoder
                    .seek_to(self.clip.source_in_secs)
                    .map_err(|e| render_err("seek", e))?;
            }
            self.video = Some(decoder);
        }
        if self.clip.kind == ClipKind::Image {
            return Ok(self.current_frame.as_ref());
        }
        let target = self.source_time(t);
        // Advance until next_frame is past the target; current is
        // the latest frame at/before it (frame hold). Frames
        // before source_in (seek landed early) are discarded.
        loop {
            if self.next_frame.is_none() && !self.video_ended {
                let decoder = self.video.as_mut().unwrap();
                match decoder.next_video_frame() {
                    Ok(Some(frame)) => {
                        if frame.pts_secs < self.clip.source_in_secs - 0.5 {
                            continue;
                        }
                        self.next_frame = Some(frame);
                    }
                    Ok(None) => self.video_ended = true,
                    Err(e) => return Err(render_err("decode video", e)),
                }
            }
            match &self.next_frame {
                Some(frame) if frame.pts_secs <= target + 1e-6 => {
                    self.current_frame = self.next_frame.take();
                }
                _ => break,
            }
        }
        Ok(self.current_frame.as_ref())
    }

    /// Mix this clip's audio overlapping [start, end) into `bus`
    /// (interleaved stereo f32 starting at `start`).
    fn mix_audio(&mut self, start: f64, end: f64, bus: &mut [f32]) -> Result<()> {
        if self.muted
            || self.clip.kind == ClipKind::Text
            || self.clip.kind == ClipKind::Subtitle
            || self.clip.kind == ClipKind::Image
        {
            return Ok(());
        }
        let overlap_start = start.max(self.clip.start_secs);
        let overlap_end = end.min(self.render_end_secs());
        if overlap_end <= overlap_start {
            return Ok(());
        }
        if !self.audio_started {
            self.audio_started = true;
            match LibavDecoder::open(&self.path) {
                Ok(mut decoder) => {
                    decoder.set_want_video(false);
                    decoder.set_audio_output(AUDIO_RATE, AUDIO_CHANNELS);
                    // Speed path stretches from the clip head;
                    // unity path seeks straight to the overlap.
                    let seek = if self.clip.p1.has_active_speed() {
                        self.clip.source_in_secs
                    } else {
                        self.source_time(overlap_start)
                    };
                    if decoder.seek_to(seek).is_ok() && decoder.has_audio() {
                        self.audio = Some(decoder);
                    } else {
                        self.audio_ended = true;
                    }
                }
                Err(_) => {
                    if self.clip.kind == ClipKind::Audio {
                        return Err(render_err(
                            &format!("open {}", self.path.display()),
                            "no decodable audio",
                        ));
                    }
                    self.audio_ended = true;
                }
            }
        }
        if self.clip.p1.has_active_speed() {
            self.fill_stretched(overlap_end)?;
            self.mix_pending(start, end, bus, true);
            return Ok(());
        }
        // Pull chunks until coverage reaches overlap_end.
        while !self.audio_ended {
            let covered_until = self
                .audio_pending
                .back()
                .map(|(t, chunk)| t + chunk.duration_secs())
                .unwrap_or(overlap_start);
            if covered_until >= overlap_end {
                break;
            }
            let Some(decoder) = &mut self.audio else {
                break;
            };
            match decoder.next_audio_chunk() {
                Ok(Some(chunk)) => {
                    let timeline_start = self.clip.timeline_time_at_source(chunk.pts_secs);
                    if timeline_start >= self.render_end_secs() {
                        self.audio_ended = true;
                        break;
                    }
                    self.audio_pending.push_back((timeline_start, chunk));
                }
                Ok(None) => self.audio_ended = true,
                Err(e) => return Err(render_err("decode audio", e)),
            }
        }
        self.mix_pending(start, end, bus, false);
        Ok(())
    }

    /// Speed path: decode source chunks into the WSOLA
    /// stretcher and pull timeline-timed output until
    /// coverage reaches `overlap_end` (or the source ends,
    /// flushing exactly to the render duration). Pitch is
    /// preserved; speed follows the curve at each chunk's
    /// timeline position.
    fn fill_stretched(&mut self, overlap_end: f64) -> Result<()> {
        if self.stretcher.is_none() {
            self.stretcher = Some(TimeStretcher::new(AUDIO_CHANNELS as usize));
            self.stretched_next_start = self.clip.start_secs;
        }
        let render_duration = self.render_end_secs() - self.clip.start_secs;
        let total_frames = (render_duration * AUDIO_RATE as f64).round() as u64;
        // Source end: clip span + transition ghost handle
        // (ghost timeline seconds at the end speed).
        let ghost_source = self
            .transition_out
            .map(|t| t.duration_secs * self.clip.p1.speed_at_fraction(1.0))
            .unwrap_or(0.0);
        let source_end = self.clip.source_in_secs + self.clip.source_span_secs() + ghost_source;
        loop {
            let covered_until = self
                .stretched_pending
                .back()
                .map(|(t, chunk)| t + chunk.duration_secs())
                .unwrap_or(self.stretched_next_start);
            if covered_until >= overlap_end || self.stretched_flushed {
                break;
            }
            // Pull what the stretcher can already synthesize.
            let speed = self.clip.evaluated_at(self.stretched_next_start).speed;
            let want = (((overlap_end - covered_until) * AUDIO_RATE as f64) as usize).max(1024);
            let out = self.stretcher.as_mut().unwrap().pull(want, speed);
            if !out.is_empty() {
                let frames = out.len() / AUDIO_CHANNELS as usize;
                self.stretched_pulled_frames += frames as u64;
                self.stretched_pending.push_back((
                    self.stretched_next_start,
                    AudioChunk {
                        pts_secs: self.stretched_next_start,
                        sample_rate: AUDIO_RATE,
                        channels: AUDIO_CHANNELS,
                        samples: out,
                    },
                ));
                self.stretched_next_start += frames as f64 / AUDIO_RATE as f64;
                continue;
            }
            // Starved: feed more source, or flush at the end.
            if self.audio_ended {
                let end_speed = self.clip.p1.speed_at_fraction(1.0);
                let out = self.stretcher.as_mut().unwrap().flush_to(
                    total_frames,
                    self.stretched_pulled_frames,
                    end_speed,
                );
                if !out.is_empty() {
                    let frames = out.len() / AUDIO_CHANNELS as usize;
                    self.stretched_pulled_frames += frames as u64;
                    self.stretched_pending.push_back((
                        self.stretched_next_start,
                        AudioChunk {
                            pts_secs: self.stretched_next_start,
                            sample_rate: AUDIO_RATE,
                            channels: AUDIO_CHANNELS,
                            samples: out,
                        },
                    ));
                    self.stretched_next_start += frames as f64 / AUDIO_RATE as f64;
                }
                self.stretched_flushed = true;
                break;
            }
            let Some(decoder) = &mut self.audio else {
                self.audio_ended = true;
                continue;
            };
            match decoder.next_audio_chunk() {
                Ok(Some(chunk)) => {
                    if chunk.pts_secs >= source_end {
                        self.audio_ended = true;
                    } else {
                        self.stretcher.as_mut().unwrap().push(&chunk.samples);
                    }
                }
                Ok(None) => self.audio_ended = true,
                Err(e) => return Err(render_err("decode audio", e)),
            }
        }
        Ok(())
    }

    /// Copy pending chunk overlaps into the bus with
    /// keyframed volume x transition weight per frame.
    fn mix_pending(&mut self, start: f64, end: f64, bus: &mut [f32], stretched: bool) {
        let channels = AUDIO_CHANNELS as usize;
        let render_end = self.render_end_secs();
        let clip = self.clip.clone();
        let (track_gain, track_pan) = (self.gain, self.pan);
        let transition_in = self.transition_in;
        let transition_out = self.transition_out;
        let clip_end = self.clip.end_secs();
        let pending = if stretched {
            &mut self.stretched_pending
        } else {
            &mut self.audio_pending
        };
        while let Some((chunk_start, chunk)) = pending.front() {
            let chunk_end = chunk_start + chunk.duration_secs();
            if chunk_end <= start {
                pending.pop_front();
                continue;
            }
            if *chunk_start >= end {
                break;
            }
            let copy_start = chunk_start.max(start).max(self.clip.start_secs);
            let copy_end = chunk_end.min(end).min(render_end);
            if copy_end > copy_start {
                let src_offset = ((copy_start - chunk_start) * AUDIO_RATE as f64) as usize;
                let dst_offset = ((copy_start - start) * AUDIO_RATE as f64) as usize;
                let frames = ((copy_end - copy_start) * AUDIO_RATE as f64) as usize;
                let src = &chunk.samples[src_offset * channels
                    ..((src_offset + frames) * channels).min(chunk.samples.len())];
                let weight_at = |t: f64| {
                    if let Some(transition) = transition_in {
                        if t >= clip.start_secs && t < clip.start_secs + transition.duration_secs {
                            return transition
                                .kind
                                .weights((t - clip.start_secs) / transition.duration_secs)
                                .1;
                        }
                    }
                    if let Some(transition) = transition_out {
                        if t >= clip_end && t < render_end {
                            return transition
                                .kind
                                .weights((t - clip_end) / transition.duration_secs)
                                .0;
                        }
                    }
                    1.0
                };
                let (pan_left, pan_right) = pan_gains(track_pan);
                mix_into_with_stereo_gain(bus, src, dst_offset * channels, channels, |frame| {
                    let t = start + frame as f64 / AUDIO_RATE as f64;
                    let gain = clip.evaluated_at(t).volume * weight_at(t) * track_gain;
                    (gain * pan_left, gain * pan_right)
                });
            }
            if chunk_end <= end {
                pending.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Pre-render one title clip to a transparent full-canvas RGBA
/// frame via ffmpeg drawtext (see module docs).
fn prerender_title(
    clip: &Clip,
    canvas: (u32, u32),
    font_path: &Path,
    tmp_dir: &Path,
    index: usize,
) -> Result<RgbaFrame> {
    let text = clip.text.clone().unwrap_or_default();
    let text_file = tmp_dir.join(format!("title-{index}.txt"));
    std::fs::write(&text_file, &text).map_err(ExportError::Spawn)?;
    let title = ExportTitle {
        text,
        start_secs: 0.0,
        end_secs: 1.0,
        style: if clip.kind == ClipKind::Subtitle && clip.text_style.is_none() {
            TextStyle::subtitle_default()
        } else {
            clip.title_style()
        },
        text_file: Some(text_file),
        // Compositor applies evaluated.offset_x/offset_y per frame.
        offset_x: 0.0,
        offset_y: 0.0,
    };
    // drawtext enable window covers t=0; font size is already in
    // canvas pixels (TextStyle::font_size_px is timeline-res).
    let filter = drawtext_filter(&title, font_path)
        .replace("between(t\\,0.000\\,1.000)", "between(t\\,0\\,1)");
    let png_path = tmp_dir.join(format!("title-{index}.png"));
    let output = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!(
                // format=rgba must be in the lavfi graph: the
                // color source otherwise negotiates yuv420p and
                // the alpha is lost before drawtext (opaque
                // black overlay covering the whole canvas).
                "color=c=black@0.0:size={}x{}:rate=1:duration=1,format=rgba",
                canvas.0, canvas.1
            ),
            "-vf",
            &filter,
            "-frames:v",
            "1",
        ])
        .arg(&png_path)
        .output()
        .map_err(ExportError::Spawn)?;
    if !output.status.success() {
        return Err(ExportError::Failed(format!(
            "title pre-render failed: {}",
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        )));
    }
    let mut decoder =
        LibavDecoder::open(&png_path).map_err(|e| render_err("open title overlay", e))?;
    decoder.set_video_max_box(canvas.0, canvas.1);
    decoder
        .frame_at(0.0)
        .map_err(|e| render_err("decode title overlay", e))?
        .ok_or_else(|| render_err("decode title overlay", "no frame"))
}

/// Export with the libav pipeline. See module docs.
pub fn run_export_libav(
    project: &Project,
    timeline_id: TimelineId,
    media_base: &Path,
    output: &Path,
    settings: &ExportSettings,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<()> {
    let result = run_export_libav_inner(
        project,
        timeline_id,
        media_base,
        output,
        settings,
        progress,
        cancel,
    );
    if result.is_err() {
        // Never leave a partial/corrupt MP4 behind (cancel or
        // failure); the caller reports the error.
        let _ = std::fs::remove_file(output);
    }
    result
}

fn run_export_libav_inner(
    project: &Project,
    timeline_id: TimelineId,
    media_base: &Path,
    output: &Path,
    settings: &ExportSettings,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<()> {
    let timeline = project
        .timeline(timeline_id)
        .map_err(|_| ExportError::EmptyTimeline)?;
    let (canvas_w, canvas_h) = (timeline.width, timeline.height);
    // Export settings may scale the canvas (resolution tier) and
    // override the frame rate; compositing happens directly at
    // output size (contain-fit per layer, same aspect as canvas),
    // title overlays stay canvas-sized and scale with the frame.
    let fps = settings.fps.unwrap_or(timeline.fps);
    let out_w = settings.output_width.unwrap_or(canvas_w);
    let out_h = settings.output_height.unwrap_or(canvas_h);
    if canvas_w == 0 || canvas_h == 0 || fps <= 0.0 {
        return Err(render_err("canvas", "invalid timeline size/fps"));
    }
    if out_w % 2 != 0 || out_h % 2 != 0 {
        return Err(render_err(
            "canvas",
            format!("H.264 yuv420p needs even dimensions, export size is {out_w}x{out_h}"),
        ));
    }
    let duration = timeline.duration_secs();
    if duration <= 0.0 {
        return Err(ExportError::EmptyTimeline);
    }

    // Collect render clips from visible tracks. Subtitle
    // clips render as overlays only in burn-in mode; embed
    // mode collects cues for the mov_text stream instead
    // (timeline-time cues: libav export does not compress
    // gaps, unlike the subprocess concat exporter).
    let mut clips: Vec<RenderClip> = Vec::new();
    let mut has_titles = false;
    let mut embed_cues: Vec<SubtitleCue> = Vec::new();
    for (track_index, track) in timeline.tracks.iter().enumerate() {
        if !track.visible {
            continue;
        }
        let sorted = track.clips_sorted();
        for clip in &sorted {
            let clip = *clip;
            let path = match clip.media_id {
                Some(media_id) => {
                    let media = project
                        .media_item(media_id)
                        .map_err(|_| ExportError::MissingMedia(media_id))?;
                    let p = Path::new(&media.path);
                    if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        media_base.join(p)
                    }
                }
                None => PathBuf::new(),
            };
            if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                if clip.text.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    continue;
                }
                if clip.kind == ClipKind::Subtitle {
                    if settings.subtitle_mode.embeds() {
                        embed_cues.push(SubtitleCue {
                            start_secs: clip.start_secs,
                            end_secs: clip.end_secs(),
                            text: clip.text.clone().unwrap_or_default(),
                        });
                    }
                    if !settings.subtitle_mode.burns() {
                        continue;
                    }
                }
                has_titles = true;
            }
            let transition_out = sorted
                .iter()
                .find(|next| {
                    next.id != clip.id && (next.start_secs - clip.end_secs()).abs() <= 0.001
                })
                .and_then(|next| effective_transition(&sorted, next));
            clips.push(RenderClip {
                track_index,
                clip: clip.clone(),
                path,
                muted: !timeline.track_audible(track),
                gain: track.gain,
                pan: track.pan,
                transition_in: effective_transition(&sorted, clip),
                transition_out,
                video: None,
                current_frame: None,
                next_frame: None,
                video_ended: false,
                title_overlay: None,
                audio: None,
                audio_pending: VecDeque::new(),
                audio_ended: false,
                audio_started: false,
                stretcher: None,
                stretched_pending: VecDeque::new(),
                stretched_next_start: clip.start_secs,
                stretched_pulled_frames: 0,
                stretched_flushed: false,
            });
        }
    }
    if clips.is_empty() {
        return Err(ExportError::EmptyTimeline);
    }

    // Title overlays (temp dir cleaned on every exit).
    let tmp_dir = std::env::temp_dir().join(format!(
        "strandcut-libav-export-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let title_result = (|| -> Result<()> {
        if has_titles {
            let font_path = discover_font(settings)?;
            std::fs::create_dir_all(&tmp_dir).map_err(ExportError::Spawn)?;
            for (index, clip) in clips
                .iter_mut()
                .filter(|c| c.clip.kind == ClipKind::Text || c.clip.kind == ClipKind::Subtitle)
                .enumerate()
            {
                clip.title_overlay = Some(prerender_title(
                    &clip.clip,
                    (canvas_w, canvas_h),
                    &font_path,
                    &tmp_dir,
                    index,
                )?);
            }
        }
        Ok(())
    })();
    if let Err(e) = title_result {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }

    embed_cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    let result = encode_timeline(
        &mut clips,
        out_w,
        out_h,
        fps,
        duration,
        output,
        settings,
        &embed_cues,
        progress,
        cancel,
    );
    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

#[allow(clippy::too_many_arguments)]
fn encode_timeline(
    clips: &mut [RenderClip],
    canvas_w: u32,
    canvas_h: u32,
    fps: f64,
    duration: f64,
    output: &Path,
    settings: &ExportSettings,
    embed_cues: &[SubtitleCue],
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<()> {
    let total_frames = ((duration * fps) - 1e-6).ceil().max(1.0) as u64;
    // fps as a rational with millisecond precision (29.97 ->
    // 29970/1000); frame pts are frame indices in 1/fps units.
    let fps_num = (fps * 1000.0).round() as i32;
    let video_tb = ff::Rational::new(1000, fps_num);
    let frame_rate = ff::Rational::new(fps_num, 1000);

    let mut octx = ff::format::output(output).map_err(|e| render_err("open output", e))?;
    let global_header = octx
        .format()
        .flags()
        .contains(ff::format::Flags::GLOBAL_HEADER);

    // --- Video encoder (probe by name; explicit failure) ---
    let encoder_name = settings.encoder.ffmpeg_name_for(settings.codec);
    let video_codec = ff::codec::encoder::find_by_name(encoder_name).ok_or_else(|| {
        ExportError::EncoderUnavailable(format!(
            "encoder {encoder_name} ({}) not found in this FFmpeg build; \
             choose another codec/encoder in export settings",
            settings.codec.label()
        ))
    })?;
    let mut video_stream = octx
        .add_stream(video_codec)
        .map_err(|e| render_err("add video stream", e))?;
    let video_index = video_stream.index();
    let mut video_encoder = ff::codec::context::Context::new_with_codec(video_codec)
        .encoder()
        .video()
        .map_err(|e| render_err("video encoder context", e))?;
    video_encoder.set_width(canvas_w);
    video_encoder.set_height(canvas_h);
    video_encoder.set_format(ff::format::Pixel::YUV420P);
    video_encoder.set_time_base(video_tb);
    video_encoder.set_frame_rate(Some(frame_rate));
    video_encoder.set_gop((fps.round() as u32).max(1) * 2);
    if global_header {
        video_encoder.set_flags(ff::codec::Flags::GLOBAL_HEADER);
    }
    let mut video_options = ff::Dictionary::new();
    match encoder_name {
        "libx264" | "libx265" => {
            video_options.set("crf", mapped_crf(settings).to_string());
            video_options.set("preset", "medium");
        }
        "libsvtav1" => {
            video_options.set("crf", mapped_crf(settings).to_string());
            // Preset 8: speed/quality balance for desktop;
            // SVT-AV1 default (10) is much faster but softer.
            video_options.set("preset", "8");
        }
        _ => {}
    }
    let mut video_encoder = video_encoder
        .open_as_with(video_codec, video_options)
        .map_err(|e| {
            ExportError::EncoderUnavailable(format!(
                "could not open encoder {encoder_name} ({e}); \
                 fall back to the Software encoder"
            ))
        })?;
    video_stream.copy_parameters_from_context(&video_encoder);
    if settings.codec == ExportCodec::Hevc {
        // hvc1 tag: Apple/QuickTime refuse the ffmpeg-default
        // hev1 tag for HEVC in MP4.
        unsafe {
            let codecpar = (*video_stream.as_mut_ptr()).codecpar;
            (*codecpar).codec_tag = u32::from_le_bytes(*b"hvc1");
        }
    }
    video_stream.set_time_base(video_tb);

    // --- Audio encoder (AAC), unless --no-audio ---
    // include_audio=false must produce a file with no audio
    // stream at all (matching the subprocess export path).
    let mut audio_encoder = None;
    let mut audio_index = usize::MAX;
    let mut audio_frame_size = 1usize;
    if settings.include_audio {
        let audio_codec = ff::codec::encoder::find_by_name("aac").ok_or_else(|| {
            ExportError::EncoderUnavailable("AAC encoder not found in this FFmpeg build".into())
        })?;
        let mut audio_stream = octx
            .add_stream(audio_codec)
            .map_err(|e| render_err("add audio stream", e))?;
        audio_index = audio_stream.index();
        let mut encoder = ff::codec::context::Context::new_with_codec(audio_codec)
            .encoder()
            .audio()
            .map_err(|e| render_err("audio encoder context", e))?;
        encoder.set_rate(AUDIO_RATE as i32);
        encoder.set_format(ff::format::Sample::F32(ff::format::sample::Type::Planar));
        encoder.set_ch_layout(ff::ChannelLayout::default_for_channels(
            AUDIO_CHANNELS as u32,
        ));
        encoder.set_bit_rate(settings.audio_bitrate_kbps as usize * 1000);
        encoder.set_time_base(ff::Rational::new(1, AUDIO_RATE as i32));
        if global_header {
            encoder.set_flags(ff::codec::Flags::GLOBAL_HEADER);
        }
        let encoder = encoder
            .open_as(audio_codec)
            .map_err(|e| render_err("open AAC encoder", e))?;
        audio_stream.copy_parameters_from_context(&encoder);
        audio_stream.set_time_base(ff::Rational::new(1, AUDIO_RATE as i32));
        audio_frame_size = encoder.frame_size().max(1) as usize;
        audio_encoder = Some(encoder);
    }

    // --- Subtitle stream (mov_text, embed mode) ---
    // Packets are written directly (mov_text payload is a
    // 2-byte big-endian length + UTF-8 text; no encoder
    // needed), interleaved with video/audio by cue start.
    let subtitle_index = if embed_cues.is_empty() {
        None
    } else {
        let subtitle_codec = ff::codec::encoder::find_by_name("mov_text").ok_or_else(|| {
            ExportError::EncoderUnavailable(
                "mov_text subtitle encoder not found in this FFmpeg build".into(),
            )
        })?;
        let mut subtitle_stream = octx
            .add_stream(subtitle_codec)
            .map_err(|e| render_err("add subtitle stream", e))?;
        subtitle_stream.set_time_base(ff::Rational::new(1, 1000));
        // add_stream alone leaves codecpar unset (codec none);
        // packets are written directly without an encoder
        // context to copy parameters from, so set them here:
        // mov_text in MP4 carries the tx3g tag.
        unsafe {
            let codecpar = (*subtitle_stream.as_mut_ptr()).codecpar;
            (*codecpar).codec_type = ff::ffi::AVMediaType::SUBTITLE;
            (*codecpar).codec_id = ff::codec::Id::MOV_TEXT.into();
            (*codecpar).codec_tag = u32::from_le_bytes(*b"tx3g");
        }
        // language=und metadata (DictionaryMut has no setter
        // in this binding version; av_dict_set directly).
        unsafe {
            let metadata = &mut (*subtitle_stream.as_mut_ptr()).metadata;
            ff::ffi::av_dict_set(metadata, c"language".as_ptr(), c"und".as_ptr(), 0);
        }
        Some(subtitle_stream.index())
    };
    let mut next_cue = 0usize;

    octx.write_header()
        .map_err(|e| render_err("write header", e))?;
    // The MP4 muxer rewrites stream time bases in write_header
    // (e.g. 1/30 -> 1/30000); packet rescaling must use the
    // post-header values or timestamps shrink by that factor.
    let video_stream_tb = octx
        .stream(video_index)
        .map(|s| s.time_base())
        .unwrap_or(video_tb);
    let audio_stream_tb = if audio_encoder.is_some() {
        octx.stream(audio_index)
            .map(|s| s.time_base())
            .unwrap_or_else(|| ff::Rational::new(1, AUDIO_RATE as i32))
    } else {
        ff::Rational::new(1, AUDIO_RATE as i32)
    };

    let mut scaler = ff::software::scaling::Context::get(
        ff::format::Pixel::RGBA,
        canvas_w,
        canvas_h,
        ff::format::Pixel::YUV420P,
        canvas_w,
        canvas_h,
        ff::software::scaling::Flags::BILINEAR,
    )
    .map_err(|e| render_err("create scaler", e))?;

    let mut audio_buffer: VecDeque<f32> = VecDeque::new();
    let mut audio_pts: i64 = 0; // in samples
    let mut audio_mixed_until = 0.0f64;

    // Bottom-to-top order indices (track 0 = top; same track:
    // earlier start below, so a transition ghost renders under
    // the incoming clip).
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by_key(|&i| {
        (
            std::cmp::Reverse(clips[i].track_index),
            clips[i].clip.start_secs.to_bits(),
        )
    });

    for frame_index in 0..total_frames {
        if cancel.load(Ordering::SeqCst) {
            return Err(ExportError::Cancelled);
        }
        let t = frame_index as f64 / fps;

        // Embed subtitle cues whose start has arrived.
        if let Some(subtitle_index) = subtitle_index {
            while next_cue < embed_cues.len() && embed_cues[next_cue].start_secs <= t {
                write_mov_text_cue(&mut octx, subtitle_index, &embed_cues[next_cue])?;
                next_cue += 1;
            }
        }

        // Composite layers bottom-to-top.
        let mut layers: Vec<Layer<'_>> = Vec::new();
        // Collect frames first (mutable borrows), then layer refs.
        let mut active: Vec<usize> = Vec::new();
        for &i in &order {
            if clips[i].active_at(t) {
                clips[i].frame_at(t, (canvas_w, canvas_h))?;
                active.push(i);
            }
        }
        // Effect-applied owned frames (borrowed pass-through
        // clones only when an effect is active).
        let mut owned: Vec<RgbaFrame> = Vec::new();
        let mut specs: Vec<(strandcut_core::EvaluatedProps, f64)> = Vec::new();
        for &i in &active {
            let frame = clips[i]
                .current_frame
                .as_ref()
                .or(clips[i].title_overlay.as_ref());
            let Some(frame) = frame else { continue };
            owned.push(
                apply_effects(frame, &clips[i].clip.p1.effects)
                    .map_err(|e| render_err("apply effects", e))?
                    .into_owned(),
            );
            specs.push((
                clips[i].clip.evaluated_at(t),
                clips[i].transition_weight_at(t),
            ));
        }
        for (frame, (evaluated, weight)) in owned.iter().zip(&specs) {
            layers.push(Layer {
                frame,
                opacity: evaluated.opacity * weight,
                scale: evaluated.scale,
                offset_x: evaluated.offset_x,
                offset_y: evaluated.offset_y,
            });
        }
        let canvas = composite(canvas_w, canvas_h, &layers);
        // RGBA -> YUV420P.
        let mut rgba = ff::frame::Video::new(ff::format::Pixel::RGBA, canvas_w, canvas_h);
        {
            let stride = rgba.stride(0);
            let row_bytes = (canvas_w * 4) as usize;
            let dst = rgba.data_mut(0);
            for row in 0..canvas_h as usize {
                dst[row * stride..row * stride + row_bytes]
                    .copy_from_slice(&canvas.data[row * row_bytes..(row + 1) * row_bytes]);
            }
        }
        let mut yuv = ff::frame::Video::empty();
        scaler
            .run(&rgba, &mut yuv)
            .map_err(|e| render_err("convert to yuv420p", e))?;
        yuv.set_pts(Some(frame_index as i64));
        video_encoder
            .send_frame(&yuv)
            .map_err(|e| render_err("encode video", e))?;
        drain_packets(
            &mut video_encoder,
            &mut octx,
            video_index,
            video_tb,
            video_stream_tb,
        )?;

        // Mix + encode audio up to the end of this frame.
        if let Some(audio_encoder) = &mut audio_encoder {
            let audio_target = ((frame_index + 1) as f64 / fps).min(duration);
            while audio_mixed_until < audio_target - 1e-9 {
                let block_end = (audio_mixed_until + 0.25).min(audio_target);
                let frames = ((block_end - audio_mixed_until) * AUDIO_RATE as f64).round() as usize;
                if frames == 0 {
                    break;
                }
                let mut bus = vec![0.0f32; frames * AUDIO_CHANNELS as usize];
                for clip in clips.iter_mut() {
                    clip.mix_audio(audio_mixed_until, block_end, &mut bus)?;
                }
                soft_clip_in_place(&mut bus);
                audio_buffer.extend(bus);
                audio_mixed_until = block_end;
            }
            while audio_buffer.len() >= audio_frame_size * AUDIO_CHANNELS as usize {
                encode_audio_frame(
                    audio_encoder,
                    &mut octx,
                    audio_index,
                    audio_stream_tb,
                    &mut audio_buffer,
                    audio_frame_size,
                    &mut audio_pts,
                )?;
            }
        }

        progress((frame_index + 1) as f64 / total_frames as f64);
    }

    // Flush audio tail (pad to a full AAC frame).
    if let Some(audio_encoder) = &mut audio_encoder {
        if !audio_buffer.is_empty() {
            let need = audio_frame_size * AUDIO_CHANNELS as usize;
            while audio_buffer.len() < need {
                audio_buffer.push_back(0.0);
            }
            encode_audio_frame(
                audio_encoder,
                &mut octx,
                audio_index,
                audio_stream_tb,
                &mut audio_buffer,
                audio_frame_size,
                &mut audio_pts,
            )?;
        }
    }
    if let Some(audio_encoder) = &mut audio_encoder {
        audio_encoder
            .send_eof()
            .map_err(|e| render_err("flush audio", e))?;
        drain_packets(
            audio_encoder,
            &mut octx,
            audio_index,
            ff::Rational::new(1, AUDIO_RATE as i32),
            audio_stream_tb,
        )?;
    }
    video_encoder
        .send_eof()
        .map_err(|e| render_err("flush video", e))?;
    drain_packets(
        &mut video_encoder,
        &mut octx,
        video_index,
        video_tb,
        video_stream_tb,
    )?;
    if let Some(subtitle_index) = subtitle_index {
        while next_cue < embed_cues.len() {
            write_mov_text_cue(&mut octx, subtitle_index, &embed_cues[next_cue])?;
            next_cue += 1;
        }
    }
    octx.write_trailer()
        .map_err(|e| render_err("write trailer", e))?;
    progress(1.0);
    Ok(())
}

/// Write one mov_text subtitle packet (stream time base
/// 1/1000): payload = u16 BE byte length + UTF-8 text.
fn write_mov_text_cue(
    octx: &mut ff::format::context::Output,
    stream_index: usize,
    cue: &SubtitleCue,
) -> Result<()> {
    let text = cue.text.as_bytes();
    let mut packet = ff::Packet::new(2 + text.len());
    {
        let data = packet.data_mut().expect("packet data");
        data[0] = (text.len() >> 8) as u8;
        data[1] = (text.len() & 0xff) as u8;
        data[2..].copy_from_slice(text);
    }
    packet.set_stream(stream_index);
    packet.set_pts(Some((cue.start_secs * 1000.0).round() as i64));
    packet.set_dts(Some((cue.start_secs * 1000.0).round() as i64));
    packet.set_duration(((cue.end_secs - cue.start_secs) * 1000.0).round() as i64);
    packet
        .write_interleaved(octx)
        .map_err(|e| render_err("mux subtitle packet", e))
}

fn drain_packets(
    encoder: &mut ff::codec::encoder::Encoder,
    octx: &mut ff::format::context::Output,
    stream_index: usize,
    encoder_tb: ff::Rational,
    stream_tb: ff::Rational,
) -> Result<()> {
    loop {
        let mut packet = ff::Packet::empty();
        match encoder.receive_packet(&mut packet) {
            Ok(()) => {
                packet.set_stream(stream_index);
                packet.rescale_ts(encoder_tb, stream_tb);
                packet
                    .write_interleaved(octx)
                    .map_err(|e| render_err("mux packet", e))?;
            }
            Err(ff::Error::Other { errno: 11 }) => break, // EAGAIN (FFmpeg defines it as 11 on all platforms)
            Err(ff::Error::Eof) => break,
            Err(e) => return Err(render_err("receive packet", e)),
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn encode_audio_frame(
    encoder: &mut ff::codec::encoder::Encoder,
    octx: &mut ff::format::context::Output,
    stream_index: usize,
    stream_tb: ff::Rational,
    buffer: &mut VecDeque<f32>,
    frame_size: usize,
    pts: &mut i64,
) -> Result<()> {
    let channels = AUDIO_CHANNELS as usize;
    // Allocate manually: frame::Audio::new does not set the
    // channel count on FFmpeg < 7, so av_frame_get_buffer inside
    // it silently allocates nothing (linesize 0).
    let mut frame = ff::frame::Audio::empty();
    frame.set_format(ff::format::Sample::F32(ff::format::sample::Type::Planar));
    frame.set_samples(frame_size);
    frame.set_ch_layout(ff::ChannelLayout::default_for_channels(
        AUDIO_CHANNELS as u32,
    ));
    frame.set_rate(AUDIO_RATE);
    let alloc = unsafe { ff::ffi::av_frame_get_buffer(frame.as_mut_ptr(), 0) };
    if alloc < 0 {
        return Err(render_err("allocate audio frame", alloc));
    }
    // Deinterleave into planar channel buffers.
    let samples: Vec<f32> = buffer.drain(..frame_size * channels).collect();
    for ch in 0..channels {
        // data_mut(ch) is unusable for planar audio: FFmpeg only
        // sets linesize[0] (per-plane size), linesize[1] is 0.
        let plane =
            unsafe { std::slice::from_raw_parts_mut((*frame.as_ptr()).data[ch], frame_size * 4) };
        for i in 0..frame_size {
            let value = samples[i * channels + ch];
            plane[i * 4..i * 4 + 4].copy_from_slice(&value.to_ne_bytes());
        }
    }
    frame.set_pts(Some(*pts));
    *pts += frame_size as i64;
    encoder
        .send_frame(&frame)
        .map_err(|e| render_err("encode audio", e))?;
    drain_packets(
        encoder,
        octx,
        stream_index,
        ff::Rational::new(1, AUDIO_RATE as i32),
        stream_tb,
    )
}

#[cfg(test)]
mod tests;
