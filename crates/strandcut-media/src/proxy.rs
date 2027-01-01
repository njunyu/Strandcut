//! Proxy media: low-resolution stand-ins for high-resolution
//! sources so preview/scrub/playback stay smooth with 4K material
//! (spec 4.6: sources above full HD get a quarter-size proxy whose
//! long edge is at least 960px, generated in the background and
//! cached; export always uses the original).
//!
//! Design choices (P0):
//! - Generation shells out to the system `ffmpeg` (H.264 + AAC,
//!   audio kept so playback timing/sound match the original).
//!   That makes proxies available in BOTH builds: the default
//!   build already requires ffmpeg/ffprobe at runtime, and the
//!   libav build still ships `ffmpeg.exe` for export. No new
//!   encoder dependency, no libav-encode plumbing yet.
//! - Cache lives in the per-user cache directory
//!   (`%LOCALAPPDATA%\Strandcut\proxies` on Windows,
//!   `~/Library/Caches/Strandcut/proxies` on macOS,
//!   `$XDG_CACHE_HOME/strandcut/proxies` or `~/.cache/...` on
//!   Linux), NOT next to the project: proxies are disposable,
//!   machine-local, and must not sync through OneDrive with the
//!   project folder.
//! - File name carries a fingerprint of (canonical source path,
//!   size, mtime). Editing/replacing the source changes the
//!   fingerprint, so a stale proxy is never reused; the orphaned
//!   file is reclaimed by the size-cap LRU prune.
//! - One background worker thread generates proxies serially
//!   (4K transcodes are CPU-heavy; parallel jobs would starve
//!   preview decoding). Requests are non-blocking; failures are
//!   reported as state, never block editing, and preview falls
//!   back to the original file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Sources whose long edge exceeds this get a proxy (spec 4.6:
/// "above full HD"; 1920x1080 itself does not).
pub const PROXY_THRESHOLD_LONG_EDGE: u32 = 1920;
/// Proxy long edge is at least this (spec 4.6), and a quarter of
/// the source long edge when that is larger (8K -> 1920).
pub const PROXY_MIN_LONG_EDGE: u32 = 960;
/// Default cache size cap; oldest proxies are pruned beyond it.
pub const DEFAULT_PROXY_CACHE_CAP_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Does this source size warrant a proxy?
pub fn needs_proxy(width: u32, height: u32) -> bool {
    width.max(height) > PROXY_THRESHOLD_LONG_EDGE
}

/// Bitrate above this warrants a proxy even at/below full HD
/// (e.g. 50 Mbps 1080p50 camera footage is heavier than many 4K30
/// files).
pub const PROXY_BITRATE_THRESHOLD_BPS: u64 = 20_000_000;
/// Frame rate above this warrants a proxy even at/below full HD.
pub const PROXY_FPS_THRESHOLD: f64 = 30.0;

/// Full-HD or lighter sources can still be too heavy for real-time
/// software preview when bitrate or frame rate is high.
pub fn needs_proxy_heavy(
    width: u32,
    height: u32,
    bitrate_bps: Option<u64>,
    fps: Option<f64>,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    needs_proxy(width, height)
        || bitrate_bps.is_some_and(|bps| bps > PROXY_BITRATE_THRESHOLD_BPS)
        || fps.is_some_and(|fps| fps > PROXY_FPS_THRESHOLD)
}

/// Proxy dimensions for a source: quarter size, long edge at
/// least [`PROXY_MIN_LONG_EDGE`], never upscale, even dimensions
/// (H.264 yuv420p). `None` when no proxy is needed.
pub fn proxy_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    proxy_dimensions_for(width, height, None, None)
}

/// [`proxy_dimensions`] with bitrate/frame-rate overload for
/// high-bitrate full-HD sources.
pub fn proxy_dimensions_for(
    width: u32,
    height: u32,
    bitrate_bps: Option<u64>,
    fps: Option<f64>,
) -> Option<(u32, u32)> {
    if width == 0 || height == 0 || !needs_proxy_heavy(width, height, bitrate_bps, fps) {
        return None;
    }
    let long = width.max(height) as f64;
    let scale = (PROXY_MIN_LONG_EDGE as f64 / long).clamp(0.25, 1.0);
    let even = |v: f64| -> u32 { ((v.round() as u32).max(2)) & !1 };
    Some((even(width as f64 * scale), even(height as f64 * scale)))
}

