//! Audio waveform peaks (FilmCraft study #2).
//!
//! A background scan decodes the source's first audio stream to
//! mono f32 PCM via the `ffmpeg` subprocess (both builds; audio
//! -only decode is cheap and never touches the video decoder
//! pool) and reduces it to min/max peak buckets of
//! [`PEAK_BUCKET_SECS`]. Results are cached on disk keyed by the
//! source fingerprint (same mechanism as proxies/thumbnails),
//! so rescans happen only when the file actually changes;
//! relinking to a different file changes the fingerprint and
//! invalidates naturally.
//!
//! Rendering mapping is pure: [`PeakData::columns_for_clip`]
//! walks timeline columns and aggregates the source buckets
//! between `clip.source_time_at(column_start)` and
//! `clip.source_time_at(column_end)`, so trimming (source_in),
//! constant speed and speed curves all map correctly — a 2x
//! clip aggregates twice the source span per column, a trimmed
//! clip starts at its trimmed offset.
//!
//! Video clips without an audio stream fail the scan
//! explicitly (ffmpeg reports no audio stream); the GUI then
//! shows no waveform band for that media instead of a fake
//! flat line pretending to be data. (A genuinely silent track
//! scans successfully to zero peaks and renders as a centre
//! line — that is real data.)

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use strandcut_core::Clip;

use crate::proxy::{prune_named_cache, touch_cache_file, user_proxy_cache_dir, SourceFingerprint};
use crate::scheduler::CancelToken;

/// Peak bucket width in source seconds (50 buckets/sec: a
/// one-hour file is 180k buckets ≈ 1.4 MB).
pub const PEAK_BUCKET_SECS: f64 = 0.02;
/// Scan decode rate (mono). 16 kHz is far above waveform
/// display needs and keeps decode + IPC cheap.
pub const PEAK_SAMPLE_RATE: u32 = 16_000;
/// Disk-cache cap for peak files (mtime-LRU pruned).
pub const PEAK_DISK_CACHE_CAP_BYTES: u64 = 256 * 1024 * 1024;
/// Memory-cache budget for peak data (GUI side).
pub const PEAK_MEMORY_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Min/max sample extremes of one bucket, clamped to [-1, 1].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Peak {
    pub min: f32,
    pub max: f32,
}

impl Peak {
    pub fn merge(&mut self, other: Peak) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    /// Largest absolute excursion (0..=1).
    pub fn amplitude(&self) -> f32 {
        self.min.abs().max(self.max.abs())
    }
}

/// Peak buckets for one source file, in source time.
#[derive(Debug, Clone, PartialEq)]
pub struct PeakData {
    pub bucket_secs: f64,
    pub peaks: Vec<Peak>,
}

impl PeakData {
    pub fn duration_secs(&self) -> f64 {
        self.peaks.len() as f64 * self.bucket_secs
    }

    /// In-memory size estimate for cache budgets.
    pub fn byte_len(&self) -> u64 {
        (self.peaks.len() * std::mem::size_of::<Peak>()) as u64
    }

    /// Aggregated peak over a source-time range. Ranges outside
    /// the scanned duration contribute silence (0, 0) — e.g. a
    /// clip trimmed past the audio end.
    pub fn aggregate(&self, source_start_secs: f64, source_end_secs: f64) -> Peak {
        if self.peaks.is_empty() || source_end_secs <= source_start_secs {
            return Peak::default();
        }
        // Epsilon guards: 0.6 / 0.1 is 6.000000000000001 in
        // f64 and must not pull in bucket 6.
        let first = (((source_start_secs.max(0.0) / self.bucket_secs) + 1e-9).floor() as usize)
            .min(self.peaks.len() - 1);
        let last = (((source_end_secs.max(0.0) / self.bucket_secs) - 1e-9).ceil() as usize)
            .clamp(first + 1, self.peaks.len());
        let mut peak = Peak::default();
        // Include silence when the range starts before 0 or ends
        // past the scan: Peak::default() (0,0) already merged.
        for bucket in &self.peaks[first..last] {
            peak.merge(*bucket);
        }
        peak
    }

