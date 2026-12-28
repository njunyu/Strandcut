//! Structured local logging and crash diagnostics.
//!
//! Privacy contract (docs/privacy.md): logs and diagnostics stay on
//! the user's machine, contain no media content and no project
//! contents, and are only shared when the user explicitly exports a
//! diagnostics report. There is no telemetry.
//!
//! Log format: one JSON object per line
//! (`{"ts":...,"level":"info","target":"app","msg":"..."}`) in
//! `<user-data-dir>/logs/strandcut.log`, rotated by size with a
//! bounded number of kept files. Logging never fails the caller:
//! every error is swallowed after a best-effort stderr note, because
//! a video editor must not crash over its own log file.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Rotate when the active log grows past this size.
pub const LOG_MAX_BYTES: u64 = 1_000_000;
/// Number of rotated files kept (`strandcut.log.1` ..= `.N`).
pub const LOG_KEEP_FILES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    /// Severity rank: lower is more severe.
    pub fn rank(self) -> u8 {
        match self {
            LogLevel::Error => 0,
            LogLevel::Warn => 1,
            LogLevel::Info => 2,
            LogLevel::Debug => 3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        }
    }
}

/// Per-user data directory, same convention as the AI model store
/// and autosave: Windows `%APPDATA%\Strandcut`, macOS
/// `~/Library/Application Support/Strandcut`, Linux
/// `$XDG_DATA_HOME/strandcut` or `~/.local/share/strandcut`.
/// Pure function over explicit inputs for testability.
pub fn user_data_dir_from(
    os: &str,
    appdata: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    match os {
        "windows" => appdata.map(|dir| PathBuf::from(dir).join("Strandcut")),
        "macos" => {
            home.map(|home| PathBuf::from(home).join("Library/Application Support/Strandcut"))
        }
        _ => match xdg_data_home {
            Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join("strandcut")),
            _ => home.map(|home| PathBuf::from(home).join(".local/share/strandcut")),
        },
    }
}

/// Read a `STRANDCUT_*` environment variable, falling back to the
/// pre-rename `SCRUBLINE_*` spelling so existing setups keep working.
pub fn env_var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).or_else(|| {
        name.strip_prefix("STRANDCUT_")
            .and_then(|rest| std::env::var_os(format!("SCRUBLINE_{rest}")))
    })
}

/// String form of [`env_var_os`].
pub fn env_var(name: &str) -> Option<String> {
    env_var_os(name).and_then(|v| v.into_string().ok())
}

/// Pre-rename (Scrubline) sibling of a Strandcut user directory.
pub fn legacy_user_dir(dir: &Path) -> Option<PathBuf> {
    let name = dir.file_name()?.to_string_lossy().into_owned();
    let legacy = match name.as_str() {
        "Strandcut" => "Scrubline",
        "strandcut" => "scrubline",
        _ => return None,
    };
    Some(dir.with_file_name(legacy))
}

/// Directory policy after the rename: use the new directory, unless
/// only the pre-rename one exists (downloaded models, preferences),
/// in which case keep using it so nothing is orphaned. No files are
/// moved implicitly.
pub fn prefer_existing_user_dir(dir: PathBuf) -> PathBuf {
    if !dir.exists() {
        if let Some(legacy) = legacy_user_dir(&dir) {
            if legacy.exists() {
                return legacy;
            }
        }
    }
    dir
}

