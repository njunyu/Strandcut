//! Timeline thumbnail strip (FilmCraft study #1).
//!
//! Planning is pure: [`thumb_interval_secs`] picks a source-time
//! grid spacing from the timeline zoom (one thumbnail roughly
//! every 72px), and [`plan_thumb_slots`] maps that grid through
//! the clip's trim/speed mapping (`Clip::timeline_time_at_source`)
//! so thumbnails stay glued to the right source frames after
//! trimming or speed changes. Grid alignment is in *source*
//! time, so the same source frame reuses one cache entry across
//! clips, trims and zooms that share an interval tier.
//!
//! Extraction shells out to `ffmpeg` (one frame, JPEG) in both
//! builds — the default build already requires ffmpeg at
//! runtime, and the libav build ships it for export; a single
//! background subprocess per thumbnail keeps the in-process
//! decoder pool free for screen/prefetch frames. Results live
//! in a per-user disk cache keyed by the source fingerprint
//! (same mechanism as proxies, see [`crate::proxy`]), pruned by
//! mtime LRU under a byte cap. The GUI additionally keeps
//! decoded images in a byte-budgeted memory LRU
//! ([`crate::scheduler::ByteLruCache`]) and renders placeholder
//! blocks for slots not yet extracted, so the strip never
//! flickers or reflows as thumbnails arrive.
//!
//! Proxy rule (study §5): sources above full HD are thumbnailed
//! ONLY from their proxy — never by decoding 4K originals in
//! the background. Until the proxy is ready the slot stays a
//! placeholder ([`ThumbSource::WaitForProxy`]).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use strandcut_core::{Clip, ClipKind};

use crate::proxy::{
    needs_proxy, prune_named_cache, touch_cache_file, user_proxy_cache_dir, SourceFingerprint,
};
use crate::scheduler::CancelToken;

/// Extracted thumbnail width in pixels. Display slots are ~72px
/// wide; 160px stays sharp on HiDPI and at the next zoom tier
/// without re-extraction.
pub const THUMB_WIDTH_PX: u32 = 160;
/// Extracted home-page project-cover width in pixels. Cards
/// are ~270px wide, so 480px stays sharp on HiDPI. Covers
/// live in the same disk cache as timeline thumbnails under
/// a `cover-` file-name prefix (see [`ThumbKey::cover`]) and
/// share its prune cap. Unlike timeline thumbnails, a cover
/// may be extracted directly from a >1080p original: it is a
/// single `-ss` seek frame per project card, not a background
/// batch, and the home page has no session to know proxy
/// readiness (home plan §3, documented exception to the
/// proxy rule above).
pub const COVER_WIDTH_PX: u32 = 480;
/// Target on-screen slot width the interval tiers aim for.
pub const THUMB_SLOT_TARGET_PX: f32 = 72.0;
/// Disk-cache cap for thumbnails (mtime-LRU pruned).
pub const THUMB_DISK_CACHE_CAP_BYTES: u64 = 512 * 1024 * 1024;
/// Memory-cache budget for decoded thumbnail images (GUI side).
pub const THUMB_MEMORY_CACHE_BYTES: u64 = 32 * 1024 * 1024;

/// Source-time grid spacings (seconds) by zoom tier.
const INTERVAL_TIERS_SECS: [f64; 11] = [
    0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0,
];

/// Thumbnail grid spacing for a timeline zoom: the finest tier
/// whose slots are at least [`THUMB_SLOT_TARGET_PX`] wide.
pub fn thumb_interval_secs(px_per_sec: f32) -> f64 {
    let px = px_per_sec.max(1.0) as f64;
    for tier in INTERVAL_TIERS_SECS {
        if tier * px >= THUMB_SLOT_TARGET_PX as f64 {
            return tier;
        }
    }
    *INTERVAL_TIERS_SECS.last().unwrap()
}

/// Which file a clip's thumbnails may be extracted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbSource {
    /// At/below full HD (or dimensions unknown): the original.
    Original,
    /// Above full HD and the proxy is ready: the proxy.
    Proxy,
    /// Above full HD, proxy not ready: placeholder only —
    /// background work must not decode the 4K original.
    WaitForProxy,
}

/// Decide the thumbnail source from source dimensions and proxy
/// readiness. `width`/`height` are the *original's* probed
/// dimensions (`None` = unknown, treated as original).
pub fn thumb_source_decision(
    width: Option<u32>,
    height: Option<u32>,
    proxy_ready: bool,
) -> ThumbSource {
    match (width, height) {
        (Some(w), Some(h)) if needs_proxy(w, h) => {
            if proxy_ready {
                ThumbSource::Proxy
            } else {
                ThumbSource::WaitForProxy
            }
        }
        _ => ThumbSource::Original,
    }
}

