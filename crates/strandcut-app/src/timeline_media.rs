//! Timeline thumbnails + waveform background service
//! (FilmCraft study #8/#1/#2).
//!
//! One worker thread runs thumbnail extraction and waveform
//! peak scans as [`Priority::Background`] jobs on the shared
//! [`PriorityQueue`]: byte-budgeted, deduplicated, deadline-
//! bounded, and cancellable when the visible window moves on
//! ([`TimelineMediaManager::cancel_except`] — scrolling/zooming
//! cancels queued work for slots that left the screen, and
//! cancels the running job's token so its ffmpeg child dies).
//! Before starting each job the worker yields while the
//! [`ForegroundGate`] is hot (screen stills / playback prefetch
//! stamp it), with a starvation bound so the strip still fills
//! during long playback. Results come back as events the GUI
//! polls on its tick; the GUI keeps decoded images / peak data
//! in byte-budgeted LRU caches and renders placeholders for
//! slots still pending, so arrival never reflows the timeline.
//!
//! Planning glue ([`plan_clip_media`]) is pure and unit-tested
//! here; `main.rs` only turns plans into Slint models.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use strandcut_core::{Clip, ClipKind, MediaId, MediaKind};
use strandcut_media::peaks::{self, PeakData};
use strandcut_media::proxy::SourceFingerprint;
use strandcut_media::scheduler::{
    CancelToken, ForegroundGate, Priority, PriorityQueue, SchedulerStats,
};
use strandcut_media::thumbs::{self, ThumbKey, ThumbSlot, ThumbSource, THUMB_DISK_CACHE_CAP_BYTES};

/// Queued background-work byte budget (estimated decoded
/// results). Visible slots are naturally bounded (~20/track),
/// so this mainly guards pathological zooms/projects.
pub const TIMELINE_MEDIA_QUEUE_BYTES: u64 = 64 * 1024 * 1024;
/// Jobs not started within this window are dropped as late
/// (the GUI re-requests whatever is still visible).
const JOB_DEADLINE: Duration = Duration::from_secs(180);
/// Foreground-hot window: background work yields while screen/
/// prefetch activity is fresher than this.
const GATE_HOT_WINDOW: Duration = Duration::from_millis(250);
/// Starvation bound for the gate yield.
const GATE_MAX_WAIT: Duration = Duration::from_secs(5);

/// What the GUI knows about a clip's source media.
#[derive(Debug, Clone)]
pub struct MediaRef {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f64>,
}

/// Per-clip thumbnail/waveform plan for the visible window.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipMediaPlan {
    /// Where thumbnails may come from (placeholder-only while
    /// a >FHD source's proxy is not ready).
    pub thumb_source: ThumbSource,
    pub slots: Vec<ThumbSlot>,
    /// Video/audio clips get a waveform band (scan may still
    /// fail explicitly for video without an audio stream).
    pub wants_peaks: bool,
}

/// Plan one clip's strip/band. Titles/subtitles and media-less
/// clips plan nothing. Image clips thumbnail from the original
/// (one still decode; the >FHD proxy rule guards video decode
/// load) and have no waveform.
pub fn plan_clip_media(
    clip: &Clip,
    media: Option<&MediaRef>,
    proxy_ready: bool,
    visible_start_secs: f64,
    visible_end_secs: f64,
    px_per_sec: f32,
    max_slots: usize,
) -> ClipMediaPlan {
    let empty = ClipMediaPlan {
        thumb_source: ThumbSource::Original,
        slots: Vec::new(),
        wants_peaks: false,
    };
    let Some(media) = media else { return empty };
    match clip.kind {
        ClipKind::Video => ClipMediaPlan {
            thumb_source: thumbs::thumb_source_decision(media.width, media.height, proxy_ready),
            slots: thumbs::plan_thumb_slots(
                clip,
                visible_start_secs,
                visible_end_secs,
                px_per_sec,
                max_slots,
            ),
            wants_peaks: true,
        },
        ClipKind::Image => ClipMediaPlan {
            thumb_source: ThumbSource::Original,
            slots: thumbs::plan_thumb_slots(
                clip,
                visible_start_secs,
                visible_end_secs,
                px_per_sec,
                max_slots,
            ),
            wants_peaks: false,
        },
        ClipKind::Audio => ClipMediaPlan {
            thumb_source: ThumbSource::Original,
            slots: Vec::new(),
            wants_peaks: true,
        },
        ClipKind::Text | ClipKind::Subtitle => empty,
    }
}

