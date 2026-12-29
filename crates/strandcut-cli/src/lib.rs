//! `strandcut` command-line entry point.
//!
//! P0 skeleton: enough CLI to prove the core/media/export loop without
//! a GUI (`new` -> hand-edit or future GUI -> `export`, plus `probe`
//! and `info`). The Windows GUI shell will sit on the same crates;
//! a JSON-RPC `api`/`serve` mode is P1 (spec section 7).

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use strandcut_core::{
    load_project, save_project_atomic, ExportCodec, ExportEncoder, ExportResolution, Project,
    SubtitleExportMode, PROJECT_FILE_EXTENSION,
};
#[cfg_attr(feature = "libav", allow(unused_imports))]
use strandcut_export::{run_export, ExportSettings};

const USAGE: &str = "\
Strandcut — open-source video editor (P0 skeleton)

USAGE:
    strandcut new <project.strandcut.json> [name]
    strandcut info <project.strandcut.json>
    strandcut probe <media-file>
    strandcut captions <project.strandcut.json> [--model tiny|base|small|large-v3-turbo]
        [--language auto|zh|en] [--clip <clip-id>] [--download]
        [--srt <output.srt>] [--srt-only]
    strandcut models [list|download <id>|delete <id>]
    strandcut tts \"<text>\" <output.wav> [--voice <sid>] [--speed 0.5..2] [--download]
    strandcut denoise <input> <output.wav> [--strength 0..100] [--download]
    strandcut separate <input> <vocals.wav> <accompaniment.wav>
        [--tier spleeter|uvr] [--download]
    strandcut matte <input> <output.png|output.webm>
        [--quality fast|balanced|quality] [--start <s>] [--duration <s>]
        [--fps <n>] [--download]
    strandcut upscale <input> <output.png|output.mp4>
        [--scale 2|4] [--start <s>] [--duration <s>] [--fps <n>] [--download]
    strandcut stabilize <input> <output.mp4>
        [--strength 0..100] [--mode crop|black] [--start <s>]
        [--duration <s>] [--fps <n>]
    strandcut export <project.strandcut.json> <output.mp4> [--no-audio]
        [--resolution canvas|720p|1080p|4k] [--fps <n>|canvas]
        [--crf 12..32] [--encoder software|nvenc|qsv|amf]
        [--codec h264|hevc|av1] [--subtitles burn|embed|both|none]
        [--audio-bitrate <kbps>]
    strandcut mcp [project.strandcut.json]
    strandcut diagnostics [output.txt]
    strandcut --help
    strandcut --version

`strandcut mcp` runs a Model Context Protocol server on
stdio (JSON-RPC 2.0) so an AI client can drive editing:
project/media/timeline tools, export, undo/redo and the
local-AI pipelines. stdout is protocol-only. The optional
argument opens an existing project as the session project.
See docs/mcp.md.

Export flags override the export settings stored in the project
file (the same preferences the GUI export panel edits). Hardware
encoders need the libav build; the default build rejects them
explicitly instead of silently substituting software. Software
codecs: h264=libx264, hevc=libx265 (hvc1 tag), av1=libsvtav1
(CRF slider is H.264 scale, AV1 maps +12); a missing encoder
fails explicitly. Subtitles default to burn-in.

Auto captions run locally with whisper.cpp (whisper-cli beside
the executable, on PATH, or STRANDCUT_WHISPER_CLI). Models are
never bundled: `captions --download` (or `models download`)
fetches the chosen tier from the official Hugging Face host
into the per-user data directory, SHA-256 verified. Without
--download a missing model is an explicit error. Generated
cues are added to the project's Subtitles track (overlapping
existing cues skipped) and the project is saved, unless
--srt-only is given.

Local AI tools: tts (Kokoro, Chinese+English voices),
denoise (DPDFNet) and separate (vocals/accompaniment;
spleeter = fast 39 MB model, uvr = high-quality 67 MB
MDX-Net, slow) run through sherpa-onnx binaries
(sherpa-onnx-offline-tts / -denoiser /
-source-separation beside the executable,
on PATH, or STRANDCUT_SHERPA_DIR); matte (MODNet) and
upscale (Real-ESRGAN) load ONNX Runtime dynamically
(libonnxruntime beside the executable or
STRANDCUT_ONNXRUNTIME); stabilize uses FFmpeg's vidstab
two-pass filters (needs a GPL FFmpeg build with
libvidstab, e.g. BtbN win64-gpl). Models are
user-downloaded with --download, SHA-256 verified, never
bundled. See docs/ai.md.
";