/// Per-user cache directory for proxies, from environment values
/// passed in (pure; [`user_proxy_cache_dir`] feeds it real env).
/// `os` is `std::env::consts::OS`-style.
pub fn proxy_cache_dir_from(
    os: &str,
    local_appdata: Option<&str>,
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    match os {
        "windows" => local_appdata
            .filter(|s| !s.is_empty())
            .map(|dir| PathBuf::from(dir).join("Strandcut").join("proxies")),
        "macos" => home
            .filter(|s| !s.is_empty())
            .map(|home| PathBuf::from(home).join("Library/Caches/Strandcut/proxies")),
        _ => {
            if let Some(xdg) = xdg_cache_home.filter(|s| !s.is_empty()) {
                Some(PathBuf::from(xdg).join("strandcut").join("proxies"))
            } else {
                home.filter(|s| !s.is_empty())
                    .map(|home| PathBuf::from(home).join(".cache/strandcut/proxies"))
            }
        }
    }
}

/// Real per-user proxy cache directory for this process.
pub fn user_proxy_cache_dir() -> Option<PathBuf> {
    proxy_cache_dir_from(
        std::env::consts::OS,
        std::env::var("LOCALAPPDATA").ok().as_deref(),
        std::env::var("XDG_CACHE_HOME").ok().as_deref(),
        std::env::var("HOME")
            .ok()
            .or_else(|| std::env::var("USERPROFILE").ok())
            .as_deref(),
    )
    .map(|dir| {
        // Rename policy: keep using a pre-rename (Scrubline) cache
        // dir when only it exists.
        match dir.parent() {
            Some(parent) => {
                strandcut_core::diag::prefer_existing_user_dir(parent.to_path_buf()).join("proxies")
            }
            None => dir,
        }
    })
}

/// FNV-1a 64-bit. `std`'s DefaultHasher is randomly keyed per
/// process, so it cannot name cache files across runs; FNV is
/// stable and plenty for a cache key (not a security boundary).
fn fnv1a64(bytes: &[u8], mut hash: u64) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Fingerprint of a source file: canonical path + size + mtime.
/// Any change to the file (replace, re-export, touch with new
/// content) yields a different fingerprint and thus a different
/// proxy file; the old one becomes LRU-prunable garbage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceFingerprint(pub u64);

impl SourceFingerprint {
    pub fn of_file(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mtime_nanos = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Ok(Self::from_parts(
            &canonical.to_string_lossy(),
            metadata.len(),
            mtime_nanos,
        ))
    }

    /// Pure constructor (unit-testable invalidation logic).
    pub fn from_parts(canonical_path: &str, size_bytes: u64, mtime_nanos: u64) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        hash = fnv1a64(canonical_path.as_bytes(), hash);
        hash = fnv1a64(&size_bytes.to_le_bytes(), hash);
        hash = fnv1a64(&mtime_nanos.to_le_bytes(), hash);
        SourceFingerprint(hash)
    }

    pub fn file_name(&self) -> String {
        format!("proxy-{:016x}.mp4", self.0)
    }
}

/// Proxy state for one source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyState {
    /// Source is at/below the threshold; preview uses it directly.
    NotNeeded,
    /// Queued or being generated; preview uses the original.
    Generating,
    /// Proxy file ready; preview/playback should use it.
    Ready(PathBuf),
    /// Generation failed; preview uses the original. Retried only
    /// on an explicit new request after `retry_after` state is
    /// cleared by toggling/re-import (see manager docs).
    Failed(String),
    /// Proxies disabled by the user toggle.
    Disabled,
}

impl ProxyState {
    /// Short badge label for the timeline/status bar.
    pub fn badge(&self) -> Option<&'static str> {
        match self {
            ProxyState::Generating => Some("proxy…"),
            ProxyState::Ready(_) => Some("proxy"),
            ProxyState::Failed(_) => Some("proxy failed"),
            ProxyState::NotNeeded | ProxyState::Disabled => None,
        }
    }
}

/// ffmpeg arguments for proxy generation. Pure function.
/// Keeps the original frame rate (timing must match the source
/// frame-for-frame for scrub/playback) and audio (AAC 128k);
/// short GOP (30) so scrub seeks land quickly; `veryfast` +
/// CRF 24 keeps generation faster than realtime on 4K while
/// staying visually clean at 960px. Output goes to a temp file
/// the caller renames into place atomically.
pub fn build_proxy_args(source: &Path, width: u32, height: u32, output: &Path) -> Vec<String> {
    vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        source.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a?".into(),
        "-vf".into(),
        format!("scale={width}:{height}"),
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-crf".into(),
        "24".into(),
        "-g".into(),
        "30".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "128k".into(),
        output.to_string_lossy().into_owned(),
    ]
}

