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
mod tests {
    use super::*;
    use strandcut_core::{MediaItem, MediaKind, Track};

    fn project_with_clips() -> (Project, Timeline) {
        let mut project = Project::new("test");
        project.media.push(MediaItem {
            id: 1,
            path: "voice.mp4".into(),
            kind: MediaKind::Video,
            duration_secs: Some(30.0),
            width: None,
            height: None,
        });
        project.media.push(MediaItem {
            id: 2,
            path: "music.mp3".into(),
            kind: MediaKind::Audio,
            duration_secs: Some(30.0),
            width: None,
            height: None,
        });
        let mut timeline = Timeline::new(10, "Main", 1920, 1080, 30.0);
        let mut track = Track::new(20, "V1");
        let mut clip = Clip::basic(30, ClipKind::Video, 2.0, 4.0);
        clip.media_id = Some(1);
        clip.source_in_secs = 5.0;
        track.clips.push(clip);
        let mut muted = Track::new(21, "Muted");
        muted.muted = true;
        let mut music = Clip::basic(31, ClipKind::Audio, 0.0, 10.0);
        music.media_id = Some(2);
        muted.clips.push(music);
        timeline.tracks = vec![track, muted];
        (project, timeline)
    }

    #[test]
    fn timeline_plan_excludes_muted_and_delays_to_position() {
        let (project, timeline) = project_with_clips();
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        assert_eq!(plan.clip_count, 1);
        assert_eq!(plan.inputs, vec![PathBuf::from("/media/voice.mp4")]);
        assert!(plan
            .filter_complex
            .contains("atrim=start=5.000000:end=9.000000"));
        assert!(plan.filter_complex.contains("adelay=2000:all=1"));
        assert!(plan.filter_complex.contains("aresample=16000"));
    }

