//! Linked-libav multi-track playback engine (feature `libav`).
//!
//! Up to [`MAX_LANES`] clips decode concurrently, one decode
//! worker thread per lane (reusing `decode_thread`, bounded
//! channels, generation-guarded seeks). Each tick the player
//! assigns segments overlapping the playhead (+ audio lookahead)
//! to lanes — topmost tracks first when more than MAX_LANES are
//! active; excess lower layers are dropped for that span and
//! `over_lane_limit` is set so the GUI can say so — composites
//! the due frames bottom-to-top at preview-canvas resolution
//! (≤960 wide, CPU alpha-over, contain-fit letterbox), and mixes
//! every unmuted lane's audio into one bus with a soft limiter.
//!
//! Sync: audio-master clock when a device exists (position from
//! samples actually played), wall-clock fallback otherwise
//! (headless/no sound card), exactly as the single-track player.
//! Gaps composite black and mix silence. Titles stay on the
//! Slint overlay in preview (export burns them into the
//! composite; font rendering may differ slightly).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use strandcut_media::compose::{
    mix_into_with_stereo_gain, pan_gains, preview_canvas_dimensions, soft_clip_in_place,
};
use strandcut_media::decode::RgbaFrame;
use strandcut_media::loudness::{LoudnessMeter, LoudnessReadings};
use strandcut_media::scheduler::{ForegroundGate, Priority};

use crate::composite_worker::{CompositeLayer, CompositeRequest, CompositeWorker};
use crate::decode_thread::{DecodeEvent, DecodeThread, QueuedAudio, SegmentRequest};
use crate::frame_queue::{FrameQueue, FRAME_QUEUE_CAPACITY};
use crate::playback::{AudioClock, PlaybackClock};
use crate::session::PlaybackSegment;

/// Concurrent decode lanes (active clips). Beyond this, lower
/// layers are dropped (topmost tracks win).
pub const MAX_LANES: usize = 4;
/// Audio buffered ahead of the playhead, seconds.
const AUDIO_BUFFER_SECS: f64 = 0.5;
/// Mix block size, seconds.
const MIX_BLOCK_SECS: f64 = 0.1;

struct AudioOutput {
    _stream: cpal::Stream,
    ring: Arc<Mutex<VecDeque<f32>>>,
    /// Samples actually delivered from the ring (not silence).
    played_samples: Arc<AtomicU64>,
    /// Samples filled with silence because the ring was empty
    /// (diagnostic, read by tests).
    #[cfg_attr(not(test), allow(dead_code))]
    underrun_samples: Arc<AtomicU64>,
    sample_rate: u32,
    channels: u16,
}

/// Convert the f32 mix bus into whatever sample format the
/// device exposes, counting real vs underrun samples so the
/// audio clock never advances over silence.
fn fill_cpal_output<T: cpal::SizedSample + cpal::FromSample<f32>>(
    output: &mut [T],
    channels: u16,
    ring: &Arc<Mutex<VecDeque<f32>>>,
    played: &Arc<AtomicU64>,
    underrun: &Arc<AtomicU64>,
) {
    let mut ring = ring.lock().unwrap();
    let channels = channels.max(1) as usize;
    let mut good = 0u64;
    let mut missing = 0u64;
    for frame in output.chunks_exact_mut(channels) {
        for sample in frame.iter_mut() {
            match ring.pop_front() {
                Some(value) => {
                    *sample = T::from_sample(value);
                    good += 1;
                }
                None => {
                    *sample = T::EQUILIBRIUM;
                    missing += 1;
                }
            }
        }
    }
    played.fetch_add(good, Ordering::Relaxed);
    underrun.fetch_add(missing, Ordering::Relaxed);
}

fn build_cpal_stream<T: cpal::SizedSample + cpal::FromSample<f32> + 'static>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: u16,
    ring: &Arc<Mutex<VecDeque<f32>>>,
    played: &Arc<AtomicU64>,
    underrun: &Arc<AtomicU64>,
) -> Result<cpal::Stream, cpal::Error> {
    let callback_ring = ring.clone();
    let callback_played = played.clone();
    let callback_underrun = underrun.clone();
    device.build_output_stream(
        config,
        move |output: &mut [T], _| {
            fill_cpal_output(
                output,
                channels,
                &callback_ring,
                &callback_played,
                &callback_underrun,
            )
        },
        |error| eprintln!("strandcut audio output error: {error}"),
        None,
    )
}