/// Cache identity of one thumbnail: fingerprinted source file +
/// source time (ms, on the interval grid) + extracted width.
/// `cover` distinguishes home-page project covers (480px,
/// `cover-` prefix) from timeline thumbnails (160px, `thumb-`
/// prefix) so the two never collide in the shared disk cache
/// even at the same source time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub fingerprint: SourceFingerprint,
    pub source_ms: i64,
    pub width_px: u32,
    pub cover: bool,
}

impl ThumbKey {
    pub fn new(fingerprint: SourceFingerprint, source_time_secs: f64) -> Self {
        ThumbKey {
            fingerprint,
            source_ms: (source_time_secs.max(0.0) * 1000.0).round() as i64,
            width_px: THUMB_WIDTH_PX,
            cover: false,
        }
    }

    /// Home-page project cover key: [`COVER_WIDTH_PX`] wide,
    /// `cover-` cache prefix.
    pub fn cover(fingerprint: SourceFingerprint, source_time_secs: f64) -> Self {
        ThumbKey {
            fingerprint,
            source_ms: (source_time_secs.max(0.0) * 1000.0).round() as i64,
            width_px: COVER_WIDTH_PX,
            cover: true,
        }
    }

    pub fn source_time_secs(&self) -> f64 {
        self.source_ms as f64 / 1000.0
    }

    pub fn file_name(&self) -> String {
        format!(
            "{}-{:016x}-{}-{}.jpg",
            if self.cover { "cover" } else { "thumb" },
            self.fingerprint.0,
            self.source_ms,
            self.width_px
        )
    }

    /// Estimated decoded size, charged to scheduler/memory
    /// budgets (16:9 RGBA at extraction width).
    pub fn est_decoded_bytes(&self) -> u64 {
        let w = self.width_px as u64;
        w * (w * 9 / 16) * 4
    }
}

/// One planned thumbnail slot on the timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThumbSlot {
    /// Timeline seconds where the slot starts (clipped to the
    /// clip and the visible window).
    pub timeline_start_secs: f64,
    /// Timeline seconds where the slot ends (next grid point,
    /// clipped likewise).
    pub timeline_end_secs: f64,
    /// Source-media time of the frame to extract (grid point).
    pub source_time_secs: f64,
}

/// Plan thumbnail slots for the visible part of `clip`.
///
/// The grid is anchored in source time at multiples of the zoom
/// tier interval; each grid point is mapped to the timeline via
/// the clip's speed integral, so a 2x clip shows thumbnails at
/// half the timeline spacing and a trimmed clip reuses the same
/// cached frames as before the trim. Image clips get a single
/// slot covering the visible part. Returns at most `max_slots`
/// (visible-window planning keeps this naturally small).
pub fn plan_thumb_slots(
    clip: &Clip,
    visible_start_secs: f64,
    visible_end_secs: f64,
    px_per_sec: f32,
    max_slots: usize,
) -> Vec<ThumbSlot> {
    let start = clip.start_secs.max(visible_start_secs);
    let end = clip.end_secs().min(visible_end_secs);
    if end <= start || max_slots == 0 {
        return Vec::new();
    }
    if clip.kind == ClipKind::Image {
        return vec![ThumbSlot {
            timeline_start_secs: start,
            timeline_end_secs: end,
            source_time_secs: 0.0,
        }];
    }
    if clip.kind != ClipKind::Video {
        return Vec::new();
    }
    let interval = thumb_interval_secs(px_per_sec);
    // Source range covered by the visible part of the clip.
    let source_start = clip.source_time_at(start);
    let source_end = clip.source_time_at(end);
    // First grid point at or before the visible source start,
    // so the slot covering the left edge is included.
    let mut grid = (source_start / interval).floor() * interval;
    if grid < 0.0 {
        grid = 0.0;
    }
    let mut slots = Vec::new();
    // Bounded loop: grid advances by interval each step; the
    // guard also covers pathological speed curves.
    for _ in 0..(max_slots + 2) {
        if grid > source_end + 1e-9 {
            break;
        }
        let slot_start = clip.timeline_time_at_source(grid).max(start);
        let slot_end = clip.timeline_time_at_source(grid + interval).min(end);
        if slot_end > slot_start + 1e-9 {
            slots.push(ThumbSlot {
                timeline_start_secs: slot_start,
                timeline_end_secs: slot_end,
                source_time_secs: grid.max(0.0),
            });
            if slots.len() >= max_slots {
                break;
            }
        }
        grid += interval;
    }
    slots
}