/// Process entry: panic hook + exit-code mapping. Kept in the lib so
/// the whole command surface is testable in-process (coverage spec:
/// only the thin `main.rs` shim is excluded, not the CLI logic).
pub fn main_entry() -> ExitCode {
    strandcut_core::diag::install_panic_hook();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("--help") | Some("-h") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some("--version") | Some("-V") => {
            println!("strandcut {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("mcp") => {
            // Subcommand (not a --flag) to match the rest of
            // the CLI; stdout becomes protocol-only here.
            let project = args.get(1).map(Path::new);
            if args.len() > 2 {
                return Err("usage: strandcut mcp [project.strandcut.json]".into());
            }
            strandcut_mcp::serve_stdio(project)
        }
        Some("diagnostics") => {
            // User-exportable diagnostics: versions/platform/log tail.
            // No media or project contents (docs/privacy.md).
            let report = strandcut_core::diag::diagnostics_report(&[(
                "libav",
                if cfg!(feature = "libav") { "on" } else { "off" },
            )]);
            match args.get(1) {
                Some(path) => {
                    std::fs::write(path, &report).map_err(|e| e.to_string())?;
                    println!("diagnostics written to {path}");
                }
                None => print!("{report}"),
            }
            Ok(())
        }
        Some("new") => {
            let path = args.get(1).ok_or("usage: strandcut new <project> [name]")?;
            let name = args.get(2).map(String::as_str).unwrap_or("Untitled");
            let project = Project::new(name);
            save_project_atomic(&project, Path::new(path)).map_err(|e| e.to_string())?;
            println!("created {path} (project file extension: .{PROJECT_FILE_EXTENSION})");
            Ok(())
        }
        Some("info") => {
            let path = args.get(1).ok_or("usage: strandcut info <project>")?;
            let project = load_project(Path::new(path)).map_err(|e| e.to_string())?;
            println!(
                "project: {} (format v{})",
                project.name, project.format_version
            );
            println!("media items: {}", project.media.len());
            for timeline in &project.timelines {
                let clips: usize = timeline.tracks.iter().map(|t| t.clips.len()).sum();
                println!(
                    "timeline {} '{}' {}x{} @ {}fps, {} track(s), {} clip(s), {:.3}s",
                    timeline.id,
                    timeline.name,
                    timeline.width,
                    timeline.height,
                    timeline.fps,
                    timeline.tracks.len(),
                    clips,
                    timeline.duration_secs()
                );
            }
            Ok(())
        }
        Some("probe") => {
            let path = args.get(1).ok_or("usage: strandcut probe <media-file>")?;
            let info = strandcut_media::probe_file(Path::new(path)).map_err(|e| e.to_string())?;
            println!("kind: {:?}", info.kind);
            if let Some(d) = info.duration_secs {
                println!("duration: {d:.3}s");
            }
            if let (Some(w), Some(h)) = (info.width, info.height) {
                println!("size: {w}x{h}");
            }
            if let Some(fps) = info.fps {
                println!("fps: {fps:.3}");
            }
            println!("video: {}, audio: {}", info.has_video, info.has_audio);
            Ok(())
        }
        Some("export") => {
            let project_path = args
                .get(1)
                .ok_or("usage: strandcut export <project> <output.mp4> [--no-audio]")?;
            let output = args
                .get(2)
                .ok_or("usage: strandcut export <project> <output.mp4> [--no-audio]")?;
            let project = load_project(Path::new(project_path)).map_err(|e| e.to_string())?;
            // Start from the project's stored export preferences
            // (GUI panel), apply CLI flag overrides.
            let mut prefs = project.export_settings.clone();
            let mut rest = args.iter().skip(3);
            while let Some(flag) = rest.next() {
                let mut value = |name: &str| -> Result<&String, String> {
                    rest.next()
                        .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
                };
                match flag.as_str() {
                    "--no-audio" => {}
                    "--resolution" => {
                        prefs.resolution = match value("--resolution")?.as_str() {
                            "canvas" => ExportResolution::Canvas,
                            "720p" => ExportResolution::P720,
                            "1080p" => ExportResolution::P1080,
                            "4k" => ExportResolution::P2160,
                            other => {
                                return Err(format!(
                                    "unknown --resolution '{other}' (canvas|720p|1080p|4k)"
                                ))
                            }
                        };
                    }
                    "--fps" => {
                        let v = value("--fps")?;
                        prefs.fps = if v == "canvas" {
                            None
                        } else {
                            Some(
                                v.parse::<f64>()
                                    .map_err(|_| format!("--fps '{v}' is not a number"))?,
                            )
                        };
                    }
                    "--crf" => {
                        let v = value("--crf")?;
                        prefs.crf = v
                            .parse::<u8>()
                            .map_err(|_| format!("--crf '{v}' is not a whole number"))?;
                    }
                    "--encoder" => {
                        prefs.encoder = match value("--encoder")?.as_str() {
                            "software" => ExportEncoder::Software,
                            "nvenc" => ExportEncoder::Nvenc,
                            "qsv" => ExportEncoder::QuickSync,
                            "amf" => ExportEncoder::Amf,
                            other => {
                                return Err(format!(
                                    "unknown --encoder '{other}' (software|nvenc|qsv|amf)"
                                ))
                            }
                        };
                    }
                    "--codec" => {
                        prefs.codec = match value("--codec")?.as_str() {
                            "h264" => ExportCodec::H264,
                            "hevc" | "h265" => ExportCodec::Hevc,
                            "av1" => ExportCodec::Av1,
                            other => {
                                return Err(format!("unknown --codec '{other}' (h264|hevc|av1)"))
                            }
                        };
                    }
                    "--subtitles" => {
                        prefs.subtitles = match value("--subtitles")?.as_str() {
                            "burn" => SubtitleExportMode::Burn,
                            "embed" => SubtitleExportMode::Embed,
                            "both" => SubtitleExportMode::Both,
                            "none" => SubtitleExportMode::None,
                            other => {
                                return Err(format!(
                                    "unknown --subtitles '{other}' (burn|embed|both|none)"
                                ))
                            }
                        };
                    }
                    "--audio-bitrate" => {
                        let v = value("--audio-bitrate")?;
                        prefs.audio_bitrate_kbps = v
                            .parse::<u32>()
                            .map_err(|_| format!("--audio-bitrate '{v}' is not a whole number"))?;
                    }
                    other => return Err(format!("unknown export flag '{other}'\n\n{USAGE}")),
                }
            }
            prefs.validate().map_err(|e| e.to_string())?;
            let canvas = project
                .active_timeline()
                .map(|t| (t.width, t.height, t.fps))
                .unwrap_or((1920, 1080, 30.0));
            let settings = ExportSettings {
                include_audio: !args.iter().any(|a| a == "--no-audio"),
                ..ExportSettings::from_preferences(&prefs, canvas)
            };
            let timeline_id = project
                .active_timeline_id
                .ok_or("project has no active timeline")?;
            let media_base: PathBuf = Path::new(project_path)
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."));
            #[cfg(feature = "libav")]
            {
                // Multi-track frame-by-frame export with progress.
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let mut last_pct = -1i32;
                strandcut_export::run_export_libav(
                    &project,
                    timeline_id,
                    &media_base,
                    Path::new(output),
                    &settings,
                    &mut |fraction| {
                        let pct = (fraction * 100.0) as i32;
                        if pct != last_pct {
                            last_pct = pct;
                            eprint!("\rexporting {pct}%");
                        }
                    },
                    &cancel,
                )
                .map_err(|e| e.to_string())?;
                eprintln!();
            }
            #[cfg(not(feature = "libav"))]
            run_export(
                &project,
                timeline_id,
                &media_base,
                Path::new(output),
                &settings,
            )
            .map_err(|e| e.to_string())?;
            println!("exported {output}");
            Ok(())
        }
        Some("captions") => captions_command(&args[1..]),
        Some("models") => models_command(&args[1..]),
        Some("tts") => tts_command(&args[1..]),
        Some("denoise") => denoise_command(&args[1..]),
        Some("separate") => separate_command(&args[1..]),
        Some("matte") => matte_command(&args[1..]),
        Some("upscale") => upscale_command(&args[1..]),
        Some("stabilize") => stabilize_command(&args[1..]),
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}

/// `strandcut models [list|download <id>|delete <id>]`
fn models_command(args: &[String]) -> Result<(), String> {
    let dir = strandcut_ai::models_dir().ok_or("no per-user data directory")?;
    match args.first().map(String::as_str) {
        None | Some("list") => {
            println!("models dir: {}", dir.display());
            for model in &strandcut_ai::SPEECH_MODELS {
                let status = match strandcut_ai::model_status(&dir, model) {
                    strandcut_ai::ModelStatus::Ready => "downloaded",
                    strandcut_ai::ModelStatus::Missing => "not downloaded",
                    strandcut_ai::ModelStatus::Corrupt { .. } => "corrupt (re-download)",
                };
                println!(
                    "{:<16} {:<18} {:>8}  {}",
                    model.id,
                    model.label,
                    model.size_label(),
                    status
                );
            }
            for model in &strandcut_ai::AI_MODELS {
                let status = match strandcut_ai::ai_model_status(&dir, model) {
                    strandcut_ai::ModelStatus::Ready => "downloaded",
                    strandcut_ai::ModelStatus::Missing => "not downloaded",
                    strandcut_ai::ModelStatus::Corrupt { .. } => "corrupt (re-download)",
                };
                println!(
                    "{:<28} {:<18} {:>8}  {}",
                    model.id,
                    model.label,
                    model.size_label(),
                    status
                );
            }
            match strandcut_ai::find_whisper_cli() {
                Some(path) => println!("whisper-cli: {}", path.display()),
                None => println!(
                    "whisper-cli: NOT FOUND ({})",
                    strandcut_ai::WHISPER_CLI_MISSING
                ),
            }
            for binary in [
                "sherpa-onnx-offline-tts",
                "sherpa-onnx-offline-denoiser",
                strandcut_ai::SEPARATION_BINARY,
            ] {
                match strandcut_ai::find_sherpa_binary(binary) {
                    Some(path) => println!("{binary}: {}", path.display()),
                    None => println!("{binary}: NOT FOUND ({})", strandcut_ai::SHERPA_MISSING),
                }
            }
            if strandcut_ai::vidstab_available() {
                println!("vidstab: available (ffmpeg libvidstab filters)");
            } else {
                println!("vidstab: NOT FOUND ({})", strandcut_ai::VIDSTAB_MISSING);
            }
            match strandcut_ai::find_onnxruntime() {
                Some(path) => println!("onnxruntime: {}", path.display()),
                None => println!(
                    "onnxruntime: NOT FOUND ({})",
                    strandcut_ai::ONNXRUNTIME_MISSING
                ),
            }
            Ok(())
        }
        Some("download") => {
            let id = args
                .get(1)
                .map(String::as_str)
                .unwrap_or(strandcut_ai::DEFAULT_MODEL_ID);
            if let Some(model) = strandcut_ai::speech_model(id) {
                download_with_progress(&dir, model)?;
                println!("downloaded {} ({})", model.id, model.size_label());
                return Ok(());
            }
            let model = strandcut_ai::ai_model(id).ok_or_else(|| {
                format!(
                    "unknown model '{id}' (tiny|base|small|large-v3-turbo|\
                     kokoro-int8-multi-lang-v1_1|dpdfnet-48k|modnet|realesr-general-x4v3|\
                     spleeter-2stems-fp16|uvr-mdx-net-voc-ft)"
                )
            })?;
            ensure_ai_model(model, true)?;
            println!("downloaded {} ({})", model.id, model.size_label());
            Ok(())
        }
        Some("delete") => {
            let id = args.get(1).ok_or("usage: strandcut models delete <id>")?;
            if let Some(model) = strandcut_ai::speech_model(id) {
                strandcut_ai::delete_model(&dir, model)?;
                println!("deleted {}", model.id);
                return Ok(());
            }
            let model =
                strandcut_ai::ai_model(id).ok_or_else(|| format!("unknown model '{id}'"))?;
            strandcut_ai::delete_ai_model(&dir, model)?;
            println!("deleted {}", model.id);
            Ok(())
        }
        Some(other) => Err(format!("unknown models command '{other}'\n\n{USAGE}")),
    }
}

fn download_with_progress(
    dir: &Path,
    model: &strandcut_ai::SpeechModel,
) -> Result<PathBuf, String> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut last_pct = u64::MAX;
    strandcut_ai::download_model(dir, model, &cancel, |phase| match phase {
        strandcut_ai::DownloadPhase::Downloading { received, total } => {
            let pct = (received * 100).checked_div(total).unwrap_or(0);
            if pct != last_pct {
                last_pct = pct;
                eprint!("\rdownloading {} {pct}%", model.file_name);
            }
        }
        strandcut_ai::DownloadPhase::Verifying => {
            eprintln!("\nverifying SHA-256…");
        }
    })
}

