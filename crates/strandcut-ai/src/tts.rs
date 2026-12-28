//! Text-to-speech pipeline: text -> Kokoro int8
//! multi-language v1.1 (sherpa-onnx subprocess) -> WAV.
//!
//! The model is user-downloaded (catalog id
//! `kokoro-int8-multi-lang-v1_1`, ~176 MB) and the engine
//! is the `sherpa-onnx-offline-tts` binary discovered by
//! [`crate::engines::find_sherpa_binary`]. Voice mapping
//! for Kokoro v1.1: sid 0-2 English female, 3-57 Chinese
//! female, 58-102 Chinese male. The zh lexicon + date /
//! number / phone rule FSTs are always passed, so Chinese
//! text with digits/dates is normalized by the engine;
//! English words outside the lexicon are skipped by
//! sherpa-onnx with a warning (visible in the error tail
//! only on failure).

use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::catalog::ai_model;
use crate::engines::{engine_threads, find_sherpa_binary, run_child_lines, sherpa_command};
use crate::models::{ai_model_file_path, ai_model_status, ModelStatus};

/// Catalog id of the TTS model this pipeline runs.
pub const TTS_MODEL_ID: &str = "kokoro-int8-multi-lang-v1_1";
/// Highest valid speaker id in Kokoro v1.1 (103 voices).
pub const TTS_MAX_SID: i32 = 102;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtsVoice {
    pub sid: i32,
    pub label: &'static str,
    /// `"en"` or `"zh"` — the language the voice is
    /// trained for; mixed text still synthesizes, the
    /// other language just sounds accented.
    pub language: &'static str,
}

/// Curated picker voices. Any sid in `0..=TTS_MAX_SID` is
/// accepted by [`synthesize_tts`]; these are the ones the
/// GUI offers by name.
pub const TTS_VOICES: [TtsVoice; 5] = [
    TtsVoice {
        sid: 0,
        label: "English female 1",
        language: "en",
    },
    TtsVoice {
        sid: 1,
        label: "English female 2",
        language: "en",
    },
    TtsVoice {
        sid: 2,
        label: "English female 3",
        language: "en",
    },
    TtsVoice {
        sid: 3,
        label: "Chinese female",
        language: "zh",
    },
    TtsVoice {
        sid: 58,
        label: "Chinese male",
        language: "zh",
    },
];

/// Parsed WAV header facts (RIFF/fmt/data chunks).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub duration_secs: f64,
}

/// Parse a WAV header from raw bytes. Pure: walks RIFF
/// chunks (fmt/data, skipping LIST/fact/etc. with their
/// odd-size padding) instead of assuming a fixed 44-byte
/// header, because sherpa/ffmpeg outputs may carry extra
/// chunks. `bytes` may be just the file head as long as it
/// covers the chunk headers; duration comes from the data
/// chunk's declared size. Returns `None` for non-WAV or
/// truncated headers.
pub fn wav_info_from_bytes(bytes: &[u8]) -> Option<WavInfo> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12usize;
    let mut fmt: Option<(u16, u32, u32, u16)> = None; // channels, rate, byte_rate, bits
    let mut data_len: Option<u64> = None;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let body = offset + 8;
        match chunk_id {
            b"fmt " => {
                if chunk_size < 16 || body + 16 > bytes.len() {
                    return None;
                }
                let channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().ok()?);
                let sample_rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
                let byte_rate = u32::from_le_bytes(bytes[body + 8..body + 12].try_into().ok()?);
                let bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().ok()?);
                fmt = Some((channels, sample_rate, byte_rate, bits));
            }
            b"data" => {
                // Streaming writers leave 0xFFFFFFFF; the
                // caller falls back to file length then.
                data_len = Some(chunk_size as u64);
                break;
            }
            _ => {}
        }
        // Chunks are word-aligned: odd sizes carry a pad.
        offset = body + chunk_size + (chunk_size % 2);
    }
    let (channels, sample_rate, byte_rate, bits) = fmt?;
    let data_len = data_len?;
    let byte_rate = if byte_rate > 0 {
        byte_rate as f64
    } else {
        sample_rate as f64 * channels as f64 * (bits as f64 / 8.0)
    };
    if sample_rate == 0 || byte_rate <= 0.0 {
        return None;
    }
    Some(WavInfo {
        sample_rate,
        channels,
        bits_per_sample: bits,
        duration_secs: data_len as f64 / byte_rate,
    })
}