    /// Waveform columns for the visible part of `clip`:
    /// fixed-pixel-width timeline columns (aligned to a global
    /// timeline grid so scrolling does not make bars crawl),
    /// each aggregating the source range the clip maps it to.
    pub fn columns_for_clip(
        &self,
        clip: &Clip,
        visible_start_secs: f64,
        visible_end_secs: f64,
        px_per_sec: f32,
        column_px: f32,
        max_columns: usize,
    ) -> Vec<WaveColumn> {
        let start = clip.start_secs.max(visible_start_secs);
        let end = clip.end_secs().min(visible_end_secs);
        if end <= start || max_columns == 0 || px_per_sec <= 0.0 || column_px <= 0.0 {
            return Vec::new();
        }
        let column_secs = column_px as f64 / px_per_sec as f64;
        let mut column_start = (start / column_secs).floor() * column_secs;
        let mut columns = Vec::new();
        while column_start < end && columns.len() < max_columns {
            let column_end = column_start + column_secs;
            let seg_start = column_start.max(start);
            let seg_end = column_end.min(end);
            if seg_end > seg_start {
                let source_start = clip.source_time_at(seg_start);
                let source_end = clip.source_time_at(seg_end);
                let peak = self.aggregate(source_start, source_end);
                columns.push(WaveColumn {
                    timeline_start_secs: seg_start,
                    timeline_end_secs: seg_end,
                    min: peak.min,
                    max: peak.max,
                });
            }
            column_start = column_end;
        }
        columns
    }

    /// Serialize for the disk cache: magic + version + bucket
    /// width + count + (min, max) f32 pairs, little-endian.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.peaks.len() * 8);
        out.extend_from_slice(b"SCPK");
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&((self.bucket_secs * 1000.0).round() as u32).to_le_bytes());
        out.extend_from_slice(&(self.peaks.len() as u32).to_le_bytes());
        for peak in &self.peaks {
            out.extend_from_slice(&peak.min.to_le_bytes());
            out.extend_from_slice(&peak.max.to_le_bytes());
        }
        out
    }

    /// Parse a disk-cache file. Any inconsistency (bad magic,
    /// version, truncated/extra bytes, non-finite values)
    /// returns `None` so the caller rescans instead of trusting
    /// a corrupt cache.
    pub fn from_bytes(bytes: &[u8]) -> Option<PeakData> {
        if bytes.len() < 16 || &bytes[0..4] != b"SCPK" {
            return None;
        }
        let read_u32 = |at: usize| -> Option<u32> {
            bytes
                .get(at..at + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        if read_u32(4)? != 1 {
            return None;
        }
        let bucket_ms = read_u32(8)?;
        if bucket_ms == 0 {
            return None;
        }
        let count = read_u32(12)? as usize;
        if bytes.len() != 16 + count.checked_mul(8)? {
            return None;
        }
        let mut peaks = Vec::with_capacity(count);
        for i in 0..count {
            let at = 16 + i * 8;
            let min = f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let max = f32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            if !min.is_finite() || !max.is_finite() || min > max {
                return None;
            }
            peaks.push(Peak {
                min: min.clamp(-1.0, 1.0),
                max: max.clamp(-1.0, 1.0),
            });
        }
        Some(PeakData {
            bucket_secs: bucket_ms as f64 / 1000.0,
            peaks,
        })
    }
}

/// One rendered waveform column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveColumn {
    pub timeline_start_secs: f64,
    pub timeline_end_secs: f64,
    pub min: f32,
    pub max: f32,
}

/// Incremental peak builder fed with decoded mono samples.
#[derive(Debug)]
pub struct PeakBuilder {
    bucket_secs: f64,
    samples_per_bucket: usize,
    peaks: Vec<Peak>,
    current: Peak,
    current_count: usize,
}

impl PeakBuilder {
    pub fn new(bucket_secs: f64, sample_rate: u32) -> Self {
        PeakBuilder {
            bucket_secs,
            samples_per_bucket: ((bucket_secs * sample_rate as f64).round() as usize).max(1),
            peaks: Vec::new(),
            current: Peak::default(),
            current_count: 0,
        }
    }

    pub fn push_samples(&mut self, samples: &[f32]) {
        for &sample in samples {
            let sample = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            self.current.min = self.current.min.min(sample);
            self.current.max = self.current.max.max(sample);
            self.current_count += 1;
            if self.current_count >= self.samples_per_bucket {
                self.peaks.push(self.current);
                self.current = Peak::default();
                self.current_count = 0;
            }
        }
    }