/// Waveform band geometry inside a 44px clip block:
/// (y offset, height). Video: bottom overlay band under the
/// thumbnail strip; audio: centred band (no thumbnails).
pub fn wave_band(kind: ClipKind) -> (f32, f32) {
    match kind {
        ClipKind::Audio => (8.0, 28.0),
        _ => (29.0, 14.0),
    }
}

/// Bar geometry for one waveform column: (top offset within
/// the band, height), at least 1px so silence reads as a
/// centre line rather than a gap.
pub fn wave_bar_geometry(min: f32, max: f32, band_height: f32) -> (f32, f32) {
    let half = band_height / 2.0;
    let top = half - max.clamp(-1.0, 1.0) * half;
    let bottom = half - min.clamp(-1.0, 1.0) * half;
    let height = (bottom - top).max(1.0);
    (top.min(band_height - 1.0).max(0.0), height.min(band_height))
}

/// Identity of one background job (dedupe + visible-set
/// cancellation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobId {
    Thumb(ThumbKey),
    Peaks(SourceFingerprint),
}

enum Job {
    Thumb {
        seq: u64,
        key: ThumbKey,
        source: PathBuf,
    },
    Peaks {
        seq: u64,
        media_id: MediaId,
        fingerprint: SourceFingerprint,
        source: PathBuf,
    },
}

impl Job {
    fn id(&self) -> JobId {
        match self {
            Job::Thumb { key, .. } => JobId::Thumb(*key),
            Job::Peaks { fingerprint, .. } => JobId::Peaks(*fingerprint),
        }
    }
    fn seq(&self) -> u64 {
        match self {
            Job::Thumb { seq, .. } | Job::Peaks { seq, .. } => *seq,
        }
    }
}

/// Worker -> GUI results, polled on the GUI tick.
#[derive(Debug)]
pub enum TimelineMediaEvent {
    ThumbReady {
        key: ThumbKey,
        path: PathBuf,
    },
    ThumbFailed {
        key: ThumbKey,
        message: String,
    },
    PeaksReady {
        media_id: MediaId,
        fingerprint: SourceFingerprint,
        data: Arc<PeakData>,
    },
    PeaksFailed {
        media_id: MediaId,
        fingerprint: SourceFingerprint,
        message: String,
    },
}

struct Shared {
    queue: PriorityQueue<Job>,
    /// JobId -> seq of the pending (queued or running) job.
    pending: HashMap<JobId, u64>,
    running: Option<(JobId, u64, CancelToken)>,
    generation: u64,
    next_seq: u64,
    shutdown: bool,
}

struct Inner {
    shared: Mutex<Shared>,
    condvar: Condvar,
    gate: ForegroundGate,
    thumb_dir: PathBuf,
    peak_dir: PathBuf,
    gate_hot_window: Duration,
    gate_max_wait: Duration,
}

