//! Decode thread: owns the libav decoder off the UI thread
//! (feature `libav` only).
//!
//! Before this, decoding ran synchronously on the 50ms UI tick:
//! a 4K software decode could block the tick (and the whole
//! window) for longer than a frame interval. Now:
//!
//! - The worker thread owns the [`LibavDecoder`] and receives
//!   commands over a channel: play a segment, decode a still
//!   (scrub preview), pause/stop, shutdown.
//! - Decoded video frames go through a bounded channel
//!   ([`FRAME_QUEUE_CAPACITY`]) into the UI-side
//!   [`crate::frame_queue::FrameQueue`]; audio chunks through a
//!   bounded channel into the player's ring-buffer filler. When
//!   a channel is full the worker blocks on send — backpressure,
//!   not unbounded memory. Seek/pause drain the channels on the
//!   UI side, which unblocks the worker so it can process the
//!   queued command; generation counters make any frame decoded
//!   for a stale position unshowable (see frame_queue).
//! - Errors are reported as events for the status bar; the
//!   worker never panics the UI down with it.
//! - Drop sends Shutdown, drains channels (unblocking a worker
//!   parked on a full channel) and joins. Switching clips,
//!   projects or closing the window therefore cannot hang on a
//!   stuck decode of one packet — the only unbounded wait left
//!   is libav itself on a pathological file.
//!
//! One worker per consumer: the player owns one, the scrub-still
//! preview owns another (a tiny decoder pool of two; multi-track
//! compositing will grow this properly).

use std::path::PathBuf;
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TryRecvError};
use std::time::Duration;

use strandcut_core::MediaId;
use strandcut_media::decode::{AudioChunk, RgbaFrame};
use strandcut_media::scheduler::{CancelToken, ForegroundGate, Priority, PriorityQueue};
use strandcut_media::timestretch::TimeStretcher;
use strandcut_media::LibavDecoder;

use crate::frame_queue::{QueuedFrame, FRAME_QUEUE_CAPACITY};
use crate::session::PlaybackSegment;

/// Audio chunks buffered between worker and player. Each chunk
/// is ~1024 samples (~21ms at 48kHz), so 64 ≈ 1.3s of audio —
/// comfortably ahead of the 0.5s ring-buffer target.
const AUDIO_CHANNEL_CAPACITY: usize = 64;

/// Play this segment (open/seek decoder, decode ahead).
#[derive(Debug, Clone)]
pub struct SegmentRequest {
    pub generation: u64,
    pub segment_index: usize,
    pub segment: PlaybackSegment,
    pub audio_rate: u32,
    pub audio_channels: u16,
}

#[derive(Debug)]
enum Command {
    PlaySegment(Box<SegmentRequest>),
    Still {
        generation: u64,
        clip_id: u64,
        media_id: MediaId,
        path: PathBuf,
        source_time_secs: f64,
        /// Screen for Program stills, Prefetch for Source
        /// monitor stills (adaptation #2).
        priority: Priority,
    },
    /// Stop decoding the current segment (pause/edit); the
    /// still-decoder cache stays warm.
    Pause,
    Shutdown,
}

/// Worker -> UI notifications (frames/audio travel on their own
/// bounded channels; these are low-rate control events).
#[derive(Debug)]
pub enum DecodeEvent {
    Opened {
        generation: u64,
        segment_index: usize,
        has_video: bool,
        has_audio: bool,
    },
    Ended {
        generation: u64,
        segment_index: usize,
    },
    StillFrame {
        generation: u64,
        clip_id: u64,
        media_id: MediaId,
        source_time_secs: f64,
        frame: Option<RgbaFrame>,
    },
    Error {
        generation: u64,
        message: String,
    },
}

/// One decoded audio chunk with timeline placement.
#[derive(Debug)]
pub struct QueuedAudio {
    pub generation: u64,
    pub segment_index: usize,
    /// Timeline seconds of the first sample.
    pub timeline_start_secs: f64,
    pub chunk: AudioChunk,
}

