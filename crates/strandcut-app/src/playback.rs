//! Playback clock and segment mapping (pure logic, no decoder or
//! audio-device dependency).
//!
//! Two clock sources share this math:
//! - wall clock (default build, and libav build without an audio
//!   device): position advances with `Instant` elapsed time;
//! - audio master clock (libav build with output): position derives
//!   from samples actually played by the device, so video frames are
//!   chosen against the audio timeline and cannot drift from sound.
//!
//! [`AudioClock`] is that second source, anchored at play/seek time.

use std::time::Instant;

use crate::session::PlaybackSegment;

/// Wall-clock playback position.
#[derive(Debug, Clone, Copy)]
pub struct PlaybackClock {
    anchor_timeline_secs: f64,
    anchor_instant: Option<Instant>,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackClock {
    pub fn new() -> Self {
        PlaybackClock {
            anchor_timeline_secs: 0.0,
            anchor_instant: None,
        }
    }

    pub fn start(&mut self, timeline_secs: f64, now: Instant) {
        self.anchor_timeline_secs = timeline_secs;
        self.anchor_instant = Some(now);
    }

    pub fn pause(&mut self, now: Instant) -> f64 {
        let position = self.position(now);
        self.anchor_timeline_secs = position;
        self.anchor_instant = None;
        position
    }

    pub fn seek(&mut self, timeline_secs: f64, now: Instant) {
        self.anchor_timeline_secs = timeline_secs;
        if self.anchor_instant.is_some() {
            self.anchor_instant = Some(now);
        }
    }

    pub fn is_running(&self) -> bool {
        self.anchor_instant.is_some()
    }

    pub fn position(&self, now: Instant) -> f64 {
        match self.anchor_instant {
            Some(anchor) => self.anchor_timeline_secs + now.duration_since(anchor).as_secs_f64(),
            None => self.anchor_timeline_secs,
        }
    }
}

/// Audio-master clock: timeline position from played sample count.
/// Anchored whenever playback (re)starts or seeks; the device
/// callback increments the shared played counter, this converts.
#[derive(Debug, Clone, Copy)]
pub struct AudioClock {
    anchor_timeline_secs: f64,
    anchor_played_frames: u64,
    sample_rate: u32,
}

impl AudioClock {
    pub fn new(sample_rate: u32) -> Self {
        AudioClock {
            anchor_timeline_secs: 0.0,
            anchor_played_frames: 0,
            sample_rate,
        }
    }

    pub fn anchor(&mut self, timeline_secs: f64, played_frames: u64) {
        self.anchor_timeline_secs = timeline_secs;
        self.anchor_played_frames = played_frames;
    }

    pub fn position(&self, played_frames: u64) -> f64 {
        if self.sample_rate == 0 {
            return self.anchor_timeline_secs;
        }
        let advanced = played_frames.saturating_sub(self.anchor_played_frames) as f64
            / self.sample_rate as f64;
        self.anchor_timeline_secs + advanced
    }
}

/// J/K/L shuttle state (study #5): a signed rate ladder
/// -4/-2/-1/0/1/2/4. L steps forward (from reverse or stop it
/// lands on 1x, then 2x, then 4x, capped); J mirrors it into
/// reverse; K stops. Pure state — the GUI decides how each
/// rate is rendered (1x through the player with audio, other
/// rates by frame extraction, muted; see docs/editing.md).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Shuttle {
    rate: f64,
}