/// Per-user thumbnail disk-cache directory (sibling of the
/// proxy cache dir, same rename policy via the proxy path).
pub fn user_thumb_cache_dir() -> Option<PathBuf> {
    user_proxy_cache_dir().and_then(|proxies| proxies.parent().map(|parent| parent.join("thumbs")))
}

/// ffmpeg arguments extracting one thumbnail JPEG. Pure.
/// `-ss` before `-i` is keyframe-seek + decode-to-target:
/// frame-accurate in modern FFmpeg and fast even on long GOPs.
pub fn build_thumb_args(
    source: &Path,
    source_time_secs: f64,
    width_px: u32,
    output: &Path,
) -> Vec<String> {
    vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-ss".into(),
        format!("{:.3}", source_time_secs.max(0.0)),
        "-i".into(),
        source.to_string_lossy().into_owned(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        // Downscale to thumbnail width; never upscale.
        format!("scale=min({width_px}\\,iw):-2"),
        "-q:v".into(),
        "5".into(),
        output.to_string_lossy().into_owned(),
    ]
}

/// Extract one thumbnail to `dest` (temp file + atomic rename,
/// so a crash never leaves a half-written cache entry).
/// Cancellable: the ffmpeg child is killed when `token` fires.
pub fn extract_thumbnail(
    source: &Path,
    source_time_secs: f64,
    width_px: u32,
    dest: &Path,
    token: &CancelToken,
) -> Result<(), String> {
    if token.is_cancelled() {
        return Err("thumbnail extraction cancelled".into());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("thumbnail cache dir: {e}"))?;
    }
    let tmp = dest.with_extension("tmp.jpg");
    let mut child = Command::new("ffmpeg")
        .args(build_thumb_args(source, source_time_secs, width_px, &tmp))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg for thumbnail: {e}"))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if token.is_cancelled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&tmp);
                    return Err("thumbnail extraction cancelled".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("thumbnail ffmpeg wait: {e}")),
        }
    };
    if !status.success() || !tmp.exists() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            use std::io::Read;
            let _ = pipe.read_to_string(&mut stderr);
        }
        let _ = std::fs::remove_file(&tmp);
        let tail: String = stderr
            .chars()
            .rev()
            .take(300)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(format!("thumbnail extraction failed: {}", tail.trim()));
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("thumbnail rename: {e}"))?;
    Ok(())
}

/// Disk-cache lookup: the cached thumbnail path when present
/// and non-empty (touches mtime for LRU), else `None`.
pub fn cached_thumbnail(dir: &Path, key: ThumbKey) -> Option<PathBuf> {
    let path = dir.join(key.file_name());
    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > 0 => {
            touch_cache_file(&path);
            Some(path)
        }
        _ => None,
    }
}

