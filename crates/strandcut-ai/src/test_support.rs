//! Shared helpers for unit tests: hermetic temp dirs, fake
//! engine scripts, sparse model files and tiny synthetic
//! ffmpeg media. Test-only; nothing here ships.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Unique temp directory per call (parallel-test safe).
pub fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-ai-test-{}-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write an executable shell script standing in for an
/// external engine binary (whisper-cli / sherpa-onnx /
/// ffmpeg / ffprobe). Unix only; callers gate with
/// `#[cfg(unix)]`.
#[cfg(unix)]
pub fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Parallel tests fork constantly; a child forked while
    // our write fd was open briefly holds it, and exec of
    // the script then fails ETXTBSY. Probe with `sh -n`
    // (syntax check, no side effects) until the file is
    // executable; no writer opens it afterwards, so the
    // real exec cannot hit the race.
    for _ in 0..100 {
        match Command::new("/bin/sh").arg("-n").arg(&path).status() {
            Ok(status) if status.success() => break,
            _ => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    path
}

/// Create a file of exactly `size` bytes without writing
/// real model data (sparse where the filesystem allows).
pub fn sparse_file(path: &Path, size: u64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = std::fs::File::create(path).unwrap();
    file.set_len(size).unwrap();
}

/// Place every file of a catalog AI model at its exact
/// catalog size (sparse), so status reads `Ready` without
/// real weights.
pub fn place_ready_ai_model(dir: &Path, model: &crate::catalog::AiModel) {
    for file in model.files {
        sparse_file(&dir.join(file.file_name), file.size_bytes);
    }
}

pub fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_ffmpeg(args: &[&str], output: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-v", "error"])
        .args(args)
        .arg(output)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg fixture failed: {args:?}");
}

/// Solid-color PNG of the given size.
pub fn make_png(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
    let path = dir.join(name);
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=red:size={width}x{height}"),
            "-frames:v",
            "1",
        ],
        &path,
    );
    path
}

/// Tiny H.264 MP4 (solid color), optionally with a sine
/// audio track.
pub fn make_mp4(
    dir: &Path,
    name: &str,
    width: u32,
    height: u32,
    fps: u32,
    duration_secs: f64,
    with_audio: bool,
) -> PathBuf {
    let path = dir.join(name);
    let video = format!("color=c=blue:size={width}x{height}:rate={fps}:duration={duration_secs}");
    let audio = format!("sine=frequency=440:duration={duration_secs}");
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", &video];
    if with_audio {
        args.extend(["-f", "lavfi", "-i", &audio]);
    }
    args.extend([
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
    ]);
    if with_audio {
        args.extend(["-c:a", "aac", "-shortest"]);
    }
    run_ffmpeg(&args, &path);
    path
}

/// Sine WAV via ffmpeg at the given sample rate.
pub fn make_wav(dir: &Path, name: &str, sample_rate: u32, duration_secs: f64) -> PathBuf {
    let path = dir.join(name);
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={duration_secs}"),
            "-ar",
            &sample_rate.to_string(),
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
        ],
        &path,
    );
    path
}

/// Minimal PCM WAV bytes with a declared data length
/// (data body actually present, zero-filled).
pub fn wav_bytes(sample_rate: u32, channels: u16, bits: u16, data_len: usize) -> Vec<u8> {
    let byte_rate = sample_rate * channels as u32 * (bits as u32 / 8);
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&(channels * (bits / 8)).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    out.resize(out.len() + data_len, 0);
    out
}