impl Shuttle {
    pub fn new() -> Self {
        Shuttle { rate: 0.0 }
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn is_stopped(&self) -> bool {
        self.rate == 0.0
    }

    /// True when the rate needs the extraction path (anything
    /// but stopped or normal 1x forward playback).
    pub fn is_extraction_rate(&self) -> bool {
        self.rate != 0.0 && self.rate != 1.0
    }

    pub fn press_l(&mut self) -> f64 {
        self.rate = match self.rate {
            r if r < 1.0 => 1.0,
            1.0 => 2.0,
            _ => 4.0,
        };
        self.rate
    }

    pub fn press_j(&mut self) -> f64 {
        self.rate = match self.rate {
            r if r > -1.0 => -1.0,
            -1.0 => -2.0,
            _ => -4.0,
        };
        self.rate
    }

    pub fn press_k(&mut self) -> f64 {
        self.rate = 0.0;
        self.rate
    }

    /// Sync with non-shuttle transport changes (Space play =
    /// 1x, pause/stop = 0).
    pub fn set_rate(&mut self, rate: f64) {
        self.rate = rate;
    }

    /// Advance a playhead by `elapsed_secs` at the current
    /// rate, clamped to [0, duration]. Returns
    /// (new_position, hit_boundary): hitting either end stops
    /// the shuttle (rate becomes 0) so the caller can park.
    pub fn advance(&mut self, position: f64, elapsed_secs: f64, duration: f64) -> (f64, bool) {
        let next = position + self.rate * elapsed_secs;
        if next >= duration && self.rate > 0.0 {
            self.rate = 0.0;
            (duration.max(0.0), true)
        } else if next <= 0.0 && self.rate < 0.0 {
            self.rate = 0.0;
            (0.0, true)
        } else {
            (next.clamp(0.0, duration.max(0.0)), false)
        }
    }
}

/// Segment containing `timeline_secs` (half-open), with the source
/// time inside it. Returns segment index into `segments`.
pub fn segment_at(segments: &[PlaybackSegment], timeline_secs: f64) -> Option<(usize, f64)> {
    segments.iter().enumerate().find_map(|(index, segment)| {
        if timeline_secs >= segment.start_secs && timeline_secs < segment.end_secs() {
            Some((index, segment.clip.source_time_at(timeline_secs)))
        } else {
            None
        }
    })
}

/// First segment starting at/after `timeline_secs` (gap skipping).
pub fn next_segment_after(segments: &[PlaybackSegment], timeline_secs: f64) -> Option<usize> {
    segments
        .iter()
        .position(|segment| segment.start_secs >= timeline_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn segment(start: f64, duration: f64, source_in: f64) -> PlaybackSegment {
        let mut clip = strandcut_core::Clip::basic(
            start as u64,
            strandcut_core::ClipKind::Video,
            start,
            duration,
        );
        clip.media_id = Some(1);
        clip.source_in_secs = source_in;
        PlaybackSegment::from_clip(clip, PathBuf::from("a.mp4"), 0, false)
    }

    #[test]
    fn wall_clock_start_pause_seek() {
        let t0 = Instant::now();
        let mut clock = PlaybackClock::new();
        assert_eq!(clock.position(t0), 0.0);
        clock.start(2.0, t0);
        assert!((clock.position(t0 + Duration::from_millis(1500)) - 3.5).abs() < 1e-9);
        let paused = clock.pause(t0 + Duration::from_secs(2));
        assert!((paused - 4.0).abs() < 1e-9);
        assert!((clock.position(t0 + Duration::from_secs(9)) - 4.0).abs() < 1e-9);
        clock.seek(1.0, t0 + Duration::from_secs(9));
        assert!((clock.position(t0 + Duration::from_secs(10)) - 1.0).abs() < 1e-9);
        clock.start(1.0, t0 + Duration::from_secs(10));
        clock.seek(5.0, t0 + Duration::from_secs(11));
        assert!((clock.position(t0 + Duration::from_secs(12)) - 6.0).abs() < 1e-9);
    }

    #[test]
    fn audio_clock_position_from_played_frames() {
        let mut clock = AudioClock::new(48_000);
        clock.anchor(10.0, 96_000);
        assert!((clock.position(96_000) - 10.0).abs() < 1e-9);
        assert!((clock.position(96_000 + 24_000) - 10.5).abs() < 1e-9);
        // Counter never runs backwards past the anchor.
        assert!((clock.position(0) - 10.0).abs() < 1e-9);
        clock.anchor(3.0, 200_000);
        assert!((clock.position(248_000) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn segment_mapping_with_gap() {
        let segments = vec![segment(0.0, 4.0, 1.0), segment(6.0, 2.0, 0.5)];
        assert_eq!(segment_at(&segments, 0.0), Some((0, 1.0)));
        assert_eq!(segment_at(&segments, 2.5), Some((0, 3.5)));
        assert_eq!(segment_at(&segments, 4.0), None); // gap
        assert_eq!(segment_at(&segments, 5.0), None);
        assert_eq!(segment_at(&segments, 6.0), Some((1, 0.5)));
        assert_eq!(segment_at(&segments, 8.0), None);
        assert_eq!(next_segment_after(&segments, 4.0), Some(1));
        assert_eq!(next_segment_after(&segments, 8.0), None);
    }
    #[test]
    fn shuttle_ladder_and_advance() {
        let mut shuttle = Shuttle::new();
        assert!(shuttle.is_stopped());
        assert_eq!(shuttle.press_l(), 1.0);
        assert!(!shuttle.is_extraction_rate());
        assert_eq!(shuttle.press_l(), 2.0);
        assert!(shuttle.is_extraction_rate());
        assert_eq!(shuttle.press_l(), 4.0);
        assert_eq!(shuttle.press_l(), 4.0); // capped
                                            // J from forward goes to reverse 1x, then accelerates.
        assert_eq!(shuttle.press_j(), -1.0);
        assert_eq!(shuttle.press_j(), -2.0);
        assert_eq!(shuttle.press_j(), -4.0);
        assert_eq!(shuttle.press_j(), -4.0);
        // L from reverse returns to forward 1x; K stops.
        assert_eq!(shuttle.press_l(), 1.0);
        assert_eq!(shuttle.press_k(), 0.0);
        assert!(shuttle.is_stopped());

        shuttle.set_rate(2.0);
        assert_eq!(shuttle.advance(1.0, 0.5, 10.0), (2.0, false));
        assert_eq!(shuttle.advance(9.5, 0.5, 10.0), (10.0, true));
        assert!(shuttle.is_stopped());
        shuttle.set_rate(-4.0);
        assert_eq!(shuttle.advance(3.0, 0.5, 10.0), (1.0, false));
        assert_eq!(shuttle.advance(1.0, 0.5, 10.0), (0.0, true));
        assert!(shuttle.is_stopped());
    }
}