pub fn user_data_dir() -> Option<PathBuf> {
    if let Some(dir) = env_var("STRANDCUT_DATA_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    user_data_dir_from(
        std::env::consts::OS,
        std::env::var("APPDATA").ok().as_deref(),
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
    .map(prefer_existing_user_dir)
}

pub fn log_dir() -> Option<PathBuf> {
    user_data_dir().map(|dir| dir.join("logs"))
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// One structured log line. Kept pure so the format is unit-tested.
pub fn format_log_line(ts_ms: u128, level: LogLevel, target: &str, msg: &str) -> String {
    let value = serde_json::json!({
        "ts": ts_ms,
        "level": level.as_str(),
        "target": target,
        "msg": msg,
    });
    value.to_string()
}

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Append one structured line to `dir/strandcut.log`, rotating first
/// when the file exceeds [`LOG_MAX_BYTES`]. Best-effort: returns the
/// io result for tests, callers in production ignore it.
pub fn append_log(dir: &Path, level: LogLevel, target: &str, msg: &str) -> std::io::Result<()> {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(dir)?;
    let path = dir.join("strandcut.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= LOG_MAX_BYTES {
            rotate(dir)?;
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(
        file,
        "{}",
        format_log_line(now_unix_ms(), level, target, msg)
    )
}

fn rotate(dir: &Path) -> std::io::Result<()> {
    // Drop the oldest, shift .N-1 -> .N, ..., active -> .1.
    let oldest = dir.join(format!("strandcut.log.{LOG_KEEP_FILES}"));
    let _ = fs::remove_file(&oldest);
    for n in (1..LOG_KEEP_FILES).rev() {
        let from = dir.join(format!("strandcut.log.{n}"));
        let to = dir.join(format!("strandcut.log.{}", n + 1));
        if from.exists() {
            fs::rename(&from, &to)?;
        }
    }
    let active = dir.join("strandcut.log");
    if active.exists() {
        fs::rename(&active, dir.join("strandcut.log.1"))?;
    }
    Ok(())
}

/// Minimum level written by [`log`] (Settings > General).
/// Default Info; Debug is opt-in.
static MIN_LOG_RANK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);

pub fn set_min_log_level(level: LogLevel) {
    MIN_LOG_RANK.store(level.rank(), std::sync::atomic::Ordering::Relaxed);
}

pub fn min_log_level() -> LogLevel {
    match MIN_LOG_RANK.load(std::sync::atomic::Ordering::Relaxed) {
        0 => LogLevel::Error,
        1 => LogLevel::Warn,
        3 => LogLevel::Debug,
        _ => LogLevel::Info,
    }
}

/// Log to the default log directory; silently no-ops when no data
/// directory can be resolved or the level is below the configured
/// minimum. Never panics.
pub fn log(level: LogLevel, target: &str, msg: &str) {
    if level.rank() > MIN_LOG_RANK.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Some(dir) = log_dir() {
        let _ = append_log(&dir, level, target, msg);
    }
}

/// Install a panic hook that records the panic (location + message,
/// no payload contents beyond the message string) to the log before
/// chaining to the previous hook. Call once at process start.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        log(
            LogLevel::Error,
            "panic",
            &format!("panic at {location}: {message}"),
        );
        previous(info);
    }));
}