/// `strandcut captions <project> [flags]` — same pipeline as
/// the GUI auto-captions panel.
fn captions_command(args: &[String]) -> Result<(), String> {
    let project_path = args
        .first()
        .ok_or("usage: strandcut captions <project.strandcut.json> [flags]")?;
    let mut model_id = strandcut_ai::DEFAULT_MODEL_ID.to_string();
    let mut language = strandcut_ai::CaptionLanguage::Auto;
    let mut clip_id: Option<u64> = None;
    let mut allow_download = false;
    let mut srt_output: Option<PathBuf> = None;
    let mut srt_only = false;
    let mut rest = args.iter().skip(1);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--model" => model_id = value("--model")?.clone(),
            "--language" => {
                let v = value("--language")?;
                language = strandcut_ai::CaptionLanguage::parse(v)
                    .ok_or_else(|| format!("unknown --language '{v}' (auto|zh|en)"))?;
            }
            "--clip" => {
                let v = value("--clip")?;
                clip_id = Some(
                    v.parse::<u64>()
                        .map_err(|_| format!("--clip '{v}' is not a clip id"))?,
                );
            }
            "--download" => allow_download = true,
            "--srt" => srt_output = Some(PathBuf::from(value("--srt")?)),
            "--srt-only" => srt_only = true,
            other => return Err(format!("unknown captions flag '{other}'\n\n{USAGE}")),
        }
    }
    let model = strandcut_ai::speech_model(&model_id)
        .ok_or_else(|| format!("unknown --model '{model_id}' (tiny|base|small|large-v3-turbo)"))?;
    let dir = strandcut_ai::models_dir().ok_or("no per-user data directory")?;
    let model_path = match strandcut_ai::model_status(&dir, model) {
        strandcut_ai::ModelStatus::Ready => strandcut_ai::model_path(&dir, model),
        _ if allow_download => download_with_progress(&dir, model)?,
        _ => {
            return Err(format!(
                "model '{}' ({}) is not downloaded; re-run with --download to fetch it \
                 from {} (SHA-256 verified, stored in {})",
                model.id,
                model.size_label(),
                model.url,
                dir.display()
            ))
        }
    };
    let mut project = load_project(Path::new(project_path)).map_err(|e| e.to_string())?;
    let timeline = project
        .active_timeline()
        .map_err(|e| e.to_string())?
        .clone();
    let media_base: PathBuf = Path::new(project_path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let scope = match clip_id {
        Some(id) => strandcut_ai::CaptionScope::Clip(id),
        None => strandcut_ai::CaptionScope::Timeline,
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut last_pct = u8::MAX;
    let cues = strandcut_ai::generate_captions(
        &strandcut_ai::CaptionRequest {
            project: &project,
            timeline: &timeline,
            scope,
            media_base: &media_base,
            model_path: &model_path,
            language,
        },
        &cancel,
        &mut |phase, pct| {
            if phase == "recognize" && pct != last_pct {
                last_pct = pct;
                eprint!("\rrecognizing {pct}%");
            }
        },
    )?;
    eprintln!();
    if let Some(srt_path) = &srt_output {
        std::fs::write(
            srt_path,
            strandcut_core::serialize_subtitles(&cues, strandcut_core::SubtitleFormat::Srt),
        )
        .map_err(|e| format!("cannot write {}: {e}", srt_path.display()))?;
        println!("wrote {} cue(s) to {}", cues.len(), srt_path.display());
    }
    if srt_only {
        if srt_output.is_none() {
            print!(
                "{}",
                strandcut_core::serialize_subtitles(&cues, strandcut_core::SubtitleFormat::Srt)
            );
        }
        return Ok(());
    }
    // Insert into the Subtitles track, skipping cues that
    // overlap existing subtitles (same rule as the GUI).
    let (added, skipped) = insert_cues_into_project(&mut project, &cues);
    save_project_atomic(&project, Path::new(project_path)).map_err(|e| e.to_string())?;
    println!("added {added} subtitle cue(s) to {project_path} ({skipped} overlapping skipped)");
    Ok(())
}

/// CLI-side cue insertion (the GUI goes through the session
/// command layer for undo; here the project file is rewritten
/// atomically). Returns (added, skipped).
fn insert_cues_into_project(
    project: &mut Project,
    cues: &[strandcut_core::SubtitleCue],
) -> (usize, usize) {
    use strandcut_core::{Clip, ClipKind, TextStyle, Track};
    let Some(timeline_id) = project.active_timeline_id else {
        return (0, cues.len());
    };
    // Ensure the Subtitles track exists (below Titles).
    let track_id = {
        let existing = project
            .timeline(timeline_id)
            .expect("active timeline")
            .tracks
            .iter()
            .find(|t| t.name == "Subtitles")
            .map(|t| t.id);
        match existing {
            Some(id) => id,
            None => {
                let id = project.alloc_id();
                let timeline = project.timeline_mut(timeline_id).expect("active timeline");
                let insert_at =
                    if timeline.tracks.first().map(|t| t.name.as_str()) == Some("Titles") {
                        1
                    } else {
                        0
                    };
                timeline
                    .tracks
                    .insert(insert_at, Track::new(id, "Subtitles"));
                id
            }
        }
    };
    let mut occupied: Vec<(f64, f64)> = {
        let timeline = project.timeline(timeline_id).expect("active timeline");
        timeline
            .track(track_id)
            .expect("subtitle track")
            .clips
            .iter()
            .map(|c| (c.start_secs, c.end_secs()))
            .collect()
    };
    let mut added = 0usize;
    let mut skipped = 0usize;
    for cue in cues {
        if occupied
            .iter()
            .any(|(start, end)| cue.start_secs < *end && *start < cue.end_secs)
        {
            skipped += 1;
            continue;
        }
        occupied.push((cue.start_secs, cue.end_secs));
        let clip_id = project.alloc_id();
        let timeline = project.timeline_mut(timeline_id).expect("active timeline");
        let track = timeline.track_mut(track_id).expect("subtitle track");
        track.clips.push(Clip {
            id: clip_id,
            kind: ClipKind::Subtitle,
            media_id: None,
            name: cue
                .text
                .lines()
                .next()
                .unwrap_or("Subtitle")
                .trim()
                .chars()
                .take(40)
                .collect(),
            start_secs: cue.start_secs,
            duration_secs: cue.end_secs - cue.start_secs,
            source_in_secs: 0.0,
            text: Some(cue.text.clone()),
            text_style: Some(TextStyle::subtitle_default()),
            opacity: 1.0,
            p1: Default::default(),
        });
        added += 1;
    }
    (added, skipped)
}

/// Ensure an AI-tools model is downloaded (explicit
/// `--download` only; never silently network).
fn ensure_ai_model(
    model: &'static strandcut_ai::AiModel,
    allow_download: bool,
) -> Result<PathBuf, String> {
    let dir = strandcut_ai::models_dir().ok_or("no per-user data directory")?;
    if strandcut_ai::ai_model_status(&dir, model) == strandcut_ai::ModelStatus::Ready {
        return Ok(dir);
    }
    if !allow_download {
        return Err(format!(
            "model '{}' ({}) is not downloaded; re-run with --download to fetch it \
             from the official source (SHA-256 verified, stored in {})",
            model.id,
            model.size_label(),
            dir.display()
        ));
    }
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut last_pct = u64::MAX;
    strandcut_ai::download_ai_model(&dir, model, &cancel, |phase| match phase {
        strandcut_ai::DownloadPhase::Downloading { received, total } => {
            let pct = (received * 100).checked_div(total).unwrap_or(0);
            if pct != last_pct {
                last_pct = pct;
                eprint!("\rdownloading {} {pct}%", model.id);
            }
        }
        strandcut_ai::DownloadPhase::Verifying => eprintln!("\nverifying SHA-256…"),
    })?;
    eprintln!();
    Ok(dir)
}

/// `strandcut tts \"<text>\" <output.wav> [--voice <sid>]
/// [--speed 0.5..2] [--download]` — Kokoro via sherpa-onnx.
/// Voices: 0/1/2 English female, 3 Chinese female, 58
/// Chinese male (any sid 0..=102 works).
fn tts_command(args: &[String]) -> Result<(), String> {
    let text = args
        .first()
        .ok_or("usage: strandcut tts \"<text>\" <output.wav> [flags]")?;
    let output = args
        .get(1)
        .ok_or("usage: strandcut tts \"<text>\" <output.wav> [flags]")?;
    let mut sid = 3;
    let mut speed = 1.0f64;
    let mut allow_download = false;
    let mut rest = args.iter().skip(2);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--voice" => {
                let v = value("--voice")?;
                sid = v
                    .parse::<i32>()
                    .map_err(|_| format!("--voice '{v}' is not a speaker id"))?;
            }
            "--speed" => {
                let v = value("--speed")?;
                speed = v
                    .parse::<f64>()
                    .map_err(|_| format!("--speed '{v}' is not a number"))?;
            }
            "--download" => allow_download = true,
            other => return Err(format!("unknown tts flag '{other}'\n\n{USAGE}")),
        }
    }
    let model = strandcut_ai::ai_model(strandcut_ai::TTS_MODEL_ID).expect("catalog");
    let dir = ensure_ai_model(model, allow_download)?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let duration = strandcut_ai::synthesize_tts(
        &dir,
        text,
        sid,
        speed,
        Path::new(output),
        &cancel,
        |message| eprint!("\rsynthesizing {message}"),
    )?;
    eprintln!();
    println!("wrote {output} ({duration:.2}s, voice {sid}, speed {speed})");
    Ok(())
}