/// Prune the thumbnail disk cache to `cap_bytes` (mtime LRU).
/// Covers (`cover-*.jpg`) share the directory and the cap, so
/// they are pruned by the same rule — otherwise they would
/// never be reclaimed.
pub fn prune_thumb_cache(dir: &Path, cap_bytes: u64) -> u64 {
    prune_named_cache(dir, cap_bytes, &[], |path| {
        path.file_name()
            .map(|n| {
                let name = n.to_string_lossy();
                name.starts_with("thumb-") || name.starts_with("cover-")
            })
            .unwrap_or(false)
            && path.extension().map(|e| e == "jpg").unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use strandcut_core::ClipKind;

    fn video_clip(start: f64, duration: f64, source_in: f64, speed: f64) -> Clip {
        let mut clip = Clip::basic(1, ClipKind::Video, start, duration);
        clip.media_id = Some(1);
        clip.source_in_secs = source_in;
        clip.p1.speed = speed;
        clip
    }

    #[test]
    fn interval_tiers_follow_zoom() {
        // Default zoom 40px/s: 2s slots are 80px.
        assert_eq!(thumb_interval_secs(40.0), 2.0);
        // Zoomed in: finer grid.
        assert_eq!(thumb_interval_secs(400.0), 0.25);
        assert_eq!(thumb_interval_secs(144.0), 0.5);
        // Zoomed out: coarser grid, slots stay >=72px.
        assert_eq!(thumb_interval_secs(4.0), 30.0);
        assert_eq!(thumb_interval_secs(10.0), 10.0);
        for px in [4.0f32, 8.0, 20.0, 40.0, 100.0, 400.0] {
            let interval = thumb_interval_secs(px);
            assert!(
                interval * px as f64 >= THUMB_SLOT_TARGET_PX as f64,
                "px={px} interval={interval}"
            );
        }
    }

    #[test]
    fn slots_map_through_trim_and_speed() {
        // Clip at t=10, 8s long, trimmed to source 4..12 at 1x.
        let clip = video_clip(10.0, 8.0, 4.0, 1.0);
        let slots = plan_thumb_slots(&clip, 0.0, 100.0, 40.0, 64);
        // Interval 2s, source grid 4,6,8,10 -> timeline 10,12,14,16.
        let sources: Vec<f64> = slots.iter().map(|s| s.source_time_secs).collect();
        assert_eq!(sources, [4.0, 6.0, 8.0, 10.0]);
        assert_eq!(slots[0].timeline_start_secs, 10.0);
        assert!((slots[0].timeline_end_secs - 12.0).abs() < 1e-9);
        assert!((slots[3].timeline_end_secs - 18.0).abs() < 1e-9);

        // Same clip at 2x: 4s timeline consumes 8 source seconds;
        // grid points land twice as dense on the timeline.
        let fast = video_clip(10.0, 4.0, 4.0, 2.0);
        let slots = plan_thumb_slots(&fast, 0.0, 100.0, 40.0, 64);
        let sources: Vec<f64> = slots.iter().map(|s| s.source_time_secs).collect();
        assert_eq!(sources, [4.0, 6.0, 8.0, 10.0]);
        assert!((slots[1].timeline_start_secs - 11.0).abs() < 1e-9);
        assert!((slots[3].timeline_end_secs - 14.0).abs() < 1e-9);

        // 0.5x slow-mo: source grid stretches over the timeline.
        let slow = video_clip(0.0, 16.0, 0.0, 0.5);
        let slots = plan_thumb_slots(&slow, 0.0, 100.0, 40.0, 64);
        assert_eq!(slots.len(), 4);
        assert!((slots[1].timeline_start_secs - 4.0).abs() < 1e-9);
    }

    #[test]
    fn slots_clip_to_visible_window_and_cap() {
        let clip = video_clip(0.0, 60.0, 0.0, 1.0);
        // Visible 10..20 at 40px/s (2s grid): slots 10..20 only,
        // including the one covering the left edge.
        let slots = plan_thumb_slots(&clip, 10.5, 19.5, 40.0, 64);
        assert_eq!(slots.first().unwrap().timeline_start_secs, 10.5);
        assert_eq!(slots.first().unwrap().source_time_secs, 10.0);
        assert_eq!(slots.last().unwrap().timeline_end_secs, 19.5);
        // Cap respected.
        assert_eq!(plan_thumb_slots(&clip, 0.0, 60.0, 400.0, 5).len(), 5);
        // Outside the clip / empty window: nothing.
        assert!(plan_thumb_slots(&clip, 70.0, 80.0, 40.0, 64).is_empty());
        assert!(plan_thumb_slots(&clip, 5.0, 5.0, 40.0, 64).is_empty());
        assert!(plan_thumb_slots(&clip, 0.0, 60.0, 40.0, 0).is_empty());
        // Audio/title clips have no thumbnail strip.
        let audio = Clip::basic(2, ClipKind::Audio, 0.0, 10.0);
        assert!(plan_thumb_slots(&audio, 0.0, 10.0, 40.0, 64).is_empty());
        // Image: one slot over the visible part.
        let image = Clip::basic(3, ClipKind::Image, 2.0, 6.0);
        let slots = plan_thumb_slots(&image, 0.0, 5.0, 40.0, 64);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].timeline_start_secs, 2.0);
        assert_eq!(slots[0].timeline_end_secs, 5.0);
        assert_eq!(slots[0].source_time_secs, 0.0);
    }

    #[test]
    fn four_k_waits_for_proxy() {
        assert_eq!(
            thumb_source_decision(Some(3840), Some(2160), false),
            ThumbSource::WaitForProxy
        );
        assert_eq!(
            thumb_source_decision(Some(3840), Some(2160), true),
            ThumbSource::Proxy
        );
        assert_eq!(
            thumb_source_decision(Some(1920), Some(1080), false),
            ThumbSource::Original
        );
        assert_eq!(
            thumb_source_decision(None, None, false),
            ThumbSource::Original
        );
        assert!(user_thumb_cache_dir().is_some());
    }

    #[test]
    fn key_and_args_shape() {
        let key = ThumbKey::new(SourceFingerprint(0xabc), 12.3456);
        assert_eq!(key.source_ms, 12346);
        assert_eq!(key.file_name(), "thumb-0000000000000abc-12346-160.jpg");
        assert!(key.est_decoded_bytes() > 0);
        let args = build_thumb_args(Path::new("/m/a.mp4"), 1.5, 160, Path::new("/tmp/t.jpg"));
        let joined = args.join(" ").replace('\\', "/");
        assert!(
            joined.starts_with("-y -v error -ss 1.500 -i /m/a.mp4"),
            "{joined}"
        );
        assert!(joined.contains("scale=min(160"), "{joined}");
        assert!(joined.ends_with("/tmp/t.jpg"), "{joined}");
    }

    #[test]
    fn cover_key_is_480px_with_cover_prefix() {
        let cover = ThumbKey::cover(SourceFingerprint(0xabc), 3.5);
        assert!(cover.cover);
        assert_eq!(cover.width_px, COVER_WIDTH_PX);
        assert_eq!(COVER_WIDTH_PX, 480);
        assert_eq!(cover.file_name(), "cover-0000000000000abc-3500-480.jpg");
        // Same source + time as a timeline thumb: distinct
        // identity and file name, no cache collision.
        let thumb = ThumbKey::new(SourceFingerprint(0xabc), 3.5);
        assert_ne!(cover, thumb);
        assert_ne!(cover.file_name(), thumb.file_name());
        // Cover extraction args carry the cover width.
        let args = build_thumb_args(
            Path::new("/m/a.mp4"),
            3.5,
            cover.width_px,
            Path::new("/tmp/c.jpg"),
        );
        assert!(args.join(" ").contains("scale=min(480"), "{args:?}");
    }

    #[test]
    fn prune_reclaims_covers_and_thumbs_only() {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-cover-prune-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "thumb-0000000000000abc-1000-160.jpg",
            "cover-0000000000000abc-3500-480.jpg",
            "cover-notes.txt",
            "thumb-diagram.png",
            "keep.jpg",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        assert!(prune_thumb_cache(&dir, 0) > 0);
        assert!(!dir.join("thumb-0000000000000abc-1000-160.jpg").exists());
        assert!(!dir.join("cover-0000000000000abc-3500-480.jpg").exists());
        // Non-JPEG and unprefixed files are not ours to delete.
        assert!(dir.join("cover-notes.txt").exists());
        assert!(dir.join("thumb-diagram.png").exists());
        assert!(dir.join("keep.jpg").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn extract_real_thumbnail_and_disk_cache() {
        if !ffmpeg_available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "strandcut-thumbs-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("v.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=2",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let fingerprint = SourceFingerprint::of_file(&source).unwrap();
        let key = ThumbKey::new(fingerprint, 1.0);
        let cache_dir = dir.join("cache");
        assert!(cached_thumbnail(&cache_dir, key).is_none());
        let dest = cache_dir.join(key.file_name());
        extract_thumbnail(&source, 1.0, THUMB_WIDTH_PX, &dest, &CancelToken::new()).unwrap();
        assert!(std::fs::metadata(&dest).unwrap().len() > 0);
        assert_eq!(cached_thumbnail(&cache_dir, key), Some(dest.clone()));
        // Prune to zero removes it; unrelated files stay.
        let other = cache_dir.join("keep.txt");
        std::fs::write(&other, b"x").unwrap();
        assert!(prune_thumb_cache(&cache_dir, 0) > 0);
        assert!(!dest.exists());
        assert!(other.exists());
        // Corrupt source: explicit error, no cache file.
        let corrupt = dir.join("c.mp4");
        std::fs::write(&corrupt, b"not media").unwrap();
        let err = extract_thumbnail(
            &corrupt,
            0.0,
            THUMB_WIDTH_PX,
            &cache_dir.join("thumb-x.jpg"),
            &CancelToken::new(),
        )
        .unwrap_err();
        assert!(err.contains("thumbnail extraction failed"), "{err}");
        // Pre-cancelled token: no work, explicit error.
        let token = CancelToken::new();
        token.cancel();
        let err = extract_thumbnail(&source, 0.0, THUMB_WIDTH_PX, &dest, &token).unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