impl AudioOutput {
    fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no audio output device".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("audio output config: {e}"))?;
        let config: cpal::StreamConfig = supported.into();
        let channels = config.channels;
        let sample_rate = config.sample_rate;
        let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let played_samples = Arc::new(AtomicU64::new(0));
        let underrun_samples = Arc::new(AtomicU64::new(0));
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build_cpal_stream::<f32>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            cpal::SampleFormat::I16 => build_cpal_stream::<i16>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            cpal::SampleFormat::U16 => build_cpal_stream::<u16>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            cpal::SampleFormat::I32 => build_cpal_stream::<i32>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            cpal::SampleFormat::U32 => build_cpal_stream::<u32>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            cpal::SampleFormat::F64 => build_cpal_stream::<f64>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            cpal::SampleFormat::U8 => build_cpal_stream::<u8>(
                &device,
                config,
                channels,
                &ring,
                &played_samples,
                &underrun_samples,
            ),
            other => {
                return Err(format!(
                    "audio device sample format {other:?} not supported"
                ))
            }
        }
        .map_err(|e| format!("open audio output: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("start audio output: {e}"))?;
        Ok(AudioOutput {
            _stream: stream,
            ring,
            played_samples,
            underrun_samples,
            sample_rate,
            channels,
        })
    }

    fn push(&self, samples: &[f32]) {
        self.ring.lock().unwrap().extend(samples.iter().copied());
    }

    fn buffered_secs(&self) -> f64 {
        let len = self.ring.lock().unwrap().len();
        len as f64 / (self.sample_rate as f64 * self.channels as f64)
    }

    fn clear(&self) {
        self.ring.lock().unwrap().clear();
    }

    /// Frames of real (non-silence) audio delivered by the device.
    /// Underrun silence is not counted in `played_samples`, so the
    /// audio clock pauses instead of running past undecoded chunks.
    fn played_frames(&self) -> u64 {
        self.played_samples.load(Ordering::Relaxed) / self.channels.max(1) as u64
    }

    #[cfg(test)]
    fn underrun_samples(&self) -> u64 {
        self.underrun_samples.load(Ordering::Relaxed)
    }
}

/// One decode lane: a worker thread plus its queues/state for
/// the segment currently assigned to it.
struct Lane {
    thread: DecodeThread,
    segment: Option<usize>,
    generation: u64,
    frame_queue: FrameQueue<RgbaFrame>,
    last_frame: Option<RgbaFrame>,
    audio_pending: VecDeque<QueuedAudio>,
    has_audio: Option<bool>,
    ended: bool,
}

impl Lane {
    fn with_gate(gate: &ForegroundGate) -> Self {
        Lane {
            thread: DecodeThread::spawn_with_gate(gate.clone()),
            segment: None,
            generation: 0,
            frame_queue: FrameQueue::new(FRAME_QUEUE_CAPACITY),
            last_frame: None,
            audio_pending: VecDeque::new(),
            has_audio: None,
            ended: false,
        }
    }

    fn reset(&mut self, generation: u64) {
        self.generation = generation;
        self.segment = None;
        self.frame_queue.clear();
        self.last_frame = None;
        self.audio_pending.clear();
        self.has_audio = None;
        self.ended = false;
        self.thread.pause();
        self.thread.drain();
    }
}

/// Multi-track playback over a fixed segment snapshot.
pub struct Player {
    segments: Vec<PlaybackSegment>,
    duration_secs: f64,
    canvas_w: u32,
    canvas_h: u32,
    lanes: Vec<Lane>,
    generation: u64,
    compositor: CompositeWorker,
    composite_generation: u64,
    audio: Option<AudioOutput>,
    pub audio_error: Option<String>,
    /// True when more than MAX_LANES clips were active and lower
    /// layers were dropped (GUI status hint).
    pub over_lane_limit: bool,
    wall_clock: PlaybackClock,
    audio_clock: Option<AudioClock>,
    playing: bool,
    gate: ForegroundGate,
    position_secs: f64,
    audio_queued_until: f64,
    /// Wall-clock instant when the audio filler first started
    /// waiting for an assigned lane's audio (None = not waiting).
    /// Bounds the wait so a broken lane cannot freeze playback.
    audio_waiting_since: Option<Instant>,
    /// Lane indices that produced the last composited frame;
    /// a change (segment start/end/gap) forces one recomposite.
    last_active: Vec<usize>,
    /// Peak levels (L, R) of the most recently mixed bus
    /// block, for the timeline meters (adaptation #14).
    /// `None` until a block is mixed (no device / not
    /// playing): the meters show "no signal", never a fake
    /// level.
    last_levels: Option<(f32, f32)>,
    /// Per-track contribution peaks (track_index -> (L, R))
    /// from the most recently mixed block, for mixer strip
    /// meters (adaptation #10). Pre-limiter contribution.
    track_levels: std::collections::HashMap<usize, (f32, f32)>,
    /// BS.1770 meter fed with the mixed bus (study #13);
    /// created with the audio device rate, reset per player
    /// (integrated = this playback run).
    loudness: Option<LoudnessMeter>,
    /// Last effect-chain error (e.g. missing LUT file),
    /// surfaced once by the GUI status bar; the frame falls
    /// back to un-effected rather than blanking.
    effect_error: Option<String>,
}