/// Background thumbnail/waveform service. See module docs.
pub struct TimelineMediaManager {
    inner: Arc<Inner>,
    events: Receiver<TimelineMediaEvent>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Default for TimelineMediaManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TimelineMediaManager {
    /// Manager over the per-user thumb/peak cache dirs
    /// (temp-dir fallback when no cache dir is determinable).
    pub fn new() -> Self {
        let thumb_dir = thumbs::user_thumb_cache_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("strandcut-thumbs"));
        let peak_dir = peaks::user_peak_cache_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("strandcut-peaks"));
        Self::with_dirs(thumb_dir, peak_dir)
    }

    pub fn with_dirs(thumb_dir: PathBuf, peak_dir: PathBuf) -> Self {
        Self::with_dirs_and_gate(thumb_dir, peak_dir, GATE_HOT_WINDOW, GATE_MAX_WAIT)
    }

    pub fn with_dirs_and_gate(
        thumb_dir: PathBuf,
        peak_dir: PathBuf,
        gate_hot_window: Duration,
        gate_max_wait: Duration,
    ) -> Self {
        let (event_tx, events) = channel::<TimelineMediaEvent>();
        let inner = Arc::new(Inner {
            shared: Mutex::new(Shared {
                queue: PriorityQueue::new(TIMELINE_MEDIA_QUEUE_BYTES),
                pending: HashMap::new(),
                running: None,
                generation: 0,
                next_seq: 0,
                shutdown: false,
            }),
            condvar: Condvar::new(),
            gate: ForegroundGate::new(),
            thumb_dir,
            peak_dir,
            gate_hot_window,
            gate_max_wait,
        });
        let worker_inner = inner.clone();
        let worker = std::thread::Builder::new()
            .name("strandcut-timeline-media".into())
            .spawn(move || worker_loop(&worker_inner, &event_tx))
            .ok();
        TimelineMediaManager {
            inner,
            events,
            worker,
        }
    }

    /// The shared foreground gate: screen-still and playback
    /// producers stamp it so background work yields to them.
    pub fn gate(&self) -> ForegroundGate {
        self.inner.gate.clone()
    }

    pub fn thumb_dir(&self) -> &PathBuf {
        &self.inner.thumb_dir
    }

    /// Request one thumbnail (non-blocking, deduplicated).
    /// Returns false when already pending or rejected by the
    /// byte budget (caller keeps the placeholder and may
    /// re-request on a later refresh).
    pub fn request_thumb(&self, key: ThumbKey, source: PathBuf) -> bool {
        self.request(JobId::Thumb(key), key.est_decoded_bytes(), |seq| {
            Job::Thumb { seq, key, source }
        })
    }

    /// Request a waveform peak scan/load for one media file.
    /// `est_bytes` is the expected peak-data size (from media
    /// duration when known).
    pub fn request_peaks(
        &self,
        media_id: MediaId,
        fingerprint: SourceFingerprint,
        source: PathBuf,
        est_bytes: u64,
    ) -> bool {
        self.request(JobId::Peaks(fingerprint), est_bytes, |seq| Job::Peaks {
            seq,
            media_id,
            fingerprint,
            source,
        })
    }

    fn request(&self, id: JobId, est_bytes: u64, make_job: impl FnOnce(u64) -> Job) -> bool {
        let mut shared = self.inner.shared.lock().unwrap();
        if shared.shutdown || shared.pending.contains_key(&id) {
            return false;
        }
        let seq = shared.next_seq;
        shared.next_seq += 1;
        let generation = shared.generation;
        let outcome = shared.queue.push(
            Priority::Background,
            generation,
            est_bytes,
            Some(Instant::now() + JOB_DEADLINE),
            CancelToken::new(),
            make_job(seq),
        );
        use strandcut_media::scheduler::PushOutcome;
        if outcome == PushOutcome::Rejected {
            return false;
        }
        shared.pending.insert(id, seq);
        self.inner.condvar.notify_one();
        true
    }

    /// Cancel every queued job not in `visible`, and cancel the
    /// running job if it left the visible set. Called on each
    /// timeline refresh with the currently-visible job ids, so
    /// scrolling/zooming/project switches drop stale work
    /// instead of letting it compete with what is on screen.
    /// Returns how many jobs were cancelled.
    pub fn cancel_except(&self, visible: &HashSet<JobId>) -> usize {
        let mut shared = self.inner.shared.lock().unwrap();
        shared.generation += 1;
        let removed = shared
            .queue
            .cancel_where(|entry| !visible.contains(&entry.payload.id()));
        let mut cancelled = removed.len();
        for entry in removed {
            if shared.pending.get(&entry.payload.id()) == Some(&entry.payload.seq()) {
                shared.pending.remove(&entry.payload.id());
            }
        }
        let running = shared
            .running
            .as_ref()
            .map(|(id, seq, token)| (*id, *seq, token.clone()));
        if let Some((id, seq, token)) = running {
            if !visible.contains(&id) && !token.is_cancelled() {
                token.cancel();
                cancelled += 1;
                // Free the dedupe slot immediately so scrolling
                // back can re-request; the dying job's cleanup
                // is seq-guarded and will not evict the new one.
                if shared.pending.get(&id) == Some(&seq) {
                    shared.pending.remove(&id);
                }
            }
        }
        cancelled
    }

    /// Next worker event, if any (GUI tick poll).
    pub fn poll_event(&self) -> Option<TimelineMediaEvent> {
        self.events.try_recv().ok()
    }

    /// Scheduler counters (diagnostics/tests).
    pub fn stats(&self) -> SchedulerStats {
        self.inner.shared.lock().unwrap().queue.stats
    }

    /// Queued + running job count (diagnostics/tests).
    pub fn pending_count(&self) -> usize {
        self.inner.shared.lock().unwrap().pending.len()
    }
}