/// [`wav_info_from_bytes`] over a file head (256 KiB is far
/// beyond any real header), with a file-length fallback
/// when the data chunk size is the streaming placeholder.
pub fn wav_info(path: &Path) -> Result<WavInfo, String> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut head = vec![0u8; 256 * 1024];
    let read = file
        .read(&mut head)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    head.truncate(read);
    let mut info = wav_info_from_bytes(&head)
        .ok_or_else(|| format!("{} is not a readable WAV file", path.display()))?;
    if info.duration_secs > 86_400.0 {
        // Implausible: data size was likely 0xFFFFFFFF.
        if let Ok(meta) = std::fs::metadata(path) {
            let byte_rate = info.sample_rate as f64
                * info.channels as f64
                * (info.bits_per_sample as f64 / 8.0);
            if byte_rate > 0.0 {
                info.duration_secs = meta.len() as f64 / byte_rate;
            }
        }
    }
    Ok(info)
}

/// Parse a sherpa-onnx TTS progress line
/// (`sample=65278, progress=1.000000`) into 0.0..=1.0.
pub fn parse_tts_progress(line: &str) -> Option<f64> {
    let rest = line.split("progress=").nth(1)?;
    let number: String = rest
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    number
        .parse::<f64>()
        .ok()
        .filter(|p| (0.0..=1.0).contains(p))
}

