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
mod tests {
    use super::*;
    use std::process::Command as ProcCommand;
    use strandcut_core::{MediaItem, MediaKind, TextStyle, Track};

    fn ffmpeg_ok() -> bool {
        ProcCommand::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn temp_path(tag: &str, ext: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "strandcut-libav-export-{tag}-{}-{}.{ext}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn make_color_media(tag: &str, color: &str, freq: u32) -> PathBuf {
        let path = temp_path(tag, "mp4");
        let status = ProcCommand::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={color}:size=320x240:rate=30:duration=2"),
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency={freq}:duration=2"),
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    }

    fn make_alpha_png() -> PathBuf {
        let path = temp_path("alpha", "png");
        let status = ProcCommand::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=green@0.5:size=320x240,format=rgba",
                "-frames:v",
                "1",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    }

    /// Canvas 320x240@30. Tracks top->bottom: Titles, red
    /// (opacity 0.5, 880Hz), alpha PNG, blue (440Hz). Clips at
    /// [offset, offset+2).
    fn project_fixture(offset: f64, mute_red: bool) -> (Project, TimelineId, Vec<PathBuf>) {
        let blue = make_color_media("blue", "blue", 440);
        let red = make_color_media("red", "red", 880);
        let png = make_alpha_png();
        let mut project = Project::new("libav-export-test");
        let timeline_id = project.active_timeline_id.unwrap();
        project.timelines[0].width = 320;
        project.timelines[0].height = 240;
        project.timelines[0].fps = 30.0;
        project.timelines[0].tracks.clear();
        let mut files = vec![blue.clone(), red.clone(), png.clone()];
        let add_media = |project: &mut Project, path: &Path, kind: MediaKind| {
            let id = project.alloc_id();
            project.media.push(MediaItem {
                id,
                path: path.to_string_lossy().into_owned(),
                kind,
                duration_secs: Some(2.0),
                width: Some(320),
                height: Some(240),
            });
            id
        };
        let blue_id = add_media(&mut project, &blue, MediaKind::Video);
        let red_id = add_media(&mut project, &red, MediaKind::Video);
        let png_id = add_media(&mut project, &png, MediaKind::Image);
        let mk_clip =
            |project: &mut Project, kind: ClipKind, media_id: Option<u64>, opacity: f64| -> Clip {
                Clip {
                    id: project.alloc_id(),
                    kind,
                    media_id,
                    name: "clip".into(),
                    start_secs: offset,
                    duration_secs: 2.0,
                    source_in_secs: 0.0,
                    text: None,
                    text_style: None,
                    opacity,
                    p1: Default::default(),
                }
            };
        // Bottom: blue.
        let mut track = Track::new(project.alloc_id(), "Blue");
        let clip = mk_clip(&mut project, ClipKind::Video, Some(blue_id), 1.0);
        track.clips.push(clip);
        project.timelines[0].tracks.push(track);
        // Alpha PNG.
        let mut track = Track::new(project.alloc_id(), "Overlay");
        let clip = mk_clip(&mut project, ClipKind::Image, Some(png_id), 1.0);
        track.clips.push(clip);
        project.timelines[0].tracks.insert(0, track);
        // Red half opacity.
        let mut track = Track::new(project.alloc_id(), "Red");
        track.muted = mute_red;
        let clip = mk_clip(&mut project, ClipKind::Video, Some(red_id), 0.5);
        track.clips.push(clip);
        project.timelines[0].tracks.insert(0, track);
        // Title on top.
        let mut track = Track::new(project.alloc_id(), "Titles");
        let mut clip = mk_clip(&mut project, ClipKind::Text, None, 1.0);
        clip.text = Some("你好 Strandcut: 100%".into());
        clip.text_style = Some(TextStyle {
            font_size_px: 36.0,
            color: "#FFCC00".into(),
            ..Default::default()
        });
        track.clips.push(clip);
        project.timelines[0].tracks.insert(0, track);
        files.push(temp_path("out", "mp4"));
        (project, timeline_id, files)
    }

    fn goertzel(samples: &[f32], rate: f64, freq: f64) -> f64 {
        let n = samples.len() as f64;
        let k = (n * freq / rate).round();
        let omega = 2.0 * std::f64::consts::PI * k / n;
        let coeff = 2.0 * omega.cos();
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &x in samples {
            let s0 = x as f64 + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        s1 * s1 + s2 * s2 - coeff * s1 * s2
    }

    fn exported_audio_powers(path: &Path) -> (f64, f64, f64) {
        let mut decoder = LibavDecoder::open(path).unwrap();
        decoder.set_want_video(false);
        decoder.set_audio_output(48_000, 2);
        let mut mono = Vec::new();
        while let Some(chunk) = decoder.next_audio_chunk().unwrap() {
            for frame in chunk.samples.as_chunks::<2>().0 {
                mono.push(frame[0]);
            }
        }
        assert!(mono.len() > 48_000, "audio samples {}", mono.len());
        (
            goertzel(&mono, 48_000.0, 440.0),
            goertzel(&mono, 48_000.0, 880.0),
            goertzel(&mono, 48_000.0, 660.0),
        )
    }

    #[test]
    fn libav_export_composites_mixes_and_burns_title() {
        if !ffmpeg_ok() {
            return;
        }
        // 0.5s leading gap -> black frames + silence, total 2.5s.
        let (project, timeline_id, files) = project_fixture(0.5, false);
        let output = files.last().unwrap().clone();
        let cancel = AtomicBool::new(false);
        let mut progress_values = Vec::new();
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output,
            &ExportSettings::default(),
            &mut |f| progress_values.push(f),
            &cancel,
        )
        .unwrap();
        assert!(progress_values.len() > 10);
        assert!(progress_values.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(*progress_values.last().unwrap(), 1.0);

        let mut decoder = LibavDecoder::open(&output).unwrap();
        assert!(decoder.has_video() && decoder.has_audio());
        let duration = decoder.duration_secs().unwrap();
        assert!((duration - 2.5).abs() < 0.15, "duration {duration}");

        // Gap frame is black.
        let gap = decoder.frame_at(0.25).unwrap().unwrap();
        assert_eq!((gap.width, gap.height), (320, 240));
        let [r, g, b, _] = gap.pixel(160, 60);
        assert!(r < 25 && g < 25 && b < 25, "gap pixel {r},{g},{b}");

        // Composite center-top: blue -> green@0.5 -> red@0.5.
        // The lavfi color source stores the PNG premultiplied
        // (0,128,0,127), so green lands at ~32 after both
        // blends; blue showing through (64) proves alpha-over.
        let frame = decoder.frame_at(1.5).unwrap().unwrap();
        let [r, g, b, _] = frame.pixel(160, 60);
        assert!(
            (r as i32 - 128).abs() < 30 && (g as i32 - 32).abs() < 25 && (b as i32 - 64).abs() < 30,
            "composite pixel {r},{g},{b}"
        );
        // Title: yellow-ish pixels in the bottom band.
        let mut yellow = 0usize;
        for y in 170..240 {
            for x in 0..320 {
                let [r, g, b, _] = frame.pixel(x, y);
                if r > 180 && g > 130 && b < 110 {
                    yellow += 1;
                }
            }
        }
        assert!(yellow > 100, "title yellow pixels {yellow}");

        // Both tones present in the mix.
        let (p440, p880, p660) = exported_audio_powers(&output);
        assert!(p440 > p660 * 20.0, "440 power {p440} vs 660 {p660}");
        assert!(p880 > p660 * 20.0, "880 power {p880} vs 660 {p660}");
        for file in files {
            let _ = std::fs::remove_file(file);
        }
    }

    #[test]
    fn libav_export_muted_track_excluded_and_cancel_removes_partial() {
        if !ffmpeg_ok() {
            return;
        }
        let (project, timeline_id, files) = project_fixture(0.0, true);
        let output = files.last().unwrap().clone();
        let cancel = AtomicBool::new(false);
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output,
            &ExportSettings::default(),
            &mut |_| {},
            &cancel,
        )
        .unwrap();
        let (p440, p880, p660) = exported_audio_powers(&output);
        assert!(p440 > p660 * 20.0, "440 power {p440} vs 660 {p660}");
        assert!(p880 < p440 * 0.05, "muted 880 leaked: {p880} vs 440 {p440}");

        // Cancel after the first progress tick: error + no file.
        let cancel = AtomicBool::new(false);
        let err = run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output,
            &ExportSettings::default(),
            &mut |_| cancel.store(true, Ordering::SeqCst),
            &cancel,
        )
        .unwrap_err();
        assert!(matches!(err, ExportError::Cancelled), "{err}");
        assert!(!output.exists(), "partial file left behind");
        for file in files {
            let _ = std::fs::remove_file(file);
        }
    }