    #[test]
    fn clip_scope_includes_muted_clip_and_speed_maps_time() {
        let (mut project, mut timeline) = project_with_clips();
        // 2x speed: 4s timeline consumes 8s of source.
        timeline.tracks[0].clips[0].p1.speed = 2.0;
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Clip(30),
            Path::new("/media"),
        )
        .unwrap();
        assert!(plan
            .filter_complex
            .contains("atrim=start=5.000000:end=13.000000"));
        assert!(plan.filter_complex.contains("atempo=2.000000"));
        // Muted clip explicitly selected still recognizes.
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Clip(31),
            Path::new("/media"),
        )
        .unwrap();
        assert_eq!(plan.clip_count, 1);
        project.media.clear();
        assert!(plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media")
        )
        .is_err());
    }

    #[test]
    fn volume_applied_and_curve_segments() {
        let (project, mut timeline) = project_with_clips();
        timeline.tracks[0].clips[0].p1.volume = 0.5;
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        assert!(plan.filter_complex.contains("volume=0.5000"));
        assert_eq!(plan.inputs.len(), 1);
        // Speed curve -> segmented chains.
        timeline.tracks[0].clips[0].p1.keyframes.speed = vec![
            strandcut_core::Keyframe {
                fraction: 0.0,
                value: 1.0,
                easing: Default::default(),
                bezier: None,
            },
            strandcut_core::Keyframe {
                fraction: 1.0,
                value: 2.0,
                easing: Default::default(),
                bezier: None,
            },
        ];
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        assert_eq!(plan.inputs.len(), 2);
        assert!(plan.filter_complex.contains("amix=inputs=2"));
    }

    #[test]
    fn segmentation_splits_long_chinese_and_english() {
        let cues = vec![SubtitleCue {
            start_secs: 0.0,
            end_secs: 12.0,
            text: "这是一个很长的中文句子，需要被切分成多条字幕才能正常阅读。后面还有第二句话继续说明。".into(),
        }];
        let out = segment_cues(&cues);
        assert!(out.len() >= 2, "{out:?}");
        for cue in &out {
            assert!(
                cue.end_secs - cue.start_secs <= MAX_CUE_SECS + 0.01,
                "{cue:?}"
            );
            assert!(display_width(&cue.text) <= MAX_CUE_WIDTH, "{cue:?}");
        }
        assert_eq!(out.first().unwrap().start_secs, 0.0);
        assert!((out.last().unwrap().end_secs - 12.0).abs() < 0.01);
        // Contiguous, no gaps/overlaps introduced.
        for pair in out.windows(2) {
            assert!((pair[0].end_secs - pair[1].start_secs).abs() < 0.01);
        }

        let cues = vec![SubtitleCue {
            start_secs: 1.0,
            end_secs: 3.0,
            text: "Short cue.".into(),
        }];
        assert_eq!(segment_cues(&cues).len(), 1);
    }

    #[test]
    fn progress_line_parsing() {
        assert_eq!(
            parse_whisper_progress("whisper_print_progress_callback: progress =  42%"),
            Some(42)
        );
        assert_eq!(
            parse_whisper_progress("whisper_init_from_file: loading"),
            None
        );
        assert_eq!(parse_whisper_progress("progress = 0%"), Some(0));
        assert_eq!(parse_whisper_progress("progress = 100%"), Some(100));
        // Out-of-range / digit-less values are not progress.
        assert_eq!(parse_whisper_progress("progress = 101%"), None);
        assert_eq!(parse_whisper_progress("progress = %"), None);
        assert_eq!(parse_whisper_progress("progress = -5%"), None);
    }

    #[test]
    fn language_codes_and_parse() {
        assert_eq!(CaptionLanguage::default(), CaptionLanguage::Auto);
        assert_eq!(CaptionLanguage::Auto.code(), "auto");
        assert_eq!(CaptionLanguage::Zh.code(), "zh");
        assert_eq!(CaptionLanguage::En.code(), "en");
        assert_eq!(
            CaptionLanguage::parse(" AUTO "),
            Some(CaptionLanguage::Auto)
        );
        assert_eq!(CaptionLanguage::parse("zh-cn"), Some(CaptionLanguage::Zh));
        assert_eq!(CaptionLanguage::parse("Chinese"), Some(CaptionLanguage::Zh));
        assert_eq!(CaptionLanguage::parse("english"), Some(CaptionLanguage::En));
        assert_eq!(CaptionLanguage::parse("fr"), None);
        assert_eq!(CaptionLanguage::parse(""), None);
    }

    #[test]
    fn atempo_chain_extremes() {
        assert_eq!(atempo_chain(1.0), "atempo=1.000000");
        assert_eq!(atempo_chain(2.0), "atempo=2.000000");
        assert_eq!(atempo_chain(4.0), "atempo=2.0,atempo=2.000000");
        assert_eq!(atempo_chain(3.0), "atempo=2.0,atempo=1.500000");
        assert_eq!(atempo_chain(0.5), "atempo=0.500000");
        assert_eq!(atempo_chain(0.25), "atempo=0.5,atempo=0.500000");
        assert_eq!(atempo_chain(0.4), "atempo=0.5,atempo=0.800000");
    }

    #[test]
    fn plan_exclusions_and_errors() {
        let (mut project, mut timeline) = project_with_clips();
        // Hidden track excluded like muted; title/image/
        // subtitle clips and clips without media excluded.
        timeline.tracks[0].visible = false;
        let mut extra = Track::new(22, "Extra");
        for (id, kind) in [
            (40, ClipKind::Text),
            (41, ClipKind::Image),
            (42, ClipKind::Subtitle),
            (43, ClipKind::Audio), // no media_id
        ] {
            extra.clips.push(Clip::basic(id, kind, 0.0, 2.0));
        }
        timeline.tracks.push(extra);
        let err = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap_err();
        assert!(err.contains("no audible clips"), "{err}");

        // Clip scope: unknown id and non-audio clip errors.
        let err = plan_audio(
            &project,
            &timeline,
            CaptionScope::Clip(999),
            Path::new("/media"),
        )
        .unwrap_err();
        assert!(!err.is_empty());
        let err = plan_audio(
            &project,
            &timeline,
            CaptionScope::Clip(40),
            Path::new("/media"),
        )
        .unwrap_err();
        assert!(err.contains("no audio to recognize"), "{err}");
        // Media item deleted after clip creation.
        project.media.retain(|item| item.id != 1);
        let err = plan_audio(
            &project,
            &timeline,
            CaptionScope::Clip(30),
            Path::new("/media"),
        )
        .unwrap_err();
        assert!(err.contains("no audio to recognize"), "{err}");
    }

    #[test]
    fn plan_absolute_path_volume_keyframes_and_duration_floor() {
        let (mut project, mut timeline) = project_with_clips();
        project.media[0].path = "/elsewhere/voice.mp4".into();
        timeline.tracks.truncate(1);
        timeline.tracks[0].clips[0].duration_secs = 0.05;
        timeline.tracks[0].clips[0].start_secs = 0.0;
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        // Absolute stored path ignores the media base.
        assert_eq!(plan.inputs, vec![PathBuf::from("/elsewhere/voice.mp4")]);
        // Duration padded to the 0.1s floor.
        assert_eq!(plan.duration_secs, 0.1);

        // Volume keyframes segment the clip like a speed
        // curve; volume clamps to 2.0.
        timeline.tracks[0].clips[0].duration_secs = 6.0;
        timeline.tracks[0].clips[0].p1.keyframes.volume = vec![
            strandcut_core::Keyframe {
                fraction: 0.0,
                value: 3.0,
                easing: Default::default(),
                bezier: None,
            },
            strandcut_core::Keyframe {
                fraction: 1.0,
                value: 3.0,
                easing: Default::default(),
                bezier: None,
            },
        ];
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        assert_eq!(plan.inputs.len(), 3);
        assert!(plan.filter_complex.contains("amix=inputs=3:normalize=0"));
        assert!(
            plan.filter_complex.contains("volume=2.0000"),
            "{}",
            plan.filter_complex
        );
        assert_eq!(plan.duration_secs, 6.0);
    }

    #[test]
    fn plan_multiple_clips_mix() {
        let (project, mut timeline) = project_with_clips();
        timeline.tracks[1].muted = false;
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        assert_eq!(plan.clip_count, 2);
        assert_eq!(plan.inputs.len(), 2);
        assert!(plan.filter_complex.contains("[seg0][seg1]amix=inputs=2"));
        assert_eq!(plan.duration_secs, 10.0);
    }

    #[test]
    fn segmentation_edge_cases() {
        // Empty / whitespace cues dropped, inner whitespace
        // normalized, very short cue extended to MIN_CUE_SECS.
        let cues = vec![
            SubtitleCue {
                start_secs: 0.0,
                end_secs: 1.0,
                text: "   ".into(),
            },
            SubtitleCue {
                start_secs: 1.0,
                end_secs: 1.2,
                text: "  hello\n  world ".into(),
            },
        ];
        let out = segment_cues(&cues);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "hello world");
        assert!((out[0].end_secs - 1.6).abs() < 1e-9);
        assert!(segment_cues(&[]).is_empty());

        // Long English: splits at sentence punctuation and
        // keeps every piece within the width/duration caps.
        let text = "This is the first sentence of a rather long passage. \
                    Here comes the second sentence with more words in it. \
                    And finally a third sentence to push it over the limit.";
        let out = segment_cues(&[SubtitleCue {
            start_secs: 0.0,
            end_secs: 15.0,
            text: text.into(),
        }]);
        assert!(out.len() >= 3, "{out:?}");
        for cue in &out {
            assert!(display_width(&cue.text) <= MAX_CUE_WIDTH, "{cue:?}");
            assert!(
                cue.end_secs - cue.start_secs <= MAX_CUE_SECS + 0.01,
                "{cue:?}"
            );
        }
        // No words lost.
        let joined = out
            .iter()
            .map(|cue| cue.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            joined,
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        );

        // One huge unbroken word: hard character cut.
        let out = segment_cues(&[SubtitleCue {
            start_secs: 0.0,
            end_secs: 4.0,
            text: "x".repeat(100),
        }]);
        assert!(out.len() >= 3, "{out:?}");
        assert_eq!(out.iter().map(|cue| cue.text.len()).sum::<usize>(), 100);

        // Display width: CJK counts double.
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("中文a"), 5);
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn whisper_discovery_order() {
        use crate::test_support::temp_dir;
        let root = temp_dir("whisper-discovery");
        let exe_dir = root.join("exe");
        let path_dir = root.join("pathbin");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();
        let name = if cfg!(windows) {
            "whisper-cli.exe"
        } else {
            "whisper-cli"
        };
        let path_var = std::env::join_paths([&path_dir]).unwrap();
        let find = |env: Option<&Path>| {
            find_whisper_cli_in(env, Some(&exe_dir), Some(path_var.as_os_str()))
        };
        assert_eq!(find(None), None);
        std::fs::write(path_dir.join(name), b"fake").unwrap();
        assert_eq!(find(None), Some(path_dir.join(name)));
        std::fs::write(exe_dir.join(name), b"fake").unwrap();
        assert_eq!(find(None), Some(exe_dir.join(name)));
        // Env wins when it points at a real file; a stale
        // env path falls through to the other locations.
        let env_cli = root.join("my-whisper");
        std::fs::write(&env_cli, b"fake").unwrap();
        assert_eq!(find(Some(&env_cli)), Some(env_cli));
        assert_eq!(find(Some(&root.join("gone"))), Some(exe_dir.join(name)));
        assert_eq!(find_whisper_cli_in(None, None, None), None);
        // ffmpeg binary env override vs PATH default.
        assert_eq!(ffmpeg_binary_from(None), PathBuf::from("ffmpeg"));
        assert_eq!(
            ffmpeg_binary_from(Some("/opt/ff/bin/ffmpeg".into())),
            PathBuf::from("/opt/ff/bin/ffmpeg")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wav_duration_probe() {
        use crate::test_support::{temp_dir, wav_bytes};
        let dir = temp_dir("wav-duration");
        let path = dir.join("a.wav");
        // 16 kHz mono 16-bit, 1s of data.
        std::fs::write(&path, wav_bytes(16_000, 1, 16, 32_000)).unwrap();
        assert!((wav_duration_secs(&path).unwrap() - 1.0).abs() < 1e-9);
        // Non-RIFF, truncated, missing, zero byte rate.
        std::fs::write(&path, b"NOPE not a wav, but long enough to read..").unwrap();
        assert_eq!(wav_duration_secs(&path), None);
        std::fs::write(&path, b"RIFF").unwrap();
        assert_eq!(wav_duration_secs(&path), None);
        assert_eq!(wav_duration_secs(&dir.join("gone.wav")), None);
        let mut bytes = wav_bytes(16_000, 1, 16, 32_000);
        bytes[28..32].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(wav_duration_secs(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn transcribe_with_fake_whisper() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("transcribe");
        let wav = dir.join("audio.wav");
        std::fs::write(&wav, b"fake wav").unwrap();
        let model = dir.join("model.bin");
        let args_file = dir.join("args.txt");
        let whisper = write_script(
            &dir,
            "whisper-cli",
            &format!(
                "echo \"$@\" > {}\n\
                 echo 'whisper_print_progress_callback: progress =  50%' >&2\n\
                 out=''; prev=''\n\
                 for a in \"$@\"; do if [ \"$prev\" = '-of' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n\
                 printf '1\\n00:00:00,500 --> 00:00:02,000\\nHello world\\n\\n2\\n00:00:02,500 --> 00:00:04,000\\nSecond cue\\n' > \"$out.srt\"\n\
                 echo 'whisper_print_progress_callback: progress = 100%' >&2",
                args_file.display()
            ),
        );
        let cancel = AtomicBool::new(false);
        let mut progress = Vec::new();
        let cues = transcribe_wav(
            &whisper,
            &model,
            &wav,
            CaptionLanguage::Zh,
            4,
            &cancel,
            &mut |percent| progress.push(percent),
        )
        .unwrap();
        assert_eq!(cues.len(), 2, "{cues:?}");
        assert_eq!(cues[0].text, "Hello world");
        assert!((cues[0].start_secs - 0.5).abs() < 1e-9);
        assert!((cues[1].end_secs - 4.0).abs() < 1e-9);
        assert_eq!(progress, vec![50, 100]);
        // Engine invocation carries model/language/threads/SRT.
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains(&format!("-m {}", model.display())), "{args}");
        assert!(args.contains("-l zh"), "{args}");
        assert!(args.contains("-t 4"), "{args}");
        assert!(args.contains("-osrt"), "{args}");
        // The intermediate SRT is cleaned up.
        assert!(!wav.with_extension("whisper.srt").exists());

        // Failing engine: stderr tail surfaces.
        let failing = write_script(
            &dir,
            "whisper-fail",
            "echo 'error: failed to load model' >&2; exit 1",
        );
        let err = transcribe_wav(
            &failing,
            &model,
            &wav,
            CaptionLanguage::Auto,
            1,
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("whisper-cli recognition failed"), "{err}");
        assert!(err.contains("failed to load model"), "{err}");

        // Exit 0 but no SRT written: explicit error.
        let silent = write_script(&dir, "whisper-silent", "exit 0");
        let err = transcribe_wav(
            &silent,
            &model,
            &wav,
            CaptionLanguage::En,
            0,
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("produced no SRT output"), "{err}");

        // Cancel kills a hung engine; missing binary spawns error.
        let slow = write_script(&dir, "whisper-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = transcribe_wav(
            &slow,
            &model,
            &wav,
            CaptionLanguage::Auto,
            1,
            &cancelled,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "whisper-cli recognition cancelled");
        let err = transcribe_wav(
            &dir.join("no-whisper"),
            &model,
            &wav,
            CaptionLanguage::Auto,
            1,
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.contains("cannot start whisper-cli recognition"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_wav_real_ffmpeg() {
        use crate::test_support::{ffmpeg_available, make_wav, temp_dir};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("extract");
        let source = make_wav(&dir, "voice.wav", 44_100, 3.0);
        let plan = AudioPlan {
            inputs: vec![source],
            filter_complex: "[0:a]atrim=start=0.000000:end=2.000000,asetpts=PTS-STARTPTS,\
                 aresample=16000,atempo=1.000000,volume=1.0000,adelay=500:all=1[seg0];\
                 [seg0]anull[mix]"
                .into(),
            duration_secs: 2.5,
            clip_count: 1,
        };
        let output = dir.join("out.wav");
        let cancel = AtomicBool::new(false);
        extract_wav_with(&plan, &output, Path::new("ffmpeg"), &cancel).unwrap();
        let duration = wav_duration_secs(&output).unwrap();
        assert!((duration - 2.5).abs() < 0.05, "duration {duration}");
        // Missing input media: ffmpeg failure is explicit.
        let bad_plan = AudioPlan {
            inputs: vec![dir.join("gone.wav")],
            ..plan.clone()
        };
        let err = extract_wav_with(&bad_plan, &output, Path::new("ffmpeg"), &cancel).unwrap_err();
        assert!(err.contains("ffmpeg audio extraction failed"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn extract_wav_fake_ffmpeg_failures() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("extract-fake");
        let plan = AudioPlan {
            inputs: vec![dir.join("in.wav")],
            filter_complex: "[0:a]anull[mix]".into(),
            duration_secs: 1.0,
            clip_count: 1,
        };
        let cancel = AtomicBool::new(false);
        let failing = write_script(&dir, "ffmpeg-fail", "echo 'bad filter' >&2; exit 1");
        let err = extract_wav_with(&plan, &dir.join("o.wav"), &failing, &cancel).unwrap_err();
        assert!(err.contains("bad filter"), "{err}");
        let slow = write_script(&dir, "ffmpeg-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = extract_wav_with(&plan, &dir.join("o.wav"), &slow, &cancelled).unwrap_err();
        assert_eq!(err, "ffmpeg audio extraction cancelled");
        let err = extract_wav_with(&plan, &dir.join("o.wav"), &dir.join("no-ffmpeg"), &cancel)
            .unwrap_err();
        assert!(
            err.contains("cannot start ffmpeg audio extraction"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn generate_captions_end_to_end_fake_whisper() {
        use crate::test_support::{ffmpeg_available, make_wav, temp_dir, write_script};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("generate");
        make_wav(&dir, "voice.wav", 44_100, 3.0);
        let mut project = Project::new("test");
        project.media.push(MediaItem {
            id: 1,
            path: "voice.wav".into(),
            kind: MediaKind::Audio,
            duration_secs: Some(3.0),
            width: None,
            height: None,
        });
        let mut timeline = Timeline::new(10, "Main", 1920, 1080, 30.0);
        let mut track = Track::new(20, "A1");
        let mut clip = Clip::basic(30, ClipKind::Audio, 0.0, 3.0);
        clip.media_id = Some(1);
        track.clips.push(clip);
        timeline.tracks = vec![track];
        let model = dir.join("model.bin");
        let request = CaptionRequest {
            project: &project,
            timeline: &timeline,
            scope: CaptionScope::Timeline,
            media_base: &dir,
            model_path: &model,
            language: CaptionLanguage::En,
        };
        let cancel = AtomicBool::new(false);

        // Missing engine is reported before any extraction.
        let err =
            generate_captions_with(&request, None, Path::new("ffmpeg"), &cancel, &mut |_, _| {})
                .unwrap_err();
        assert_eq!(err, WHISPER_CLI_MISSING);

        // Full pipeline: real ffmpeg extraction, fake
        // whisper recognition, segmentation.
        let whisper = write_script(
            &dir,
            "whisper-cli",
            "echo 'whisper_print_progress_callback: progress =  80%' >&2\n\
             out=''; prev=''\n\
             for a in \"$@\"; do if [ \"$prev\" = '-of' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n\
             printf '1\\n00:00:00,250 --> 00:00:01,750\\nRecognized speech here\\n' > \"$out.srt\"",
        );
        let mut phases = Vec::new();
        let cues = generate_captions_with(
            &request,
            Some(&whisper),
            Path::new("ffmpeg"),
            &cancel,
            &mut |phase, percent| phases.push((phase.to_string(), percent)),
        )
        .unwrap();
        assert_eq!(cues.len(), 1, "{cues:?}");
        assert_eq!(cues[0].text, "Recognized speech here");
        assert!((cues[0].start_secs - 0.25).abs() < 1e-9);
        assert_eq!(phases.first().unwrap(), &("extract".to_string(), 0));
        assert!(phases.contains(&("extract".to_string(), 100)));
        assert!(phases.contains(&("recognize".to_string(), 80)));

        // Empty recognition is an explicit error, not an
        // empty subtitle track.
        let empty = write_script(
            &dir,
            "whisper-empty",
            "out=''; prev=''\n\
             for a in \"$@\"; do if [ \"$prev\" = '-of' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n\
             : > \"$out.srt\"",
        );
        let err = generate_captions_with(
            &request,
            Some(&empty),
            Path::new("ffmpeg"),
            &cancel,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(err.contains("no speech recognized"), "{err}");

        // Extraction failure (media file gone) propagates.
        std::fs::remove_file(dir.join("voice.wav")).unwrap();
        let err = generate_captions_with(
            &request,
            Some(&whisper),
            Path::new("ffmpeg"),
            &cancel,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(err.contains("ffmpeg audio extraction failed"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn public_wrappers_and_zero_duration_clip() {
        use crate::test_support::{ffmpeg_available, make_wav, temp_dir};
        // Discovery wrappers read the real env/exe/PATH:
        // whatever they return must be consistent.
        if let Some(cli) = find_whisper_cli() {
            assert!(cli.is_file(), "{cli:?}");
        }
        assert!(!ffmpeg_binary().as_os_str().is_empty());
        // Zero-duration clip: single segment, speed falls
        // back to 1.0 instead of dividing by zero.
        let (project, mut timeline) = project_with_clips();
        timeline.tracks.truncate(1);
        timeline.tracks[0].clips[0].duration_secs = 0.0;
        let plan = plan_audio(
            &project,
            &timeline,
            CaptionScope::Timeline,
            Path::new("/media"),
        )
        .unwrap();
        assert!(plan.filter_complex.contains("atempo=1.000000"));
        if !ffmpeg_available() {
            return;
        }
        // extract_wav public entry (ffmpeg from env/PATH).
        let dir = temp_dir("public-extract");
        let source = make_wav(&dir, "voice.wav", 44_100, 1.0);
        let plan = AudioPlan {
            inputs: vec![source],
            filter_complex: "[0:a]aresample=16000[seg0];[seg0]anull[mix]".into(),
            duration_secs: 1.0,
            clip_count: 1,
        };
        let cancel = AtomicBool::new(false);
        let output = dir.join("out.wav");
        extract_wav(&plan, &output, &cancel).unwrap();
        assert!(wav_duration_secs(&output).unwrap() > 0.9);
        // generate_captions public entry: with no whisper
        // installed this is WHISPER_CLI_MISSING; with one
        // installed the fake model path fails recognition.
        // Either way an explicit error, never empty cues.
        let mut project = Project::new("test");
        project.media.push(MediaItem {
            id: 1,
            path: "voice.wav".into(),
            kind: MediaKind::Audio,
            duration_secs: Some(1.0),
            width: None,
            height: None,
        });
        let mut timeline = Timeline::new(10, "Main", 1920, 1080, 30.0);
        let mut track = Track::new(20, "A1");
        let mut clip = Clip::basic(30, ClipKind::Audio, 0.0, 1.0);
        clip.media_id = Some(1);
        track.clips.push(clip);
        timeline.tracks = vec![track];
        let request = CaptionRequest {
            project: &project,
            timeline: &timeline,
            scope: CaptionScope::Timeline,
            media_base: &dir,
            model_path: &dir.join("no-model.bin"),
            language: CaptionLanguage::Auto,
        };
        let err = generate_captions(&request, &cancel, &mut |_, _| {}).unwrap_err();
        assert!(!err.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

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