/// `strandcut denoise <input> <output.wav> [--strength
/// 0..100] [--download]` — DPDFNet via sherpa-onnx. Input
/// audio is extracted to 48 kHz mono first (ffmpeg).
fn denoise_command(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .ok_or("usage: strandcut denoise <input> <output.wav> [flags]")?;
    let output = args
        .get(1)
        .ok_or("usage: strandcut denoise <input> <output.wav> [flags]")?;
    let mut strength = 80.0f64;
    let mut allow_download = false;
    let mut rest = args.iter().skip(2);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--strength" => {
                let v = value("--strength")?;
                strength = v
                    .parse::<f64>()
                    .map_err(|_| format!("--strength '{v}' is not a number"))?;
            }
            "--download" => allow_download = true,
            other => return Err(format!("unknown denoise flag '{other}'\n\n{USAGE}")),
        }
    }
    let model = strandcut_ai::ai_model(strandcut_ai::DENOISE_MODEL_ID).expect("catalog");
    let dir = ensure_ai_model(model, allow_download)?;
    let tmp = std::env::temp_dir().join(format!("strandcut-denoise-in-{}.wav", std::process::id()));
    let extract = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args([
            "-v", "error", "-y", "-i", input, "-vn", "-ac", "1", "-ar", "48000",
        ])
        .arg(&tmp)
        .status()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    if !extract.success() {
        return Err(format!(
            "no usable audio in {input} (ffmpeg extraction failed)"
        ));
    }
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = strandcut_ai::denoise_wav(
        &dir,
        &tmp,
        Path::new(output),
        strength,
        &cancel,
        |message| eprint!("\rdenoising {message}"),
    );
    let _ = std::fs::remove_file(&tmp);
    result?;
    eprintln!();
    println!("wrote {output} (strength {strength})");
    Ok(())
}