/// Synthesize `text` to a WAV file at `output`, returning
/// the audio duration in seconds (24 kHz mono for Kokoro).
///
/// `speed` is 0.5..=2.0 (1.0 = natural; mapped to
/// sherpa's length-scale as its inverse). `progress`
/// receives display strings: percent (`"42%"`) as the
/// engine reports sample progress. Cancel kills the
/// engine subprocess and removes the partial output.
pub fn synthesize_tts(
    models_dir: &Path,
    text: &str,
    sid: i32,
    speed: f64,
    output: &Path,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<f64, String> {
    synthesize_tts_with_binary(
        models_dir,
        text,
        sid,
        speed,
        output,
        find_sherpa_binary("sherpa-onnx-offline-tts").as_deref(),
        cancel,
        progress,
    )
}

/// [`synthesize_tts`] with engine discovery injected
/// (`None` = engine not found), hermetic in tests with
/// a fake sherpa script.
#[allow(clippy::too_many_arguments)]
pub(crate) fn synthesize_tts_with_binary(
    models_dir: &Path,
    text: &str,
    sid: i32,
    speed: f64,
    output: &Path,
    binary: Option<&Path>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
) -> Result<f64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("TTS text is empty".to_string());
    }
    if !speed.is_finite() || !(0.5..=2.0).contains(&speed) {
        return Err(format!("TTS speed must be 0.5..=2.0, got {speed}"));
    }
    if !(0..=TTS_MAX_SID).contains(&sid) {
        return Err(format!(
            "TTS speaker id must be 0..={TTS_MAX_SID} for Kokoro v1.1, got {sid}"
        ));
    }
    let model = ai_model(TTS_MODEL_ID).expect("catalog contains TTS model");
    match ai_model_status(models_dir, model) {
        ModelStatus::Ready => {}
        ModelStatus::Missing => {
            return Err(format!(
                "Kokoro TTS model is not downloaded yet ({}); download it first",
                model.size_label()
            ))
        }
        ModelStatus::Corrupt { .. } => {
            return Err(
                "Kokoro TTS model files are corrupt (size mismatch); delete and re-download"
                    .to_string(),
            )
        }
    }
    let binary = binary.ok_or_else(|| crate::engines::SHERPA_MISSING.to_string())?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    let path = |name: &str| ai_model_file_path(models_dir, model, name);
    // Comma-joined lists are sherpa's convention; a models
    // path containing a comma would break them (documented
    // limitation, same as upstream examples).
    let lexicon = format!(
        "{},{}",
        path("lexicon-us-en.txt").display(),
        path("lexicon-zh.txt").display()
    );
    let rule_fsts = format!(
        "{},{},{}",
        path("date-zh.fst").display(),
        path("number-zh.fst").display(),
        path("phone-zh.fst").display()
    );
    let mut command = sherpa_command(binary);
    command
        .arg(format!(
            "--kokoro-model={}",
            path("model.int8.onnx").display()
        ))
        .arg(format!("--kokoro-voices={}", path("voices.bin").display()))
        .arg(format!("--kokoro-tokens={}", path("tokens.txt").display()))
        .arg(format!("--kokoro-lexicon={lexicon}"))
        .arg(format!("--tts-rule-fsts={rule_fsts}"))
        .arg(format!("--sid={sid}"))
        .arg(format!("--kokoro-length-scale={:.4}", 1.0 / speed))
        .arg(format!("--num-threads={}", engine_threads()))
        .arg(format!("--output-filename={}", output.display()))
        .arg(text);
    let mut last_percent = -1i32;
    let mut on_line = |line: &str| {
        if let Some(fraction) = parse_tts_progress(line) {
            let percent = (fraction * 100.0).round() as i32;
            if percent != last_percent {
                last_percent = percent;
                progress(format!("{percent}%"));
            }
        }
    };
    let result = run_child_lines(command, cancel, "sherpa-onnx TTS", &mut on_line);
    if let Err(message) = result {
        let _ = std::fs::remove_file(output);
        return Err(message);
    }
    let info = wav_info(output).map_err(|e| format!("TTS produced no usable WAV: {e}"))?;
    if info.duration_secs <= 0.0 {
        let _ = std::fs::remove_file(output);
        return Err("TTS produced empty audio (text may contain no speakable words)".to_string());
    }
    if last_percent != 100 {
        progress("100%".to_string());
    }
    Ok(info.duration_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_bytes(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        for (id, body) in chunks {
            out.extend_from_slice(*id);
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body);
            if body.len() % 2 == 1 {
                out.push(0);
            }
        }
        let riff_size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&riff_size.to_le_bytes());
        out
    }

    fn fmt_body(channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let byte_rate = rate * channels as u32 * (bits as u32 / 8);
        let mut body = Vec::new();
        body.extend_from_slice(&1u16.to_le_bytes()); // PCM
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&rate.to_le_bytes());
        body.extend_from_slice(&byte_rate.to_le_bytes());
        body.extend_from_slice(&(channels * (bits / 8)).to_le_bytes());
        body.extend_from_slice(&bits.to_le_bytes());
        body
    }

    #[test]
    fn wav_header_parsing() {
        // 24 kHz mono 16-bit, 1.5 s of data.
        let data = vec![0u8; 24_000 * 2 * 3 / 2];
        let bytes = wav_bytes(&[(b"fmt ", &fmt_body(1, 24_000, 16)), (b"data", &data)]);
        let info = wav_info_from_bytes(&bytes).unwrap();
        assert_eq!(info.sample_rate, 24_000);
        assert_eq!(info.channels, 1);
        assert!((info.duration_secs - 1.5).abs() < 1e-9);

        // Extra odd-sized LIST chunk before data, and a
        // head-only slice (data body truncated) still
        // parses from the declared chunk size.
        let bytes = wav_bytes(&[
            (b"fmt ", &fmt_body(2, 48_000, 16)),
            (b"LIST", b"abc"),
            (b"data", &vec![0u8; 48_000 * 4]),
        ]);
        let info = wav_info_from_bytes(&bytes[..80]).unwrap();
        assert_eq!(info.channels, 2);
        assert!((info.duration_secs - 1.0).abs() < 1e-9);

        assert!(wav_info_from_bytes(b"not a wav file at all").is_none());
        assert!(wav_info_from_bytes(&bytes[..10]).is_none());
    }

    #[test]
    fn voices_and_progress_parsing() {
        assert_eq!(TTS_VOICES.len(), 5);
        assert_eq!(TTS_VOICES[0].sid, 0);
        assert_eq!(TTS_VOICES[3].language, "zh");
        assert_eq!(TTS_VOICES[4].sid, 58);
        for voice in &TTS_VOICES {
            assert!((0..=TTS_MAX_SID).contains(&voice.sid));
        }
        assert_eq!(
            parse_tts_progress("sample=65278, progress=1.000000"),
            Some(1.0)
        );
        assert_eq!(parse_tts_progress("sample=10, progress=0.25"), Some(0.25));
        assert_eq!(parse_tts_progress("Elapsed seconds: 5.8 s"), None);
    }

    #[test]
    fn validation_errors_before_engine_lookup() {
        let cancel = AtomicBool::new(false);
        let dir = Path::new("/nonexistent-models");
        let out = Path::new("/tmp/strandcut-tts-test.wav");
        assert!(synthesize_tts(dir, "  ", 0, 1.0, out, &cancel, |_| {})
            .unwrap_err()
            .contains("empty"));
        assert!(synthesize_tts(dir, "hi", 0, 3.0, out, &cancel, |_| {})
            .unwrap_err()
            .contains("speed"));
        assert!(synthesize_tts(dir, "hi", 999, 1.0, out, &cancel, |_| {})
            .unwrap_err()
            .contains("speaker id"));
        // Valid inputs, missing model: explicit download error.
        assert!(synthesize_tts(dir, "hi", 0, 1.0, out, &cancel, |_| {})
            .unwrap_err()
            .contains("not downloaded"));
        // Boundary validation: speed/sid edges accepted by
        // validation (then missing-model), just outside not.
        for (sid, speed) in [(0, 0.5), (TTS_MAX_SID, 2.0)] {
            assert!(synthesize_tts(dir, "hi", sid, speed, out, &cancel, |_| {})
                .unwrap_err()
                .contains("not downloaded"));
        }
        for (sid, speed, needle) in [
            (-1, 1.0, "speaker id"),
            (0, 0.49, "speed"),
            (0, f64::NAN, "speed"),
            (0, f64::INFINITY, "speed"),
        ] {
            assert!(synthesize_tts(dir, "hi", sid, speed, out, &cancel, |_| {})
                .unwrap_err()
                .contains(needle));
        }
    }

    #[test]
    fn wav_info_more_cases() {
        use crate::test_support::{temp_dir, wav_bytes};
        // Byte-rate zero in fmt: derived from rate/channels/bits.
        let mut bytes = wav_bytes(24_000, 1, 16, 48_000);
        bytes[28..32].copy_from_slice(&0u32.to_le_bytes());
        let info = wav_info_from_bytes(&bytes).unwrap();
        assert!((info.duration_secs - 1.0).abs() < 1e-9);
        // fmt chunk too small, missing data, missing fmt,
        // zero sample rate, truncated chunk header.
        let mut bad = wav_bytes(24_000, 1, 16, 0);
        bad[16..20].copy_from_slice(&8u32.to_le_bytes());
        assert!(wav_info_from_bytes(&bad).is_none());
        let no_data = &wav_bytes(24_000, 1, 16, 48_000)[..36];
        assert!(wav_info_from_bytes(no_data).is_none());
        let mut no_fmt = Vec::new();
        no_fmt.extend_from_slice(b"RIFF");
        no_fmt.extend_from_slice(&0u32.to_le_bytes());
        no_fmt.extend_from_slice(b"WAVEdata");
        no_fmt.extend_from_slice(&4u32.to_le_bytes());
        no_fmt.extend_from_slice(&[0; 4]);
        assert!(wav_info_from_bytes(&no_fmt).is_none());
        let zero_rate = wav_bytes(0, 1, 16, 0);
        assert!(wav_info_from_bytes(&zero_rate).is_none());
        assert!(wav_info_from_bytes(&wav_bytes(24_000, 1, 16, 0)[..20]).is_none());
        assert!(wav_info_from_bytes(b"RIFX....WAVE....").is_none());

        // File variant: missing, non-WAV, streaming-size
        // placeholder falls back to file length.
        let dir = temp_dir("wav-info");
        assert!(wav_info(&dir.join("gone.wav"))
            .unwrap_err()
            .contains("cannot open"));
        let text = dir.join("x.wav");
        std::fs::write(&text, b"plain text, not audio........").unwrap();
        assert!(wav_info(&text).unwrap_err().contains("not a readable WAV"));
        let streaming = dir.join("stream.wav");
        let mut bytes = wav_bytes(24_000, 1, 16, 48_000);
        bytes[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&streaming, &bytes).unwrap();
        let info = wav_info(&streaming).unwrap();
        // ~1s from file length, not the absurd declared size.
        assert!(
            info.duration_secs > 0.9 && info.duration_secs < 1.1,
            "{info:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // Progress parsing edges.
        assert_eq!(parse_tts_progress("progress=0"), Some(0.0));
        assert_eq!(parse_tts_progress("progress=1.5"), None);
        assert_eq!(parse_tts_progress("progress=abc"), None);
        assert_eq!(parse_tts_progress("no progress here"), None);
    }

    #[cfg(unix)]
    #[test]
    fn synthesize_with_fake_sherpa() {
        use crate::test_support::{place_ready_ai_model, temp_dir, wav_bytes, write_script};
        let dir = temp_dir("tts-fake");
        let models = dir.join("models");
        let model = ai_model(TTS_MODEL_ID).unwrap();
        place_ready_ai_model(&models, model);
        // Prepared 1.5s 24kHz WAV the fake engine "produces".
        let produced = dir.join("produced.wav");
        std::fs::write(&produced, wav_bytes(24_000, 1, 16, 72_000)).unwrap();
        let args_file = dir.join("args.txt");
        let fake = write_script(
            &dir,
            "sherpa-onnx-offline-tts",
            &format!(
                "echo \"$@\" > {}\n\
                 echo 'sample=100, progress=0.500000'\n\
                 out=''\n\
                 for a in \"$@\"; do case \"$a\" in --output-filename=*) out=\"${{a#--output-filename=}}\";; esac; done\n\
                 cp {} \"$out\"",
                args_file.display(),
                produced.display()
            ),
        );
        let cancel = AtomicBool::new(false);
        let output = dir.join("nested/speech.wav");
        let mut progress = Vec::new();
        let duration = synthesize_tts_with_binary(
            &models,
            "  hello world  ",
            58,
            2.0,
            &output,
            Some(&fake),
            &cancel,
            |percent| progress.push(percent),
        )
        .unwrap();
        assert!((duration - 1.5).abs() < 1e-9, "{duration}");
        assert_eq!(progress, vec!["50%".to_string(), "100%".to_string()]);
        assert!(output.is_file());
        // Command mapping: sid, inverse length-scale for
        // speed 2, model/lexicon/rule-fst paths, trimmed text.
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("--sid=58"), "{args}");
        assert!(args.contains("--kokoro-length-scale=0.5000"), "{args}");
        assert!(args.contains("model.int8.onnx"), "{args}");
        assert!(args.contains("lexicon-us-en.txt"), "{args}");
        assert!(args.contains("lexicon-zh.txt"), "{args}");
        assert!(args.contains("date-zh.fst"), "{args}");
        assert!(args.contains("--num-threads="), "{args}");
        assert!(args.trim_end().ends_with("hello world"), "{args}");

        // Missing engine with ready model: placement error.
        let err = synthesize_tts_with_binary(&models, "hi", 0, 1.0, &output, None, &cancel, |_| {})
            .unwrap_err();
        assert_eq!(err, crate::engines::SHERPA_MISSING);

        // Engine failure removes partial output, tail shown.
        std::fs::write(&output, b"partial").unwrap();
        let failing = write_script(
            &dir,
            "sherpa-fail",
            "echo 'unknown word skipped' >&2; exit 1",
        );
        let err = synthesize_tts_with_binary(
            &models,
            "hi",
            0,
            1.0,
            &output,
            Some(&failing),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("sherpa-onnx TTS failed"), "{err}");
        assert!(err.contains("unknown word"), "{err}");
        assert!(!output.exists());

        // Engine writes nothing: no usable WAV error.
        let silent = write_script(&dir, "sherpa-silent", "exit 0");
        let err = synthesize_tts_with_binary(
            &models,
            "hi",
            0,
            1.0,
            &output,
            Some(&silent),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("no usable WAV"), "{err}");

        // Engine writes empty audio: explicit error, removed.
        let empty_wav = dir.join("empty.wav");
        std::fs::write(&empty_wav, wav_bytes(24_000, 1, 16, 0)).unwrap();
        let empty = write_script(
            &dir,
            "sherpa-empty",
            &format!(
                "out=''; for a in \"$@\"; do case \"$a\" in --output-filename=*) out=\"${{a#--output-filename=}}\";; esac; done; cp {} \"$out\"",
                empty_wav.display()
            ),
        );
        let err = synthesize_tts_with_binary(
            &models,
            "hi",
            0,
            1.0,
            &output,
            Some(&empty),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("empty audio"), "{err}");
        assert!(!output.exists());

        // Cancel kills a hung engine.
        let slow = write_script(&dir, "sherpa-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = synthesize_tts_with_binary(
            &models,
            "hi",
            0,
            1.0,
            &output,
            Some(&slow),
            &cancelled,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "sherpa-onnx TTS cancelled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn synthesize_corrupt_model() {
        use crate::test_support::{sparse_file, temp_dir};
        let dir = temp_dir("tts-corrupt");
        sparse_file(&dir.join("kokoro-int8-multi-lang-v1_1/tokens.txt"), 3);
        let cancel = AtomicBool::new(false);
        let err = synthesize_tts_with_binary(
            &dir,
            "hi",
            0,
            1.0,
            &dir.join("out.wav"),
            None,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("corrupt"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wav_info_directory_and_output_parent_blocker() {
        use crate::test_support::{place_ready_ai_model, temp_dir};
        let dir = temp_dir("tts-blocker");
        // Unix: opening a directory succeeds, reading fails.
        // Windows: opening a directory fails with access denied.
        let err = wav_info(&dir).unwrap_err();
        assert!(
            err.contains("cannot read") || err.contains("cannot open"),
            "{err}"
        );
        // Output parent is a regular file.
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model(TTS_MODEL_ID).unwrap());
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let cancel = AtomicBool::new(false);
        let err = synthesize_tts_with_binary(
            &models,
            "hi",
            0,
            1.0,
            &blocker.join("out.wav"),
            Some(Path::new("/bin/true")),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cannot create"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod coverage2_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn wav_info_streaming_placeholder_with_zero_bits() {
        use crate::test_support::{temp_dir, wav_bytes};
        // Streaming data size (0xFFFFFFFF) plus a fmt chunk
        // claiming 0 bits/sample: the file-length fallback
        // cannot derive a byte rate, so the declared
        // (absurd) duration is reported as-is rather than
        // dividing by zero or panicking.
        let dir = temp_dir("wav-info-zero-bits");
        let path = dir.join("stream.wav");
        let mut bytes = wav_bytes(24_000, 1, 16, 48_000);
        bytes[34..36].copy_from_slice(&0u16.to_le_bytes()); // bits
        bytes[40..44].copy_from_slice(&u32::MAX.to_le_bytes()); // data size
        std::fs::write(&path, &bytes).unwrap();
        let info = wav_info(&path).unwrap();
        assert_eq!(info.bits_per_sample, 0);
        assert!(info.duration_secs > 86_400.0, "{info:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn synthesize_relative_output_and_duplicate_progress() {
        use crate::test_support::{place_ready_ai_model, temp_dir, wav_bytes, write_script};
        let dir = temp_dir("tts-relative");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model(TTS_MODEL_ID).unwrap());
        let produced = dir.join("produced.wav");
        std::fs::write(&produced, wav_bytes(24_000, 1, 16, 48_000)).unwrap();
        // Engine reports the same percent twice; the sink
        // must see it once.
        let fake = write_script(
            &dir,
            "sherpa-dup-progress",
            &format!(
                "echo 'sample=100, progress=0.500000'\n\
                 echo 'sample=101, progress=0.500000'\n\
                 out=''; for a in \"$@\"; do case \"$a\" in --output-filename=*) out=\"${{a#--output-filename=}}\";; esac; done\n\
                 cp {} \"$out\"",
                produced.display()
            ),
        );
        // Bare relative output name: no parent directory to
        // create; the file lands in the working directory.
        let output = PathBuf::from(format!("strandcut-tts-relative-{}.wav", std::process::id()));
        let _ = std::fs::remove_file(&output);
        let cancel = AtomicBool::new(false);
        let mut progress = Vec::new();
        let duration = synthesize_tts_with_binary(
            &models,
            "hello",
            0,
            1.0,
            &output,
            Some(&fake),
            &cancel,
            |percent| progress.push(percent),
        )
        .unwrap();
        assert!((duration - 1.0).abs() < 1e-9, "{duration}");
        assert_eq!(progress, vec!["50%".to_string(), "100%".to_string()]);
        assert!(output.is_file());
        let _ = std::fs::remove_file(&output);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
