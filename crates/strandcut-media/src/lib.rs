//! Media probing and decoding.
//!
//! Two implementations behind one seam ([`probe_file`] -> [`MediaInfo`],
//! [`decode`] for frames/audio):
//!
//! - Default build (P0 transitional): shells out to the system
//!   `ffprobe` binary and parses its JSON output. Builds everywhere
//!   without FFmpeg development libraries.
//! - Feature `libav`: links libav* in-process via ffmpeg-the-third
//!   (spec sections 5 and 6.2; on Windows the BtbN `win64-gpl-shared`
//!   build located via `FFMPEG_DIR`, DLLs shipped next to the
//!   executable). Probe, preview decoding and audio decoding all run
//!   in-process; export still uses the ffmpeg subprocess for now.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

pub mod compose;
pub mod decode;
pub mod formats;
pub mod loudness;
pub mod peaks;
pub mod proxy;
pub mod scheduler;
pub mod scopes;
pub mod thumbs;
pub mod timestretch;

#[cfg(feature = "libav")]
pub use decode::{probe_file_libav, LibavDecoder};

use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use strandcut_core::MediaKind;

#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    pub kind: MediaKind,
    pub duration_secs: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub has_video: bool,
    pub has_audio: bool,
}

#[derive(Debug)]
pub enum ProbeError {
    /// ffprobe could not be started (not installed / not on PATH).
    Spawn(std::io::Error),
    /// ffprobe ran but rejected the file; carries its stderr tail.
    Failed(String),
    /// ffprobe output was not the JSON shape we expect.
    Parse(serde_json::Error),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::Spawn(e) => {
                write!(f, "could not run ffprobe (is FFmpeg installed?): {e}")
            }
            ProbeError::Failed(msg) => write!(f, "ffprobe failed: {msg}"),
            ProbeError::Parse(e) => write!(f, "could not parse ffprobe output: {e}"),
        }
    }
}

impl std::error::Error for ProbeError {}

pub type Result<T> = std::result::Result<T, ProbeError>;

/// Probe one media file. With feature `libav` this uses linked
/// libavformat; otherwise the system `ffprobe`.
pub fn probe_file(path: &Path) -> Result<MediaInfo> {
    #[cfg(feature = "libav")]
    {
        probe_file_libav(path)
    }
    #[cfg(not(feature = "libav"))]
    {
        probe_file_ffprobe(path)
    }
}

/// Probe one media file with the system `ffprobe` subprocess.
/// Kept as the default-build implementation and as the reference
/// the libav probe is tested against.
pub fn probe_file_ffprobe(path: &Path) -> Result<MediaInfo> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .map_err(ProbeError::Spawn)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .chars()
            .rev()
            .take(400)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(ProbeError::Failed(tail.trim().to_string()));
    }
    parse_probe_json(&String::from_utf8_lossy(&output.stdout))
}

#[derive(Debug, Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    format: Option<ProbeFormat>,
}

#[derive(Debug, Deserialize)]
struct ProbeStream {
    codec_type: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    r_frame_rate: Option<String>,
    duration: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}

/// Parse `ffprobe -of json` output. Pure function, unit-tested with a
/// fixture so CI needs no media files.
pub fn parse_probe_json(json: &str) -> Result<MediaInfo> {
    let parsed: ProbeOutput = serde_json::from_str(json).map_err(ProbeError::Parse)?;
    let video = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video"));
    let has_audio = parsed
        .streams
        .iter()
        .any(|s| s.codec_type.as_deref() == Some("audio"));
    let duration_secs = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(|d| d.parse::<f64>().ok())
        .or_else(|| {
            video
                .and_then(|v| v.duration.as_deref())
                .and_then(|d| d.parse::<f64>().ok())
        });
    // A still image probes as a single-frame video stream; duration
    // near zero with no audio is our P0 heuristic for Image.
    let kind = if video.is_some() {
        if !has_audio && duration_secs.map(|d| d < 0.1).unwrap_or(false) {
            MediaKind::Image
        } else {
            MediaKind::Video
        }
    } else {
        MediaKind::Audio
    };
    Ok(MediaInfo {
        kind,
        duration_secs,
        width: video.and_then(|v| v.width),
        height: video.and_then(|v| v.height),
        fps: video
            .and_then(|v| v.r_frame_rate.as_deref())
            .and_then(parse_frame_rate),
        has_video: video.is_some(),
        has_audio,
    })
}

