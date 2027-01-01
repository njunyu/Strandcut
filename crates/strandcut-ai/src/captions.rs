//! Auto-captions pipeline: timeline/clip audio -> 16 kHz WAV
//! (ffmpeg) -> whisper.cpp recognition (subprocess) ->
//! segmented subtitle cues in timeline seconds.
//!
//! Scope semantics (also in docs/ai.md):
//! - **Timeline**: every audible clip (visible, unmuted track;
//!   video/audio kinds) is mixed at its timeline position.
//!   Muted/hidden tracks, titles, subtitles and images are
//!   excluded, exactly like playback/export audibility.
//! - **Clip**: only the selected clip, even if its track is
//!   muted/hidden (explicit user choice), placed at its
//!   timeline start so cue times need no further mapping.
//! - Clip speed (constant or curve) is applied while
//!   extracting, so recognized times are already timeline
//!   times. Curves are approximated in <=2s segments with a
//!   constant atempo each (error well under a frame of cue
//!   timing). Volume (static + keyframes, sampled per
//!   segment) is applied; a clip faded to silence produces
//!   no captions, matching what the viewer hears.
//! - Transition crossfades are not applied to the recognition
//!   mix (both sides audible in the overlap window); this is
//!   a recognition-only simplification, export is unaffected.
//!
//! The engine is the `whisper-cli` binary from whisper.cpp
//! (MIT), run as a subprocess so a crash or OOM in native
//! code cannot take the editor down, and so the Windows
//! bundle can ship it beside `strandcut.exe` like the FFmpeg
//! DLLs. Discovery: `STRANDCUT_WHISPER_CLI` env, then beside
//! the current executable, then `PATH`.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use strandcut_core::{Clip, ClipId, ClipKind, Project, SubtitleCue, Timeline};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionScope {
    Timeline,
    Clip(ClipId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionLanguage {
    #[default]
    Auto,
    Zh,
    En,
}

impl CaptionLanguage {
    /// whisper.cpp `-l` argument.
    pub fn code(&self) -> &'static str {
        match self {
            CaptionLanguage::Auto => "auto",
            CaptionLanguage::Zh => "zh",
            CaptionLanguage::En => "en",
        }
    }

    pub fn parse(text: &str) -> Option<CaptionLanguage> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(CaptionLanguage::Auto),
            "zh" | "zh-cn" | "chinese" => Some(CaptionLanguage::Zh),
            "en" | "english" => Some(CaptionLanguage::En),
            _ => None,
        }
    }
}

/// One ffmpeg invocation worth of audio extraction.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioPlan {
    /// Input files, one `-i` each (a file may repeat when a
    /// clip is split into speed/volume segments).
    pub inputs: Vec<PathBuf>,
    pub filter_complex: String,
    /// Timeline duration the WAV is padded/trimmed to.
    pub duration_secs: f64,
    /// Audible clips that contributed (for status reporting).
    pub clip_count: usize,
}

fn atempo_chain(speed: f64) -> String {
    let mut parts = Vec::new();
    let mut remaining = speed;
    while remaining > 2.0 {
        parts.push("atempo=2.0".to_string());
        remaining /= 2.0;
    }
    while remaining < 0.5 {
        parts.push("atempo=0.5".to_string());
        remaining /= 0.5;
    }
    parts.push(format!("atempo={remaining:.6}"));
    parts.join(",")
}

fn resolve_media_path(media_base: &Path, stored: &str) -> PathBuf {
    let path = PathBuf::from(stored);
    if path.is_absolute() {
        path
    } else {
        media_base.join(path)
    }
}