/// `strandcut separate <input> <vocals.wav>
/// <accompaniment.wav> [--tier spleeter|uvr] [--download]`
/// — vocal/accompaniment separation via sherpa-onnx.
/// Input audio is extracted to 44.1 kHz stereo first
/// (ffmpeg; mono sources are duplicated to both channels
/// by the resampler).
fn separate_command(args: &[String]) -> Result<(), String> {
    let usage = "usage: strandcut separate <input> <vocals.wav> <accompaniment.wav> [flags]";
    let input = args.first().ok_or(usage)?;
    let vocals = args.get(1).ok_or(usage)?;
    let accompaniment = args.get(2).ok_or(usage)?;
    let mut tier = strandcut_ai::SeparationTier::Spleeter;
    let mut allow_download = false;
    let mut rest = args.iter().skip(3);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--tier" => {
                let v = value("--tier")?;
                tier = strandcut_ai::SeparationTier::parse(v)
                    .ok_or_else(|| format!("unknown --tier '{v}' (spleeter|uvr)"))?;
            }
            "--download" => allow_download = true,
            other => return Err(format!("unknown separate flag '{other}'\n\n{USAGE}")),
        }
    }
    let model = strandcut_ai::ai_model(tier.model_id()).expect("catalog");
    let dir = ensure_ai_model(model, allow_download)?;
    let tmp =
        std::env::temp_dir().join(format!("strandcut-separate-in-{}.wav", std::process::id()));
    let extract = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args([
            "-v", "error", "-y", "-i", input, "-vn", "-ac", "2", "-ar", "44100",
        ])
        .arg(&tmp)
        .status()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    if !extract.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "no usable audio in {input} (ffmpeg extraction failed)"
        ));
    }
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = strandcut_ai::separate_wav(
        &dir,
        tier,
        &tmp,
        Path::new(vocals),
        Path::new(accompaniment),
        &cancel,
        |message| eprint!("\rseparating {message}"),
    );
    let _ = std::fs::remove_file(&tmp);
    result?;
    eprintln!();
    println!("wrote {vocals} + {accompaniment} (tier {})", tier.id());
    Ok(())
}