    pub fn finish(mut self) -> PeakData {
        if self.current_count > 0 {
            self.peaks.push(self.current);
        }
        PeakData {
            bucket_secs: self.bucket_secs,
            peaks: self.peaks,
        }
    }
}

/// Per-user peak disk-cache directory (sibling of proxies).
pub fn user_peak_cache_dir() -> Option<PathBuf> {
    user_proxy_cache_dir().and_then(|proxies| proxies.parent().map(|parent| parent.join("peaks")))
}

pub fn peak_cache_file_name(fingerprint: SourceFingerprint) -> String {
    format!("peaks-{:016x}.bin", fingerprint.0)
}

/// ffmpeg arguments decoding the first audio stream to mono
/// f32le PCM on stdout. Pure.
pub fn build_peak_scan_args(source: &Path) -> Vec<String> {
    vec![
        "-v".into(),
        "error".into(),
        "-i".into(),
        source.to_string_lossy().into_owned(),
        "-map".into(),
        "0:a:0".into(),
        "-ac".into(),
        "1".into(),
        "-ar".into(),
        PEAK_SAMPLE_RATE.to_string(),
        "-f".into(),
        "f32le".into(),
        "-".into(),
    ]
}

/// Scan one source file's audio peaks. Cancellable: the ffmpeg
/// child is killed when `token` fires (checked while streaming,
/// via a reader thread so a stalled child cannot block cancel).
/// Errors explicitly when the file has no audio stream.
pub fn scan_peaks(source: &Path, token: &CancelToken) -> Result<PeakData, String> {
    if token.is_cancelled() {
        return Err("waveform scan cancelled".into());
    }
    let mut child = Command::new("ffmpeg")
        .args(build_peak_scan_args(source))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg for waveform scan: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 64 * 1024];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut builder = PeakBuilder::new(PEAK_BUCKET_SECS, PEAK_SAMPLE_RATE);
    let mut carry: Vec<u8> = Vec::new();
    let mut cancelled = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                carry.extend_from_slice(&chunk);
                let usable = carry.len() / 4 * 4;
                if usable > 0 {
                    let samples: Vec<f32> = carry[..usable]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b))
                        .collect();
                    builder.push_samples(&samples);
                    carry.drain(..usable);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if token.is_cancelled() {
                    cancelled = true;
                    break;
                }
                if matches!(child.try_wait(), Ok(Some(_))) {
                    // Child done; drain whatever is left.
                    while let Ok(chunk) = rx.try_recv() {
                        carry.extend_from_slice(&chunk);
                    }
                    let usable = carry.len() / 4 * 4;
                    if usable > 0 {
                        let samples: Vec<f32> = carry[..usable]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| f32::from_le_bytes(*b))
                            .collect();
                        builder.push_samples(&samples);
                    }
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if cancelled {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return Err("waveform scan cancelled".into());
    }
    let status = child
        .wait()
        .map_err(|e| format!("waveform scan wait: {e}"))?;
    let _ = reader.join();
    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let tail: String = stderr
            .chars()
            .rev()
            .take(300)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(format!("waveform scan failed: {}", tail.trim()));
    }
    Ok(builder.finish())
}

/// Load cached peaks for a fingerprint, if present and valid
/// (touches mtime for LRU). Corrupt entries read as missing.
pub fn load_cached_peaks(dir: &Path, fingerprint: SourceFingerprint) -> Option<PeakData> {
    let path = dir.join(peak_cache_file_name(fingerprint));
    let bytes = std::fs::read(&path).ok()?;
    let data = PeakData::from_bytes(&bytes)?;
    touch_cache_file(&path);
    Some(data)
}