/// Generate one proxy file synchronously (worker-thread body and
/// integration-test entry). Writes via temp + rename so a crash
/// mid-generation never leaves a half file that looks ready.
pub fn generate_proxy(source: &Path, width: u32, height: u32, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("proxy cache dir: {e}"))?;
    }
    let tmp = dest.with_extension("tmp.mp4");
    let output = Command::new("ffmpeg")
        .args(build_proxy_args(source, width, height, &tmp))
        .output()
        .map_err(|e| format!("could not run ffmpeg for proxy: {e}"))?;
    if !output.status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .chars()
            .rev()
            .take(300)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(format!("proxy generation failed: {}", tail.trim()));
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("proxy rename: {e}"))?;
    Ok(())
}

/// Total size of proxy files in `dir` (0 if missing).
pub fn cache_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| is_proxy_file(&e.path()))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

fn is_proxy_file(path: &Path) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy().starts_with("proxy-"))
        .unwrap_or(false)
        && path.extension().map(|e| e == "mp4").unwrap_or(false)
}

/// LRU prune: delete oldest-modified proxy files until the cache
/// is at/under `cap_bytes`. Files in `keep` (currently in use)
/// are never deleted. Returns bytes freed. Last-access is tracked
/// by touching mtime on use (see manager), so mtime order is
/// approximately least-recently-used order.
pub fn prune_cache(dir: &Path, cap_bytes: u64, keep: &[PathBuf]) -> u64 {
    prune_named_cache(dir, cap_bytes, keep, is_proxy_file)
}

/// Generic form of [`prune_cache`] for the thumbnail/peak disk
/// caches (same fingerprint naming + mtime-LRU discipline):
/// delete oldest-modified files matching `is_cache_file` until
/// their total size is at/under `cap_bytes`, never touching
/// `keep`. Returns bytes freed.
pub fn prune_named_cache(
    dir: &Path,
    cap_bytes: u64,
    keep: &[PathBuf],
    is_cache_file: impl Fn(&Path) -> bool,
) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_cache_file(p))
        .filter_map(|p| {
            let m = std::fs::metadata(&p).ok()?;
            Some((m.modified().ok()?, m.len(), p))
        })
        .collect();
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    if total <= cap_bytes {
        return 0;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let mut freed = 0;
    for (_, len, path) in files {
        if total <= cap_bytes {
            break;
        }
        if keep.contains(&path) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            freed += len;
        }
    }
    freed
}

struct Job {
    source: PathBuf,
    width: u32,
    height: u32,
    dest: PathBuf,
}

type SharedStates = Arc<Mutex<HashMap<PathBuf, ProxyState>>>;

/// Background proxy manager: request/status/toggle/clear.
/// Thread-safe; the GUI polls [`ProxyManager::status_for`] and
/// [`ProxyManager::effective_path`] from its tick.
pub struct ProxyManager {
    cache_dir: PathBuf,
    cap_bytes: u64,
    enabled: bool,
    states: SharedStates,
    jobs: Option<Sender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Default for ProxyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProxyManager {
    /// Manager over the per-user cache dir (falls back to a temp
    /// dir if no cache dir can be determined).
    pub fn new() -> Self {
        let dir = user_proxy_cache_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("strandcut-proxies"));
        Self::with_cache_dir(dir, DEFAULT_PROXY_CACHE_CAP_BYTES)
    }

