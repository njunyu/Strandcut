//! Two-pass video stabilization through FFmpeg's
//! libvidstab filters (`vidstabdetect` +
//! `vidstabtransform`), run as ffmpeg subprocesses with
//! the same discovery as captions/matte
//! (`STRANDCUT_FFMPEG` env, else PATH).
//!
//! libvidstab is GPL, so only GPL FFmpeg builds carry
//! these filters; a build without them is an explicit
//! error ([`VIDSTAB_MISSING`]), never a silent
//! pass-through or a weaker substitute filter. The
//! intermediate `.trf` transform file lives beside the
//! output under a unique name and is deleted on success,
//! failure, and cancel alike.
//!
//! Both passes decode the same seeked segment at the
//! same fps and the same (even-rounded) dimensions:
//! vidstab transforms are in pixel units of the frames
//! pass 1 analyzed, so pass 2 must feed
//! `vidstabtransform` identical geometry.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

use crate::captions::ffmpeg_binary;
use crate::matte::{check_cancel, drain_stderr, probe_media, tail_text};

/// Error shown when the discovered ffmpeg has no
/// libvidstab filters. Deliberately explicit about what
/// build is needed and how to point Strandcut at it:
/// stabilization must never silently degrade to an
/// unstabilized copy.
pub const VIDSTAB_MISSING: &str = "video stabilization needs an FFmpeg build with libvidstab \
    (the vidstabdetect/vidstabtransform filters), which the ffmpeg Strandcut found does not \
    have: libvidstab is GPL, so use a GPL build such as BtbN's win64-gpl or gyan.dev's full \
    build (both built with --enable-libvidstab), put that ffmpeg on PATH or set \
    STRANDCUT_FFMPEG to its full path, then restart Strandcut. \
    Stabilization is not applied without it (no silent fallback)";

/// Whether the discovered ffmpeg provides both
/// libvidstab filters. Probed once per process and
/// cached (so fixing PATH or `STRANDCUT_FFMPEG`
/// needs a restart, as
/// [`VIDSTAB_MISSING`] says); an ffmpeg that cannot be
/// started at all reports `false`.
pub fn vidstab_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let Ok(output) = Command::new(ffmpeg_binary())
            .args(["-hide_banner", "-filters"])
            .stdin(Stdio::null())
            .output()
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let has_filter = |name: &str| {
            text.lines()
                .any(|line| line.split_whitespace().any(|token| token == name))
        };
        has_filter("vidstabdetect") && has_filter("vidstabtransform")
    })
}

/// What happens to the borders the stabilized frame
/// motion exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StabilizeMode {
    /// Optimal static zoom (`optzoom=1`): crop/zoom just
    /// enough that no black borders ever show, at the
    /// cost of a slightly tighter frame.
    #[default]
    Crop,
    /// No zoom (`optzoom=0`): keep the full frame and
    /// fill exposed edges with black (`crop=black`).
    BlackBorder,
}

impl StabilizeMode {
    pub fn parse(text: &str) -> Option<StabilizeMode> {
        match text.trim().to_ascii_lowercase().as_str() {
            "crop" => Some(StabilizeMode::Crop),
            "black" => Some(StabilizeMode::BlackBorder),
            _ => None,
        }
    }

    fn optzoom(&self) -> u32 {
        match self {
            StabilizeMode::Crop => 1,
            StabilizeMode::BlackBorder => 0,
        }
    }
}

/// Stabilization settings for [`stabilize_video_segment`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizeParams {
    /// 0..=100, mapped to the vidstabtransform
    /// `smoothing` window by [`smoothing_for_strength`];
    /// clamped into range when used.
    pub strength: f64,
    pub mode: StabilizeMode,
}

impl Default for StabilizeParams {
    fn default() -> Self {
        StabilizeParams {
            strength: 50.0,
            mode: StabilizeMode::default(),
        }
    }
}

/// Map a 0..=100 strength to the vidstabtransform
/// `smoothing` value (half-window, in frames, of the
/// camera-path low-pass filter): 0 -> 1 (almost no
/// smoothing), 100 -> 30 (very stiff camera path),
/// linear in between, rounded and clamped. Pure.
pub fn smoothing_for_strength(strength: f64) -> u32 {
    if strength.is_nan() {
        return 1;
    }
    let clamped = strength.clamp(0.0, 100.0);
    (1.0 + clamped / 100.0 * 29.0).round() as u32
}