    #[test]
    fn libav_export_honors_portrait_canvas_tier_fps_and_crf() {
        if !ffmpeg_ok() {
            return;
        }
        let (mut project, timeline_id, files) = project_fixture(0.0, false);
        // Portrait canvas; export preferences: 720 tier (short
        // side 720 -> 720x1280), 24fps override, CRF 28.
        project.timelines[0].width = 1080;
        project.timelines[0].height = 1920;
        project.timelines[0].fps = 30.0;
        let prefs = strandcut_core::ExportPreferences {
            resolution: strandcut_core::ExportResolution::P720,
            fps: Some(24.0),
            crf: 28,
            audio_bitrate_kbps: 96,
            ..Default::default()
        };
        let settings = ExportSettings::from_preferences(&prefs, (1080, 1920, 30.0));
        let output = files.last().unwrap().clone();
        let cancel = AtomicBool::new(false);
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output,
            &settings,
            &mut |_| {},
            &cancel,
        )
        .unwrap();

        // ffprobe: output geometry, frame rate, duration.
        let probe = ProcCommand::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height,r_frame_rate",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
            ])
            .arg(&output)
            .output()
            .unwrap();
        assert!(probe.status.success());
        let text = String::from_utf8_lossy(&probe.stdout).to_string();
        assert!(text.contains("720,1280,24/1"), "ffprobe: {text}");
        let duration: f64 = text
            .lines()
            .filter_map(|line| line.trim().parse::<f64>().ok())
            .next_back()
            .unwrap_or(0.0);
        assert!((duration - 2.0).abs() < 0.2, "duration {duration}: {text}");
        for file in files {
            let _ = std::fs::remove_file(file);
        }
    }
    /// P1: crossfade transition (ghost freeze past source end),
    /// volume keyframe fade-out, opacity/scale keyframes and a
    /// saturation-0 effect, verified by exported pixels/audio.
    #[test]
    fn libav_export_p1_transition_keyframes_and_effects() {
        use strandcut_core::{
            Effect, EffectKind, Keyframe, KeyframeProperty, Transition, TransitionKind,
        };
        if !ffmpeg_ok() {
            return;
        }
        let blue = make_color_media("p1blue", "blue", 440);
        let red = make_color_media("p1red", "red", 880);
        let output = temp_path("p1out", "mp4");
        let output2 = temp_path("p1out2", "mp4");

        let build = |with_transition: bool| -> (Project, TimelineId) {
            let mut project = Project::new("p1-export-test");
            let timeline_id = project.active_timeline_id.unwrap();
            project.timelines[0].width = 320;
            project.timelines[0].height = 240;
            project.timelines[0].fps = 30.0;
            project.timelines[0].tracks.clear();
            let add_media = |project: &mut Project, path: &Path| {
                let id = project.alloc_id();
                project.media.push(MediaItem {
                    id,
                    path: path.to_string_lossy().into_owned(),
                    kind: MediaKind::Video,
                    duration_secs: Some(2.0),
                    width: Some(320),
                    height: Some(240),
                });
                id
            };
            let blue_id = add_media(&mut project, &blue);
            let red_id = add_media(&mut project, &red);
            let mut track = Track::new(project.alloc_id(), "Track 1");
            let mut blue_clip = Clip::basic(project.alloc_id(), ClipKind::Video, 0.0, 2.0);
            blue_clip.media_id = Some(blue_id);
            // Volume keyframes: full -> silent across the clip.
            blue_clip.p1.keyframes.volume = vec![Keyframe::new(0.0, 1.0), Keyframe::new(1.0, 0.0)];
            track.clips.push(blue_clip);
            let mut red_clip = Clip::basic(project.alloc_id(), ClipKind::Video, 2.0, 2.0);
            red_clip.media_id = Some(red_id);
            if with_transition {
                red_clip.p1.transition_in = Some(Transition {
                    kind: TransitionKind::Crossfade,
                    duration_secs: 1.0,
                });
            }
            track.clips.push(red_clip);
            project.timelines[0].tracks.push(track);
            (project, timeline_id)
        };

        // --- Transition + volume keyframes ---
        let (project, timeline_id) = build(true);
        let cancel = AtomicBool::new(false);
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output,
            &ExportSettings::default(),
            &mut |_| {},
            &cancel,
        )
        .unwrap();
        let mut decoder = LibavDecoder::open(&output).unwrap();
        let duration = decoder.duration_secs().unwrap();
        assert!((duration - 4.0).abs() < 0.15, "duration {duration}");
        // Before the seam: blue. Midpoint 2.5: 50/50 purple
        // (ghost blue frozen past its source end). After: red.
        let frame = decoder.frame_at(1.0).unwrap().unwrap();
        let [r, _, b, _] = frame.pixel(160, 120);
        assert!(b > 180 && r < 60, "pre-seam {r},{b}");
        let frame = decoder.frame_at(2.5).unwrap().unwrap();
        let [r, g, b, _] = frame.pixel(160, 120);
        assert!(
            (r as i32 - 128).abs() < 35 && (b as i32 - 128).abs() < 35 && g < 60,
            "crossfade midpoint {r},{g},{b}"
        );
        let frame = decoder.frame_at(3.5).unwrap().unwrap();
        let [r, _, b, _] = frame.pixel(160, 120);
        assert!(r > 180 && b < 60, "post-transition {r},{b}");

        // Audio windows: early 440 (volume ~1), late 880 with
        // 440 faded out by the volume keyframe + transition.
        let mut audio = LibavDecoder::open(&output).unwrap();
        audio.set_want_video(false);
        audio.set_audio_output(48_000, 2);
        let mut mono = Vec::new();
        while let Some(chunk) = audio.next_audio_chunk().unwrap() {
            for frame in chunk.samples.as_chunks::<2>().0 {
                mono.push(frame[0]);
            }
        }
        let window =
            |from: f64, to: f64| &mono[(from * 48_000.0) as usize..(to * 48_000.0) as usize];
        let early_440 = goertzel(window(0.1, 0.6), 48_000.0, 440.0);
        let early_880 = goertzel(window(0.1, 0.6), 48_000.0, 880.0);
        assert!(
            early_440 > early_880 * 20.0,
            "early {early_440} vs {early_880}"
        );
        let late_440 = goertzel(window(3.2, 3.8), 48_000.0, 440.0);
        let late_880 = goertzel(window(3.2, 3.8), 48_000.0, 880.0);
        assert!(late_880 > late_440 * 20.0, "late {late_880} vs {late_440}");
        // Volume keyframe: RMS late in the blue clip (1.6-1.9,
        // gain ~0.1) far below early (0.1-0.4, gain ~0.9).
        let rms = |samples: &[f32]| {
            (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
        };
        assert!(
            rms(window(1.6, 1.9)) < rms(window(0.1, 0.4)) * 0.35,
            "volume fade rms {} vs {}",
            rms(window(1.6, 1.9)),
            rms(window(0.1, 0.4))
        );

        // --- Opacity/scale keyframes + saturation 0 ---
        let (mut project, timeline_id) = build(false);
        // Move red above blue (own track, same span as blue is
        // not possible here: red is [2,4); instead overlap by
        // moving it to [0,2) on a top track).
        let red_clip = project.timelines[0].tracks[0].clips.remove(1);
        let mut top = Track::new(project.alloc_id(), "Top");
        let mut red_clip = red_clip;
        red_clip.start_secs = 0.0;
        red_clip.p1.keyframes.opacity = vec![Keyframe::new(0.0, 0.0), Keyframe::new(1.0, 1.0)];
        red_clip.p1.keyframes.scale = vec![Keyframe::new(0.0, 0.5), Keyframe::new(1.0, 0.5)];
        red_clip.p1.effects.push(Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Saturation)
        });
        top.clips.push(red_clip);
        project.timelines[0].tracks.insert(0, top);
        let _ = KeyframeProperty::Opacity; // (enum referenced for clarity)
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output2,
            &ExportSettings::default(),
            &mut |_| {},
            &cancel,
        )
        .unwrap();
        let mut decoder = LibavDecoder::open(&output2).unwrap();
        // Early: opacity ~0.05, center still blue.
        let frame = decoder.frame_at(0.1).unwrap().unwrap();
        let [r, _, b, _] = frame.pixel(160, 120);
        assert!(b > 150 && r < 80, "opacity fade start {r},{b}");
        // Late: opacity ~0.95, scale 0.5, saturation 0: center
        // gray (desaturated red), corner still blue.
        let frame = decoder.frame_at(1.9).unwrap().unwrap();
        let [r, g, b, _] = frame.pixel(160, 120);
        assert!(
            (r as i32 - g as i32).abs() < 25 && (g as i32 - b as i32).abs() < 25 && r > 40,
            "desaturated center {r},{g},{b}"
        );
        let [r, _, b, _] = frame.pixel(8, 8);
        assert!(b > 150 && r < 80, "scale corner {r},{b}");

        for file in [blue, red, output, output2] {
            let _ = std::fs::remove_file(file);
        }
    }

    fn probe_streams(path: &Path) -> String {
        let probe = ProcCommand::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name,codec_tag_string",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(probe.status.success());
        String::from_utf8_lossy(&probe.stdout).to_string()
    }

    /// P1 remainder: subtitle burn+embed, 2x speed (duration
    /// halved, pitch preserved), HEVC hvc1, AV1 encode.
    #[test]
    fn libav_export_subtitles_speed_and_codecs() {
        use strandcut_core::SubtitleExportMode;
        if !ffmpeg_ok() {
            return;
        }
        let blue = make_color_media("subspeed", "blue", 440);
        let mut project = Project::new("subtitle-speed-codec-test");
        let timeline_id = project.active_timeline_id.unwrap();
        project.timelines[0].width = 320;
        project.timelines[0].height = 240;
        project.timelines[0].fps = 30.0;
        project.timelines[0].tracks.clear();
        let media_id = project.alloc_id();
        project.media.push(MediaItem {
            id: media_id,
            path: blue.to_string_lossy().into_owned(),
            kind: MediaKind::Video,
            duration_secs: Some(2.0),
            width: Some(320),
            height: Some(240),
        });
        // 2s source at 2x = 1s timeline.
        let mut clip = Clip::basic(project.alloc_id(), ClipKind::Video, 0.0, 1.0);
        clip.media_id = Some(media_id);
        clip.p1.speed = 2.0;
        let mut track = Track::new(project.alloc_id(), "Track 1");
        track.clips.push(clip);
        project.timelines[0].tracks.push(track);
        // Subtitle cue over most of the clip.
        let mut cue = Clip::basic(project.alloc_id(), ClipKind::Subtitle, 0.1, 0.8);
        cue.text = Some("你好字幕 Subtitle".into());
        cue.text_style = Some(TextStyle::subtitle_default());
        let mut track = Track::new(project.alloc_id(), "Subtitles");
        track.clips.push(cue);
        project.timelines[0].tracks.insert(0, track);

        let cancel = AtomicBool::new(false);
        let output = temp_path("subboth", "mp4");
        let settings = ExportSettings {
            subtitle_mode: SubtitleExportMode::Both,
            ..Default::default()
        };
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &output,
            &settings,
            &mut |_| {},
            &cancel,
        )
        .unwrap();

        // Duration halved by 2x speed.
        let mut decoder = LibavDecoder::open(&output).unwrap();
        let duration = decoder.duration_secs().unwrap();
        assert!((duration - 1.0).abs() < 0.15, "duration {duration}");
        // Burned subtitle: near-white pixels in the bottom band
        // over the blue background (dark box + white text).
        let frame = decoder.frame_at(0.5).unwrap().unwrap();
        let mut white = 0usize;
        for y in 180..240 {
            for x in 0..320 {
                let [r, g, b, _] = frame.pixel(x, y);
                if r > 200 && g > 200 && b > 200 {
                    white += 1;
                }
            }
        }
        assert!(white > 50, "subtitle white pixels {white}");
        // Embedded mov_text stream present and extractable.
        let streams = probe_streams(&output);
        assert!(
            streams.contains("mov_text,subtitle,tx3g"),
            "streams: {streams}"
        );
        let extract = ProcCommand::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-map", "0:s:0", "-f", "srt", "-"])
            .output()
            .unwrap();
        assert!(extract.status.success());
        let srt = String::from_utf8_lossy(&extract.stdout).to_string();
        assert!(srt.contains("你好字幕 Subtitle"), "extracted srt: {srt}");
        // Pitch preserved: 440Hz dominates, not shifted to 880.
        let mut audio = LibavDecoder::open(&output).unwrap();
        audio.set_want_video(false);
        audio.set_audio_output(48_000, 2);
        let mut mono = Vec::new();
        while let Some(chunk) = audio.next_audio_chunk().unwrap() {
            for frame in chunk.samples.as_chunks::<2>().0 {
                mono.push(frame[0]);
            }
        }
        assert!(mono.len() > 24_000, "audio samples {}", mono.len());
        let p440 = goertzel(&mono, 48_000.0, 440.0);
        let p880 = goertzel(&mono, 48_000.0, 880.0);
        assert!(
            p440 > p880 * 10.0,
            "pitch shifted? 440 {p440} vs 880 {p880}"
        );

        // HEVC: codec_name=hevc with hvc1 tag.
        let hevc_out = temp_path("hevc", "mp4");
        let settings = ExportSettings {
            codec: ExportCodec::Hevc,
            subtitle_mode: SubtitleExportMode::None,
            ..Default::default()
        };
        run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &hevc_out,
            &settings,
            &mut |_| {},
            &cancel,
        )
        .unwrap();
        let streams = probe_streams(&hevc_out);
        assert!(streams.contains("hevc,video,hvc1"), "streams: {streams}");

        // AV1 (libsvtav1): verify when the encoder exists in
        // this FFmpeg build; report timing for the record.
        let av1_out = temp_path("av1", "mp4");
        let settings = ExportSettings {
            codec: ExportCodec::Av1,
            subtitle_mode: SubtitleExportMode::None,
            ..Default::default()
        };
        let started = std::time::Instant::now();
        match run_export_libav(
            &project,
            timeline_id,
            Path::new("."),
            &av1_out,
            &settings,
            &mut |_| {},
            &cancel,
        ) {
            Ok(()) => {
                eprintln!("AV1 export of 1s 320x240@30 took {:?}", started.elapsed());
                let streams = probe_streams(&av1_out);
                assert!(streams.contains("av1,video"), "streams: {streams}");
            }
            Err(ExportError::EncoderUnavailable(message)) => {
                eprintln!("AV1 encoder unavailable here: {message}");
            }
            Err(error) => panic!("AV1 export failed: {error}"),
        }

        for file in [blue, output, hevc_out, av1_out] {
            let _ = std::fs::remove_file(file);
        }
    }
}
