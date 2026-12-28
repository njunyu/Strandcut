//! Preview frame extraction.
//!
//! P0 TRANSITIONAL IMPLEMENTATION: the preview image at the playhead
//! is produced by running the system `ffmpeg` to extract one frame as
//! a PNG into a cache directory. Per spec sections 4.6 and 5, the
//! production preview decodes in-process over linked libav* (decoder
//! pool + proxy media + GPU/CPU compositing, frame-identical to
//! export). This module is the seam that swap will keep: callers ask
//! for "the frame of media X at source time T" and get an image path.
//!
//! Two guards keep scrubbing from spawning an ffmpeg process per
//! mouse-move: source times are quantized to a 100ms grid and cached
//! by (media, quantized time), and [`ScrubDebouncer`] rate-limits
//! extractions during a drag, remembering only the latest position.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use strandcut_core::MediaId;

/// Preview frames are quantized to this grid (seconds). 10fps preview
/// is the P0 limitation noted in the README; playback advances the
/// playhead in real time but the picture updates on this grid.
pub const FRAME_QUANTUM_SECS: f64 = 0.1;
/// Longest edge of an extracted preview frame.
pub const PREVIEW_MAX_WIDTH: u32 = 960;

/// Cache identity of one preview frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameKey {
    pub media_id: MediaId,
    /// Source time in milliseconds, snapped to the quantum grid.
    pub source_ms: i64,
}

impl FrameKey {
    pub fn new(media_id: MediaId, source_time_secs: f64) -> Self {
        let quantum_ms = (FRAME_QUANTUM_SECS * 1000.0) as i64;
        let ms = (source_time_secs.max(0.0) * 1000.0).round() as i64;
        let snapped = (ms + quantum_ms / 2) / quantum_ms * quantum_ms;
        FrameKey {
            media_id,
            source_ms: snapped,
        }
    }

    pub fn source_time_secs(&self) -> f64 {
        self.source_ms as f64 / 1000.0
    }

    fn file_name(&self) -> String {
        format!("frame-{}-{}.png", self.media_id, self.source_ms)
    }
}

/// Build the ffmpeg argument list that extracts one frame. Pure
/// function; `-ss` before `-i` seeks by keyframe+decode, which is
/// frame-accurate for output seeking in modern FFmpeg and fast.
pub fn build_extract_args(source: &Path, source_time_secs: f64, output_png: &Path) -> Vec<String> {
    vec![
        "-y".into(),
        "-ss".into(),
        format!("{:.3}", source_time_secs.max(0.0)),
        "-i".into(),
        source.to_string_lossy().into_owned(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        // Downscale wide sources for preview; never upscale.
        format!("scale=min({PREVIEW_MAX_WIDTH}\\,iw):-2"),
        output_png.to_string_lossy().into_owned(),
    ]
}

/// On-disk + in-memory cache of extracted preview frames.
#[derive(Debug)]
pub struct FrameCache {
    dir: PathBuf,
    entries: HashMap<FrameKey, PathBuf>,
}

impl FrameCache {
    /// Cache under the OS temp dir, namespaced per process so stale
    /// frames from earlier runs/sessions are never shown.
    pub fn new() -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("strandcut-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(FrameCache {
            dir,
            entries: HashMap::new(),
        })
    }

    pub fn with_dir(dir: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(FrameCache {
            dir,
            entries: HashMap::new(),
        })
    }

    /// Drop all cached frames (e.g. a proxy just became ready and
    /// frames extracted from the original should be re-extracted
    /// from the proxy instead of reused).
    pub fn clear(&mut self) {
        for path in self.entries.values() {
            let _ = std::fs::remove_file(path);
        }
        self.entries.clear();
    }

    pub fn cached(&self, key: FrameKey) -> Option<&Path> {
        self.entries.get(&key).map(PathBuf::as_path)
    }

    /// Return the frame image for `key`, extracting it with ffmpeg on
    /// a cache miss. Errors are strings for the status bar.
    pub fn get_or_extract(&mut self, key: FrameKey, source: &Path) -> Result<PathBuf, String> {
        if let Some(path) = self.entries.get(&key) {
            return Ok(path.clone());
        }
        let output = self.dir.join(key.file_name());
        let args = build_extract_args(source, key.source_time_secs(), &output);
        let result = Command::new("ffmpeg")
            .args(&args)
            .output()
            .map_err(|e| format!("could not run ffmpeg for preview frame: {e}"))?;
        if !result.status.success() || !output.exists() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(300)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(format!("preview frame extraction failed: {}", tail.trim()));
        }
        self.entries.insert(key, output.clone());
        Ok(output)
    }
}