/// Build the extraction plan. Pure (no IO) so the mixing
/// semantics are unit-testable.
pub fn plan_audio(
    project: &Project,
    timeline: &Timeline,
    scope: CaptionScope,
    media_base: &Path,
) -> Result<AudioPlan, String> {
    let mut clips: Vec<(&Clip, PathBuf)> = Vec::new();
    match scope {
        CaptionScope::Timeline => {
            for track in &timeline.tracks {
                if !track.visible || track.muted {
                    continue;
                }
                for clip in &track.clips {
                    if let Some(path) = audible_clip_path(project, clip, media_base) {
                        clips.push((clip, path));
                    }
                }
            }
        }
        CaptionScope::Clip(clip_id) => {
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            let path = audible_clip_path(project, clip, media_base).ok_or_else(|| {
                "selected clip has no audio to recognize (image/title/subtitle)".to_string()
            })?;
            clips.push((clip, path));
        }
    }
    if clips.is_empty() {
        return Err("no audible clips to recognize (check muted/hidden tracks)".to_string());
    }

    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut chains: Vec<String> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    for (clip, path) in &clips {
        // Segment only when speed/volume vary over time;
        // constant clips stay one exact chain.
        let varying = clip.p1.has_speed_curve() || !clip.p1.keyframes.volume.is_empty();
        let segments = if varying {
            ((clip.duration_secs / 2.0).ceil() as usize).clamp(1, 32)
        } else {
            1
        };
        for segment in 0..segments {
            let t0 = clip.start_secs + clip.duration_secs * segment as f64 / segments as f64;
            let t1 = clip.start_secs + clip.duration_secs * (segment + 1) as f64 / segments as f64;
            let s0 = clip.source_time_at(t0);
            let s1 = clip.source_time_at(t1);
            let speed = if t1 > t0 {
                ((s1 - s0) / (t1 - t0)).clamp(0.25, 4.0)
            } else {
                1.0
            };
            let volume = clip.evaluated_at((t0 + t1) / 2.0).volume.clamp(0.0, 2.0);
            let index = inputs.len();
            inputs.push(path.clone());
            let label = format!("seg{index}");
            let delay_ms = (t0 * 1000.0).round() as i64;
            chains.push(format!(
                "[{index}:a]atrim=start={s0:.6}:end={s1:.6},asetpts=PTS-STARTPTS,\
                 aresample=16000,{atempo},volume={volume:.4},\
                 adelay={delay_ms}:all=1[{label}]",
                atempo = atempo_chain(speed),
            ));
            labels.push(format!("[{label}]"));
        }
    }
    let duration_secs = timeline.duration_secs().max(0.1);
    let mix = if labels.len() == 1 {
        format!("{}anull[mix]", labels[0])
    } else {
        format!(
            "{}amix=inputs={}:normalize=0[mix]",
            labels.join(""),
            labels.len()
        )
    };
    chains.push(mix);
    Ok(AudioPlan {
        inputs,
        filter_complex: chains.join(";"),
        duration_secs,
        clip_count: clips.len(),
    })
}

fn audible_clip_path(project: &Project, clip: &Clip, media_base: &Path) -> Option<PathBuf> {
    if clip.kind != ClipKind::Video && clip.kind != ClipKind::Audio {
        return None;
    }
    let media_id = clip.media_id?;
    let item = project.media.iter().find(|item| item.id == media_id)?;
    Some(resolve_media_path(media_base, &item.path))
}

/// Run ffmpeg to render the plan to a 16 kHz mono WAV.
pub fn extract_wav(plan: &AudioPlan, output: &Path, cancel: &AtomicBool) -> Result<(), String> {
    extract_wav_with(plan, output, &ffmpeg_binary(), cancel)
}

/// [`extract_wav`] with an injected ffmpeg binary
/// (hermetic in tests).
pub(crate) fn extract_wav_with(
    plan: &AudioPlan,
    output: &Path,
    ffmpeg: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut command = Command::new(ffmpeg);
    command.arg("-y").arg("-v").arg("error");
    for input in &plan.inputs {
        command.arg("-i").arg(input);
    }
    command
        .arg("-filter_complex")
        .arg(&plan.filter_complex)
        .arg("-map")
        .arg("[mix]")
        .arg("-ac")
        .arg("1")
        .arg("-ar")
        .arg("16000")
        .arg("-t")
        .arg(format!("{:.3}", plan.duration_secs))
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    run_child(command, cancel, "ffmpeg audio extraction", &mut |_| {})
}