    pub fn with_cache_dir(cache_dir: PathBuf, cap_bytes: u64) -> Self {
        let states: SharedStates = Arc::new(Mutex::new(HashMap::new()));
        let (sender, receiver) = channel::<Job>();
        let worker_states = states.clone();
        let worker_dir = cache_dir.clone();
        let worker = std::thread::Builder::new()
            .name("strandcut-proxy".into())
            .spawn(move || proxy_worker(receiver, worker_states, worker_dir, cap_bytes))
            .ok();
        ProxyManager {
            cache_dir,
            cap_bytes,
            enabled: true,
            states,
            jobs: Some(sender),
            worker,
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn cap_bytes(&self) -> u64 {
        self.cap_bytes
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// User toggle. Disabling keeps cache files (re-enabling is
    /// instant for already-generated proxies) but preview uses
    /// originals; enabling re-requests are the caller's job
    /// (it knows the media list).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Request a proxy for `source` (non-blocking). Returns the
    /// current state: `Ready` immediately when a fingerprinted
    /// cache file already exists, `Generating` when queued,
    /// `NotNeeded`/`Disabled` as applicable. A `Failed` source is
    /// not retried implicitly (avoid a failing-ffmpeg loop every
    /// tick); call [`ProxyManager::forget`] to allow a retry.
    pub fn request(&self, source: &Path, width: u32, height: u32) -> ProxyState {
        self.request_with_hints(source, width, height, None, None)
    }

    /// Like [`Self::request`], with bitrate (bps) and frame-rate
    /// hints so high-bitrate full-HD footage also gets a proxy.
    pub fn request_with_hints(
        &self,
        source: &Path,
        width: u32,
        height: u32,
        bitrate_bps: Option<u64>,
        fps: Option<f64>,
    ) -> ProxyState {
        if !self.enabled {
            return ProxyState::Disabled;
        }
        let Some((proxy_w, proxy_h)) = proxy_dimensions_for(width, height, bitrate_bps, fps) else {
            return ProxyState::NotNeeded;
        };
        let key = source.to_path_buf();
        {
            let mut states = self.states.lock().unwrap();
            if let Some(state) = states.get(&key) {
                // A Ready proxy deleted behind our back (manual
                // cache cleanup in Explorer) regenerates.
                let stale = matches!(state, ProxyState::Ready(path) if !path.exists());
                if !stale {
                    return state.clone();
                }
                states.remove(&key);
            }
        }
        let dest = match SourceFingerprint::of_file(source) {
            Ok(fingerprint) => self.cache_dir.join(fingerprint.file_name()),
            Err(e) => {
                let state = ProxyState::Failed(format!("proxy fingerprint: {e}"));
                self.states.lock().unwrap().insert(key, state.clone());
                return state;
            }
        };
        if dest.exists()
            && std::fs::metadata(&dest)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            // Cache hit from an earlier session: touch for LRU.
            touch_cache_file(&dest);
            let state = ProxyState::Ready(dest);
            self.states.lock().unwrap().insert(key, state.clone());
            return state;
        }
        self.states
            .lock()
            .unwrap()
            .insert(key.clone(), ProxyState::Generating);
        let job = Job {
            source: key,
            width: proxy_w,
            height: proxy_h,
            dest,
        };
        match &self.jobs {
            Some(sender) if sender.send(job).is_ok() => ProxyState::Generating,
            _ => {
                let state = ProxyState::Failed("proxy worker unavailable".into());
                self.states
                    .lock()
                    .unwrap()
                    .insert(source.to_path_buf(), state.clone());
                state
            }
        }
    }

    pub fn status_for(&self, source: &Path) -> Option<ProxyState> {
        if !self.enabled {
            return Some(ProxyState::Disabled);
        }
        self.states.lock().unwrap().get(source).cloned()
    }

    /// Path preview/playback should decode for `source`: the
    /// ready proxy when enabled and available, else the original.
    /// Export must NEVER use this — it always takes originals.
    pub fn effective_path(&self, source: &Path) -> PathBuf {
        if self.enabled {
            if let Some(ProxyState::Ready(proxy)) = self.status_for(source) {
                if proxy.exists() {
                    return proxy;
                }
            }
        }
        source.to_path_buf()
    }

    /// Forget state for one source (allows retry after failure;
    /// next request re-checks the cache file).
    pub fn forget(&self, source: &Path) {
        self.states.lock().unwrap().remove(source);
    }

    /// Snapshot of all known states (status-bar summaries).
    pub fn states_snapshot(&self) -> Vec<(PathBuf, ProxyState)> {
        self.states
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub fn cache_size_bytes(&self) -> u64 {
        cache_size_bytes(&self.cache_dir)
    }

    /// Manual cleanup: delete every cached proxy and forget all
    /// states (next request regenerates). A proxy file currently
    /// open by the player may refuse deletion on Windows; it is
    /// then simply left behind and pruned later. Returns bytes
    /// freed.
    pub fn clear_cache(&self) -> u64 {
        self.states.lock().unwrap().clear();
        prune_cache(&self.cache_dir, 0, &[])
    }

    /// Block until `source` leaves `Generating` or timeout
    /// (tests and headless tooling; the GUI polls instead).
    pub fn wait_for(&self, source: &Path, timeout: Duration) -> Option<ProxyState> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.status_for(source) {
                Some(ProxyState::Generating) => {
                    if std::time::Instant::now() >= deadline {
                        return Some(ProxyState::Generating);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                other => return other,
            }
        }
    }
}

impl Drop for ProxyManager {
    fn drop(&mut self) {
        // Close the job channel; the worker exits after its
        // current job. Join with the handle we own — generation
        // of one proxy is bounded (ffmpeg on one file), and app
        // shutdown already waits on other threads. If a job is
        // somehow stuck, detach rather than hang the UI forever:
        // join is only attempted when no job is generating.
        self.jobs = None;
        let generating = self
            .states
            .lock()
            .map(|states| states.values().any(|s| matches!(s, ProxyState::Generating)))
            .unwrap_or(false);
        if let Some(worker) = self.worker.take() {
            if generating {
                // Detach: process exit reaps it; a half-written
                // temp file is ignored by the fingerprint check.
                drop(worker);
            } else {
                let _ = worker.join();
            }
        }
    }
}

/// Mark a cache file as just-used (mtime = LRU clock for
/// [`prune_named_cache`]).
pub fn touch_cache_file(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn proxy_worker(receiver: Receiver<Job>, states: SharedStates, cache_dir: PathBuf, cap_bytes: u64) {
    while let Ok(job) = receiver.recv() {
        let result = generate_proxy(&job.source, job.width, job.height, &job.dest);
        let state = match result {
            Ok(()) => ProxyState::Ready(job.dest.clone()),
            Err(message) => ProxyState::Failed(message),
        };
        states.lock().unwrap().insert(job.source.clone(), state);
        // Enforce the cap after each generation, keeping every
        // proxy this session considers ready.
        let keep: Vec<PathBuf> = states
            .lock()
            .unwrap()
            .values()
            .filter_map(|s| match s {
                ProxyState::Ready(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        prune_cache(&cache_dir, cap_bytes, &keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_threshold_and_dimensions_follow_spec() {
        // At/below FHD: no proxy.
        assert!(!needs_proxy(1920, 1080));
        assert_eq!(proxy_dimensions(1920, 1080), None);
        assert_eq!(proxy_dimensions(1280, 720), None);
        // High-bitrate / high-fps FHD: proxy even at 1920x1080.
        assert!(needs_proxy_heavy(1920, 1080, Some(50_000_000), Some(50.0)));
        assert_eq!(
            proxy_dimensions_for(1920, 1080, Some(50_000_000), Some(50.0)),
            Some((960, 540))
        );
        assert!(needs_proxy_heavy(1920, 1080, None, Some(60.0)));
        assert!(needs_proxy_heavy(1920, 1080, Some(25_000_000), None));
        assert!(!needs_proxy_heavy(1920, 1080, Some(10_000_000), Some(30.0)));
        // 4K: quarter size, long edge 960.
        assert_eq!(proxy_dimensions(3840, 2160), Some((960, 540)));
        // Vertical 4K: long edge is height.
        assert_eq!(proxy_dimensions(2160, 3840), Some((540, 960)));
        // Just above FHD: scaled up to the 960 floor, not quarter.
        assert_eq!(proxy_dimensions(2560, 1440), Some((960, 540)));
        // 8K: quarter size wins over the floor.
        assert_eq!(proxy_dimensions(7680, 4320), Some((1920, 1080)));
        // Odd source dims still yield even proxy dims.
        let (w, h) = proxy_dimensions(3841, 2161).unwrap();
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn fingerprint_changes_with_size_or_mtime() {
        let a = SourceFingerprint::from_parts("/media/a.mp4", 1000, 42);
        assert_eq!(a, SourceFingerprint::from_parts("/media/a.mp4", 1000, 42));
        assert_ne!(a, SourceFingerprint::from_parts("/media/a.mp4", 1001, 42));
        assert_ne!(a, SourceFingerprint::from_parts("/media/a.mp4", 1000, 43));
        assert_ne!(a, SourceFingerprint::from_parts("/media/b.mp4", 1000, 42));
        assert!(a.file_name().starts_with("proxy-"));
        assert!(a.file_name().ends_with(".mp4"));
    }

    #[test]
    fn cache_dir_per_platform() {
        assert_eq!(
            proxy_cache_dir_from("windows", Some(r"C:\Users\u\AppData\Local"), None, None),
            Some(
                PathBuf::from(r"C:\Users\u\AppData\Local")
                    .join("Strandcut")
                    .join("proxies")
            )
        );
        assert_eq!(
            proxy_cache_dir_from("macos", None, None, Some("/Users/u")),
            Some(PathBuf::from("/Users/u/Library/Caches/Strandcut/proxies"))
        );
        assert_eq!(
            proxy_cache_dir_from("linux", None, Some("/home/u/.cache"), Some("/home/u")),
            Some(PathBuf::from("/home/u/.cache/strandcut/proxies"))
        );
        assert_eq!(
            proxy_cache_dir_from("linux", None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.cache/strandcut/proxies"))
        );
        assert_eq!(proxy_cache_dir_from("linux", None, None, None), None);
    }

    #[test]
    fn proxy_args_shape() {
        let args = build_proxy_args(Path::new("/m/a b.mp4"), 960, 540, Path::new("/c/p.mp4"));
        let joined = args.join(" ").replace('\\', "/");
        assert!(joined.contains("-i /m/a b.mp4"), "{joined}");
        assert!(joined.contains("scale=960:540"), "{joined}");
        assert!(joined.contains("-c:v libx264"), "{joined}");
        assert!(joined.contains("-c:a aac"), "{joined}");
        assert!(joined.contains("-g 30"), "{joined}");
        assert!(joined.ends_with("/c/p.mp4"), "{joined}");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-proxy-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prune_cache_evicts_oldest_first_and_keeps_in_use() {
        let dir = temp_dir("prune");
        let make = |name: &str, bytes: usize, age_secs: u64| -> PathBuf {
            let path = dir.join(name);
            std::fs::write(&path, vec![0u8; bytes]).unwrap();
            let when = SystemTime::now() - Duration::from_secs(age_secs);
            // Windows requires a write handle to set times.
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
            path
        };
        let oldest = make("proxy-0000000000000001.mp4", 100, 300);
        let middle = make("proxy-0000000000000002.mp4", 100, 200);
        let newest = make("proxy-0000000000000003.mp4", 100, 100);
        // Non-proxy files are never touched.
        let other = dir.join("keep.txt");
        std::fs::write(&other, vec![0u8; 100]).unwrap();
        assert_eq!(cache_size_bytes(&dir), 300);

        // Cap 150: evict oldest + middle, keep newest.
        let freed = prune_cache(&dir, 150, &[]);
        assert_eq!(freed, 200);
        assert!(!oldest.exists() && !middle.exists() && newest.exists());
        assert!(other.exists());

        // Cap 0 but newest in use: kept.
        let freed = prune_cache(&dir, 0, std::slice::from_ref(&newest));
        assert_eq!(freed, 0);
        assert!(newest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manager_state_machine_without_ffmpeg_dependence() {
        let dir = temp_dir("manager");
        let source = dir.join("small.mp4");
        std::fs::write(&source, b"not really media").unwrap();
        let mut manager = ProxyManager::with_cache_dir(dir.join("cache"), 1024 * 1024);

        // Below threshold: NotNeeded, effective path is original.
        assert_eq!(manager.request(&source, 1280, 720), ProxyState::NotNeeded);
        assert_eq!(manager.effective_path(&source), source);

        // Disabled toggle wins over everything.
        manager.set_enabled(false);
        assert_eq!(manager.request(&source, 3840, 2160), ProxyState::Disabled);
        assert_eq!(manager.effective_path(&source), source);
        manager.set_enabled(true);

        // Pre-existing fingerprinted cache file: instant Ready.
        let fingerprint = SourceFingerprint::of_file(&source).unwrap();
        let cached = manager.cache_dir().join(fingerprint.file_name());
        std::fs::create_dir_all(manager.cache_dir()).unwrap();
        std::fs::write(&cached, b"proxy bytes").unwrap();
        assert_eq!(
            manager.request(&source, 3840, 2160),
            ProxyState::Ready(cached.clone())
        );
        assert_eq!(manager.effective_path(&source), cached);

        // Source changes -> fingerprint changes -> cache miss ->
        // Generating (worker will fail on fake media, which is
        // also a valid terminal state to observe).
        std::fs::write(&source, b"changed content, different size").unwrap();
        manager.forget(&source);
        let state = manager.request(&source, 3840, 2160);
        assert_eq!(state, ProxyState::Generating);
        let terminal = manager.wait_for(&source, Duration::from_secs(30));
        assert!(
            matches!(terminal, Some(ProxyState::Failed(_))),
            "fake media must fail, got {terminal:?}"
        );
        // Failure falls back to the original, never blocks.
        assert_eq!(manager.effective_path(&source), source);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Integration: synthetic 4K source -> background proxy ->
    /// ffprobe shape + a decoded proxy frame with correct pixels.
    /// Solid red keeps the 4K encode/decode cheap on small CI
    /// machines; geometry/timing are what is under test.
    #[test]
    fn proxy_generation_from_4k_source() {
        if Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true)
        {
            return;
        }
        let dir = temp_dir("4k");
        let source = dir.join("uhd.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=3840x2160:rate=24:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "30",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());

        let manager = ProxyManager::with_cache_dir(dir.join("cache"), 100 * 1024 * 1024);
        assert_eq!(manager.request(&source, 3840, 2160), ProxyState::Generating);
        // While generating, preview falls back to the original.
        assert_eq!(manager.effective_path(&source), source);
        let state = manager
            .wait_for(&source, Duration::from_secs(120))
            .expect("proxy state");
        let ProxyState::Ready(proxy) = state else {
            panic!("expected Ready, got {state:?}");
        };
        assert_eq!(manager.effective_path(&source), proxy);

        // Proxy shape: 960x540, ~1s, audio kept.
        let info = crate::probe_file_ffprobe(&proxy).unwrap();
        assert_eq!(info.width, Some(960));
        assert_eq!(info.height, Some(540));
        assert!(info.has_video && info.has_audio);
        let duration = info.duration_secs.unwrap();
        assert!((duration - 1.0).abs() < 0.2, "duration {duration}");

        // A frame decoded from the proxy (the preview path) is
        // the right size and actually red.
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-ss", "0.5", "-i"])
            .arg(&proxy)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 960 * 540 * 3);
        let center = (270 * 960 + 480) * 3;
        let (r, g, b) = (
            output.stdout[center],
            output.stdout[center + 1],
            output.stdout[center + 2],
        );
        assert!(r > 180 && g < 80 && b < 80, "expected red, got {r},{g},{b}");

        // Second request is a cache hit (same fingerprint).
        manager.forget(&source);
        assert_eq!(
            manager.request(&source, 3840, 2160),
            ProxyState::Ready(proxy.clone())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn badges_and_dimension_edges() {
        assert_eq!(ProxyState::Generating.badge(), Some("proxy…"));
        assert_eq!(
            ProxyState::Ready(PathBuf::from("/c/p.mp4")).badge(),
            Some("proxy")
        );
        assert_eq!(
            ProxyState::Failed("boom".into()).badge(),
            Some("proxy failed")
        );
        assert_eq!(ProxyState::NotNeeded.badge(), None);
        assert_eq!(ProxyState::Disabled.badge(), None);
        // Threshold is strict: 1920 itself needs no proxy,
        // 1921 does (scaled to the 960 floor).
        assert!(!needs_proxy(1920, 1920));
        assert!(needs_proxy(1921, 100));
        assert_eq!(proxy_dimensions(1921, 1080), Some((960, 540)));
        assert_eq!(proxy_dimensions(0, 4000), None);
        assert_eq!(proxy_dimensions(4000, 0), None);
        // Extreme aspect: quarter scale, even dims, min 2.
        assert_eq!(proxy_dimensions(10000, 10), Some((2500, 2)));
        // Cache dir: empty env values fall through.
        assert_eq!(proxy_cache_dir_from("windows", Some(""), None, None), None);
        assert_eq!(proxy_cache_dir_from("macos", None, None, Some("")), None);
        assert_eq!(
            proxy_cache_dir_from("linux", None, Some(""), Some("/home/u")),
            Some(PathBuf::from("/home/u/.cache/strandcut/proxies"))
        );
        // Real cache dir, when determinable, ends in proxies.
        if let Some(dir) = user_proxy_cache_dir() {
            assert!(dir.ends_with("proxies"), "{dir:?}");
        }
    }

    #[test]
    fn fingerprint_file_and_name_format() {
        let dir = temp_dir("fingerprint");
        let source = dir.join("a.mp4");
        std::fs::write(&source, b"12345").unwrap();
        let first = SourceFingerprint::of_file(&source).unwrap();
        // Stable for an unchanged file; name is fixed-width hex.
        assert_eq!(first, SourceFingerprint::of_file(&source).unwrap());
        let name = first.file_name();
        assert_eq!(name.len(), "proxy-".len() + 16 + ".mp4".len());
        assert!(name[6..22].chars().all(|c| c.is_ascii_hexdigit()));
        // Size change changes the fingerprint.
        std::fs::write(&source, b"123456").unwrap();
        assert_ne!(first, SourceFingerprint::of_file(&source).unwrap());
        // Missing file is an IO error, not a fingerprint.
        assert!(SourceFingerprint::of_file(&dir.join("gone.mp4")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_prune_and_size_edges() {
        let dir = temp_dir("prune-edges");
        // Missing dir: size 0, prune frees 0.
        let missing = dir.join("nope");
        assert_eq!(cache_size_bytes(&missing), 0);
        assert_eq!(prune_cache(&missing, 0, &[]), 0);
        // Only proxy-*.mp4 counts (including a leftover
        // .tmp.mp4); other files are invisible to size
        // and prune.
        std::fs::write(dir.join("proxy-aaa.mp4"), vec![0u8; 50]).unwrap();
        std::fs::write(dir.join("proxy-bbb.tmp.mp4"), vec![0u8; 50]).unwrap();
        std::fs::write(dir.join("other.mp4"), vec![0u8; 50]).unwrap();
        std::fs::write(dir.join("proxy-ccc.txt"), vec![0u8; 50]).unwrap();
        assert_eq!(cache_size_bytes(&dir), 100);
        // Under cap: nothing freed.
        assert_eq!(prune_cache(&dir, 100, &[]), 0);
        // Cap 0 frees both proxy files, leaves the rest.
        assert_eq!(prune_cache(&dir, 0, &[]), 100);
        assert!(dir.join("other.mp4").exists());
        assert!(dir.join("proxy-ccc.txt").exists());
        assert_eq!(cache_size_bytes(&dir), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generate_proxy_real_and_failure() {
        if Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true)
        {
            return;
        }
        let dir = temp_dir("generate");
        let source = dir.join("src.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=320x180:rate=10:duration=0.5",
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
        // Dest parent is created; no temp file remains.
        let dest = dir.join("cache/proxy-0000000000000001.mp4");
        generate_proxy(&source, 160, 90, &dest).unwrap();
        assert!(dest.is_file());
        assert!(!dest.with_extension("tmp.mp4").exists());
        let info = crate::probe_file_ffprobe(&dest).unwrap();
        assert_eq!((info.width, info.height), (Some(160), Some(90)));
        // Corrupt source: explicit failure, no dest/temp.
        let corrupt = dir.join("corrupt.mp4");
        std::fs::write(&corrupt, b"not media").unwrap();
        let dest2 = dir.join("cache/proxy-0000000000000002.mp4");
        let err = generate_proxy(&corrupt, 160, 90, &dest2).unwrap_err();
        assert!(err.contains("proxy generation failed"), "{err}");
        assert!(!dest2.exists());
        assert!(!dest2.with_extension("tmp.mp4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manager_more_state_transitions() {
        let dir = temp_dir("manager-more");
        let cache = dir.join("cache");
        let mut manager = ProxyManager::with_cache_dir(cache.clone(), 4096);
        assert_eq!(manager.cache_dir(), cache.as_path());
        assert_eq!(manager.cap_bytes(), 4096);
        assert!(manager.is_enabled());
        assert_eq!(manager.cache_size_bytes(), 0);
        assert!(manager.states_snapshot().is_empty());

        // Unknown source: no status, effective = original,
        // wait_for returns immediately with None.
        let source = dir.join("uhd.mp4");
        std::fs::write(&source, b"fake uhd").unwrap();
        assert_eq!(manager.status_for(&source), None);
        assert_eq!(manager.effective_path(&source), source);
        assert_eq!(manager.wait_for(&source, Duration::from_millis(10)), None);

        // Missing source file: fingerprint failure state,
        // not retried implicitly, forget allows retry.
        let gone = dir.join("gone.mp4");
        let state = manager.request(&gone, 3840, 2160);
        assert!(matches!(state, ProxyState::Failed(_)), "{state:?}");
        assert_eq!(manager.request(&gone, 3840, 2160), state);
        assert_eq!(manager.effective_path(&gone), gone);
        manager.forget(&gone);
        assert_eq!(manager.status_for(&gone), None);

        // Ready state whose file is deleted behind our back
        // regenerates on the next request (worker fails on
        // the fake media, a valid terminal state).
        std::fs::create_dir_all(&cache).unwrap();
        let fingerprint = SourceFingerprint::of_file(&source).unwrap();
        let cached = cache.join(fingerprint.file_name());
        std::fs::write(&cached, b"proxy").unwrap();
        assert_eq!(
            manager.request(&source, 3840, 2160),
            ProxyState::Ready(cached.clone())
        );
        assert_eq!(manager.states_snapshot().len(), 1);
        assert_eq!(manager.cache_size_bytes(), 5);
        std::fs::remove_file(&cached).unwrap();
        // effective_path falls back even before re-request.
        assert_eq!(manager.effective_path(&source), source);
        assert_eq!(manager.request(&source, 3840, 2160), ProxyState::Generating);
        let terminal = manager.wait_for(&source, Duration::from_secs(30));
        assert!(
            matches!(terminal, Some(ProxyState::Failed(_))),
            "{terminal:?}"
        );

        // clear_cache frees proxy files and forgets states.
        std::fs::write(cache.join("proxy-0000000000000009.mp4"), vec![0u8; 64]).unwrap();
        let freed = manager.clear_cache();
        assert_eq!(freed, 64);
        assert!(manager.states_snapshot().is_empty());
        assert_eq!(manager.cache_size_bytes(), 0);

        // Disabled: status reports Disabled regardless.
        manager.set_enabled(false);
        assert!(!manager.is_enabled());
        assert_eq!(manager.status_for(&source), Some(ProxyState::Disabled));
        manager.set_enabled(true);
        assert_eq!(manager.status_for(&source), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manager_default_constructs() {
        // Default manager over the per-user cache dir (or
        // temp fallback); constructing/dropping writes
        // nothing and joins the idle worker.
        let manager = ProxyManager::default();
        assert!(manager.is_enabled());
        assert_eq!(manager.cap_bytes(), DEFAULT_PROXY_CACHE_CAP_BYTES);
        assert!(
            manager.cache_dir().ends_with("proxies")
                || manager.cache_dir().ends_with("strandcut-proxies")
        );
    }
}