impl Player {
    /// `canvas_w/h` are the timeline canvas; compositing happens
    /// at preview size (width capped at 960).
    pub fn new(
        segments: Vec<PlaybackSegment>,
        duration_secs: f64,
        canvas_w: u32,
        canvas_h: u32,
    ) -> Self {
        Self::with_gate(
            segments,
            duration_secs,
            canvas_w,
            canvas_h,
            ForegroundGate::new(),
        )
    }

    /// Player sharing the GUI foreground gate: lane prefetch
    /// stamps it so background thumbnail/waveform work yields
    /// during playback (scheduler priorities, study #8).
    pub fn with_gate(
        segments: Vec<PlaybackSegment>,
        duration_secs: f64,
        canvas_w: u32,
        canvas_h: u32,
        gate: ForegroundGate,
    ) -> Self {
        let (audio, audio_error) = match AudioOutput::open() {
            Ok(output) => (Some(output), None),
            Err(message) => (None, Some(message)),
        };
        let (canvas_w, canvas_h) = preview_canvas_dimensions(canvas_w, canvas_h);
        let loudness = audio
            .as_ref()
            .map(|output| LoudnessMeter::new(output.sample_rate));
        Player {
            segments,
            duration_secs,
            canvas_w,
            canvas_h,
            lanes: (0..MAX_LANES).map(|_| Lane::with_gate(&gate)).collect(),
            generation: 0,
            compositor: CompositeWorker::new(),
            composite_generation: 0,
            audio,
            audio_error,
            over_lane_limit: false,
            wall_clock: PlaybackClock::new(),
            audio_clock: None,
            playing: false,
            gate,
            position_secs: 0.0,
            audio_queued_until: 0.0,
            audio_waiting_since: None,
            last_active: Vec::new(),
            last_levels: None,
            track_levels: std::collections::HashMap::new(),
            loudness,
            effect_error: None,
        }
    }

    pub fn has_audio_output(&self) -> bool {
        self.audio.is_some()
    }

    /// Latest mixed-bus peak levels (L, R), 0..=1.
    pub fn levels(&self) -> Option<(f32, f32)> {
        self.last_levels
    }

    /// Per-track contribution peaks from the last mixed
    /// block (mixer strip meters).
    pub fn track_levels(&self) -> &std::collections::HashMap<usize, (f32, f32)> {
        &self.track_levels
    }

    /// BS.1770 readings for this playback run (None without
    /// an audio device: no bus is mixed, so no fake numbers).
    pub fn loudness(&self) -> Option<LoudnessReadings> {
        self.loudness.as_ref().map(|meter| meter.readings())
    }