/// Still-image classification for the AI file commands:
/// ffprobe reports some images (PNG) with no duration,
/// which the media probe heuristic reads as Video, so
/// known image extensions win here.
fn cli_media_kind(input: &str, probed: strandcut_core::MediaKind) -> strandcut_core::MediaKind {
    let lower = input.to_ascii_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".tif", ".tiff",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        strandcut_core::MediaKind::Image
    } else {
        probed
    }
}

/// `strandcut matte <input> <output.png|output.webm>
/// [--quality fast|balanced|quality] [--start <s>]
/// [--duration <s>] [--fps <n>] [--download]` — MODNet
/// background removal; image -> alpha PNG, video -> VP9
/// alpha WebM segment.
fn matte_command(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .ok_or("usage: strandcut matte <input> <output.png|output.webm> [flags]")?;
    let output = args
        .get(1)
        .ok_or("usage: strandcut matte <input> <output.png|output.webm> [flags]")?;
    let mut quality = strandcut_ai::MatteQuality::Balanced;
    let mut start = 0.0f64;
    let mut duration: Option<f64> = None;
    let mut fps = 30.0f64;
    let mut allow_download = false;
    let mut rest = args.iter().skip(2);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--quality" => {
                let v = value("--quality")?;
                quality = strandcut_ai::MatteQuality::parse(v)
                    .ok_or_else(|| format!("unknown --quality '{v}' (fast|balanced|quality)"))?;
            }
            "--start" => {
                start = value("--start")?
                    .parse::<f64>()
                    .map_err(|_| "--start is not a number".to_string())?;
            }
            "--duration" => {
                duration = Some(
                    value("--duration")?
                        .parse::<f64>()
                        .map_err(|_| "--duration is not a number".to_string())?,
                );
            }
            "--fps" => {
                fps = value("--fps")?
                    .parse::<f64>()
                    .map_err(|_| "--fps is not a number".to_string())?;
            }
            "--download" => allow_download = true,
            other => return Err(format!("unknown matte flag '{other}'\n\n{USAGE}")),
        }
    }
    let model = strandcut_ai::ai_model(strandcut_ai::MATTE_MODEL_ID).expect("catalog");
    let dir = ensure_ai_model(model, allow_download)?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let info = strandcut_media::probe_file(Path::new(input)).map_err(|e| e.to_string())?;
    match cli_media_kind(input, info.kind) {
        strandcut_core::MediaKind::Image => {
            let (w, h) = strandcut_ai::matte_image_file(
                &dir,
                Path::new(input),
                Path::new(output),
                quality,
                &cancel,
                |message| eprint!("\rmatting {message}"),
            )?;
            eprintln!();
            println!("wrote {output} ({w}x{h} alpha PNG)");
            Ok(())
        }
        strandcut_core::MediaKind::Video => {
            let duration = duration
                .or(info.duration_secs)
                .ok_or("could not determine video duration; pass --duration")?;
            let result = strandcut_ai::matte_video_segment(
                &dir,
                Path::new(input),
                Path::new(output),
                start,
                duration,
                fps,
                quality,
                &cancel,
                |message| eprint!("\rmatting {message}"),
            )?;
            eprintln!();
            println!(
                "wrote {output} ({}x{} alpha WebM, {} frames, {:.2}s/frame inference)",
                result.width, result.height, result.frames, result.seconds_per_frame
            );
            Ok(())
        }
        strandcut_core::MediaKind::Audio => Err("matte needs an image or video input".to_string()),
    }
}

