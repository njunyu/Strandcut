//! Bounded frame queue between the decode thread and the UI
//! (pure logic, no decoder dependency — unit-tested with fake
//! frames).
//!
//! Why bounded: a decoded preview frame is capped at 960px wide
//! (960x540 RGBA ≈ 2 MB), so [`FRAME_QUEUE_CAPACITY`] frames cost
//! at most ~25 MB — versus ~33 MB for ONE full-res 4K RGBA frame.
//! When the queue is full the decode thread blocks on its channel
//! send (backpressure) instead of piling up memory; it resumes
//! as the UI consumes. The channel capacity and this queue's
//! capacity are the same number, so total in-flight frames stay
//! within ~2x capacity.
//!
//! Generations: every play/seek/scrub bumps a generation counter.
//! Frames carry the generation they were decoded for; the queue
//! discards frames from older generations so a slow decode of a
//! stale position can never paint over the current one.

use std::collections::VecDeque;

/// Frames buffered between decode thread and UI. 12 frames is
/// ~0.4s at 30fps: enough to absorb decode jitter, small enough
/// that a seek does not waste much decoded work.
pub const FRAME_QUEUE_CAPACITY: usize = 12;

/// One queued frame with its timeline presentation time.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedFrame<T> {
    pub generation: u64,
    /// Timeline seconds at which this frame becomes due.
    pub timeline_pts_secs: f64,
    pub frame: T,
}

/// Bounded FIFO with due-frame selection and drop accounting.
#[derive(Debug)]
pub struct FrameQueue<T> {
    capacity: usize,
    frames: VecDeque<QueuedFrame<T>>,
    /// Frames skipped because a newer frame was already due
    /// (decode/UI fell behind the audio clock).
    pub dropped_late: u64,
    /// Frames discarded for belonging to an old generation.
    pub dropped_stale: u64,
}

impl<T> FrameQueue<T> {
    pub fn new(capacity: usize) -> Self {
        FrameQueue {
            capacity: capacity.max(1),
            frames: VecDeque::new(),
            dropped_late: 0,
            dropped_stale: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.frames.len() >= self.capacity
    }

    /// Push a decoded frame. Returns false when full — the
    /// producer must wait (backpressure), the frame is NOT
    /// silently dropped, because dropping the newest frame would
    /// freeze the picture while audio runs on.
    pub fn push(&mut self, frame: QueuedFrame<T>) -> bool {
        if self.is_full() {
            return false;
        }
        self.frames.push_back(frame);
        true
    }

    /// Drop everything (seek/scrub/segment switch). Returns how
    /// many frames were discarded.
    pub fn clear(&mut self) -> usize {
        let count = self.frames.len();
        self.frames.clear();
        count
    }

    /// The frame to show at `position_secs` for `generation`:
    /// the latest queued frame whose PTS is due. Earlier due
    /// frames are dropped and counted as late (the UI fell
    /// behind; showing them would add latency, not smoothness).
    /// Frames from other generations are discarded as stale.
    /// Returns `None` when nothing is due yet (keep showing the
    /// previous frame).
    pub fn take_due(&mut self, position_secs: f64, generation: u64) -> Option<QueuedFrame<T>> {
        // Discard stale-generation frames at the head. (Frames
        // are pushed in decode order, so generations are
        // non-decreasing; a stale frame can only precede current
        // ones.)
        while let Some(front) = self.frames.front() {
            if front.generation == generation {
                break;
            }
            self.frames.pop_front();
            self.dropped_stale += 1;
        }
        let mut due: Option<QueuedFrame<T>> = None;
        while let Some(front) = self.frames.front() {
            if front.generation != generation {
                break;
            }
            if front.timeline_pts_secs <= position_secs + 1e-6 {
                let frame = self.frames.pop_front().unwrap();
                if due.is_some() {
                    // A newer frame is also due: the previous
                    // candidate never reached the screen.
                    self.dropped_late += 1;
                }
                due = Some(frame);
            } else {
                break;
            }
        }
        due
    }

    /// Peek at the next frame's PTS (diagnostics/tests).
    pub fn next_pts(&self) -> Option<f64> {
        self.frames.front().map(|f| f.timeline_pts_secs)
    }
}

/// Which monitor a frame request serves (adaptation #2).
/// Program frames are what the user is cutting against —
/// screen priority; Source preview frames rank below them
/// but above background thumbnail/waveform work, so scrubbing
/// the source never starves the program picture and vice
/// versa (scheduler priorities, study #8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonitorKind {
    Program,
    Source,
}

impl MonitorKind {
    pub fn priority(self) -> strandcut_media::scheduler::Priority {
        match self {
            MonitorKind::Program => strandcut_media::scheduler::Priority::Screen,
            MonitorKind::Source => strandcut_media::scheduler::Priority::Prefetch,
        }
    }
}

/// Pending monitor frame requests, coalesced per monitor
/// (only the latest position per monitor is worth decoding)
/// and drained highest-priority first: a queued Program
/// request always executes before a queued Source request.
#[derive(Debug, Default)]
pub struct MonitorFrameRequests<T> {
    program: Option<T>,
    source: Option<T>,
}