/// Result of [`stabilize_video_segment`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StabilizeInfo {
    /// Actual output dimensions: the source size with
    /// odd sides rounded down to even (yuv420p chroma).
    pub width: u32,
    pub height: u32,
    /// Frames written, from pass 2's final ffmpeg
    /// `frame=` progress value; falls back to a
    /// `duration * fps` estimate if ffmpeg reported no
    /// frame count.
    pub frames: u64,
}

/// Escape a path for use as a filter option value
/// (`result=`/`input=`). FFmpeg parses the filtergraph
/// twice (graph level, then option level), which makes
/// the usual single-backslash escaping insufficient:
/// the value is single-quoted, backslashes are doubled,
/// the drive-letter/option-separator colon gets a
/// single backslash, and an apostrophe is written as
/// close-quote + `\\\'` + reopen-quote so the rest of
/// the path stays quoted. Verified against ffmpeg with
/// paths combining a drive colon, backslashes, spaces,
/// an apostrophe, and `[];,=` characters; the vidstab
/// filter must stay last in its filterchain for this
/// to hold. Pure.
pub(crate) fn escape_filter_path(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len() + 2);
    escaped.push('\'');
    for ch in path.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            ':' => escaped.push_str("\\:"),
            '\'' => escaped.push_str("'\\\\\\''"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('\'');
    escaped
}

/// Parse one ffmpeg `-progress` line into a 0..=100
/// percent of `duration_secs`, or `None` for lines that
/// carry no timestamp. `out_time_us` is microseconds;
/// `out_time_ms` is also microseconds despite the name
/// (a long-standing ffmpeg quirk, kept for
/// compatibility); `out_time` is `HH:MM:SS.micro`.
/// Pure.
pub(crate) fn parse_progress_percent(line: &str, duration_secs: f64) -> Option<u8> {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let value = value.trim();
    let secs = match key.trim() {
        "out_time_us" | "out_time_ms" => {
            let micros: i64 = value.parse().ok()?;
            if micros < 0 {
                return None;
            }
            micros as f64 / 1_000_000.0
        }
        "out_time" => {
            let mut parts = value.split(':');
            let hours: f64 = parts.next()?.parse().ok()?;
            let minutes: f64 = parts.next()?.parse().ok()?;
            let seconds: f64 = parts.next()?.parse().ok()?;
            if parts.next().is_some() || hours < 0.0 || minutes < 0.0 || seconds < 0.0 {
                return None;
            }
            hours * 3600.0 + minutes * 60.0 + seconds
        }
        _ => return None,
    };
    Some(((secs / duration_secs * 100.0).floor()).clamp(0.0, 100.0) as u8)
}

/// Parse the `frame=` count from an ffmpeg `-progress`
/// line. Pure.
fn parse_progress_frame(line: &str) -> Option<u64> {
    let (key, value) = line.split_once('=')?;
    if key.trim() != "frame" {
        return None;
    }
    value.trim().parse().ok()
}

/// Round dimensions down to even (minimum 2) for
/// yuv420p. Pure.
fn even_dims(width: u32, height: u32) -> (u32, u32) {
    ((width & !1).max(2), (height & !1).max(2))
}

/// Validate segment parameters before touching ffmpeg
/// or the media, returning the clamped strength.
fn validate_params(
    start_secs: f64,
    duration_secs: f64,
    fps: f64,
    params: StabilizeParams,
) -> Result<f64, String> {
    if !start_secs.is_finite() || start_secs < 0.0 {
        return Err(format!(
            "stabilize segment start must be >= 0, got {start_secs}"
        ));
    }
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(format!(
            "stabilize segment duration must be > 0, got {duration_secs}"
        ));
    }
    if !fps.is_finite() || fps <= 0.0 || fps > 120.0 {
        return Err(format!(
            "stabilize segment fps must be in (0, 120], got {fps}"
        ));
    }
    if !params.strength.is_finite() {
        return Err(format!(
            "stabilize strength must be in 0..=100, got {}",
            params.strength
        ));
    }
    Ok(params.strength.clamp(0.0, 100.0))
}

/// Deletes the `.trf` transform file on drop, covering
/// success, failure, and cancel exits uniformly.
struct TrfGuard(PathBuf);