/// `strandcut upscale <input> <output.png|output.mp4>
/// [--scale 2|4] [--start <s>] [--duration <s>] [--fps <n>]
/// [--download]` — Real-ESRGAN AI upscaling; image -> PNG,
/// video -> MP4 segment (audio kept). CPU inference is
/// slow; output resolution caps are explicit errors.
fn upscale_command(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .ok_or("usage: strandcut upscale <input> <output.png|output.mp4> [flags]")?;
    let output = args
        .get(1)
        .ok_or("usage: strandcut upscale <input> <output.png|output.mp4> [flags]")?;
    let mut scale = strandcut_ai::UpscaleScale::X2;
    let mut start = 0.0f64;
    let mut duration: Option<f64> = None;
    let mut fps = 30.0f64;
    let mut allow_download = false;
    let mut rest = args.iter().skip(2);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--scale" => {
                let v = value("--scale")?;
                scale = strandcut_ai::UpscaleScale::parse(v)
                    .ok_or_else(|| format!("unknown --scale '{v}' (2|4)"))?;
            }
            "--start" => {
                start = value("--start")?
                    .parse::<f64>()
                    .map_err(|_| "--start is not a number".to_string())?;
            }
            "--duration" => {
                duration = Some(
                    value("--duration")?
                        .parse::<f64>()
                        .map_err(|_| "--duration is not a number".to_string())?,
                );
            }
            "--fps" => {
                fps = value("--fps")?
                    .parse::<f64>()
                    .map_err(|_| "--fps is not a number".to_string())?;
            }
            "--download" => allow_download = true,
            other => return Err(format!("unknown upscale flag '{other}'\n\n{USAGE}")),
        }
    }
    let model = strandcut_ai::ai_model(strandcut_ai::UPSCALE_MODEL_ID).expect("catalog");
    let dir = ensure_ai_model(model, allow_download)?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let info = strandcut_media::probe_file(Path::new(input)).map_err(|e| e.to_string())?;
    match cli_media_kind(input, info.kind) {
        strandcut_core::MediaKind::Image => {
            let started = std::time::Instant::now();
            let (w, h) = strandcut_ai::upscale_image_file(
                &dir,
                Path::new(input),
                Path::new(output),
                scale,
                &cancel,
                |message| eprint!("\rupscaling {message}"),
            )?;
            eprintln!();
            println!(
                "wrote {output} ({w}x{h} PNG, {}x, {:.2}s)",
                scale.factor(),
                started.elapsed().as_secs_f64()
            );
            Ok(())
        }
        strandcut_core::MediaKind::Video => {
            let duration = duration
                .or(info.duration_secs)
                .ok_or("could not determine video duration; pass --duration")?;
            let result = strandcut_ai::upscale_video_segment(
                &dir,
                Path::new(input),
                Path::new(output),
                start,
                duration,
                fps,
                scale,
                &cancel,
                |message| eprint!("\rupscaling {message}"),
            )?;
            eprintln!();
            println!(
                "wrote {output} ({}x{} MP4, {} frames, {:.2}s/frame inference)",
                result.width, result.height, result.frames, result.seconds_per_frame
            );
            Ok(())
        }
        strandcut_core::MediaKind::Audio => {
            Err("upscale needs an image or video input".to_string())
        }
    }
}