impl Drop for FrameCache {
    fn drop(&mut self) {
        // Best effort: preview frames are disposable cache.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Rate-limits frame extraction while scrubbing: the first request
/// goes through immediately, further requests inside the interval
/// collapse into one pending request (latest wins) that `poll`
/// releases once the interval has elapsed.
#[derive(Debug)]
pub struct ScrubDebouncer {
    min_interval: Duration,
    last_extract: Option<Instant>,
    pending: Option<FrameKey>,
}

impl ScrubDebouncer {
    pub fn new(min_interval: Duration) -> Self {
        ScrubDebouncer {
            min_interval,
            last_extract: None,
            pending: None,
        }
    }

    /// Ask to show `key` now. Returns `Some(key)` if extraction may
    /// start immediately, `None` if it was queued as pending.
    pub fn request(&mut self, key: FrameKey, now: Instant) -> Option<FrameKey> {
        match self.last_extract {
            None => {
                self.last_extract = Some(now);
                self.pending = None;
                Some(key)
            }
            Some(last) if now.duration_since(last) >= self.min_interval => {
                self.last_extract = Some(now);
                self.pending = None;
                Some(key)
            }
            Some(_) => {
                self.pending = Some(key);
                None
            }
        }
    }

    /// Called from the UI timer; releases the pending key when due.
    pub fn poll(&mut self, now: Instant) -> Option<FrameKey> {
        let key = self.pending?;
        let last = self.last_extract?;
        if now.duration_since(last) >= self.min_interval {
            self.pending = None;
            self.last_extract = Some(now);
            Some(key)
        } else {
            None
        }
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_key_quantizes_to_100ms_grid() {
        assert_eq!(FrameKey::new(7, 1.24).source_ms, 1200);
        assert_eq!(FrameKey::new(7, 1.26).source_ms, 1300);
        assert_eq!(FrameKey::new(7, 0.0).source_ms, 0);
        assert_eq!(FrameKey::new(7, -3.0).source_ms, 0);
        // Nearby scrub positions share one cache entry.
        assert_eq!(FrameKey::new(7, 2.01), FrameKey::new(7, 2.04));
        assert_ne!(FrameKey::new(7, 2.01), FrameKey::new(8, 2.01));
    }

    #[test]
    fn extract_args_shape() {
        let args = build_extract_args(
            Path::new("/media/a b.mp4"),
            12.3456,
            Path::new("/tmp/f.png"),
        );
        let joined = args.join(" ").replace('\\', "/");
        assert!(
            joined.starts_with("-y -ss 12.346 -i /media/a b.mp4"),
            "{joined}"
        );
        assert!(joined.contains("-frames:v 1"), "{joined}");
        assert!(joined.contains("scale=min(960"), "{joined}");
        assert!(joined.ends_with("/tmp/f.png"), "{joined}");
    }

    #[test]
    fn debouncer_collapses_drag_burst_to_latest() {
        let t0 = Instant::now();
        let mut d = ScrubDebouncer::new(Duration::from_millis(80));
        let k = |ms| FrameKey {
            media_id: 1,
            source_ms: ms,
        };
        // First request immediate.
        assert_eq!(d.request(k(0), t0), Some(k(0)));
        // Burst inside the interval: queued, latest wins.
        assert_eq!(d.request(k(100), t0 + Duration::from_millis(10)), None);
        assert_eq!(d.request(k(200), t0 + Duration::from_millis(20)), None);
        assert!(d.has_pending());
        // Not due yet.
        assert_eq!(d.poll(t0 + Duration::from_millis(50)), None);
        // Due: only the latest position is extracted.
        assert_eq!(d.poll(t0 + Duration::from_millis(90)), Some(k(200)));
        assert!(!d.has_pending());
        // After the interval a fresh request is immediate again.
        assert_eq!(
            d.request(k(300), t0 + Duration::from_millis(200)),
            Some(k(300))
        );
    }
}
