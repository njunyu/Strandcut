//! Speech denoise pipeline: 48 kHz WAV -> DPDFNet
//! (sherpa-onnx subprocess) -> denoised 48 kHz WAV.
//!
//! The model is user-downloaded (catalog id
//! `dpdfnet-48k`, ~11 MB) and the engine is the
//! `sherpa-onnx-offline-denoiser` binary discovered by
//! [`crate::engines::find_sherpa_binary`]. Resampling to
//! 48 kHz is the caller's job (ffmpeg in the app layer);
//! this function validates the rate and errors explicitly
//! instead of letting the engine silently misprocess.
//!
//! Strength semantics: the GUI slider is 0..=100 where
//! 100 = full denoising (no attenuation limit) and lower
//! values cap how much the noise floor may be pulled
//! down, which keeps some room tone and avoids pumping
//! artifacts on already-clean speech.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::catalog::ai_model;
use crate::engines::{find_sherpa_binary, run_child_lines, sherpa_command, SHERPA_MISSING};
use crate::models::{ai_model_file_path, ai_model_status, ModelStatus};
use crate::tts::wav_info;

/// Catalog id of the denoise model this pipeline runs.
pub const DENOISE_MODEL_ID: &str = "dpdfnet-48k";
/// The only sample rate the pinned DPDFNet model accepts.
pub const DENOISE_SAMPLE_RATE: u32 = 48_000;

/// Map a 0..=100 strength slider to DPDFNet's
/// attenuation limit in dB: 100 -> 0 (sherpa convention:
/// 0 = unlimited), 0 -> 30 dB cap, linear in between.
/// Out-of-range strengths clamp; non-finite input is
/// treated as full strength.
pub fn attenuation_limit_db_for_strength(strength: f64) -> f64 {
    if !strength.is_finite() {
        return 0.0;
    }
    let strength = strength.clamp(0.0, 100.0);
    (100.0 - strength) * 0.3
}