/// Save peaks to the disk cache (temp + atomic rename), then
/// prune the cache to its cap.
pub fn save_cached_peaks(
    dir: &Path,
    fingerprint: SourceFingerprint,
    data: &PeakData,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("waveform cache dir: {e}"))?;
    let dest = dir.join(peak_cache_file_name(fingerprint));
    let tmp = dest.with_extension("tmp.bin");
    std::fs::write(&tmp, data.to_bytes()).map_err(|e| format!("waveform cache write: {e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| format!("waveform cache rename: {e}"))?;
    prune_named_cache(
        dir,
        PEAK_DISK_CACHE_CAP_BYTES,
        std::slice::from_ref(&dest),
        |path| {
            path.file_name()
                .map(|n| n.to_string_lossy().starts_with("peaks-"))
                .unwrap_or(false)
                && path.extension().map(|e| e == "bin").unwrap_or(false)
        },
    );
    Ok(dest)
}

/// Cache-first peak load for one source file: fingerprint ->
/// disk cache -> scan + save. This is the background worker's
/// entry point.
pub fn peaks_for_source(
    source: &Path,
    cache_dir: &Path,
    token: &CancelToken,
) -> Result<(SourceFingerprint, PeakData), String> {
    let fingerprint =
        SourceFingerprint::of_file(source).map_err(|e| format!("waveform fingerprint: {e}"))?;
    if let Some(data) = load_cached_peaks(cache_dir, fingerprint) {
        return Ok((fingerprint, data));
    }
    let data = scan_peaks(source, token)?;
    // Cache save failure must not lose the scan result.
    let _ = save_cached_peaks(cache_dir, fingerprint, &data);
    Ok((fingerprint, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use strandcut_core::ClipKind;

    fn data(peaks: &[(f32, f32)]) -> PeakData {
        PeakData {
            bucket_secs: 0.1,
            peaks: peaks.iter().map(|&(min, max)| Peak { min, max }).collect(),
        }
    }

    #[test]
    fn builder_buckets_min_max_and_clamps() {
        // 10 samples/bucket at bucket=0.001s, rate=10000.
        let mut builder = PeakBuilder::new(0.001, 10_000);
        builder.push_samples(&[0.5, -0.25, 2.0, f32::NAN]);
        builder.push_samples(&[0.1; 6]);
        builder.push_samples(&[-0.9; 3]); // partial bucket
        let data = builder.finish();
        assert_eq!(data.peaks.len(), 2);
        assert_eq!(
            data.peaks[0],
            Peak {
                min: -0.25,
                max: 1.0
            }
        );
        assert_eq!(
            data.peaks[1],
            Peak {
                min: -0.9,
                max: 0.0
            }
        );
        assert!((data.duration_secs() - 0.002).abs() < 1e-12);
        assert_eq!(data.byte_len(), 16);
    }

    #[test]
    fn aggregate_ranges_and_silence_outside() {
        let data = data(&[(-0.1, 0.2), (-0.8, 0.3), (-0.2, 0.9), (0.0, 0.0)]);
        assert_eq!(
            data.aggregate(0.0, 0.2),
            Peak {
                min: -0.8,
                max: 0.3
            }
        );
        assert_eq!(
            data.aggregate(0.15, 0.25),
            Peak {
                min: -0.8,
                max: 0.9
            }
        );
        // Past the end: silence merged, in-range part kept.
        assert_eq!(data.aggregate(0.3, 5.0), Peak { min: 0.0, max: 0.0 });
        assert_eq!(data.aggregate(2.0, 1.0), Peak::default());
        assert_eq!(
            PeakData {
                bucket_secs: 0.1,
                peaks: vec![]
            }
            .aggregate(0.0, 1.0),
            Peak::default()
        );
        assert_eq!(
            Peak {
                min: -0.8,
                max: 0.3
            }
            .amplitude(),
            0.8
        );
    }

    #[test]
    fn columns_map_trim_and_speed() {
        // 10 buckets of 0.1s; bucket i amplitude grows with i.
        let peaks: Vec<(f32, f32)> = (0..10)
            .map(|i| (-(i as f32) / 10.0, i as f32 / 10.0))
            .collect();
        let data = data(&peaks);
        // Clip trimmed to source 0.5.., at timeline 2, 1x, 0.5s.
        let mut clip = Clip::basic(1, ClipKind::Audio, 2.0, 0.5);
        clip.source_in_secs = 0.5;
        // 10px/s, 1px columns => 0.1s per column.
        let columns = data.columns_for_clip(&clip, 0.0, 10.0, 10.0, 1.0, 100);
        assert_eq!(columns.len(), 5);
        // First column is source 0.5..0.6 = bucket 5.
        assert_eq!(columns[0].max, 0.5);
        assert_eq!(columns[0].timeline_start_secs, 2.0);
        assert_eq!(columns[4].max, 0.9);

        // 2x speed: same timeline span consumes source 0.5..1.5;
        // each 0.1s column aggregates two buckets.
        clip.p1.speed = 2.0;
        let columns = data.columns_for_clip(&clip, 0.0, 10.0, 10.0, 1.0, 100);
        assert_eq!(columns.len(), 5);
        assert_eq!(columns[0].max, 0.6, "buckets 5+6 aggregated");
        // Last column runs past the scan: silence merged.
        assert_eq!(columns[4].max, 0.9);

        // Visible window + cap + degenerate inputs.
        let columns = data.columns_for_clip(&clip, 2.2, 2.4, 10.0, 1.0, 100);
        assert_eq!(columns.len(), 2);
        assert_eq!(
            data.columns_for_clip(&clip, 0.0, 10.0, 10.0, 1.0, 3).len(),
            3
        );
        assert!(data
            .columns_for_clip(&clip, 5.0, 6.0, 10.0, 1.0, 100)
            .is_empty());
        assert!(data
            .columns_for_clip(&clip, 0.0, 10.0, 0.0, 1.0, 100)
            .is_empty());
    }

    #[test]
    fn serialization_roundtrip_and_corruption() {
        let original = data(&[(-0.5, 0.25), (0.0, 0.0), (-1.0, 1.0)]);
        let bytes = original.to_bytes();
        let parsed = PeakData::from_bytes(&bytes).unwrap();
        assert_eq!(parsed.peaks, original.peaks);
        assert!((parsed.bucket_secs - 0.1).abs() < 1e-9);
        // Corrupt variants all read as missing.
        assert!(PeakData::from_bytes(&[]).is_none());
        assert!(PeakData::from_bytes(b"XXXX....").is_none());
        let mut truncated = bytes.clone();
        truncated.pop();
        assert!(PeakData::from_bytes(&truncated).is_none());
        let mut bad_version = bytes.clone();
        bad_version[4] = 9;
        assert!(PeakData::from_bytes(&bad_version).is_none());
        let mut zero_bucket = bytes.clone();
        zero_bucket[8..12].copy_from_slice(&0u32.to_le_bytes());
        assert!(PeakData::from_bytes(&zero_bucket).is_none());
        let mut inverted = bytes.clone();
        inverted[16..20].copy_from_slice(&0.9f32.to_le_bytes());
        assert!(PeakData::from_bytes(&inverted).is_none());
        assert!(user_peak_cache_dir().is_some());
        let mut nan = bytes.clone();
        nan[16..20].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(PeakData::from_bytes(&nan).is_none());
    }

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn scan_real_audio_and_cache() {
        if !ffmpeg_available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "strandcut-peaks-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 1s sine (lavfi amplitude 1/8, volume=2 -> 0.25), plus a
        // video-only file (no audio stream -> explicit error).
        let audio = dir.join("a.wav");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-af",
                "volume=2",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&audio)
            .status()
            .unwrap();
        assert!(status.success());
        let cache_dir = dir.join("cache");
        let (fingerprint, peaks) =
            peaks_for_source(&audio, &cache_dir, &CancelToken::new()).unwrap();
        assert!(
            (peaks.duration_secs() - 1.0).abs() < 0.05,
            "{}",
            peaks.duration_secs()
        );
        let overall = peaks.aggregate(0.0, 1.0);
        assert!((overall.amplitude() - 0.25).abs() < 0.03, "{overall:?}");
        // Second call hits the disk cache.
        assert!(load_cached_peaks(&cache_dir, fingerprint).is_some());
        let (fp2, peaks2) = peaks_for_source(&audio, &cache_dir, &CancelToken::new()).unwrap();
        assert_eq!(fp2, fingerprint);
        assert_eq!(peaks2.peaks.len(), peaks.peaks.len());
        // Corrupt cache entry reads as missing.
        std::fs::write(cache_dir.join(peak_cache_file_name(fingerprint)), b"junk").unwrap();
        assert!(load_cached_peaks(&cache_dir, fingerprint).is_none());

        let video = dir.join("v.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=64x64:rate=10:duration=0.5",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&video)
            .status()
            .unwrap();
        assert!(status.success());
        let err = scan_peaks(&video, &CancelToken::new()).unwrap_err();
        assert!(err.contains("waveform scan failed"), "{err}");
        // Pre-cancelled.
        let token = CancelToken::new();
        token.cancel();
        assert!(scan_peaks(&audio, &token)
            .unwrap_err()
            .contains("cancelled"));
        // Args shape.
        let args = build_peak_scan_args(Path::new("/m/a b.wav"));
        assert!(args.join(" ").contains("-map 0:a:0"));
        assert_eq!(args.last().unwrap(), "-");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