    /// Take the pending effect-chain error, if any.
    pub fn take_effect_error(&mut self) -> Option<String> {
        self.effect_error.take()
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn position_secs(&self) -> f64 {
        self.position_secs
    }

    pub fn dropped_late_frames(&self) -> u64 {
        self.lanes.iter().map(|l| l.frame_queue.dropped_late).sum()
    }

    fn reset_lanes(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        for lane in &mut self.lanes {
            lane.reset(generation);
        }
        self.over_lane_limit = false;
        self.last_active.clear();
        self.composite_generation += 1;
    }

    pub fn play_from(&mut self, timeline_secs: f64, now: Instant) -> Result<(), String> {
        self.gate.note_foreground(Priority::Prefetch);
        self.position_secs = timeline_secs.clamp(0.0, self.duration_secs);
        self.reset_lanes();
        if let Some(audio) = &self.audio {
            audio.clear();
            let mut clock = AudioClock::new(audio.sample_rate);
            clock.anchor(self.position_secs, audio.played_frames());
            self.audio_clock = Some(clock);
        }
        self.wall_clock.start(self.position_secs, now);
        self.audio_queued_until = self.position_secs;
        self.audio_waiting_since = None;
        self.playing = true;
        Ok(())
    }

    pub fn pause(&mut self, now: Instant) {
        self.position_secs = self.current_position(now);
        self.wall_clock.pause(now);
        self.playing = false;
        self.last_levels = None;
        if let Some(audio) = &self.audio {
            audio.clear();
        }
        self.reset_lanes();
    }

    pub fn seek(&mut self, timeline_secs: f64, now: Instant) {
        let was_playing = self.playing;
        self.position_secs = timeline_secs.clamp(0.0, self.duration_secs);
        self.reset_lanes();
        if let Some(audio) = &self.audio {
            audio.clear();
            if let Some(clock) = &mut self.audio_clock {
                clock.anchor(self.position_secs, audio.played_frames());
            }
        }
        self.wall_clock.seek(self.position_secs, now);
        self.audio_queued_until = self.position_secs;
        self.audio_waiting_since = None;
        self.playing = was_playing;
    }

    fn current_position(&self, now: Instant) -> f64 {
        if !self.playing {
            return self.position_secs;
        }
        if let (Some(audio), Some(clock)) = (&self.audio, &self.audio_clock) {
            clock.position(audio.played_frames())
        } else {
            self.wall_clock.position(now)
        }
    }

    /// Advance playback; returns (position, composited frame if
    /// any lane produced a due frame or the active set changed,
    /// ended). Never blocks on decoding.
    pub fn tick(&mut self, now: Instant) -> Result<(f64, Option<RgbaFrame>, bool), String> {
        if !self.playing {
            return Ok((self.position_secs, None, false));
        }
        let position = self.current_position(now);
        if position >= self.duration_secs {
            self.position_secs = self.duration_secs;
            self.playing = false;
            if let Some(audio) = &self.audio {
                audio.clear();
            }
            self.reset_lanes();
            return Ok((self.position_secs, None, true));
        }
        self.position_secs = position;
        self.assign_lanes(position);
        self.drain_lanes(position)?;
        self.fill_audio(position, now);

        // Composite only when a lane has a newly-due frame or
        // the active layer set changed (segment start/end/gap).
        // At 50fps a frame arrives every 20ms, so compositing on
        // every 50ms tick used to redo ~2MB of RGBA work for the
        // same frame and starved the GUI thread.
        let mut dirty = false;
        for lane in &mut self.lanes {
            if let Some(queued) = lane.frame_queue.take_due(position, lane.generation) {
                lane.last_frame = Some(queued.frame);
                dirty = true;
            }
        }
        let active: Vec<usize> = self
            .lanes
            .iter()
            .enumerate()
            .filter_map(|(lane_index, lane)| {
                let index = lane.segment?;
                let segment = &self.segments[index];
                (lane.last_frame.is_some()
                    && position >= segment.start_secs
                    && position < segment.render_end_secs())
                .then_some(lane_index)
            })
            .collect();
        let active_changed = active != self.last_active;
        if dirty || active_changed {
            self.last_active = active;
            self.submit_composite(position);
        }
        let frame = self.take_composite();
        Ok((position, frame, false))
    }

    /// Hand owned layer frames to the compositing worker; the GUI
    /// thread never runs the 960x540 pixel loop or effect chains.
    fn submit_composite(&mut self, position: f64) {
        // Bottom-to-top: highest track_index first; on the same
        // track the outgoing transition ghost (earlier start)
        // renders below the incoming clip.
        let mut active: Vec<usize> = Vec::new();
        for (lane_index, lane) in self.lanes.iter().enumerate() {
            let Some(index) = lane.segment else { continue };
            let segment = &self.segments[index];
            if position < segment.start_secs || position >= segment.render_end_secs() {
                continue;
            }
            if lane.last_frame.is_some() {
                active.push(lane_index);
            }
        }
        active.sort_by_key(|&lane_index| {
            let segment = &self.segments[self.lanes[lane_index].segment.unwrap()];
            (
                std::cmp::Reverse(segment.track_index),
                segment.start_secs.to_bits(),
            )
        });
        let layers: Vec<CompositeLayer> = active
            .into_iter()
            .map(|lane_index| {
                let segment = &self.segments[self.lanes[lane_index].segment.unwrap()];
                CompositeLayer {
                    frame: self.lanes[lane_index].last_frame.as_ref().unwrap().clone(),
                    evaluated: segment.clip.evaluated_at(position),
                    weight: segment.transition_weight_at(position),
                    effects: segment.clip.p1.effects.clone(),
                }
            })
            .collect();
        self.compositor.submit(CompositeRequest {
            generation: self.composite_generation,
            canvas_w: self.canvas_w,
            canvas_h: self.canvas_h,
            layers,
        });
    }

    /// Take the newest finished composite for the current
    /// generation (older results after a seek are discarded).
    fn take_composite(&mut self) -> Option<RgbaFrame> {
        let mut frame = None;
        while let Some(result) = self.compositor.take_result() {
            if result.generation == self.composite_generation {
                if let Some(message) = result.effect_error {
                    self.effect_error = Some(message);
                }
                frame = Some(result.frame);
            }
        }
        frame
    }

    /// Assign segments overlapping [position, position+lookahead]
    /// to lanes, topmost tracks first; release lanes whose
    /// segment ended.
    fn assign_lanes(&mut self, position: f64) {
        let lookahead_end = position + AUDIO_BUFFER_SECS + MIX_BLOCK_SECS;
        // Release finished lanes.
        for lane in &mut self.lanes {
            if let Some(index) = lane.segment {
                if self.segments[index].render_end_secs() <= position {
                    self.generation += 1;
                    lane.reset(self.generation);
                }
            }
        }
        // Candidates not yet assigned, topmost first.
        let assigned: Vec<usize> = self.lanes.iter().filter_map(|l| l.segment).collect();
        let mut candidates: Vec<usize> = self
            .segments
            .iter()
            .enumerate()
            .filter(|(index, s)| {
                !assigned.contains(index)
                    && s.render_end_secs() > position
                    && s.start_secs < lookahead_end
            })
            .map(|(index, _)| index)
            .collect();
        candidates.sort_by_key(|&i| (self.segments[i].track_index, i));
        self.over_lane_limit = false;
        for index in candidates {
            let Some(lane) = self.lanes.iter_mut().find(|l| l.segment.is_none()) else {
                // More active clips than lanes: lower layers
                // (later in topmost-first order) are dropped.
                if self.segments[index].start_secs <= position
                    && position < self.segments[index].render_end_secs()
                {
                    self.over_lane_limit = true;
                }
                continue;
            };
            self.generation += 1;
            let generation = self.generation;
            lane.reset(generation);
            lane.segment = Some(index);
            let (audio_rate, audio_channels) = match &self.audio {
                Some(audio) => (audio.sample_rate, audio.channels),
                None => (48_000, 2),
            };
            lane.thread.play_segment(SegmentRequest {
                generation,
                segment_index: index,
                segment: self.segments[index].clone(),
                audio_rate,
                audio_channels,
            });
        }
    }

    fn drain_lanes(&mut self, position: f64) -> Result<(), String> {
        for lane in &mut self.lanes {
            while let Some(event) = lane.thread.try_recv_event() {
                match event {
                    DecodeEvent::Opened {
                        generation,
                        segment_index,
                        has_audio,
                        ..
                    } => {
                        if generation == lane.generation && lane.segment == Some(segment_index) {
                            lane.has_audio = Some(has_audio);
                        }
                    }
                    DecodeEvent::Ended {
                        generation,
                        segment_index,
                    } => {
                        if generation == lane.generation && lane.segment == Some(segment_index) {
                            lane.ended = true;
                        }
                    }
                    DecodeEvent::Error {
                        generation,
                        message,
                    } => {
                        if generation == lane.generation {
                            return Err(message);
                        }
                    }
                    DecodeEvent::StillFrame { .. } => {}
                }
            }
            while !lane.frame_queue.is_full() {
                let Some(frame) = lane.thread.try_recv_video() else {
                    break;
                };
                if frame.generation == lane.generation {
                    lane.frame_queue.push(frame);
                }
            }
            // Pre-roll chunks from a keyframe seek before the
            // playhead can never be mixed; drop them so they do
            // not occupy the pending window and stall delivery.
            while lane
                .audio_pending
                .front()
                .map(|a| a.timeline_start_secs + a.chunk.duration_secs() <= position)
                .unwrap_or(false)
            {
                lane.audio_pending.pop_front();
            }
            while lane.audio_pending.len() < 256 {
                let Some(audio) = lane.thread.try_recv_audio() else {
                    break;
                };
                if audio.generation != lane.generation {
                    continue;
                }
                if audio.timeline_start_secs + audio.chunk.duration_secs() <= position {
                    continue;
                }
                lane.audio_pending.push_back(audio);
            }
        }
        Ok(())
    }

    /// Mix audio blocks up to AUDIO_BUFFER_SECS ahead. A block is
    /// held back while an assigned unmuted lane that should
    /// contribute has not delivered yet (brief ring underrun
    /// beats desync); a 500ms cap prevents a broken lane from
    /// freezing playback forever.
    fn fill_audio(&mut self, position: f64, now: Instant) {
        let Some(audio) = &self.audio else {
            return;
        };
        let (rate, channels) = (audio.sample_rate, audio.channels);
        while audio.buffered_secs() < AUDIO_BUFFER_SECS {
            let block_start = self.audio_queued_until.max(position);
            if block_start >= self.duration_secs {
                break;
            }
            let block_end = (block_start + MIX_BLOCK_SECS).min(self.duration_secs);
            // Wait for lanes that owe audio for this block?
            let waiting = self.lanes.iter().any(|lane| {
                let Some(index) = lane.segment else {
                    return false;
                };
                let segment = &self.segments[index];
                !segment.muted
                    && lane.has_audio != Some(false)
                    && !lane.ended
                    && segment.start_secs < block_end
                    && segment.render_end_secs() > block_start
                    && lane
                        .audio_pending
                        .back()
                        .map(|a| a.timeline_start_secs + a.chunk.duration_secs() < block_end)
                        .unwrap_or(true)
            });
            if waiting {
                let since = self.audio_waiting_since.get_or_insert(now);
                // Never inject silence ahead of a lane that owes
                // audio: the audio clock pauses on underrun, so
                // once real chunks arrive they are mixed at their
                // true timeline position instead of being discarded
                // as "late" against a buffer of synthetic silence.
                // Re-anchor the mix cursor periodically while the
                // ring is empty in case it drifted ahead.
                if now.duration_since(*since) < Duration::from_millis(500)
                    || audio.buffered_secs() >= 0.02
                {
                    break;
                }
                audio.clear();
                self.audio_queued_until = position;
                self.audio_waiting_since = None;
                continue;
            } else {
                self.audio_waiting_since = None;
            }
            let frames = ((block_end - block_start) * rate as f64).round() as usize;
            if frames == 0 {
                break;
            }
            self.track_levels.clear();
            let mut bus = vec![0.0f32; frames * channels as usize];
            for lane in &mut self.lanes {
                let Some(index) = lane.segment else { continue };
                let segment = &self.segments[index];
                if segment.muted {
                    // Still drain pending so it cannot pile up.
                    while lane
                        .audio_pending
                        .front()
                        .map(|a| a.timeline_start_secs + a.chunk.duration_secs() <= block_end)
                        .unwrap_or(false)
                    {
                        lane.audio_pending.pop_front();
                    }
                    continue;
                }
                let peaks = mix_lane_audio(
                    lane,
                    segment,
                    block_start,
                    block_end,
                    rate,
                    channels,
                    &mut bus,
                );
                let entry = self
                    .track_levels
                    .entry(segment.track_index)
                    .or_insert((0.0, 0.0));
                entry.0 = entry.0.max(peaks.0);
                entry.1 = entry.1.max(peaks.1);
            }
            soft_clip_in_place(&mut bus);
            self.last_levels = Some(bus_peaks(&bus, channels));
            if let Some(meter) = &mut self.loudness {
                meter.push(&bus, channels as usize);
            }
            audio.push(&bus);
            self.audio_queued_until = block_end;
        }
    }
}

/// Peak absolute sample per side of an interleaved mix bus.
/// Mono feeds both meters; channels beyond stereo fold into
/// their side by index parity. Empty bus = silence (0, 0).
pub fn bus_peaks(bus: &[f32], channels: u16) -> (f32, f32) {
    let channels = (channels as usize).max(1);
    let (mut left, mut right) = (0.0f32, 0.0f32);
    for frame in bus.chunks(channels) {
        for (index, sample) in frame.iter().enumerate() {
            let peak = sample.abs().min(1.0);
            if channels == 1 || index % 2 == 0 {
                left = left.max(peak);
            }
            if channels == 1 || index % 2 == 1 {
                right = right.max(peak);
            }
        }
    }
    (left, right)
}

/// Copy one lane's pending audio overlapping [start, end) into
/// the mix bus, consuming chunks that end within the block.
fn mix_lane_audio(
    lane: &mut Lane,
    segment: &PlaybackSegment,
    start: f64,
    end: f64,
    rate: u32,
    channels: u16,
    bus: &mut [f32],
) -> (f32, f32) {
    let channels = channels as usize;
    let mut peaks = (0.0f32, 0.0f32);
    // Fast path: when neither volume keyframes nor transitions are
    // active, gain is constant across the whole mix block — no
    // per-frame keyframe evaluation at all.
    let static_gain = if segment.clip.p1.keyframes.volume.is_empty()
        && segment.transition_in.is_none()
        && segment.transition_out.is_none()
    {
        Some(segment.clip.p1.volume * segment.gain)
    } else {
        None
    };
    while let Some(queued) = lane.audio_pending.front() {
        let chunk_start = queued.timeline_start_secs;
        let chunk_end = chunk_start + queued.chunk.duration_secs();
        if chunk_end <= start {
            lane.audio_pending.pop_front();
            continue;
        }
        if chunk_start >= end {
            break;
        }
        let copy_start = chunk_start.max(start).max(segment.start_secs);
        let copy_end = chunk_end.min(end).min(segment.render_end_secs());
        if copy_end > copy_start {
            let src_offset = ((copy_start - chunk_start) * rate as f64) as usize;
            let dst_offset = ((copy_start - start) * rate as f64) as usize;
            let frames = ((copy_end - copy_start) * rate as f64) as usize;
            let samples = &queued.chunk.samples;
            let src = &samples
                [src_offset * channels..((src_offset + frames) * channels).min(samples.len())];
            // Keyframed volume x transition weight x track
            // mixer gain, panned per side, once per audio frame
            // (dst frame 0 = timeline `start`).
            let (pan_left, pan_right) = pan_gains(segment.pan);
            mix_into_with_stereo_gain(bus, src, dst_offset * channels, channels, |frame| {
                let gain = static_gain.unwrap_or_else(|| {
                    let t = start + frame as f64 / rate as f64;
                    segment.clip.evaluated_at(t).volume
                        * segment.transition_audio_weight_at(t)
                        * segment.gain
                });
                (gain * pan_left, gain * pan_right)
            });
            // Contribution peaks for the mixer strip meter
            // (approximate: source peak x static gains).
            let src_peaks = bus_peaks(src, channels as u16);
            let approx = (segment.clip.p1.volume * segment.gain) as f32;
            peaks.0 = peaks.0.max(src_peaks.0 * approx * pan_left as f32);
            peaks.1 = peaks.1.max(src_peaks.1 * approx * pan_right as f32);
        }
        if chunk_end <= end {
            lane.audio_pending.pop_front();
        } else {
            break;
        }
    }
    peaks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    fn make_color_media(tag: &str, color: &str, freq: u32) -> Option<PathBuf> {
        if Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true)
        {
            return None;
        }
        let path = std::env::temp_dir().join(format!(
            "strandcut-player-{tag}-{}-{}.mp4",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let status = Command::new("ffmpeg")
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
        status.success().then_some(path)
    }

    fn segment(clip_id: u64, path: PathBuf, track_index: usize, opacity: f64) -> PlaybackSegment {
        let mut clip =
            strandcut_core::Clip::basic(clip_id, strandcut_core::ClipKind::Video, 0.0, 2.0);
        clip.media_id = Some(clip_id);
        clip.opacity = opacity;
        PlaybackSegment::from_clip(clip, path, track_index, false)
    }

    /// Device sample formats other than f32 must be converted,
    /// and silence from an empty ring must be counted separately
    /// so the audio clock never advances over it.
    #[test]
    fn fill_cpal_output_converts_samples_and_counts_underrun() {
        let ring = Arc::new(Mutex::new(VecDeque::from(vec![0.5f32, -0.5, 0.25, -0.25])));
        let played = Arc::new(AtomicU64::new(0));
        let underrun = Arc::new(AtomicU64::new(0));
        let mut output = [0i16; 6];
        fill_cpal_output(&mut output, 2, &ring, &played, &underrun);
        assert_eq!(&output, &[16384, -16384, 8192, -8192, 0, 0]);
        assert_eq!(played.load(Ordering::Relaxed), 4);
        assert_eq!(underrun.load(Ordering::Relaxed), 2);

        let ring = Arc::new(Mutex::new(VecDeque::from(vec![0.5f32, -0.5])));
        let played = Arc::new(AtomicU64::new(0));
        let underrun = Arc::new(AtomicU64::new(0));
        let mut output = [0.0f32; 4];
        fill_cpal_output(&mut output, 2, &ring, &played, &underrun);
        assert_eq!(&output, &[0.5, -0.5, 0.0, 0.0]);
        assert_eq!(played.load(Ordering::Relaxed), 2);
        assert_eq!(underrun.load(Ordering::Relaxed), 2);
    }

    /// Regression: slow video decode must not starve/release the
    /// audio ring with synthetic silence and discard real chunks
    /// as "late" (the silent-playback bug on heavy footage).
    /// Skips when no audio device exists (headless/CI).
    #[test]
    fn playback_delivers_real_audio_without_starvation() {
        let Some(sine) = make_color_media("audio", "black", 440) else {
            return;
        };
        let mut player = Player::new(vec![segment(1, sine.clone(), 0, 1.0)], 2.0, 320, 240);
        if !player.has_audio_output() {
            let _ = std::fs::remove_file(&sine);
            return;
        }
        player.play_from(0.0, Instant::now()).unwrap();
        let mut max_level = (0.0f32, 0.0f32);
        let mut stable_since: Option<(u64, usize)> = None;
        let mut settled = false;
        for tick in 0..150 {
            let (_position, _frame, ended) = player.tick(Instant::now()).unwrap();
            if let Some(levels) = player.levels() {
                max_level = (max_level.0.max(levels.0), max_level.1.max(levels.1));
            }
            let underrun = player.audio.as_ref().unwrap().underrun_samples();
            // Startup underrun is expected while the first chunks
            // decode; once it stops growing for 10 ticks the ring
            // must stay fed for the rest of playback.
            match stable_since {
                Some((value, count)) if value == underrun => {
                    if count + 1 >= 10 {
                        settled = true;
                    } else {
                        stable_since = Some((value, count + 1));
                    }
                }
                _ => stable_since = Some((underrun, 0)),
            }
            if settled {
                assert_eq!(
                    player.audio.as_ref().unwrap().underrun_samples(),
                    stable_since.unwrap().0,
                    "audio ring starved after warmup"
                );
            }
            if ended {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(settled, "audio ring never reached steady state");
        assert!(max_level.0 > 0.05, "no audible signal: {max_level:?}");
        let _ = std::fs::remove_file(&sine);
    }

    #[test]
    fn bus_peaks_reports_real_levels() {
        assert_eq!(bus_peaks(&[], 2), (0.0, 0.0));
        assert_eq!(bus_peaks(&[0.5, -0.25, -0.1, 0.75], 2), (0.5, 0.75));
        assert_eq!(bus_peaks(&[-0.3, 0.2], 1), (0.3, 0.3));
        assert_eq!(bus_peaks(&[2.0, -2.0], 2), (1.0, 1.0));
    }

    #[test]
    fn player_composites_two_tracks_to_end() {
        let (Some(blue), Some(red)) = (
            make_color_media("blue", "blue", 440),
            make_color_media("red", "red", 880),
        ) else {
            return;
        };
        let segments = vec![
            segment(1, red, 0, 0.5),  // top track
            segment(2, blue, 1, 1.0), // bottom track
        ];
        let mut player = Player::new(segments, 2.0, 320, 240);
        player.play_from(0.0, Instant::now()).unwrap();
        let mut frames = 0usize;
        let mut purple = 0usize;
        let mut ended = false;
        for _ in 0..300 {
            let (_position, frame, done) = player.tick(Instant::now()).unwrap();
            if let Some(frame) = frame {
                assert_eq!((frame.width, frame.height), (320, 240));
                frames += 1;
                let [r, g, b, _] = frame.pixel(160, 120);
                if r > 80 && b > 80 && g < 80 {
                    purple += 1;
                }
            }
            if done {
                ended = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ended, "playback did not end");
        assert!(frames >= 10, "only {frames} frames");
        assert!(purple >= 5, "only {purple} composited purple frames");
        eprintln!("dropped late frames: {}", player.dropped_late_frames());
    }
}