/// Denoise a 48 kHz WAV file into `output`.
///
/// `strength` is 0..=100 (see
/// [`attenuation_limit_db_for_strength`]). `progress`
/// receives display strings (`"denoising"`, then
/// `"done"`; the engine reports no intermediate percent).
/// Cancel kills the engine subprocess and removes the
/// partial output.
pub fn denoise_wav(
    models_dir: &Path,
    input: &Path,
    output: &Path,
    strength: f64,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<(), String> {
    denoise_wav_with_binary(
        models_dir,
        input,
        output,
        strength,
        find_sherpa_binary("sherpa-onnx-offline-denoiser").as_deref(),
        cancel,
        progress,
    )
}

/// [`denoise_wav`] with engine discovery injected
/// (`None` = engine not found), hermetic in tests with
/// a fake sherpa script.
#[allow(clippy::too_many_arguments)]
pub(crate) fn denoise_wav_with_binary(
    models_dir: &Path,
    input: &Path,
    output: &Path,
    strength: f64,
    binary: Option<&Path>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
) -> Result<(), String> {
    if !strength.is_finite() {
        return Err(format!("denoise strength must be 0..=100, got {strength}"));
    }
    let info = wav_info(input)?;
    if info.sample_rate != DENOISE_SAMPLE_RATE {
        return Err(format!(
            "denoise input must be {DENOISE_SAMPLE_RATE} Hz WAV, got {} Hz ({}); \
             resample to 48 kHz first",
            info.sample_rate,
            input.display()
        ));
    }
    let model = ai_model(DENOISE_MODEL_ID).expect("catalog contains denoise model");
    match ai_model_status(models_dir, model) {
        ModelStatus::Ready => {}
        ModelStatus::Missing => {
            return Err(format!(
                "DPDFNet denoise model is not downloaded yet ({}); download it first",
                model.size_label()
            ))
        }
        ModelStatus::Corrupt { .. } => {
            return Err("DPDFNet denoise model file is corrupt (size mismatch); \
                 delete and re-download"
                .to_string())
        }
    }
    let binary = binary.ok_or_else(|| SHERPA_MISSING.to_string())?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    let limit_db = attenuation_limit_db_for_strength(strength);
    let mut command = sherpa_command(binary);
    command
        .arg(format!(
            "--speech-denoiser-dpdfnet-model={}",
            ai_model_file_path(models_dir, model, "dpdfnet2_48khz_hr.onnx").display()
        ))
        .arg(format!(
            "--speech-denoiser-dpdfnet-attenuation-limit-db={limit_db:.2}"
        ))
        .arg(format!("--input-wav={}", input.display()))
        .arg(format!("--output-wav={}", output.display()));
    progress("denoising".to_string());
    let result = run_child_lines(command, cancel, "sherpa-onnx denoise", &mut |_| {});
    if let Err(message) = result {
        let _ = std::fs::remove_file(output);
        return Err(message);
    }
    if !output.is_file() {
        return Err("denoise engine produced no output file".to_string());
    }
    progress("done".to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_mapping() {
        assert_eq!(attenuation_limit_db_for_strength(100.0), 0.0);
        assert_eq!(attenuation_limit_db_for_strength(0.0), 30.0);
        assert!((attenuation_limit_db_for_strength(60.0) - 12.0).abs() < 1e-9);
        assert!((attenuation_limit_db_for_strength(50.0) - 15.0).abs() < 1e-9);
        // Clamps and non-finite.
        assert_eq!(attenuation_limit_db_for_strength(150.0), 0.0);
        assert_eq!(attenuation_limit_db_for_strength(-5.0), 30.0);
        assert_eq!(attenuation_limit_db_for_strength(f64::NAN), 0.0);
    }

    #[test]
    fn rejects_wrong_sample_rate_and_missing_model() {
        // Minimal 16 kHz WAV header + tiny data chunk.
        let dir = std::env::temp_dir().join(format!("strandcut-ai-denoise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("in16.wav");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&16_000u32.to_le_bytes());
        bytes.extend_from_slice(&32_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(&input, &bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let err = denoise_wav(
            Path::new("/nonexistent-models"),
            &input,
            &dir.join("out.wav"),
            100.0,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("48000"), "{err}");
        // Missing input file is an explicit error too.
        assert!(denoise_wav(
            Path::new("/nonexistent-models"),
            &dir.join("nope.wav"),
            &dir.join("out.wav"),
            100.0,
            &cancel,
            |_| {},
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strength_and_input_validation() {
        use crate::test_support::{temp_dir, wav_bytes};
        // Attenuation mapping is monotonic decreasing.
        let mut previous = f64::INFINITY;
        for strength in [0.0, 25.0, 50.0, 75.0, 100.0] {
            let limit = attenuation_limit_db_for_strength(strength);
            assert!(limit < previous, "{strength} -> {limit}");
            previous = limit;
        }
        assert_eq!(attenuation_limit_db_for_strength(f64::INFINITY), 0.0);

        let dir = temp_dir("denoise-validation");
        let input = dir.join("in48.wav");
        std::fs::write(&input, wav_bytes(48_000, 1, 16, 9_600)).unwrap();
        let cancel = AtomicBool::new(false);
        // Non-finite strength errors before anything else.
        for strength in [f64::NAN, f64::INFINITY] {
            let err = denoise_wav_with_binary(
                &dir,
                &input,
                &dir.join("out.wav"),
                strength,
                None,
                &cancel,
                |_| {},
            )
            .unwrap_err();
            assert!(err.contains("strength must be 0..=100"), "{err}");
        }
        // Valid 48k input, missing model.
        let err = denoise_wav_with_binary(
            &dir.join("no-models"),
            &input,
            &dir.join("out.wav"),
            100.0,
            None,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("not downloaded"), "{err}");
        // Corrupt model file.
        crate::test_support::sparse_file(&dir.join("dpdfnet2_48khz_hr.onnx"), 10);
        let err = denoise_wav_with_binary(
            &dir,
            &input,
            &dir.join("out.wav"),
            100.0,
            None,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("corrupt"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn denoise_with_fake_sherpa() {
        use crate::test_support::{place_ready_ai_model, temp_dir, wav_bytes, write_script};
        let dir = temp_dir("denoise-fake");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model(DENOISE_MODEL_ID).unwrap());
        let input = dir.join("in.wav");
        std::fs::write(&input, wav_bytes(48_000, 1, 16, 48_000)).unwrap();
        let cancel = AtomicBool::new(false);

        // Missing engine with ready model.
        let err = denoise_wav_with_binary(
            &models,
            &input,
            &dir.join("out.wav"),
            100.0,
            None,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, SHERPA_MISSING);

        // Fake engine copies input to output; check the
        // attenuation-limit mapping in its arguments.
        let args_file = dir.join("args.txt");
        let fake = write_script(
            &dir,
            "sherpa-onnx-offline-denoiser",
            &format!(
                "echo \"$@\" > {}\n\
                 in=''; out=''\n\
                 for a in \"$@\"; do case \"$a\" in --input-wav=*) in=\"${{a#--input-wav=}}\";; --output-wav=*) out=\"${{a#--output-wav=}}\";; esac; done\n\
                 cp \"$in\" \"$out\"",
                args_file.display()
            ),
        );
        let output = dir.join("nested/out.wav");
        let mut progress = Vec::new();
        denoise_wav_with_binary(
            &models,
            &input,
            &output,
            60.0,
            Some(&fake),
            &cancel,
            |stage| progress.push(stage),
        )
        .unwrap();
        assert_eq!(progress, vec!["denoising".to_string(), "done".to_string()]);
        assert_eq!(
            std::fs::read(&output).unwrap(),
            std::fs::read(&input).unwrap()
        );
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(
            args.contains("--speech-denoiser-dpdfnet-attenuation-limit-db=12.00"),
            "{args}"
        );
        assert!(args.contains("dpdfnet2_48khz_hr.onnx"), "{args}");
        assert!(
            args.contains(&format!("--input-wav={}", input.display())),
            "{args}"
        );

        // Full strength maps to 0.00 (unlimited).
        denoise_wav_with_binary(
            &models,
            &input,
            &output,
            100.0,
            Some(&fake),
            &cancel,
            |_| {},
        )
        .unwrap();
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("attenuation-limit-db=0.00"), "{args}");

        // Engine failure removes partial output.
        std::fs::write(&output, b"partial").unwrap();
        let failing = write_script(
            &dir,
            "denoiser-fail",
            "echo 'model load failed' >&2; exit 1",
        );
        let err = denoise_wav_with_binary(
            &models,
            &input,
            &output,
            50.0,
            Some(&failing),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("sherpa-onnx denoise failed"), "{err}");
        assert!(err.contains("model load failed"), "{err}");
        assert!(!output.exists());

        // Engine produces no file.
        let silent = write_script(&dir, "denoiser-silent", "exit 0");
        let err = denoise_wav_with_binary(
            &models,
            &input,
            &output,
            50.0,
            Some(&silent),
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("produced no output"), "{err}");

        // Cancel kills a hung engine.
        let slow = write_script(&dir, "denoiser-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = denoise_wav_with_binary(
            &models,
            &input,
            &output,
            50.0,
            Some(&slow),
            &cancelled,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "sherpa-onnx denoise cancelled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn denoise_output_parent_blocker() {
        use crate::test_support::{place_ready_ai_model, temp_dir, wav_bytes};
        let dir = temp_dir("denoise-blocker");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model(DENOISE_MODEL_ID).unwrap());
        let input = dir.join("in.wav");
        std::fs::write(&input, wav_bytes(48_000, 1, 16, 9_600)).unwrap();
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let cancel = AtomicBool::new(false);
        let err = denoise_wav_with_binary(
            &models,
            &input,
            &blocker.join("out.wav"),
            50.0,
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

    #[cfg(unix)]
    #[test]
    fn denoise_relative_output_path() {
        use crate::test_support::{place_ready_ai_model, temp_dir, wav_bytes, write_script};
        let dir = temp_dir("denoise-relative");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model(DENOISE_MODEL_ID).unwrap());
        let input = dir.join("in.wav");
        std::fs::write(&input, wav_bytes(48_000, 1, 16, 48_000)).unwrap();
        let fake = write_script(
            &dir,
            "denoiser-copy",
            "in=''; out=''; for a in \"$@\"; do case \"$a\" in --input-wav=*) in=\"${a#--input-wav=}\";; --output-wav=*) out=\"${a#--output-wav=}\";; esac; done; cp \"$in\" \"$out\"",
        );
        // Bare relative output name: no parent to create.
        let output = PathBuf::from(format!(
            "strandcut-denoise-relative-{}.wav",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&output);
        let cancel = AtomicBool::new(false);
        let mut progress = Vec::new();
        denoise_wav_with_binary(
            &models,
            &input,
            &output,
            80.0,
            Some(&fake),
            &cancel,
            |stage| progress.push(stage),
        )
        .unwrap();
        assert_eq!(progress, vec!["denoising".to_string(), "done".to_string()]);
        assert!(output.is_file());
        let _ = std::fs::remove_file(&output);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