/// Handle to the decode worker thread.
pub struct DecodeThread {
    /// Foreground gate stamped on screen/prefetch requests so
    /// background thumbnail/waveform work yields to decoding
    /// (scheduler priorities, FilmCraft study #8).
    gate: ForegroundGate,
    commands: Option<Sender<Command>>,
    video_rx: Receiver<QueuedFrame<RgbaFrame>>,
    audio_rx: Receiver<QueuedAudio>,
    event_rx: Receiver<DecodeEvent>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DecodeThread {
    pub fn spawn() -> Self {
        Self::spawn_with_gate(ForegroundGate::new())
    }

    /// Spawn sharing the GUI's foreground gate (the timeline
    /// thumbnail/waveform worker yields while it is hot).
    pub fn spawn_with_gate(gate: ForegroundGate) -> Self {
        let (command_tx, command_rx) = channel::<Command>();
        let (video_tx, video_rx) = sync_channel::<QueuedFrame<RgbaFrame>>(FRAME_QUEUE_CAPACITY);
        let (audio_tx, audio_rx) = sync_channel::<QueuedAudio>(AUDIO_CHANNEL_CAPACITY);
        let (event_tx, event_rx) = channel::<DecodeEvent>();
        let worker = std::thread::Builder::new()
            .name("strandcut-decode".into())
            .spawn(move || worker_loop(command_rx, video_tx, audio_tx, event_tx))
            .expect("spawn decode thread");
        DecodeThread {
            gate,
            commands: Some(command_tx),
            video_rx,
            audio_rx,
            event_rx,
            worker: Some(worker),
        }
    }

    fn send(&self, command: Command) {
        if let Some(sender) = &self.commands {
            // A dead worker surfaces as missing frames + the
            // Error event it sent before dying; sending must
            // never panic the UI.
            let _ = sender.send(command);
        }
    }

    pub fn play_segment(&self, request: SegmentRequest) {
        // Playback decode-ahead: prefetch priority.
        self.gate.note_foreground(Priority::Prefetch);
        self.send(Command::PlaySegment(Box::new(request)));
    }

    pub fn request_still(
        &self,
        generation: u64,
        clip_id: u64,
        media_id: MediaId,
        path: PathBuf,
        source_time_secs: f64,
    ) {
        // The frame under the playhead: screen priority.
        self.request_still_prioritized(
            generation,
            clip_id,
            media_id,
            path,
            source_time_secs,
            Priority::Screen,
        );
    }

    /// Still at an explicit scheduling priority (Source
    /// monitor: Prefetch, below Program screen frames).
    pub fn request_still_prioritized(
        &self,
        generation: u64,
        clip_id: u64,
        media_id: MediaId,
        path: PathBuf,
        source_time_secs: f64,
        priority: Priority,
    ) {
        self.gate.note_foreground(priority);
        self.send(Command::Still {
            generation,
            clip_id,
            media_id,
            path,
            source_time_secs,
            priority,
        });
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    /// Discard everything the worker already produced. Called on
    /// seek/pause/segment switch: unblocks a worker parked on a
    /// full channel so it can reach the queued command, and
    /// guarantees no stale frame/audio is consumed afterwards
    /// (generation checks are the second line of defence).
    pub fn drain(&self) {
        while self.video_rx.try_recv().is_ok() {}
        while self.audio_rx.try_recv().is_ok() {}
        while self.event_rx.try_recv().is_ok() {}
    }

    pub fn try_recv_video(&self) -> Option<QueuedFrame<RgbaFrame>> {
        self.video_rx.try_recv().ok()
    }

    pub fn try_recv_audio(&self) -> Option<QueuedAudio> {
        self.audio_rx.try_recv().ok()
    }

    pub fn try_recv_event(&self) -> Option<DecodeEvent> {
        self.event_rx.try_recv().ok()
    }

    /// Test/headless helper: wait for the next event.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<DecodeEvent> {
        self.event_rx.recv_timeout(timeout).ok()
    }
}

impl Drop for DecodeThread {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        self.commands = None;
        if let Some(worker) = self.worker.take() {
            // Drain while joining: the worker may be blocked
            // sending into a full channel and only reaches the
            // Shutdown command once the send completes.
            while !worker.is_finished() {
                self.drain();
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = worker.join();
        }
    }
}

struct ActiveSegment {
    request: SegmentRequest,
    decoder: LibavDecoder,
    video_done: bool,
    audio_done: bool,
    /// Speed path: WSOLA stretcher fed with decoded chunks,
    /// output queued on the timeline cursor. `None` at unity
    /// speed (direct chunk forwarding, bit-identical).
    stretcher: Option<TimeStretcher>,
    stretched_next_start: f64,
    stretched_pulled_frames: u64,
    stretched_flushed: bool,
}

/// Coalesce + priority-order one command burst. Returns
/// (shutdown, pause, work in execution order). Same-kind work
/// keeps only the latest (a scrub burst's earlier stills are
/// late work and are cancelled, never decoded); execution
/// order comes from the shared [`PriorityQueue`]: screen
/// stills before prefetch segment opens.
fn order_commands(batch: Vec<Command>) -> (bool, bool, Vec<Command>) {
    let mut pause = false;
    let mut latest_still: Option<Command> = None;
    let mut latest_segment: Option<Command> = None;
    for command in batch {
        match command {
            Command::Shutdown => return (true, pause, Vec::new()),
            Command::Pause => {
                pause = true;
                latest_still = None;
                latest_segment = None;
            }
            still @ Command::Still { .. } => latest_still = Some(still),
            segment @ Command::PlaySegment(_) => latest_segment = Some(segment),
        }
    }
    // Estimated decoded bytes charged to the queue budget:
    // one capped preview frame for a still, a full frame queue
    // for a prefetch segment. Budget is unbounded here (at
    // most two commands survive coalescing); the queue is the
    // ordering/cancellation mechanism, not a memory gate.
    const FRAME_BYTES: u64 = 960 * 540 * 4;
    let mut queue = PriorityQueue::new(u64::MAX);
    if let Some(segment) = latest_segment {
        queue.push(
            Priority::Prefetch,
            0,
            FRAME_BYTES * FRAME_QUEUE_CAPACITY as u64,
            None,
            CancelToken::new(),
            segment,
        );
    }
    if let Some(still) = latest_still {
        let priority = match &still {
            Command::Still { priority, .. } => *priority,
            _ => Priority::Screen,
        };
        queue.push(priority, 0, FRAME_BYTES, None, CancelToken::new(), still);
    }
    let mut work = Vec::new();
    while let Some(scheduled) = queue.pop() {
        work.push(scheduled.payload);
    }
    (false, pause, work)
}

fn worker_loop(
    commands: Receiver<Command>,
    video_tx: SyncSender<QueuedFrame<RgbaFrame>>,
    audio_tx: SyncSender<QueuedAudio>,
    event_tx: Sender<DecodeEvent>,
) {
    let mut active: Option<ActiveSegment> = None;
    let mut still_decoder: Option<(PathBuf, LibavDecoder)> = None;
    loop {
        // Collect pending commands, coalescing bursts: during a
        // scrub drag dozens of Still/PlaySegment commands can
        // queue up; only the latest matters. Pause/Shutdown are
        // never coalesced away.
        let mut batch: Vec<Command> = Vec::new();
        match commands.try_recv() {
            Ok(command) => batch.push(command),
            Err(TryRecvError::Empty) => {
                if active.is_none() {
                    // Idle: block until the next command (or the
                    // handle drops and the channel closes).
                    match commands.recv() {
                        Ok(command) => batch.push(command),
                        Err(_) => return,
                    }
                }
            }
            Err(TryRecvError::Disconnected) => return,
        }
        while let Ok(command) = commands.try_recv() {
            batch.push(command);
        }
        if !batch.is_empty() {
            // Priority scheduling (study #8): screen stills run
            // before playback-prefetch segment opens; superseded
            // same-kind commands are cancelled (only the latest
            // still/segment in a burst matters); Pause clears
            // queued work, Shutdown wins immediately.
            let (shutdown, pause, work) = order_commands(batch);
            if shutdown {
                return;
            }
            if pause {
                active = None;
            }
            for command in work {
                match command {
                    Command::PlaySegment(request) => {
                        active = open_segment(*request, &event_tx);
                    }
                    Command::Still {
                        generation,
                        clip_id,
                        media_id,
                        path,
                        source_time_secs,
                        priority: _,
                    } => {
                        decode_still(
                            generation,
                            clip_id,
                            media_id,
                            path,
                            source_time_secs,
                            &mut still_decoder,
                            &event_tx,
                        );
                    }
                    _ => unreachable!(),
                }
            }
            continue;
        }

        // No commands: decode one step of the active segment.
        let Some(segment) = &mut active else {
            continue;
        };
        match decode_step(segment, &video_tx, &audio_tx) {
            Ok(true) => {}
            Ok(false) => {
                // Segment fully decoded (or past its end).
                let done = active.take().unwrap();
                let _ = event_tx.send(DecodeEvent::Ended {
                    generation: done.request.generation,
                    segment_index: done.request.segment_index,
                });
            }
            Err(message) => {
                let failed = active.take().unwrap();
                let _ = event_tx.send(DecodeEvent::Error {
                    generation: failed.request.generation,
                    message,
                });
            }
        }
    }
}

fn open_segment(request: SegmentRequest, event_tx: &Sender<DecodeEvent>) -> Option<ActiveSegment> {
    let segment = &request.segment;
    let source_time = segment.source_in_secs;
    let opened = LibavDecoder::open(&segment.path).and_then(|mut decoder| {
        decoder.set_audio_output(request.audio_rate, request.audio_channels);
        decoder.seek_to(source_time)?;
        Ok(decoder)
    });
    match opened {
        Ok(decoder) => {
            let _ = event_tx.send(DecodeEvent::Opened {
                generation: request.generation,
                segment_index: request.segment_index,
                has_video: decoder.has_video(),
                has_audio: decoder.has_audio(),
            });
            let segment_start = segment.start_secs;
            let stretcher = if segment.clip.p1.has_active_speed() {
                Some(TimeStretcher::new(request.audio_channels as usize))
            } else {
                None
            };
            Some(ActiveSegment {
                video_done: !decoder.has_video(),
                audio_done: !decoder.has_audio(),
                stretched_next_start: segment_start,
                stretcher,
                stretched_pulled_frames: 0,
                stretched_flushed: false,
                request,
                decoder,
            })
        }
        Err(message) => {
            let _ = event_tx.send(DecodeEvent::Error {
                generation: request.generation,
                message,
            });
            None
        }
    }
}

fn decode_still(
    generation: u64,
    clip_id: u64,
    media_id: MediaId,
    path: PathBuf,
    source_time_secs: f64,
    cache: &mut Option<(PathBuf, LibavDecoder)>,
    event_tx: &Sender<DecodeEvent>,
) {
    let need_open = cache.as_ref().map(|(p, _)| *p != path).unwrap_or(true);
    if need_open {
        match LibavDecoder::open(&path) {
            Ok(decoder) => *cache = Some((path.clone(), decoder)),
            Err(message) => {
                let _ = event_tx.send(DecodeEvent::Error {
                    generation,
                    message,
                });
                return;
            }
        }
    }
    let decoder = &mut cache.as_mut().unwrap().1;
    match decoder.frame_at(source_time_secs) {
        Ok(frame) => {
            let _ = event_tx.send(DecodeEvent::StillFrame {
                generation,
                clip_id,
                media_id,
                source_time_secs,
                frame,
            });
        }
        Err(message) => {
            // A failed seek can leave the decoder in a bad state;
            // drop it so the next still reopens cleanly.
            *cache = None;
            let _ = event_tx.send(DecodeEvent::Error {
                generation,
                message,
            });
        }
    }
}

/// One decode step: forward already-decoded frames/chunks
/// (blocking sends = backpressure), then pump one packet.
/// Returns false when the segment is finished.
fn decode_step(
    active: &mut ActiveSegment,
    video_tx: &SyncSender<QueuedFrame<RgbaFrame>>,
    audio_tx: &SyncSender<QueuedAudio>,
) -> Result<bool, String> {
    let segment = &active.request.segment;
    let generation = active.request.generation;
    let segment_index = active.request.segment_index;

    // Audio is forwarded before video on purpose: the video
    // channel has bounded backpressure (12 frames) and can block
    // this worker when preview decoding falls behind. Draining
    // audio first keeps the sound track continuous instead of
    // starving it behind a slow 4K picture.
    if let Some(mut stretcher) = active.stretcher.take() {
        // Speed path: feed source chunks to the stretcher,
        // queue stretched output on the timeline cursor.
        let ghost_source = segment
            .transition_out
            .map(|t| t.duration_secs * segment.clip.p1.speed_at_fraction(1.0))
            .unwrap_or(0.0);
        let source_end = segment.source_in_secs + segment.clip.source_span_secs() + ghost_source;
        while let Some(chunk) = active.decoder.take_audio_chunk() {
            if chunk.pts_secs >= source_end {
                active.audio_done = true;
                continue;
            }
            stretcher.push(&chunk.samples);
        }
        let rate = active.request.audio_rate;
        loop {
            let speed = segment.clip.evaluated_at(active.stretched_next_start).speed;
            let out = stretcher.pull(4096, speed);
            if out.is_empty() {
                break;
            }
            let frames = out.len() / active.request.audio_channels as usize;
            active.stretched_pulled_frames += frames as u64;
            let queued = QueuedAudio {
                generation,
                segment_index,
                timeline_start_secs: active.stretched_next_start,
                chunk: AudioChunk {
                    sample_rate: rate,
                    channels: active.request.audio_channels,
                    samples: out,
                    pts_secs: active.stretched_next_start,
                },
            };
            active.stretched_next_start += frames as f64 / rate as f64;
            if audio_tx.send(queued).is_err() {
                active.stretcher = Some(stretcher);
                return Ok(false);
            }
        }
        if active.audio_done && !active.stretched_flushed {
            active.stretched_flushed = true;
            let total_frames =
                ((segment.render_end_secs() - segment.start_secs) * rate as f64).round() as u64;
            let end_speed = segment.clip.p1.speed_at_fraction(1.0);
            let out = stretcher.flush_to(total_frames, active.stretched_pulled_frames, end_speed);
            if !out.is_empty() {
                let queued = QueuedAudio {
                    generation,
                    segment_index,
                    timeline_start_secs: active.stretched_next_start,
                    chunk: AudioChunk {
                        sample_rate: rate,
                        channels: active.request.audio_channels,
                        samples: out,
                        pts_secs: active.stretched_next_start,
                    },
                };
                if audio_tx.send(queued).is_err() {
                    active.stretcher = Some(stretcher);
                    return Ok(false);
                }
            }
        }
        active.stretcher = Some(stretcher);
    } else {
        while let Some(chunk) = active.decoder.take_audio_chunk() {
            let timeline_start = segment.clip.timeline_time_at_source(chunk.pts_secs);
            if timeline_start >= segment.render_end_secs() {
                active.audio_done = true;
                continue;
            }
            if timeline_start + chunk.duration_secs() <= segment.start_secs {
                continue;
            }
            let queued = QueuedAudio {
                generation,
                segment_index,
                timeline_start_secs: timeline_start,
                chunk,
            };
            if audio_tx.send(queued).is_err() {
                return Ok(false);
            }
        }
    }

    while let Some(frame) = active.decoder.take_video_frame() {
        // Speed-aware retiming: source pts -> timeline via the
        // clip's speed integral inverse.
        let timeline_pts = segment.clip.timeline_time_at_source(frame.pts_secs);
        if timeline_pts >= segment.render_end_secs() {
            active.video_done = true;
            continue;
        }
        if timeline_pts < segment.start_secs - 0.5 {
            continue; // seek landed early; not part of the clip
        }
        let queued = QueuedFrame {
            generation,
            timeline_pts_secs: timeline_pts,
            frame,
        };
        // Preview backpressure: drop the frame instead of blocking
        // the worker. A full video channel must never starve audio
        // chunks that are interleaved in the same container.
        let _ = video_tx.try_send(queued);
    }

    if active.video_done && active.audio_done {
        return Ok(false);
    }
    // pump_once returns false only at EOF with both queues
    // empty (flushed leftovers are forwarded at the top of the
    // next step, after which pump reports false).
    let pumped = active.decoder.pump_once()?;
    if !pumped && active.stretcher.is_some() && !active.stretched_flushed {
        // Source EOF before the nominal source end (short
        // audio): flush the stretcher tail so the segment
        // still covers its timeline duration.
        active.audio_done = true;
        return decode_step(active, video_tx, audio_tx);
    }
    Ok(pumped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as ProcCommand;

    fn make_media() -> Option<PathBuf> {
        if ProcCommand::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true)
        {
            return None;
        }
        let path = std::env::temp_dir().join(format!(
            "strandcut-decode-thread-{}-{}.mp4",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let status = ProcCommand::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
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
            .ok()?;
        status.success().then_some(path)
    }

    #[test]
    fn decode_thread_streams_segment_and_still_then_shuts_down() {
        let Some(path) = make_media() else { return };
        let thread = DecodeThread::spawn();
        let mut clip = strandcut_core::Clip::basic(1, strandcut_core::ClipKind::Video, 0.0, 2.0);
        clip.media_id = Some(1);
        let segment = PlaybackSegment::from_clip(clip, path.clone(), 0, false);
        thread.play_segment(SegmentRequest {
            generation: 7,
            segment_index: 0,
            segment,
            audio_rate: 48_000,
            audio_channels: 2,
        });
        // Drain like the player would until Ended; count frames.
        let mut frames = 0usize;
        let mut audio_chunks = 0usize;
        let mut opened = false;
        let mut ended = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !ended && std::time::Instant::now() < deadline {
            while let Some(frame) = thread.try_recv_video() {
                assert_eq!(frame.generation, 7);
                assert_eq!((frame.frame.width, frame.frame.height), (320, 240));
                frames += 1;
            }
            while let Some(audio) = thread.try_recv_audio() {
                assert_eq!(audio.generation, 7);
                audio_chunks += 1;
            }
            match thread.recv_event_timeout(Duration::from_millis(5)) {
                Some(DecodeEvent::Opened { has_audio, .. }) => {
                    opened = true;
                    assert!(has_audio);
                }
                Some(DecodeEvent::Ended { generation, .. }) => {
                    assert_eq!(generation, 7);
                    ended = true;
                }
                Some(DecodeEvent::Error { message, .. }) => panic!("decode error: {message}"),
                _ => {}
            }
        }
        // Ended can arrive while frames still sit in the channel.
        while let Some(frame) = thread.try_recv_video() {
            assert_eq!(frame.generation, 7);
            frames += 1;
        }
        while thread.try_recv_audio().is_some() {
            audio_chunks += 1;
        }
        assert!(opened && ended, "opened={opened} ended={ended}");
        assert!(frames >= 50, "frames {frames}");
        assert!(audio_chunks > 0);

        // Still request on the same worker.
        thread.request_still(9, 1, 1, path.clone(), 1.0);
        let mut still = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while still.is_none() && std::time::Instant::now() < deadline {
            if let Some(DecodeEvent::StillFrame {
                generation, frame, ..
            }) = thread.recv_event_timeout(Duration::from_millis(100))
            {
                assert_eq!(generation, 9);
                still = frame;
            }
        }
        let still = still.expect("still frame");
        assert_eq!((still.width, still.height), (320, 240));

        // Drop must join promptly even with a full channel:
        // queue a segment and immediately drop without draining.
        let mut clip = strandcut_core::Clip::basic(1, strandcut_core::ClipKind::Video, 0.0, 2.0);
        clip.media_id = Some(1);
        let segment = PlaybackSegment::from_clip(clip, path.clone(), 0, false);
        thread.play_segment(SegmentRequest {
            generation: 11,
            segment_index: 0,
            segment,
            audio_rate: 48_000,
            audio_channels: 2,
        });
        std::thread::sleep(Duration::from_millis(200));
        let started = std::time::Instant::now();
        drop(thread);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "shutdown took {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_file(&path);
    }
    #[test]
    fn command_bursts_coalesce_and_screen_beats_prefetch() {
        let segment = |generation: u64| {
            let mut clip =
                strandcut_core::Clip::basic(1, strandcut_core::ClipKind::Video, 0.0, 2.0);
            clip.media_id = Some(1);
            Command::PlaySegment(Box::new(SegmentRequest {
                generation,
                segment_index: 0,
                segment: PlaybackSegment::from_clip(clip, PathBuf::from("/m/a.mp4"), 0, false),
                audio_rate: 48_000,
                audio_channels: 2,
            }))
        };
        let still = |generation: u64| Command::Still {
            generation,
            clip_id: 1,
            media_id: 1,
            path: PathBuf::from("/m/a.mp4"),
            source_time_secs: 0.5,
            priority: Priority::Screen,
        };
        // Burst: segment, stale still, fresh still. Screen
        // still runs first; the stale still is cancelled.
        let (shutdown, pause, work) = order_commands(vec![segment(1), still(2), still(3)]);
        assert!(!shutdown && !pause);
        assert_eq!(work.len(), 2);
        assert!(matches!(work[0], Command::Still { generation: 3, .. }));
        assert!(matches!(work[1], Command::PlaySegment(_)));
        // Pause clears work queued before it; work after a
        // pause survives.
        let (_, pause, work) = order_commands(vec![segment(1), Command::Pause]);
        assert!(pause && work.is_empty());
        let (_, pause, work) = order_commands(vec![Command::Pause, still(4)]);
        assert!(pause && work.len() == 1);
        // Shutdown wins immediately.
        let (shutdown, _, work) = order_commands(vec![still(5), Command::Shutdown]);
        assert!(shutdown && work.is_empty());
    }
}