/// ffmpeg binary: `STRANDCUT_FFMPEG` override, else PATH
/// (same convention as the media/export crates).
pub fn ffmpeg_binary() -> PathBuf {
    ffmpeg_binary_from(strandcut_core::diag::env_var_os("STRANDCUT_FFMPEG"))
}

/// [`ffmpeg_binary`] over an injected env value.
pub(crate) fn ffmpeg_binary_from(env_value: Option<std::ffi::OsString>) -> PathBuf {
    env_value
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

/// Locate the whisper.cpp CLI. Explicit env wins, then a
/// sibling of the current executable (the Windows bundle
/// layout), then PATH.
pub fn find_whisper_cli() -> Option<PathBuf> {
    let env_path = strandcut_core::diag::env_var_os("STRANDCUT_WHISPER_CLI").map(PathBuf::from);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    find_whisper_cli_in(
        env_path.as_deref(),
        exe_dir.as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

/// Discovery core over injected locations (hermetic in
/// tests; the public wrapper feeds it the real env/exe).
pub(crate) fn find_whisper_cli_in(
    env_path: Option<&Path>,
    exe_dir: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = env_path {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    let exe_name = if cfg!(windows) {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    };
    if let Some(dir) = exe_dir {
        let sibling = dir.join(exe_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    // PATH lookup without extra dependencies.
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub const WHISPER_CLI_MISSING: &str = "whisper-cli (whisper.cpp) not found: install it beside \
    the Strandcut executable, put it on PATH, or set STRANDCUT_WHISPER_CLI";

/// Parse a whisper.cpp progress line
/// (`whisper_print_progress_callback: progress =  42%`).
pub fn parse_whisper_progress(line: &str) -> Option<u8> {
    let rest = line.split("progress =").nth(1)?;
    let number: String = rest
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    number.parse::<u8>().ok().filter(|p| *p <= 100)
}

/// Run whisper-cli on a 16 kHz WAV, returning raw cues in
/// WAV (= timeline) seconds. `progress` receives 0..=100.
pub fn transcribe_wav(
    whisper_cli: &Path,
    model_path: &Path,
    wav_path: &Path,
    language: CaptionLanguage,
    threads: usize,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u8),
) -> Result<Vec<SubtitleCue>, String> {
    let output_base = wav_path.with_extension("whisper");
    let srt_path = wav_path.with_extension("whisper.srt");
    let mut command = Command::new(whisper_cli);
    command
        .arg("-m")
        .arg(model_path)
        .arg("-f")
        .arg(wav_path)
        .arg("-l")
        .arg(language.code())
        .arg("-t")
        .arg(threads.max(1).to_string())
        .arg("-pp")
        .arg("-osrt")
        .arg("-of")
        .arg(&output_base)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut on_line = |line: &str| {
        if let Some(percent) = parse_whisper_progress(line) {
            progress(percent);
        }
    };
    let result = run_child(command, cancel, "whisper-cli recognition", &mut on_line);
    let cues = match result {
        Ok(()) => {
            let text = std::fs::read_to_string(&srt_path).map_err(|e| {
                format!(
                    "whisper-cli produced no SRT output ({}): {e}",
                    srt_path.display()
                )
            })?;
            Ok(strandcut_core::parse_subtitles(&text).cues)
        }
        Err(message) => Err(message),
    };
    let _ = std::fs::remove_file(&srt_path);
    cues
}

/// Spawn, drain stderr line by line (progress + error tail),
/// honor cancel by killing the child.
fn run_child(
    mut command: Command,
    cancel: &AtomicBool,
    what: &str,
    on_line: &mut impl FnMut(&str),
) -> Result<(), String> {
    let mut child: Child = command
        .spawn()
        .map_err(|e| format!("cannot start {what}: {e}"))?;
    let stderr = child.stderr.take().expect("stderr piped");
    // Drain on a thread so a full pipe cannot deadlock the
    // child while we poll for cancel.
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    let drain = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if sender.send(line.trim_end().to_string()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut tail: Vec<String> = Vec::new();
    let status = loop {
        while let Ok(line) = receiver.try_recv() {
            on_line(&line);
            tail.push(line);
            if tail.len() > 8 {
                tail.remove(0);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = drain.join();
                    return Err(format!("{what} cancelled"));
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => return Err(format!("{what} failed: {e}")),
        }
    };
    let _ = drain.join();
    while let Ok(line) = receiver.try_recv() {
        on_line(&line);
        tail.push(line);
    }
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed ({status}): {}", tail.join(" | ")))
    }
}

/// Display width estimate: CJK/fullwidth chars count double,
/// which is how subtitle line-length limits are usually
/// expressed (42 latin chars ≈ 21 CJK chars per line).
fn display_width(text: &str) -> usize {
    text.chars()
        .map(|c| {
            if ('\u{1100}'..='\u{11ff}').contains(&c)
                || ('\u{2e80}'..='\u{9fff}').contains(&c)
                || ('\u{ac00}'..='\u{d7a3}').contains(&c)
                || ('\u{f900}'..='\u{faff}').contains(&c)
                || ('\u{fe30}'..='\u{fe6f}').contains(&c)
                || ('\u{ff00}'..='\u{ff60}').contains(&c)
            {
                2
            } else {
                1
            }
        })
        .sum()
}

pub const MAX_CUE_SECS: f64 = 7.0;
pub const MAX_CUE_WIDTH: usize = 42;
pub const MIN_CUE_SECS: f64 = 0.6;

/// Split over-long recognition cues into readable subtitle
/// cues. Splits prefer sentence punctuation, then commas,
/// then spaces, then a hard character cut; time is allocated
/// proportionally to display width. Whisper's own segments
/// can run 10s+ with no punctuation (especially Chinese),
/// which is unreadable as a single cue.
pub fn segment_cues(cues: &[SubtitleCue]) -> Vec<SubtitleCue> {
    let mut out = Vec::new();
    for cue in cues {
        let text = cue.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        split_cue(cue.start_secs, cue.end_secs, &text, &mut out);
    }
    out
}

fn split_cue(start: f64, end: f64, text: &str, out: &mut Vec<SubtitleCue>) {
    let duration = (end - start).max(0.0);
    if duration <= MAX_CUE_SECS && display_width(text) <= MAX_CUE_WIDTH {
        out.push(SubtitleCue {
            start_secs: start,
            end_secs: end.max(start + MIN_CUE_SECS),
            text: text.to_string(),
        });
        return;
    }
    // Choose a split point near the middle: best punctuation
    // break in the central half, else a space, else hard cut.
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let total_width = display_width(text) as f64;
    let mut best: Option<(usize, u8)> = None; // (byte index after break, priority)
    let mut width_so_far = 0usize;
    for (i, (byte, c)) in chars.iter().enumerate() {
        width_so_far += display_width(&c.to_string());
        let fraction = width_so_far as f64 / total_width.max(1.0);
        if !(0.25..=0.75).contains(&fraction) || i + 1 >= chars.len() {
            continue;
        }
        let priority = match c {
            '。' | '！' | '？' | '.' | '!' | '?' => 3,
            '，' | '、' | '；' | ',' | ';' | ':' | '：' => 2,
            ' ' => 1,
            _ => 0,
        };
        if priority > 0 && best.map(|(_, p)| priority >= p).unwrap_or(true) {
            best = Some((byte + c.len_utf8(), priority));
        }
    }
    let split_byte = match best {
        Some((byte, _)) => byte,
        None => {
            // Hard cut at half the display width.
            let mut width = 0usize;
            let mut byte = text.len() / 2;
            for (b, c) in text.char_indices() {
                width += display_width(&c.to_string());
                if width as f64 >= total_width / 2.0 {
                    byte = b + c.len_utf8();
                    break;
                }
            }
            byte
        }
    };
    let (left, right) = text.split_at(split_byte);
    let (left, right) = (left.trim(), right.trim());
    if left.is_empty() || right.is_empty() {
        out.push(SubtitleCue {
            start_secs: start,
            end_secs: end.max(start + MIN_CUE_SECS),
            text: text.to_string(),
        });
        return;
    }
    let left_fraction = display_width(left) as f64 / total_width.max(1.0);
    let mid = start + duration * left_fraction;
    split_cue(start, mid, left, out);
    split_cue(mid, end, right, out);
}

/// Inputs for [`generate_captions`].
pub struct CaptionRequest<'a> {
    pub project: &'a Project,
    pub timeline: &'a Timeline,
    pub scope: CaptionScope,
    pub media_base: &'a Path,
    pub model_path: &'a Path,
    pub language: CaptionLanguage,
}

/// Full pipeline: plan -> extract -> transcribe -> segment.
/// Progress is reported as (phase, percent) where phase is
/// "extract" (0/100) or "recognize" (0..=100).
pub fn generate_captions(
    request: &CaptionRequest,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(&str, u8),
) -> Result<Vec<SubtitleCue>, String> {
    generate_captions_with(
        request,
        find_whisper_cli().as_deref(),
        &ffmpeg_binary(),
        cancel,
        progress,
    )
}

/// [`generate_captions`] with injected engine binaries
/// (hermetic in tests: a fake whisper-cli script plus the
/// real ffmpeg). `whisper_cli: None` is the missing-engine
/// error, exactly as discovery failure reports it.
pub(crate) fn generate_captions_with(
    request: &CaptionRequest,
    whisper_cli: Option<&Path>,
    ffmpeg: &Path,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(&str, u8),
) -> Result<Vec<SubtitleCue>, String> {
    let whisper_cli = whisper_cli.ok_or_else(|| WHISPER_CLI_MISSING.to_string())?;
    let plan = plan_audio(
        request.project,
        request.timeline,
        request.scope,
        request.media_base,
    )?;
    let wav_path = std::env::temp_dir().join(format!(
        "strandcut-captions-{}-{}.wav",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    progress("extract", 0);
    let extracted = extract_wav_with(&plan, &wav_path, ffmpeg, cancel);
    if let Err(message) = extracted {
        let _ = std::fs::remove_file(&wav_path);
        return Err(message);
    }
    progress("extract", 100);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let raw = transcribe_wav(
        whisper_cli,
        request.model_path,
        &wav_path,
        request.language,
        threads,
        cancel,
        &mut |percent| progress("recognize", percent),
    );
    let _ = std::fs::remove_file(&wav_path);
    let raw = raw?;
    if raw.is_empty() {
        return Err(
            "no speech recognized (silent audio, or try a larger model / explicit language)"
                .to_string(),
        );
    }
    Ok(segment_cues(&raw))
}

/// Read a whole file (test helper kept here so integration
/// tests share the WAV duration probe).
pub fn wav_duration_secs(path: &Path) -> Option<f64> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 44];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"RIFF" {
        return None;
    }
    let byte_rate = u32::from_le_bytes(header[28..32].try_into().ok()?) as f64;
    let data_len = std::fs::metadata(path).ok()?.len().saturating_sub(44) as f64;
    if byte_rate > 0.0 {
        Some(data_len / byte_rate)
    } else {
        None
    }
}

#[cfg(test)]
mod captions_tests;

#[cfg(test)]
mod coverage2_tests {
    use super::*;

    #[test]
    fn segment_cues_single_char_over_long_duration() {
        // Duration alone forces a split attempt, but a
        // one-character cue has no usable split point: it
        // stays one cue spanning the whole range.
        let cues = segment_cues(&[SubtitleCue {
            start_secs: 2.0,
            end_secs: 102.0,
            text: "x".to_string(),
        }]);
        assert_eq!(cues.len(), 1);
        assert_eq!((cues[0].start_secs, cues[0].end_secs), (2.0, 102.0));
        assert_eq!(cues[0].text, "x");
    }

    #[test]
    fn wav_duration_probe_rejects_non_riff_and_zero_byte_rate() {
        use crate::test_support::temp_dir;
        let dir = temp_dir("wav-duration-bad");
        let not_riff = dir.join("not-riff.wav");
        std::fs::write(&not_riff, vec![b'x'; 100]).unwrap();
        assert_eq!(wav_duration_secs(&not_riff), None);
        // RIFF header with a zero byte rate cannot yield a
        // duration (no division by zero).
        let mut header = vec![0u8; 100];
        header[0..4].copy_from_slice(b"RIFF");
        let zero_rate = dir.join("zero-rate.wav");
        std::fs::write(&zero_rate, &header).unwrap();
        assert_eq!(wav_duration_secs(&zero_rate), None);
        // Positive byte rate: (file_len - 44) / byte_rate.
        header[28..32].copy_from_slice(&28u32.to_le_bytes());
        let rated = dir.join("rated.wav");
        std::fs::write(&rated, &header).unwrap();
        assert_eq!(wav_duration_secs(&rated), Some(2.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn transcribe_failure_tail_keeps_only_last_lines() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("transcribe-tail");
        // Twelve stderr lines, then a pause so the drain
        // loop (not the final drain) processes them, then
        // failure: the error tail is capped at 8 lines.
        let fake = write_script(
            &dir,
            "whisper-fail",
            "i=1; while [ $i -le 12 ]; do printf 'err-%02d\\n' $i >&2; i=$((i+1)); done; sleep 0.5; exit 1",
        );
        let cancel = AtomicBool::new(false);
        let err = transcribe_wav(
            &fake,
            &dir.join("model.bin"),
            &dir.join("voice.wav"),
            CaptionLanguage::Auto,
            1,
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("err-12"), "{err}");
        assert!(err.contains("err-05"), "{err}");
        assert!(!err.contains("err-04"), "tail capped: {err}");
        assert!(!err.contains("err-01"), "tail capped: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn transcribe_delivers_every_progress_line_of_chatty_child() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("transcribe-chatty");
        let fake = write_script(
            &dir,
            "whisper-chatty",
            "awk 'BEGIN { for (i = 0; i < 20000; i++) print \"whisper_print_progress_callback: progress = 42%\" > \"/dev/stderr\" }'",
        );
        let cancel = AtomicBool::new(false);
        for _ in 0..3 {
            let mut count = 0usize;
            // No SRT is produced, so this errors after the
            // child exits; every progress line must still
            // have been delivered first.
            let err = transcribe_wav(
                &fake,
                &dir.join("model.bin"),
                &dir.join("voice.wav"),
                CaptionLanguage::Auto,
                1,
                &cancel,
                &mut |percent| {
                    assert_eq!(percent, 42);
                    count += 1;
                },
            )
            .unwrap_err();
            assert!(err.contains("produced no SRT output"), "{err}");
            assert_eq!(count, 20000);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn transcribe_progress_panic_does_not_deadlock_drain() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("transcribe-panic");
        let fake = write_script(
            &dir,
            "whisper-panic",
            "echo 'whisper_print_progress_callback: progress = 10%' >&2; sleep 0.3; echo 'whisper_print_progress_callback: progress = 20%' >&2; sleep 0.3; echo done >&2",
        );
        let cancel = AtomicBool::new(false);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            transcribe_wav(
                &fake,
                &dir.join("model.bin"),
                &dir.join("voice.wav"),
                CaptionLanguage::Auto,
                1,
                &cancel,
                &mut |_| panic!("progress sink exploded"),
            )
        }));
        assert!(result.is_err(), "panic propagates to the caller");
        std::thread::sleep(std::time::Duration::from_millis(900));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