/// ffprobe reports frame rates as rationals like "30000/1001".
fn parse_frame_rate(rate: &str) -> Option<f64> {
    let (num, den) = rate.split_once('/')?;
    let num: f64 = num.parse().ok()?;
    let den: f64 = den.parse().ok()?;
    if den == 0.0 {
        return None;
    }
    Some(num / den)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        "streams": [
            {"codec_type": "video", "width": 1920, "height": 1080,
             "r_frame_rate": "30000/1001", "duration": "12.512000"},
            {"codec_type": "audio", "r_frame_rate": "0/0"}
        ],
        "format": {"duration": "12.512000"}
    }"#;

    #[test]
    fn parses_video_with_audio() {
        let info = parse_probe_json(FIXTURE).unwrap();
        assert_eq!(info.kind, MediaKind::Video);
        assert_eq!(info.width, Some(1920));
        assert_eq!(info.height, Some(1080));
        assert!(info.has_video && info.has_audio);
        assert!((info.duration_secs.unwrap() - 12.512).abs() < 1e-9);
        assert!((info.fps.unwrap() - 29.97).abs() < 0.01);
    }

    #[test]
    fn parses_audio_only() {
        let info =
            parse_probe_json(r#"{"streams":[{"codec_type":"audio"}],"format":{"duration":"3.5"}}"#)
                .unwrap();
        assert_eq!(info.kind, MediaKind::Audio);
        assert!(!info.has_video && info.has_audio);
        assert_eq!(info.width, None);
        assert_eq!(info.fps, None);
        assert_eq!(info.duration_secs, Some(3.5));
    }

    #[test]
    fn parses_image_heuristic_and_duration_fallbacks() {
        // Single-frame video stream, near-zero duration,
        // no audio: a still image.
        let info = parse_probe_json(
            r#"{"streams":[{"codec_type":"video","width":800,"height":600,
               "r_frame_rate":"25/1","duration":"0.040000"}],
               "format":{"duration":"0.040000"}}"#,
        )
        .unwrap();
        assert_eq!(info.kind, MediaKind::Image);
        assert_eq!(info.fps, Some(25.0));
        // Same but with audio: a (very short) video.
        let info = parse_probe_json(
            r#"{"streams":[{"codec_type":"video","width":800,"height":600},
               {"codec_type":"audio"}],"format":{"duration":"0.04"}}"#,
        )
        .unwrap();
        assert_eq!(info.kind, MediaKind::Video);
        // No format duration: fall back to the video
        // stream's duration.
        let info = parse_probe_json(
            r#"{"streams":[{"codec_type":"video","width":640,"height":480,
               "duration":"7.25"}]}"#,
        )
        .unwrap();
        assert_eq!(info.duration_secs, Some(7.25));
        assert_eq!(info.kind, MediaKind::Video);
        // Unparseable durations read as unknown, not zero;
        // unknown duration with video is Video (not Image).
        let info = parse_probe_json(
            r#"{"streams":[{"codec_type":"video","duration":"N/A"}],
               "format":{"duration":"N/A"}}"#,
        )
        .unwrap();
        assert_eq!(info.duration_secs, None);
        assert_eq!(info.kind, MediaKind::Video);
        // Empty output shape: no streams at all.
        let info = parse_probe_json("{}").unwrap();
        assert_eq!(info.kind, MediaKind::Audio);
        assert!(!info.has_video && !info.has_audio);
        assert_eq!(info.duration_secs, None);
        // Subtitle/data streams are neither video nor audio.
        let info = parse_probe_json(
            r#"{"streams":[{"codec_type":"subtitle"},{"codec_type":"data"}],
               "format":{"duration":"9.0"}}"#,
        )
        .unwrap();
        assert!(!info.has_video && !info.has_audio);
    }

    #[test]
    fn frame_rate_parsing() {
        assert_eq!(parse_frame_rate("30/1"), Some(30.0));
        assert_eq!(parse_frame_rate("0/0"), None);
        assert_eq!(parse_frame_rate("25"), None);
        assert_eq!(parse_frame_rate("abc/def"), None);
        assert_eq!(parse_frame_rate("30/xyz"), None);
        let fps = parse_frame_rate("24000/1001").unwrap();
        assert!((fps - 23.976).abs() < 0.001, "{fps}");
    }

    #[test]
    fn probe_errors_display_and_parse_failure() {
        let spawn = ProbeError::Spawn(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no ffprobe",
        ));
        assert!(spawn.to_string().contains("could not run ffprobe"));
        assert!(spawn.to_string().contains("no ffprobe"));
        let failed = ProbeError::Failed("invalid data".into());
        assert_eq!(failed.to_string(), "ffprobe failed: invalid data");
        let err = parse_probe_json("this is not json").unwrap_err();
        assert!(matches!(err, ProbeError::Parse(_)), "{err:?}");
        assert!(err.to_string().contains("could not parse ffprobe output"));
        // Wrong JSON shape (streams not an array) is Parse too.
        assert!(matches!(
            parse_probe_json(r#"{"streams":42}"#).unwrap_err(),
            ProbeError::Parse(_)
        ));
        // Error trait object works.
        let boxed: Box<dyn std::error::Error> = Box::new(failed);
        assert!(boxed.to_string().contains("invalid data"));
    }

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-media-test-{}-{tag}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn probe_real_synthetic_media() {
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("probe");
        let make = |args: &[&str], name: &str| {
            let path = dir.join(name);
            let status = Command::new("ffmpeg")
                .args(["-y", "-v", "error"])
                .args(args)
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success(), "fixture {name}");
            path
        };
        // Video + audio.
        let video = make(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=320x240:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ],
            "v.mp4",
        );
        let info = probe_file_ffprobe(&video).unwrap();
        assert_eq!(info.kind, MediaKind::Video);
        assert_eq!((info.width, info.height), (Some(320), Some(240)));
        assert!(info.has_video && info.has_audio);
        assert!((info.fps.unwrap() - 30.0).abs() < 0.1);
        assert!((info.duration_secs.unwrap() - 1.0).abs() < 0.2);
        // probe_file wrapper agrees (default build).
        #[cfg(not(feature = "libav"))]
        assert_eq!(probe_file(&video).unwrap(), info);

        // Audio only.
        let audio = make(
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.5",
                "-c:a",
                "pcm_s16le",
            ],
            "a.wav",
        );
        let info = probe_file_ffprobe(&audio).unwrap();
        assert_eq!(info.kind, MediaKind::Audio);
        assert!(!info.has_video && info.has_audio);

        // Still image.
        let image = make(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=green:size=64x48",
                "-frames:v",
                "1",
            ],
            "i.png",
        );
        // ffprobe reports no duration for a PNG, so the
        // near-zero-duration Image heuristic does not fire
        // and kind reads Video (current behavior; dims and
        // stream flags are exact).
        let info = probe_file_ffprobe(&image).unwrap();
        assert_eq!((info.width, info.height), (Some(64), Some(48)));
        assert!(info.has_video && !info.has_audio);
        assert_eq!(info.duration_secs, None);

        // Corrupt and missing files: Failed with stderr tail.
        let corrupt = dir.join("c.mp4");
        std::fs::write(&corrupt, b"definitely not media").unwrap();
        let err = probe_file_ffprobe(&corrupt).unwrap_err();
        assert!(matches!(err, ProbeError::Failed(_)), "{err:?}");
        let err = probe_file_ffprobe(&dir.join("gone.mp4")).unwrap_err();
        assert!(matches!(err, ProbeError::Failed(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