/// Build a user-exportable diagnostics report: versions, platform,
/// and the tail of the local log. Contains no project or media
/// contents (see docs/privacy.md). `extra` lets callers add
/// feature flags (e.g. libav on/off) as key/value pairs.
pub fn diagnostics_report(extra: &[(&str, &str)]) -> String {
    let mut out = String::new();
    out.push_str("Strandcut diagnostics\n");
    out.push_str(&format!("version: {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!(
        "platform: {} {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    out.push_str(&format!(
        "project_format_version: {}\n",
        crate::model::PROJECT_FORMAT_VERSION
    ));
    for (key, value) in extra {
        out.push_str(&format!("{key}: {value}\n"));
    }
    out.push_str("\n--- log tail (local only, no media/project contents) ---\n");
    match log_dir() {
        Some(dir) => {
            let path = dir.join("strandcut.log");
            match fs::read_to_string(&path) {
                Ok(text) => {
                    let lines: Vec<&str> = text.lines().collect();
                    let start = lines.len().saturating_sub(200);
                    for line in &lines[start..] {
                        out.push_str(line);
                        out.push('\n');
                    }
                    if lines.is_empty() {
                        out.push_str("(log empty)\n");
                    }
                }
                Err(_) => out.push_str("(no log file yet)\n"),
            }
        }
        None => out.push_str("(no user data directory resolved)\n"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-diag-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn data_dir_per_os() {
        assert_eq!(
            user_data_dir_from("windows", Some(r"C:\Users\a\AppData\Roaming"), None, None),
            Some(PathBuf::from(r"C:\Users\a\AppData\Roaming").join("Strandcut"))
        );
        assert_eq!(
            user_data_dir_from("macos", None, None, Some("/Users/a")),
            Some(PathBuf::from(
                "/Users/a/Library/Application Support/Strandcut"
            ))
        );
        assert_eq!(
            user_data_dir_from("linux", None, Some("/xdg/data"), Some("/home/a")),
            Some(PathBuf::from("/xdg/data/strandcut"))
        );
        assert_eq!(
            user_data_dir_from("linux", None, Some(""), Some("/home/a")),
            Some(PathBuf::from("/home/a/.local/share/strandcut"))
        );
        assert_eq!(user_data_dir_from("linux", None, None, None), None);
    }

    #[test]
    fn log_line_is_structured_json() {
        let line = format_log_line(123, LogLevel::Warn, "export", "slow \"disk\"\nline2");
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["ts"], 123);
        assert_eq!(value["level"], "warn");
        assert_eq!(value["target"], "export");
        assert_eq!(value["msg"], "slow \"disk\"\nline2");
    }

    #[test]
    fn append_and_rotate_bounds_files() {
        let dir = temp_dir("rotate");
        append_log(&dir, LogLevel::Info, "test", "first").unwrap();
        // Grow past the cap, then append again to trigger rotation.
        let big = "x".repeat((LOG_MAX_BYTES as usize) + 1);
        append_log(&dir, LogLevel::Info, "test", &big).unwrap();
        append_log(&dir, LogLevel::Info, "test", "after-rotate").unwrap();
        assert!(dir.join("strandcut.log.1").exists());
        let active = fs::read_to_string(dir.join("strandcut.log")).unwrap();
        assert!(active.contains("after-rotate"));
        assert!(!active.contains("first"));
        // Rotate repeatedly: kept files stay bounded.
        for _ in 0..5 {
            append_log(&dir, LogLevel::Info, "test", &big).unwrap();
            append_log(&dir, LogLevel::Info, "test", "tick").unwrap();
        }
        assert!(!dir
            .join(format!("strandcut.log.{}", LOG_KEEP_FILES + 1))
            .exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_env_and_dir_fallbacks() {
        // Legacy SCRUBLINE_* env vars still honored; new name wins.
        std::env::remove_var("STRANDCUT_RENAME_PROBE");
        std::env::set_var("SCRUBLINE_RENAME_PROBE", "legacy");
        assert_eq!(env_var("STRANDCUT_RENAME_PROBE").as_deref(), Some("legacy"));
        std::env::set_var("STRANDCUT_RENAME_PROBE", "current");
        assert_eq!(
            env_var("STRANDCUT_RENAME_PROBE").as_deref(),
            Some("current")
        );
        std::env::remove_var("STRANDCUT_RENAME_PROBE");
        std::env::remove_var("SCRUBLINE_RENAME_PROBE");
        // Only legacy dir exists -> keep using it; new dir wins once present.
        let base = temp_dir("legacy-dir");
        let legacy = base.join("scrubline");
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(prefer_existing_user_dir(base.join("strandcut")), legacy);
        std::fs::create_dir_all(base.join("strandcut")).unwrap();
        assert_eq!(
            prefer_existing_user_dir(base.join("strandcut")),
            base.join("strandcut")
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn diagnostics_report_shape() {
        let report = diagnostics_report(&[("libav", "off")]);
        assert!(report.contains("Strandcut diagnostics"));
        assert!(report.contains("libav: off"));
        assert!(report.contains("project_format_version:"));
    }
}