impl<T> MonitorFrameRequests<T> {
    pub fn new() -> Self {
        MonitorFrameRequests {
            program: None,
            source: None,
        }
    }

    /// Queue (or replace) the pending request for a monitor.
    pub fn push(&mut self, monitor: MonitorKind, request: T) {
        match monitor {
            MonitorKind::Program => self.program = Some(request),
            MonitorKind::Source => self.source = Some(request),
        }
    }

    /// Take the highest-priority pending request.
    pub fn pop(&mut self) -> Option<(MonitorKind, T)> {
        if let Some(request) = self.program.take() {
            return Some((MonitorKind::Program, request));
        }
        self.source
            .take()
            .map(|request| (MonitorKind::Source, request))
    }

    pub fn is_empty(&self) -> bool {
        self.program.is_none() && self.source.is_none()
    }

    pub fn clear(&mut self) {
        self.program = None;
        self.source = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(generation: u64, pts: f64, payload: i32) -> QueuedFrame<i32> {
        QueuedFrame {
            generation,
            timeline_pts_secs: pts,
            frame: payload,
        }
    }

    #[test]
    fn backpressure_when_full() {
        let mut queue = FrameQueue::new(3);
        assert!(queue.push(frame(1, 0.0, 0)));
        assert!(queue.push(frame(1, 0.1, 1)));
        assert!(queue.push(frame(1, 0.2, 2)));
        assert!(queue.is_full());
        // Full: producer is told to wait, frame not accepted.
        assert!(!queue.push(frame(1, 0.3, 3)));
        assert_eq!(queue.len(), 3);
        // Consuming frees space again.
        assert_eq!(queue.take_due(0.0, 1).unwrap().frame, 0);
        assert!(queue.push(frame(1, 0.3, 3)));
    }

    #[test]
    fn take_due_picks_latest_due_and_counts_late_drops() {
        let mut queue = FrameQueue::new(12);
        for i in 0..6 {
            queue.push(frame(1, i as f64 * 0.1, i));
        }
        // Nothing due before the first PTS.
        assert!(queue.take_due(-0.1, 1).is_none());
        // At 0.35 the 0.3 frame shows; 0.0/0.1/0.2 dropped late.
        let due = queue.take_due(0.35, 1).unwrap();
        assert_eq!(due.frame, 3);
        assert_eq!(queue.dropped_late, 3);
        // Next frame not due yet: keep showing previous (None).
        assert!(queue.take_due(0.39, 1).is_none());
        assert_eq!(queue.next_pts(), Some(0.4));
        // Steady state: one frame per tick, no drops.
        assert_eq!(queue.take_due(0.4, 1).unwrap().frame, 4);
        assert_eq!(queue.take_due(0.5, 1).unwrap().frame, 5);
        assert_eq!(queue.dropped_late, 3);
        assert!(queue.is_empty());
    }

    #[test]
    fn stale_generation_frames_never_surface() {
        let mut queue = FrameQueue::new(12);
        // Generation 1 frames decoded before a seek, then
        // generation 2 frames for the new position.
        queue.push(frame(1, 5.0, 100));
        queue.push(frame(1, 5.1, 101));
        queue.push(frame(2, 20.0, 200));
        queue.push(frame(2, 20.1, 201));
        // Even though gen-1 frames are "due" by PTS, only the
        // current generation may show.
        let due = queue.take_due(20.05, 2).unwrap();
        assert_eq!(due.frame, 200);
        assert_eq!(queue.dropped_stale, 2);
        assert_eq!(queue.dropped_late, 0);
    }

    #[test]
    fn seek_clear_discards_everything() {
        let mut queue = FrameQueue::new(12);
        for i in 0..4 {
            queue.push(frame(1, i as f64, i));
        }
        assert_eq!(queue.clear(), 4);
        assert!(queue.is_empty());
        assert!(queue.take_due(10.0, 1).is_none());
        // Queue is reusable after clear (new generation).
        queue.push(frame(2, 10.0, 42));
        assert_eq!(queue.take_due(10.0, 2).unwrap().frame, 42);
    }
    #[test]
    fn monitor_requests_drain_program_before_source_and_coalesce() {
        use strandcut_media::scheduler::Priority;
        assert_eq!(MonitorKind::Program.priority(), Priority::Screen);
        assert_eq!(MonitorKind::Source.priority(), Priority::Prefetch);
        assert!(MonitorKind::Program.priority() < MonitorKind::Source.priority());
        let mut requests = MonitorFrameRequests::new();
        assert!(requests.is_empty());
        requests.push(MonitorKind::Source, "source-1");
        requests.push(MonitorKind::Program, "program-1");
        // Coalescing: only the latest source position survives.
        requests.push(MonitorKind::Source, "source-2");
        assert_eq!(requests.pop(), Some((MonitorKind::Program, "program-1")));
        assert_eq!(requests.pop(), Some((MonitorKind::Source, "source-2")));
        assert_eq!(requests.pop(), None);
        requests.push(MonitorKind::Source, "source-3");
        requests.clear();
        assert!(requests.is_empty());
    }
}