impl Drop for TimelineMediaManager {
    fn drop(&mut self) {
        {
            let mut shared = self.inner.shared.lock().unwrap();
            shared.shutdown = true;
            shared.queue.clear();
            if let Some((_, _, token)) = &shared.running {
                token.cancel();
            }
        }
        self.inner.condvar.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn worker_loop(inner: &Inner, events: &Sender<TimelineMediaEvent>) {
    let mut thumbs_since_prune = 0usize;
    loop {
        // Wait for the next job (priority order; cancelled/
        // expired jobs are dropped inside pop()).
        let scheduled = {
            let mut shared = inner.shared.lock().unwrap();
            loop {
                if shared.shutdown {
                    return;
                }
                if let Some(job) = shared.queue.pop() {
                    // pop() may have dropped cancelled jobs whose
                    // dedupe entries cancel_except already freed;
                    // running registration happens here so Drop /
                    // cancel_except can reach the token.
                    shared.running = Some((job.payload.id(), job.payload.seq(), job.token.clone()));
                    break job;
                }
                shared = inner.condvar.wait(shared).unwrap();
            }
        };
        let job = scheduled.payload;
        let token = scheduled.token;
        // Yield to foreground decode while the gate is hot.
        let waited_from = Instant::now();
        while inner.gate.should_yield(
            waited_from.elapsed(),
            inner.gate_hot_window,
            inner.gate_max_wait,
        ) && !token.is_cancelled()
        {
            std::thread::sleep(Duration::from_millis(25));
            if inner.shared.lock().unwrap().shutdown {
                break;
            }
        }
        if !token.is_cancelled() {
            let event = execute(inner, &job, &token, &mut thumbs_since_prune);
            if !token.is_cancelled() {
                if let Some(event) = event {
                    let _ = events.send(event);
                }
            }
        }
        let mut shared = inner.shared.lock().unwrap();
        if shared.pending.get(&job.id()) == Some(&job.seq()) {
            shared.pending.remove(&job.id());
        }
        if matches!(&shared.running, Some((_, seq, _)) if *seq == job.seq()) {
            shared.running = None;
        }
    }
}

fn execute(
    inner: &Inner,
    job: &Job,
    token: &CancelToken,
    thumbs_since_prune: &mut usize,
) -> Option<TimelineMediaEvent> {
    match job {
        Job::Thumb { key, source, .. } => {
            if let Some(path) = thumbs::cached_thumbnail(&inner.thumb_dir, *key) {
                return Some(TimelineMediaEvent::ThumbReady { key: *key, path });
            }
            let dest = inner.thumb_dir.join(key.file_name());
            match thumbs::extract_thumbnail(
                source,
                key.source_time_secs(),
                key.width_px,
                &dest,
                token,
            ) {
                Ok(()) => {
                    *thumbs_since_prune += 1;
                    if *thumbs_since_prune >= 32 {
                        *thumbs_since_prune = 0;
                        thumbs::prune_thumb_cache(&inner.thumb_dir, THUMB_DISK_CACHE_CAP_BYTES);
                    }
                    Some(TimelineMediaEvent::ThumbReady {
                        key: *key,
                        path: dest,
                    })
                }
                Err(message) => Some(TimelineMediaEvent::ThumbFailed { key: *key, message }),
            }
        }
        Job::Peaks {
            media_id,
            fingerprint,
            source,
            ..
        } => {
            // Cache-first by the caller-computed fingerprint;
            // scan the original (audio-only decode; proxies
            // would give identical audio but a less stable key).
            if let Some(data) = peaks::load_cached_peaks(&inner.peak_dir, *fingerprint) {
                return Some(TimelineMediaEvent::PeaksReady {
                    media_id: *media_id,
                    fingerprint: *fingerprint,
                    data: Arc::new(data),
                });
            }
            match peaks::scan_peaks(source, token) {
                Ok(data) => {
                    let _ = peaks::save_cached_peaks(&inner.peak_dir, *fingerprint, &data);
                    Some(TimelineMediaEvent::PeaksReady {
                        media_id: *media_id,
                        fingerprint: *fingerprint,
                        data: Arc::new(data),
                    })
                }
                Err(message) => Some(TimelineMediaEvent::PeaksFailed {
                    media_id: *media_id,
                    fingerprint: *fingerprint,
                    message,
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as ProcCommand;

    fn media_ref(kind: MediaKind, w: Option<u32>, h: Option<u32>) -> MediaRef {
        MediaRef {
            path: PathBuf::from("/media/a.mp4"),
            kind,
            width: w,
            height: h,
            duration_secs: Some(10.0),
        }
    }

    #[test]
    fn plan_decisions_by_kind_and_proxy() {
        let mut clip = Clip::basic(1, ClipKind::Video, 0.0, 10.0);
        clip.media_id = Some(1);
        // 4K without proxy: slots planned (placeholders) but
        // extraction must wait; waveform still wanted.
        let plan = plan_clip_media(
            &clip,
            Some(&media_ref(MediaKind::Video, Some(3840), Some(2160))),
            false,
            0.0,
            10.0,
            40.0,
            64,
        );
        assert_eq!(plan.thumb_source, ThumbSource::WaitForProxy);
        assert!(!plan.slots.is_empty());
        assert!(plan.wants_peaks);
        // Proxy ready: extract from proxy.
        let plan = plan_clip_media(
            &clip,
            Some(&media_ref(MediaKind::Video, Some(3840), Some(2160))),
            true,
            0.0,
            10.0,
            40.0,
            64,
        );
        assert_eq!(plan.thumb_source, ThumbSource::Proxy);
        // Audio: no strip, waveform yes.
        let audio = Clip::basic(2, ClipKind::Audio, 0.0, 10.0);
        let plan = plan_clip_media(
            &audio,
            Some(&media_ref(MediaKind::Audio, None, None)),
            false,
            0.0,
            10.0,
            40.0,
            64,
        );
        assert!(plan.slots.is_empty() && plan.wants_peaks);
        // Title / no media: nothing.
        let title = Clip::basic(3, ClipKind::Text, 0.0, 10.0);
        let plan = plan_clip_media(&title, None, false, 0.0, 10.0, 40.0, 64);
        assert!(plan.slots.is_empty() && !plan.wants_peaks);
        // Image: single slot from original even at 4K dims.
        let image = Clip::basic(4, ClipKind::Image, 0.0, 10.0);
        let plan = plan_clip_media(
            &image,
            Some(&media_ref(MediaKind::Image, Some(3840), Some(2160))),
            false,
            0.0,
            10.0,
            40.0,
            64,
        );
        assert_eq!(plan.thumb_source, ThumbSource::Original);
        assert_eq!(plan.slots.len(), 1);
        assert!(!plan.wants_peaks);
    }

    #[test]
    fn wave_geometry() {
        assert_eq!(wave_band(ClipKind::Video), (29.0, 14.0));
        assert_eq!(wave_band(ClipKind::Audio), (8.0, 28.0));
        // Silence: 1px centre line.
        let (top, height) = wave_bar_geometry(0.0, 0.0, 14.0);
        assert_eq!(height, 1.0);
        assert!((top - 7.0).abs() < 0.01);
        // Full scale: whole band.
        let (top, height) = wave_bar_geometry(-1.0, 1.0, 14.0);
        assert_eq!((top, height), (0.0, 14.0));
        // Positive-only peak sits in the top half.
        let (top, height) = wave_bar_geometry(0.0, 0.5, 28.0);
        assert!((top - 7.0).abs() < 0.01 && (height - 7.0).abs() < 0.01);
    }

    fn ffmpeg_available() -> bool {
        ProcCommand::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-timeline-media-{}-{tag}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_av(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("av.mp4");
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
                "-preset",
                "ultrafast",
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

    fn wait_events(manager: &TimelineMediaManager, want: usize) -> Vec<TimelineMediaEvent> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut events = Vec::new();
        while events.len() < want && Instant::now() < deadline {
            match manager.poll_event() {
                Some(event) => events.push(event),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        events
    }

    #[test]
    fn worker_extracts_thumb_and_peaks_with_dedupe() {
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("e2e");
        let source = make_av(&dir);
        let manager = TimelineMediaManager::with_dirs(dir.join("thumbs"), dir.join("peaks"));
        let fingerprint = SourceFingerprint::of_file(&source).unwrap();
        let key = ThumbKey::new(fingerprint, 1.0);
        assert!(manager.request_thumb(key, source.clone()));
        assert!(!manager.request_thumb(key, source.clone()), "dedupe");
        assert!(manager.request_peaks(7, fingerprint, source.clone(), 1024));
        assert!(!manager.request_peaks(7, fingerprint, source.clone(), 1024));
        let events = wait_events(&manager, 2);
        assert_eq!(events.len(), 2, "{events:?}");
        let mut thumb_path = None;
        let mut peak_count = 0;
        for event in events {
            match event {
                TimelineMediaEvent::ThumbReady { key: k, path } => {
                    assert_eq!(k, key);
                    thumb_path = Some(path);
                }
                TimelineMediaEvent::PeaksReady { media_id, data, .. } => {
                    assert_eq!(media_id, 7);
                    peak_count = data.peaks.len();
                }
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert!(thumb_path.unwrap().exists());
        assert!(peak_count > 50, "peaks {peak_count}");
        assert_eq!(manager.pending_count(), 0);
        // Re-request after completion: disk-cache hit events.
        assert!(manager.request_thumb(key, source.clone()));
        assert!(manager.request_peaks(7, fingerprint, source, 1024));
        assert_eq!(wait_events(&manager, 2).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_except_drops_queued_and_running() {
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("cancel");
        let source = make_av(&dir);
        // Long gate windows: the worker pops job 1 and yields,
        // so job 2 stays queued; both must cancel cleanly.
        let manager = TimelineMediaManager::with_dirs_and_gate(
            dir.join("thumbs"),
            dir.join("peaks"),
            Duration::from_secs(60),
            Duration::from_secs(60),
        );
        manager.gate().note_foreground(Priority::Screen);
        let fingerprint = SourceFingerprint::of_file(&source).unwrap();
        let key1 = ThumbKey::new(fingerprint, 0.0);
        let key2 = ThumbKey::new(fingerprint, 1.0);
        assert!(manager.request_thumb(key1, source.clone()));
        assert!(manager.request_thumb(key2, source.clone()));
        std::thread::sleep(Duration::from_millis(200));
        let cancelled = manager.cancel_except(&HashSet::new());
        assert_eq!(cancelled, 2, "running + queued");
        // No events for cancelled jobs, even after gate clears.
        manager.gate().clear();
        std::thread::sleep(Duration::from_millis(300));
        assert!(manager.poll_event().is_none());
        assert_eq!(manager.pending_count(), 0);
        // Scrolling back re-requests successfully.
        assert!(manager.request_thumb(key1, source));
        let events = wait_events(&manager, 1);
        assert!(matches!(
            events.first(),
            Some(TimelineMediaEvent::ThumbReady { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_reports_failures_explicitly() {
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("fail");
        let corrupt = dir.join("c.mp4");
        std::fs::write(&corrupt, b"not media at all").unwrap();
        let manager = TimelineMediaManager::with_dirs(dir.join("thumbs"), dir.join("peaks"));
        let fingerprint = SourceFingerprint::of_file(&corrupt).unwrap();
        let key = ThumbKey::new(fingerprint, 0.0);
        assert!(manager.request_thumb(key, corrupt.clone()));
        assert!(manager.request_peaks(3, fingerprint, corrupt, 1024));
        let events = wait_events(&manager, 2);
        assert_eq!(events.len(), 2);
        assert!(events
            .iter()
            .any(|e| matches!(e, TimelineMediaEvent::ThumbFailed { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e, TimelineMediaEvent::PeaksFailed { .. })));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