/// `strandcut stabilize <input> <output.mp4>
/// [--strength 0..100] [--mode crop|black] [--start <s>]
/// [--duration <s>] [--fps <n>]` — FFmpeg vidstab
/// two-pass stabilization; no model download (the
/// engine is the ffmpeg binary's libvidstab filters).
fn stabilize_command(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .ok_or("usage: strandcut stabilize <input> <output.mp4> [flags]")?;
    let output = args
        .get(1)
        .ok_or("usage: strandcut stabilize <input> <output.mp4> [flags]")?;
    let mut params = strandcut_ai::StabilizeParams::default();
    let mut start = 0.0f64;
    let mut duration: Option<f64> = None;
    let mut fps = 30.0f64;
    let mut rest = args.iter().skip(2);
    while let Some(flag) = rest.next() {
        let mut value = |name: &str| -> Result<&String, String> {
            rest.next()
                .ok_or_else(|| format!("{name} needs a value\n\n{USAGE}"))
        };
        match flag.as_str() {
            "--strength" => {
                params.strength = value("--strength")?
                    .parse::<f64>()
                    .map_err(|_| "--strength is not a number".to_string())?;
            }
            "--mode" => {
                let v = value("--mode")?;
                params.mode = strandcut_ai::StabilizeMode::parse(v)
                    .ok_or_else(|| format!("unknown --mode '{v}' (crop|black)"))?;
            }
            "--start" => {
                start = value("--start")?
                    .parse::<f64>()
                    .map_err(|_| "--start is not a number".to_string())?;
            }
            "--duration" => {
                duration = Some(
                    value("--duration")?
                        .parse::<f64>()
                        .map_err(|_| "--duration is not a number".to_string())?,
                );
            }
            "--fps" => {
                fps = value("--fps")?
                    .parse::<f64>()
                    .map_err(|_| "--fps is not a number".to_string())?;
            }
            other => return Err(format!("unknown stabilize flag '{other}'\n\n{USAGE}")),
        }
    }
    let info = strandcut_media::probe_file(Path::new(input)).map_err(|e| e.to_string())?;
    if info.kind != strandcut_core::MediaKind::Video {
        return Err("stabilize needs a video input".to_string());
    }
    let duration = duration
        .or(info.duration_secs)
        .ok_or("could not determine video duration; pass --duration")?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = strandcut_ai::stabilize_video_segment(
        Path::new(input),
        Path::new(output),
        start,
        duration,
        fps,
        params,
        &cancel,
        |message| eprint!("\rstabilizing {message}"),
    )?;
    eprintln!();
    println!(
        "wrote {output} ({}x{} MP4, {} frames, strength {})",
        result.width, result.height, result.frames, params.strength
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start_secs: f64, end_secs: f64, text: &str) -> strandcut_core::SubtitleCue {
        strandcut_core::SubtitleCue {
            start_secs,
            end_secs,
            text: text.into(),
        }
    }

    #[test]
    fn insert_cues_without_active_timeline_skips_all() {
        let mut project = Project::new("broken");
        project.active_timeline_id = None;
        let cues = [cue(0.0, 1.0, "one"), cue(1.0, 2.0, "two")];
        assert_eq!(insert_cues_into_project(&mut project, &cues), (0, 2));
        assert_eq!(project.timelines[0].tracks.len(), 1);
    }

    #[test]
    fn insert_cues_creates_subtitles_track_and_skips_overlap() {
        let mut project = Project::new("captions");
        let cues = [
            cue(0.0, 1.0, "one"),
            cue(0.5, 1.5, "overlapping"),
            cue(2.0, 3.0, "two"),
        ];
        assert_eq!(insert_cues_into_project(&mut project, &cues), (2, 1));
        let subtitles = project.timelines[0]
            .tracks
            .iter()
            .find(|track| track.name == "Subtitles")
            .unwrap();
        assert_eq!(subtitles.clips.len(), 2);
        // A second insertion reuses the track.
        assert_eq!(
            insert_cues_into_project(&mut project, &[cue(4.0, 5.0, "three")]),
            (1, 0)
        );
        assert_eq!(
            project.timelines[0]
                .tracks
                .iter()
                .filter(|track| track.name == "Subtitles")
                .count(),
            1
        );
    }

    #[test]
    fn cli_media_kind_image_extensions_win() {
        use strandcut_core::MediaKind;
        for name in [
            "a.png", "a.JPG", "a.jpeg", "a.webp", "a.bmp", "a.gif", "a.tif", "a.tiff",
        ] {
            assert_eq!(
                cli_media_kind(name, MediaKind::Video),
                MediaKind::Image,
                "{name}"
            );
        }
        assert_eq!(cli_media_kind("a.mp4", MediaKind::Video), MediaKind::Video);
        assert_eq!(cli_media_kind("a.wav", MediaKind::Audio), MediaKind::Audio);
        assert_eq!(cli_media_kind("noext", MediaKind::Video), MediaKind::Video);
    }
}