impl Drop for TrfGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Unique `.trf` path beside the output file.
fn trf_path(output_mp4: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = match output_mp4.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    dir.join(format!(
        ".strandcut-vidstab-{}-{}-{nanos}.trf",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Run one ffmpeg pass, reporting overall percent
/// strings: this pass occupies
/// `base_percent..base_percent + 50` of the total.
/// Returns the final `frame=` count ffmpeg reported, if
/// any. Cancel kills the child; failure carries the
/// stderr tail.
#[allow(clippy::too_many_arguments)]
fn run_pass(
    mut command: Command,
    label: &str,
    duration_secs: f64,
    base_percent: u8,
    cancel: &AtomicBool,
    last_percent: &mut i64,
    progress: &mut impl FnMut(String),
) -> Result<Option<u64>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {label} (is ffmpeg installed?): {e}"))?;
    let (tail, drain) = drain_stderr(&mut child);
    let stdout = child.stdout.take().expect("stdout piped");
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut lines = BufReader::new(stdout).lines();
        while let Some(Ok(line)) = lines.next() {
            if sender.send(line).is_err() {
                return;
            }
        }
    });

    let mut frames: Option<u64> = None;
    let mut cancelled = false;
    loop {
        match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(line) => {
                if let Some(frame) = parse_progress_frame(&line) {
                    frames = Some(frame);
                }
                if let Some(percent) = parse_progress_percent(&line, duration_secs) {
                    // Cap this pass at base+49; the caller
                    // emits the pass boundary (50% / 100%)
                    // once the pass actually finished.
                    let overall = base_percent as i64 + (percent.min(99) as i64) / 2;
                    if overall != *last_percent {
                        *last_percent = overall;
                        progress(format!("{overall}%"));
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if cancelled {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        let _ = drain.join();
        return Err("video stabilization cancelled".to_string());
    }
    // Stdout closed; the child is finishing (encoder
    // flush). Cancel still applies while waiting.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    let _ = drain.join();
                    return Err("video stabilization cancelled".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => {
                let _ = reader.join();
                let _ = drain.join();
                return Err(format!("{label} failed: {e}"));
            }
        }
    };
    let _ = reader.join();
    let _ = drain.join();
    if status.success() {
        Ok(frames)
    } else {
        Err(format!("{label} failed ({status}): {}", tail_text(&tail)))
    }
}

/// Stabilize a video segment to an MP4 (H.264 CRF 18,
/// yuv420p, source dimensions rounded down to even;
/// source audio kept as AAC 160k when present,
/// video-only otherwise).
///
/// Two libvidstab passes over the seeked segment at
/// `fps`: `vidstabdetect` (shakiness 8, accuracy 15)
/// analyzes motion into a temporary `.trf` beside the
/// output, then `vidstabtransform` applies it with the
/// smoothing window from [`smoothing_for_strength`] and
/// the border behavior from `params.mode`. `progress`
/// receives percent strings (`"42%"`); pass 1 occupies
/// 0-50%, pass 2 50-100%. Cancel kills the running
/// pass and deletes the partial output and the `.trf`;
/// failure does the same and carries ffmpeg's stderr
/// tail. A ffmpeg without libvidstab errors with
/// [`VIDSTAB_MISSING`] before anything is written.
#[allow(clippy::too_many_arguments)]
pub fn stabilize_video_segment(
    input: &Path,
    output_mp4: &Path,
    start_secs: f64,
    duration_secs: f64,
    fps: f64,
    params: StabilizeParams,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
) -> Result<StabilizeInfo, String> {
    let strength = validate_params(start_secs, duration_secs, fps, params)?;
    if !vidstab_available() {
        return Err(VIDSTAB_MISSING.to_string());
    }
    check_cancel(cancel, "video stabilization")?;
    let probe = probe_media(input)?;
    let (width, height) = even_dims(probe.width, probe.height);
    if let Some(parent) = output_mp4.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    let trf = TrfGuard(trf_path(output_mp4));
    let trf_escaped = escape_filter_path(&trf.0.to_string_lossy());
    let mut last_percent = 0i64;
    progress("0%".to_string());

    // Pass 1: analyze motion into the .trf file. The
    // fps/scale prefix must match pass 2 exactly, and
    // vidstabdetect stays last in the chain (see
    // escape_filter_path).
    let mut detect = Command::new(ffmpeg_binary());
    detect
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-progress",
            "pipe:1",
            "-ss",
        ])
        .arg(format!("{start_secs:.3}"))
        .arg("-i")
        .arg(input)
        .args(["-t"])
        .arg(format!("{duration_secs:.3}"))
        .args(["-map", "0:v:0", "-an", "-vf"])
        .arg(format!(
            "fps={fps:.3},scale={width}:{height},\
             vidstabdetect=result={trf_escaped}:shakiness=8:accuracy=15"
        ))
        .args(["-f", "null", "-"]);
    run_pass(
        detect,
        "ffmpeg vidstabdetect pass",
        duration_secs,
        0,
        cancel,
        &mut last_percent,
        &mut progress,
    )?;
    check_cancel(cancel, "video stabilization")?;
    progress("50%".to_string());
    last_percent = 50;

    // Pass 2: apply the transforms and encode. Audio is
    // mapped from the same seeked input and bounded by
    // the same output -t, so it stays aligned with the
    // video without -shortest truncating either stream.
    let mut transform = Command::new(ffmpeg_binary());
    transform
        .args([
            "-y",
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-progress",
            "pipe:1",
            "-ss",
        ])
        .arg(format!("{start_secs:.3}"))
        .arg("-i")
        .arg(input)
        .args(["-t"])
        .arg(format!("{duration_secs:.3}"))
        .args(["-map", "0:v:0"]);
    if probe.has_audio {
        transform.args(["-map", "0:a:0"]);
    }
    transform.args(["-vf"]).arg(format!(
        "fps={fps:.3},scale={width}:{height},format=yuv420p,\
         vidstabtransform=input={trf_escaped}:smoothing={}:optzoom={}:crop=black:interpol=bicubic",
        smoothing_for_strength(strength),
        params.mode.optzoom()
    ));
    transform.args([
        "-c:v", "libx264", "-crf", "18", "-preset", "medium", "-pix_fmt", "yuv420p",
    ]);
    if probe.has_audio {
        transform.args(["-c:a", "aac", "-b:a", "160k"]);
    } else {
        transform.arg("-an");
    }
    transform.arg(output_mp4);
    let frames = match run_pass(
        transform,
        "ffmpeg vidstabtransform pass",
        duration_secs,
        50,
        cancel,
        &mut last_percent,
        &mut progress,
    ) {
        Ok(frames) => frames,
        Err(message) => {
            let _ = std::fs::remove_file(output_mp4);
            return Err(message);
        }
    };
    let output_len = std::fs::metadata(output_mp4)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if frames == Some(0) || output_len == 0 {
        let _ = std::fs::remove_file(output_mp4);
        return Err(format!(
            "no frames stabilized from {} at {start_secs:.3}s for {duration_secs:.3}s \
             (segment outside the media?)",
            input.display()
        ));
    }
    progress("100%".to_string());
    Ok(StabilizeInfo {
        width,
        height,
        frames: frames.unwrap_or_else(|| ((duration_secs * fps).round() as u64).max(1)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_mapping() {
        assert_eq!(smoothing_for_strength(0.0), 1);
        assert_eq!(smoothing_for_strength(50.0), 16);
        assert_eq!(smoothing_for_strength(100.0), 30);
        // Clamped outside the range, monotonic inside.
        assert_eq!(smoothing_for_strength(-20.0), 1);
        assert_eq!(smoothing_for_strength(250.0), 30);
        assert_eq!(smoothing_for_strength(f64::NAN), 1);
        assert!(smoothing_for_strength(25.0) < smoothing_for_strength(75.0));
    }

    #[test]
    fn mode_parse() {
        assert_eq!(StabilizeMode::parse("crop"), Some(StabilizeMode::Crop));
        assert_eq!(
            StabilizeMode::parse("black"),
            Some(StabilizeMode::BlackBorder)
        );
        assert_eq!(StabilizeMode::parse(" Crop "), Some(StabilizeMode::Crop));
        assert_eq!(StabilizeMode::parse("zoom"), None);
        assert_eq!(StabilizeMode::default(), StabilizeMode::Crop);
        assert_eq!(StabilizeParams::default().strength, 50.0);
    }

    #[test]
    fn escape_filter_path_cases() {
        // Plain path: just quoted.
        assert_eq!(escape_filter_path("/tmp/a.trf"), "'/tmp/a.trf'");
        // Windows drive colon, backslashes, and a space.
        assert_eq!(
            escape_filter_path(r"C:\Users\a b\file.trf"),
            r#"'C\:\\Users\\a b\\file.trf'"#
        );
        // Apostrophe: close, escaped quote, reopen, so
        // the remainder stays inside the quotes.
        assert_eq!(
            escape_filter_path("/tmp/it's.trf"),
            r#"'/tmp/it'\\\''s.trf'"#
        );
        // Apostrophe followed by more specials (the
        // combination naive escaping gets wrong).
        assert_eq!(
            escape_filter_path(r"C:\O'Brien\temp.trf"),
            r#"'C\:\\O'\\\''Brien\\temp.trf'"#
        );
    }

    #[test]
    fn progress_percent_parsing() {
        assert_eq!(parse_progress_percent("out_time_us=1500000", 3.0), Some(50));
        // out_time_ms is microseconds too (ffmpeg quirk).
        assert_eq!(parse_progress_percent("out_time_ms=1500000", 3.0), Some(50));
        assert_eq!(
            parse_progress_percent("out_time=00:00:01.500000", 3.0),
            Some(50)
        );
        assert_eq!(parse_progress_percent("out_time_us=0", 3.0), Some(0));
        // Past the end clamps to 100.
        assert_eq!(
            parse_progress_percent("out_time_us=99000000", 3.0),
            Some(100)
        );
        // Non-timestamp and malformed lines carry nothing.
        assert_eq!(parse_progress_percent("frame=42", 3.0), None);
        assert_eq!(parse_progress_percent("progress=end", 3.0), None);
        assert_eq!(parse_progress_percent("out_time_us=N/A", 3.0), None);
        assert_eq!(parse_progress_percent("out_time_us=-5", 3.0), None);
        assert_eq!(parse_progress_percent("out_time_us=1500000", 0.0), None);
        assert_eq!(parse_progress_frame("frame=42"), Some(42));
        assert_eq!(parse_progress_frame("fps=30.0"), None);
    }

    #[test]
    fn parameter_validation() {
        let params = StabilizeParams::default();
        assert_eq!(validate_params(0.0, 3.0, 30.0, params), Ok(50.0));
        // Strength clamps instead of erroring.
        let strong = StabilizeParams {
            strength: 250.0,
            ..params
        };
        assert_eq!(validate_params(0.0, 3.0, 30.0, strong), Ok(100.0));
        for (start, duration, fps) in [
            (-1.0, 3.0, 30.0),
            (0.0, 0.0, 30.0),
            (0.0, -3.0, 30.0),
            (0.0, 3.0, 0.0),
            (0.0, 3.0, 121.0),
            (f64::NAN, 3.0, 30.0),
        ] {
            assert!(
                validate_params(start, duration, fps, params).is_err(),
                "start={start} duration={duration} fps={fps} must error"
            );
        }
        // Validation fires before any ffmpeg/media access,
        // so this errors identically with or without
        // libvidstab installed.
        let cancel = AtomicBool::new(false);
        let err = stabilize_video_segment(
            Path::new("/nonexistent.mp4"),
            Path::new("/nonexistent-out.mp4"),
            -1.0,
            3.0,
            30.0,
            params,
            &cancel,
            |_| {},
        )
        .expect_err("negative start must error");
        assert!(err.contains("start must be >= 0"), "{err}");
    }

    #[test]
    fn vidstab_detection_matches_ffmpeg() {
        // Conditional: only assert when an ffmpeg runs at
        // all (CI may have none). The expected value is
        // derived from that ffmpeg's own filter list, so
        // a build without libvidstab expects false rather
        // than flaking; on a libvidstab build (this dev
        // machine) this asserts true.
        let Ok(output) = Command::new(ffmpeg_binary())
            .args(["-hide_banner", "-filters"])
            .stdin(Stdio::null())
            .output()
        else {
            return;
        };
        if !output.status.success() {
            return;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let expected = text.contains("vidstabdetect") && text.contains("vidstabtransform");
        assert_eq!(vidstab_available(), expected);
    }

    #[test]
    fn pure_helpers() {
        assert_eq!(even_dims(161, 121), (160, 120));
        assert_eq!(even_dims(160, 120), (160, 120));
        assert_eq!(even_dims(1, 0), (2, 2));
        assert_eq!(StabilizeMode::Crop.optzoom(), 1);
        assert_eq!(StabilizeMode::BlackBorder.optzoom(), 0);
        assert_eq!(
            StabilizeMode::parse("BLACK"),
            Some(StabilizeMode::BlackBorder)
        );
        assert_eq!(StabilizeMode::parse(""), None);
        // Smoothing table spot checks (linear 1..30).
        assert_eq!(smoothing_for_strength(10.0), 4);
        assert_eq!(smoothing_for_strength(90.0), 27);
        // Progress parsing: hours, garbage, negatives.
        assert_eq!(
            parse_progress_percent("out_time=01:00:00.000000", 7200.0),
            Some(50)
        );
        assert_eq!(parse_progress_percent("out_time=00:00:01", 2.0), Some(50));
        assert_eq!(parse_progress_percent("out_time=1:2:3:4", 2.0), None);
        assert_eq!(parse_progress_percent("out_time=-1:00:00", 2.0), None);
        assert_eq!(parse_progress_percent("out_time_us=abc", 2.0), None);
        assert_eq!(parse_progress_percent("no-equals-sign", 2.0), None);
        assert_eq!(
            parse_progress_percent("out_time_us=1000000", f64::NAN),
            None
        );
        assert_eq!(parse_progress_frame("frame= 42"), Some(42));
        assert_eq!(parse_progress_frame("frame=abc"), None);
        assert_eq!(parse_progress_frame("frame"), None);
        // Strength validation: non-finite errors, finite
        // clamps (covered above for the clamp).
        let nan = StabilizeParams {
            strength: f64::NAN,
            ..Default::default()
        };
        assert!(validate_params(0.0, 1.0, 30.0, nan)
            .unwrap_err()
            .contains("strength must be in 0..=100"));
        // .trf path: beside output, unique per call, guard
        // deletes on drop.
        let out = Path::new("/tmp/some-dir/out.mp4");
        let a = trf_path(out);
        let b = trf_path(out);
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(Path::new("/tmp/some-dir")));
        assert!(a.to_string_lossy().ends_with(".trf"));
        assert_eq!(
            trf_path(Path::new("bare.mp4")).parent(),
            Some(Path::new("."))
        );
        let dir = crate::test_support::temp_dir("trf-guard");
        let trf = dir.join("x.trf");
        std::fs::write(&trf, b"transforms").unwrap();
        drop(TrfGuard(trf.clone()));
        assert!(!trf.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_pass_with_fake_ffmpeg() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-pass");
        let cancel = AtomicBool::new(false);
        // Progress lines map into the pass's 50% window.
        let ok = write_script(
            &dir,
            "ff-ok",
            "echo 'frame=10'\necho 'out_time_us=500000'\necho 'frame=20'\necho 'out_time_us=1000000'\necho 'progress=end'",
        );
        let mut last = 0i64;
        let mut progress = Vec::new();
        let frames = run_pass(
            Command::new(&ok),
            "fake pass",
            1.0,
            50,
            &cancel,
            &mut last,
            &mut |percent| progress.push(percent),
        )
        .unwrap();
        assert_eq!(frames, Some(20));
        assert_eq!(progress, vec!["75%".to_string(), "99%".to_string()]);

        // Failure carries the stderr tail.
        let fail = write_script(&dir, "ff-fail", "echo 'filter exploded' >&2; exit 1");
        let err = run_pass(
            Command::new(&fail),
            "fake pass",
            1.0,
            0,
            &cancel,
            &mut last,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("fake pass failed"), "{err}");
        assert!(err.contains("filter exploded"), "{err}");

        // Cancel kills a hung pass; missing binary errors.
        let slow = write_script(&dir, "ff-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = run_pass(
            Command::new(&slow),
            "fake pass",
            1.0,
            0,
            &cancelled,
            &mut last,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "video stabilization cancelled");
        let err = run_pass(
            Command::new(dir.join("no-ff")),
            "fake pass",
            1.0,
            0,
            &cancel,
            &mut last,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cannot start fake pass"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stabilize_real_vidstab_small_segment() {
        use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("stabilize-real");
        let input = make_mp4(&dir, "in.mp4", 162, 122, 10, 1.0, true);
        let output = dir.join("nested/out.mp4");
        let cancel = AtomicBool::new(false);
        if !vidstab_available() {
            // Explicit missing-filter error, nothing written.
            let err = stabilize_video_segment(
                &input,
                &output,
                0.0,
                1.0,
                10.0,
                StabilizeParams::default(),
                &cancel,
                |_| {},
            )
            .unwrap_err();
            assert_eq!(err, VIDSTAB_MISSING);
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let mut progress = Vec::new();
        let info = stabilize_video_segment(
            &input,
            &output,
            0.0,
            1.0,
            10.0,
            StabilizeParams {
                strength: 80.0,
                mode: StabilizeMode::Crop,
            },
            &cancel,
            |percent| progress.push(percent),
        )
        .unwrap();
        assert_eq!((info.width, info.height), (162, 122));
        assert!(info.frames >= 8, "frames {}", info.frames);
        assert_eq!(progress.first().map(String::as_str), Some("0%"));
        assert!(progress.contains(&"50%".to_string()), "{progress:?}");
        assert_eq!(progress.last().map(String::as_str), Some("100%"));
        let probe = crate::matte::probe_media(&output).unwrap();
        assert_eq!((probe.width, probe.height), (162, 122));
        assert!(probe.has_audio, "source audio kept");
        // No .trf left beside the output.
        let leftovers: Vec<_> = std::fs::read_dir(output.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "trf"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // Black-border mode, no-audio source.
        let silent = make_mp4(&dir, "silent.mp4", 96, 96, 10, 0.6, false);
        let silent_out = dir.join("silent-out.mp4");
        let info = stabilize_video_segment(
            &silent,
            &silent_out,
            0.0,
            0.6,
            10.0,
            StabilizeParams {
                strength: 0.0,
                mode: StabilizeMode::BlackBorder,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((info.width, info.height), (96, 96));
        assert!(!crate::matte::probe_media(&silent_out).unwrap().has_audio);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stabilize_error_paths() {
        use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
        if !ffmpeg_available() || !vidstab_available() {
            // Without vidstab every call is VIDSTAB_MISSING
            // (asserted in the real-segment test).
            return;
        }
        let dir = temp_dir("stabilize-errors");
        let input = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.6, false);
        let cancel = AtomicBool::new(false);
        // Missing / corrupt input fails at probe.
        assert!(stabilize_video_segment(
            &dir.join("gone.mp4"),
            &dir.join("o.mp4"),
            0.0,
            0.6,
            10.0,
            StabilizeParams::default(),
            &cancel,
            |_| {},
        )
        .is_err());
        // Cancel preset: explicit, no output.
        let cancelled = AtomicBool::new(true);
        let out = dir.join("cancelled.mp4");
        let err = stabilize_video_segment(
            &input,
            &out,
            0.0,
            0.6,
            10.0,
            StabilizeParams::default(),
            &cancelled,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert!(!out.exists());
        // Segment beyond the media: no frames / pass
        // failure, partial output removed, .trf cleaned.
        let beyond = dir.join("beyond.mp4");
        let err = stabilize_video_segment(
            &input,
            &beyond,
            30.0,
            0.6,
            10.0,
            StabilizeParams::default(),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(
            err.contains("no frames") || err.contains("pass failed"),
            "{err}"
        );
        assert!(!beyond.exists());
        let trfs: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "trf"))
            .collect();
        assert!(trfs.is_empty(), "{trfs:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stabilize_output_parent_blocker() {
        use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
        if !ffmpeg_available() || !vidstab_available() {
            return;
        }
        let dir = temp_dir("stabilize-blocker");
        let input = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.6, false);
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let cancel = AtomicBool::new(false);
        let err = stabilize_video_segment(
            &input,
            &blocker.join("out.mp4"),
            0.0,
            0.6,
            10.0,
            StabilizeParams::default(),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cannot create"), "{err}");
        // Output path is a directory: pass 2 fails and
        // the error carries the pass label.
        let out_dir = dir.join("out.mp4");
        std::fs::create_dir_all(&out_dir).unwrap();
        let err = stabilize_video_segment(
            &input,
            &out_dir,
            0.0,
            0.6,
            10.0,
            StabilizeParams::default(),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(
            err.contains("vidstabtransform pass failed") || err.contains("no frames"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_pass_cancel_from_progress_callback() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-pass-cancel");
        // Script reports progress, then hangs; the
        // progress callback raises cancel, and the pass
        // must kill the child instead of waiting it out.
        let slow = write_script(
            &dir,
            "ff-slow-progress",
            "echo 'out_time_us=500000'; exec sleep 30",
        );
        let cancel = AtomicBool::new(false);
        let mut last = 0i64;
        let started = std::time::Instant::now();
        let err = run_pass(
            Command::new(&slow),
            "fake pass",
            1.0,
            0,
            &cancel,
            &mut last,
            &mut |_| cancel.store(true, Ordering::Relaxed),
        )
        .unwrap_err();
        assert_eq!(err, "video stabilization cancelled");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod coverage2_tests {
    use super::*;

    #[test]
    fn progress_percent_malformed_out_time_fields() {
        // Each HH:MM:SS field failing to parse (or missing)
        // yields no percent instead of a bogus one.
        assert_eq!(parse_progress_percent("out_time=aa:00:01", 2.0), None);
        assert_eq!(parse_progress_percent("out_time=00:bb:01", 2.0), None);
        assert_eq!(parse_progress_percent("out_time=00:00:cc", 2.0), None);
        assert_eq!(parse_progress_percent("out_time=00:00", 2.0), None);
        assert_eq!(parse_progress_percent("out_time=00", 2.0), None);
        assert_eq!(
            parse_progress_percent("out_time=00:01:30.000000", 180.0),
            Some(50)
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_pass_cancel_while_waiting_for_exit_after_stdout_close() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-pass-wait-cancel");
        // Child closes stdout immediately but keeps running
        // (encoder-flush shape): the pass leaves the progress
        // loop and must still honor cancel while waiting.
        let script = write_script(&dir, "ff-close-stdout", "exec 1>&-; exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let mut last = 0i64;
        let started = std::time::Instant::now();
        let err = run_pass(
            Command::new(&script),
            "fake pass",
            1.0,
            0,
            &cancelled,
            &mut last,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "video stabilization cancelled");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_pass_progress_panic_does_not_deadlock_reader() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-pass-panic");
        // A panicking progress callback drops the receiver;
        // the reader thread must exit on its next send
        // instead of blocking forever on a full pipe.
        let script = write_script(
            &dir,
            "ff-chatty",
            "echo 'out_time_us=500000'; sleep 0.3; echo 'frame=1'; sleep 0.3; echo 'frame=2'",
        );
        let cancel = AtomicBool::new(false);
        let mut last = 0i64;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_pass(
                Command::new(&script),
                "fake pass",
                1.0,
                0,
                &cancel,
                &mut last,
                &mut |_| panic!("progress sink exploded"),
            )
        }));
        assert!(result.is_err(), "panic propagates to the caller");
        // Give the detached reader a moment to observe the
        // dropped receiver and exit.
        std::thread::sleep(std::time::Duration::from_millis(900));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_params_rejects_all_invalid_inputs() {
        let ok = StabilizeParams::default();
        // Valid boundary: strength clamps to 0..=100.
        assert_eq!(validate_params(0.0, 1.0, 30.0, ok).unwrap(), 50.0);
        assert_eq!(
            validate_params(
                0.0,
                1.0,
                120.0,
                StabilizeParams {
                    strength: 200.0,
                    ..ok
                }
            )
            .unwrap(),
            100.0
        );
        assert_eq!(
            validate_params(
                0.0,
                1.0,
                1.0,
                StabilizeParams {
                    strength: -5.0,
                    ..ok
                }
            )
            .unwrap(),
            0.0
        );
        for (start, duration, fps, strength, needle) in [
            (-1.0, 1.0, 30.0, 50.0, "start must be >= 0"),
            (f64::NAN, 1.0, 30.0, 50.0, "start must be >= 0"),
            (0.0, 0.0, 30.0, 50.0, "duration must be > 0"),
            (0.0, f64::INFINITY, 30.0, 50.0, "duration must be > 0"),
            (0.0, 1.0, 0.0, 50.0, "fps must be in"),
            (0.0, 1.0, 121.0, 50.0, "fps must be in"),
            (0.0, 1.0, f64::NAN, 50.0, "fps must be in"),
            (0.0, 1.0, 30.0, f64::NAN, "strength must be in"),
        ] {
            let err = validate_params(start, duration, fps, StabilizeParams { strength, ..ok })
                .unwrap_err();
            assert!(err.contains(needle), "{err}");
        }
        // Public entry returns the same explicit errors before
        // checking vidstab availability.
        let cancel = AtomicBool::new(false);
        let err = stabilize_video_segment(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            -1.0,
            1.0,
            30.0,
            ok,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("start must be >= 0"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn run_pass_failure_and_cancel_paths() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("stabilize-run-pass-fail");
        let cancel = AtomicBool::new(false);
        let mut last = -1i64;
        // Missing binary.
        let err = run_pass(
            Command::new(dir.join("no-ffmpeg")),
            "fake pass",
            1.0,
            0,
            &cancel,
            &mut last,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cannot start fake pass"), "{err}");
        // Non-zero exit with stderr tail and stdout progress.
        let failing = write_script(
            &dir,
            "ff-fail",
            "echo 'frame=7'; echo 'out_time_us=500000'; echo 'vidstab unavailable' >&2; exit 2",
        );
        let mut seen = Vec::new();
        let err = run_pass(
            Command::new(&failing),
            "fake detect",
            1.0,
            0,
            &cancel,
            &mut last,
            &mut |p| seen.push(p),
        )
        .unwrap_err();
        assert!(err.contains("failed"), "{err}");
        assert!(err.contains("vidstab unavailable"), "{err}");
        assert!(!seen.is_empty(), "progress reported before failure");
        // Cancel while stdout is open and the child sleeps.
        let slow = write_script(&dir, "ff-slow", "exec sleep 30");
        let cancel_now = AtomicBool::new(true);
        let err = run_pass(
            Command::new(&slow),
            "fake detect",
            1.0,
            0,
            &cancel_now,
            &mut last,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "video stabilization cancelled");
        // Progress parsing with frame count on success.
        let ok = write_script(
            &dir,
            "ff-ok",
            "echo 'frame=23'; echo 'out_time=00:00:00.500000'; echo 'progress=end'",
        );
        let frames = run_pass(
            Command::new(&ok),
            "fake transform",
            1.0,
            50,
            &cancel,
            &mut last,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(frames, Some(23));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
