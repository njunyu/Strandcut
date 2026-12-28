//! Real-engine integration tests for TTS / denoise /
//! background removal, gated on environment so CI without
//! the sherpa-onnx binaries and model files stays green:
//!
//! ```sh
//! STRANDCUT_AI_E2E=1 \
//! STRANDCUT_SHERPA_DIR=/path/to/sherpa-onnx/bin \
//! cargo test -p strandcut-ai --test ai_tools_e2e -- --nocapture
//! ```
//!
//! Assets default to `~/workspace/strandcut-ai2` (override
//! with `STRANDCUT_AI_E2E_ASSETS`): a directory laid out
//! like a models dir — `kokoro-int8-multi-lang-v1_1/…`,
//! `dpdfnet2_48khz_hr.onnx`, `modnet_quantized.onnx` —
//! plus samples `noisy48.wav` (48 kHz speech + noise,
//! noise-only head) and `portrait.jpg`. The ONNX Runtime
//! library is found through `STRANDCUT_SHERPA_DIR/../lib`.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use strandcut_ai::{
    ai_model, ai_model_status, denoise_wav, find_onnxruntime, find_sherpa_binary, matte_image_file,
    matte_video_segment, psnr_db, stabilize_video_segment, synthesize_tts, upscale_image_file,
    upscale_video_segment, vidstab_available, MatteQuality, ModelStatus, StabilizeMode,
    StabilizeParams, UpscaleScale,
};

fn assets_dir() -> Option<PathBuf> {
    if std::env::var("STRANDCUT_AI_E2E").as_deref() != Ok("1") {
        eprintln!("skipping: STRANDCUT_AI_E2E=1 not set");
        return None;
    }
    let dir = std::env::var("STRANDCUT_AI_E2E_ASSETS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("workspace/strandcut-ai2")
        });
    for id in [
        "kokoro-int8-multi-lang-v1_1",
        "dpdfnet-48k",
        "modnet",
        "realesr-general-x4v3",
    ] {
        let model = ai_model(id).unwrap();
        assert_eq!(
            ai_model_status(&dir, model),
            ModelStatus::Ready,
            "{id} not ready under {}",
            dir.display()
        );
    }
    assert!(
        find_sherpa_binary("sherpa-onnx-offline-tts").is_some(),
        "set STRANDCUT_SHERPA_DIR to the sherpa-onnx bin directory"
    );
    assert!(
        find_onnxruntime().is_some(),
        "ONNX Runtime not found via STRANDCUT_SHERPA_DIR/../lib"
    );
    Some(dir)
}

fn temp_out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("strandcut-ai-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// RMS (linear, 0..1) of the first `secs` of a 16-bit
/// mono WAV, plus the peak absolute sample.
fn wav_rms_peak(path: &PathBuf, secs: f64) -> (f64, f64) {
    let bytes = std::fs::read(path).unwrap();
    let info = strandcut_ai::wav_info(path).unwrap();
    let data_at = bytes
        .windows(4)
        .position(|w| w == b"data")
        .expect("data chunk")
        + 8;
    let count = ((info.sample_rate as f64 * secs) as usize).min((bytes.len() - data_at) / 2);
    let mut sum = 0.0f64;
    let mut peak = 0.0f64;
    for i in 0..count {
        let sample = i16::from_le_bytes(
            bytes[data_at + i * 2..data_at + i * 2 + 2]
                .try_into()
                .unwrap(),
        ) as f64
            / 32768.0;
        sum += sample * sample;
        peak = peak.max(sample.abs());
    }
    ((sum / count.max(1) as f64).sqrt(), peak)
}

#[test]
fn kokoro_tts_english_and_chinese() {
    let Some(models) = assets_dir() else { return };
    let cancel = AtomicBool::new(false);

    let en_out = temp_out("tts-en.wav");
    let started = std::time::Instant::now();
    let duration = synthesize_tts(
        &models,
        "Hello from Strandcut. This is a local text to speech test.",
        0,
        1.0,
        &en_out,
        &cancel,
        |p| eprintln!("tts en {p}"),
    )
    .expect("english TTS");
    let (rms, peak) = wav_rms_peak(&en_out, duration);
    eprintln!(
        "TTS en sid0: {duration:.2}s audio in {:.2}s, rms {rms:.4}, peak {peak:.3}",
        started.elapsed().as_secs_f64()
    );
    assert!((1.0..10.0).contains(&duration), "duration {duration}");
    assert!(
        rms > 0.01 && peak > 0.1,
        "silent output? rms {rms} peak {peak}"
    );

    let zh_out = temp_out("tts-zh.wav");
    let started = std::time::Instant::now();
    let duration = synthesize_tts(
        &models,
        "你好，这是本地语音合成测试。今天是二零二六年十二月二十七日。",
        3,
        1.0,
        &zh_out,
        &cancel,
        |p| eprintln!("tts zh {p}"),
    )
    .expect("chinese TTS");
    let (rms, peak) = wav_rms_peak(&zh_out, duration);
    eprintln!(
        "TTS zh sid3: {duration:.2}s audio in {:.2}s, rms {rms:.4}, peak {peak:.3}",
        started.elapsed().as_secs_f64()
    );
    assert!((1.0..15.0).contains(&duration), "duration {duration}");
    assert!(
        rms > 0.01 && peak > 0.1,
        "silent output? rms {rms} peak {peak}"
    );
}

#[test]
fn dpdfnet_denoise_drops_noise_floor() {
    let Some(models) = assets_dir() else { return };
    let cancel = AtomicBool::new(false);
    let input = models.join("noisy48.wav");
    // First 0.9 s is noise only (verified by RMS profile).
    let (noise_rms, _) = wav_rms_peak(&input, 0.9);
    let noise_db = 20.0 * noise_rms.log10();

    let out = temp_out("denoised-full.wav");
    let started = std::time::Instant::now();
    denoise_wav(&models, &input, &out, 100.0, &cancel, |p| {
        eprintln!("denoise {p}")
    })
    .expect("denoise full strength");
    let (out_rms, _) = wav_rms_peak(&out, 0.9);
    let drop_db = noise_db - 20.0 * out_rms.max(1e-9).log10();
    eprintln!(
        "denoise strength=100: noise floor {noise_db:.1} dB -> {:.1} dB \
         (drop {drop_db:.1} dB) in {:.2}s",
        20.0 * out_rms.max(1e-9).log10(),
        started.elapsed().as_secs_f64()
    );
    assert!(drop_db > 20.0, "noise drop only {drop_db:.1} dB");

    // Strength 60 maps to a 12 dB attenuation limit; the
    // noise-only head should drop by about that much.
    let out = temp_out("denoised-60.wav");
    denoise_wav(&models, &input, &out, 60.0, &cancel, |_| {}).expect("denoise strength 60");
    let (out_rms, _) = wav_rms_peak(&out, 0.9);
    let drop_db = noise_db - 20.0 * out_rms.max(1e-9).log10();
    eprintln!("denoise strength=60 (12 dB limit): noise drop {drop_db:.1} dB");
    assert!(
        (8.0..16.0).contains(&drop_db),
        "expected ~12 dB drop, got {drop_db:.1} dB"
    );
}

/// Decode an image/video first frame to RGBA via ffmpeg
/// for alpha statistics.
fn decode_rgba(path: &PathBuf, width: u32, height: u32) -> Vec<u8> {
    decode_rgba_with(path, width, height, None)
}

fn decode_rgba_with(path: &PathBuf, width: u32, height: u32, decoder: Option<&str>) -> Vec<u8> {
    let mut command = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary());
    command.args(["-v", "error"]);
    if let Some(decoder) = decoder {
        command.args(["-c:v", decoder]);
    }
    let output = command
        .arg("-i")
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .output()
        .expect("ffmpeg decode");
    assert!(output.status.success(), "ffmpeg decode failed");
    assert_eq!(output.stdout.len(), width as usize * height as usize * 4);
    output.stdout
}

fn alpha_mean(rgba: &[u8], width: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> f64 {
    let mut sum = 0u64;
    let mut count = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            sum += rgba[(y as usize * width as usize + x as usize) * 4 + 3] as u64;
            count += 1;
        }
    }
    sum as f64 / count as f64 / 255.0
}

#[test]
fn modnet_matte_image_corners_and_center() {
    let Some(models) = assets_dir() else { return };
    let cancel = AtomicBool::new(false);
    let out = temp_out("portrait-matte.png");
    let started = std::time::Instant::now();
    let (width, height) = matte_image_file(
        &models,
        &models.join("portrait.jpg"),
        &out,
        MatteQuality::Balanced,
        &cancel,
        |p| eprintln!("matte image {p}"),
    )
    .expect("matte image");
    eprintln!(
        "matte image {width}x{height} in {:.2}s",
        started.elapsed().as_secs_f64()
    );
    assert_eq!((width, height), (640, 564));
    let rgba = decode_rgba(&out, width, height);
    let corner = 48;
    let corners = [
        alpha_mean(&rgba, width, 0, 0, corner, corner),
        alpha_mean(&rgba, width, width - corner, 0, width, corner),
        alpha_mean(&rgba, width, 0, height - corner, corner, height),
        alpha_mean(&rgba, width, width - corner, height - corner, width, height),
    ];
    // Central region where the subject sits.
    let center = alpha_mean(
        &rgba,
        width,
        width * 2 / 5,
        height / 4,
        width * 3 / 5,
        height * 3 / 4,
    );
    eprintln!("matte alpha corners {corners:?} center {center:.3}");
    for (i, value) in corners.iter().enumerate() {
        assert!(*value < 0.1, "corner {i} alpha {value:.3} not transparent");
    }
    assert!(center > 0.5, "center alpha {center:.3} not foreground");
}

#[test]
fn modnet_matte_video_segment_webm_alpha() {
    let Some(models) = assets_dir() else { return };
    let cancel = AtomicBool::new(false);
    // Synthetic clip: looped portrait + sine audio, so the
    // segment path exercises decode, per-frame matting,
    // VP9 alpha encode and Opus muxing.
    let clip = temp_out("portrait-clip.mp4");
    let status = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args(["-y", "-v", "error", "-loop", "1", "-i"])
        .arg(models.join("portrait.jpg"))
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "2",
            "-r",
            "10",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&clip)
        .status()
        .expect("ffmpeg make clip");
    assert!(status.success());

    let out = temp_out("portrait-matte.webm");
    let started = std::time::Instant::now();
    let info = matte_video_segment(
        &models,
        &clip,
        &out,
        0.5,
        1.0,
        5.0,
        MatteQuality::Fast,
        &cancel,
        |p| eprintln!("matte video {p}"),
    )
    .expect("matte video segment");
    eprintln!(
        "matte video {}x{} {} frames, {:.3}s/frame inference, {:.2}s total",
        info.width,
        info.height,
        info.frames,
        info.seconds_per_frame,
        started.elapsed().as_secs_f64()
    );
    assert_eq!((info.width, info.height), (640, 564));
    assert!((4..=6).contains(&info.frames), "frames {}", info.frames);
    assert!(info.seconds_per_frame > 0.0);

    // Alpha survives VP9 yuva420p: corners transparent.
    // (ffmpeg's native VP9 decoder drops alpha; libvpx
    // exposes yuva420p.)
    let rgba = decode_rgba_with(&out, info.width, info.height, Some("libvpx-vp9"));
    let corner_alpha = alpha_mean(&rgba, info.width, 0, 0, 48, 48);
    let center_alpha = alpha_mean(
        &rgba,
        info.width,
        info.width * 2 / 5,
        info.height / 4,
        info.width * 3 / 5,
        info.height * 3 / 4,
    );
    eprintln!("webm alpha corner {corner_alpha:.3} center {center_alpha:.3}");
    assert!(corner_alpha < 0.1, "webm corner alpha {corner_alpha:.3}");
    assert!(center_alpha > 0.5, "webm center alpha {center_alpha:.3}");

    // Audio track muxed from the source segment.
    let probe = std::process::Command::new(strandcut_ai::ffprobe_binary())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&out)
        .output()
        .expect("ffprobe webm");
    let codec = String::from_utf8_lossy(&probe.stdout).trim().to_string();
    eprintln!("webm audio codec: {codec}");
    assert_eq!(codec, "opus");
}

/// Mean absolute horizontal+vertical gradient (detail
/// energy) of an RGBA frame, luma only.
fn gradient_energy(rgba: &[u8], width: u32, height: u32) -> f64 {
    let luma = |x: u32, y: u32| -> f64 {
        let i = (y as usize * width as usize + x as usize) * 4;
        0.299 * rgba[i] as f64 + 0.587 * rgba[i + 1] as f64 + 0.114 * rgba[i + 2] as f64
    };
    let mut sum = 0.0;
    let mut count = 0u64;
    for y in 0..height - 1 {
        for x in 0..width - 1 {
            sum += (luma(x + 1, y) - luma(x, y)).abs() + (luma(x, y + 1) - luma(x, y)).abs();
            count += 1;
        }
    }
    sum / count.max(1) as f64
}

fn ffmpeg_ok(args: &[&str], output: &PathBuf) {
    let status = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args(args)
        .arg(output)
        .status()
        .expect("ffmpeg");
    assert!(status.success(), "ffmpeg {args:?} failed");
}

#[test]
fn realesrgan_upscale_image_beats_bilinear_detail() {
    let Some(models) = assets_dir() else { return };
    let cancel = AtomicBool::new(false);
    // Ground truth: detailed synthetic frame; low-res:
    // lanczos downscale to 1/4. Model 4x vs bilinear 4x
    // are both compared back against the ground truth.
    let truth = temp_out("upscale-truth.png");
    ffmpeg_ok(
        &[
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=512x384:rate=1",
            "-frames:v",
            "1",
        ],
        &truth,
    );
    let low = temp_out("upscale-low.png");
    ffmpeg_ok(
        &[
            "-y",
            "-v",
            "error",
            "-i",
            truth.to_str().unwrap(),
            "-vf",
            "scale=128:96:flags=lanczos",
            "-frames:v",
            "1",
        ],
        &low,
    );
    let bilinear = temp_out("upscale-bilinear.png");
    ffmpeg_ok(
        &[
            "-y",
            "-v",
            "error",
            "-i",
            low.to_str().unwrap(),
            "-vf",
            "scale=512:384:flags=bilinear",
            "-frames:v",
            "1",
        ],
        &bilinear,
    );
    let out = temp_out("upscale-4x.png");
    let started = std::time::Instant::now();
    let (width, height) = upscale_image_file(&models, &low, &out, UpscaleScale::X4, &cancel, |p| {
        eprintln!("upscale image {p}")
    })
    .expect("upscale image 4x");
    let secs = started.elapsed().as_secs_f64();
    assert_eq!((width, height), (512, 384));
    let truth_rgba = decode_rgba(&truth, 512, 384);
    let model_rgba = decode_rgba(&out, 512, 384);
    let bilinear_rgba = decode_rgba(&bilinear, 512, 384);
    let model_psnr = psnr_db(&model_rgba, &truth_rgba, 4);
    let bilinear_psnr = psnr_db(&bilinear_rgba, &truth_rgba, 4);
    let truth_grad = gradient_energy(&truth_rgba, 512, 384);
    let model_grad = gradient_energy(&model_rgba, 512, 384);
    let bilinear_grad = gradient_energy(&bilinear_rgba, 512, 384);
    eprintln!(
        "upscale 128x96->512x384 in {secs:.2}s; PSNR model {model_psnr:.2} dB vs \
         bilinear {bilinear_psnr:.2} dB; gradient energy truth {truth_grad:.2}, \
         model {model_grad:.2}, bilinear {bilinear_grad:.2}"
    );
    // Detail recovery: model gradient energy must land
    // closer to the ground truth than bilinear's.
    assert!(
        (model_grad - truth_grad).abs() < (bilinear_grad - truth_grad).abs(),
        "model detail {model_grad:.2} not closer to truth {truth_grad:.2} \
         than bilinear {bilinear_grad:.2}"
    );
    assert!(
        model_psnr > bilinear_psnr - 3.0,
        "model PSNR {model_psnr:.2} far below bilinear {bilinear_psnr:.2}"
    );

    // 2x path dimensions.
    let out2 = temp_out("upscale-2x.png");
    let (width, height) =
        upscale_image_file(&models, &low, &out2, UpscaleScale::X2, &cancel, |_| {})
            .expect("upscale image 2x");
    assert_eq!((width, height), (256, 192));
}

#[test]
fn realesrgan_upscale_video_segment_keeps_audio() {
    let Some(models) = assets_dir() else { return };
    let cancel = AtomicBool::new(false);
    let clip = temp_out("upscale-clip.mp4");
    ffmpeg_ok(
        &[
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ],
        &clip,
    );
    let out = temp_out("upscale-clip-2x.mp4");
    let info = upscale_video_segment(
        &models,
        &clip,
        &out,
        0.0,
        1.0,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |p| eprintln!("upscale video {p}"),
    )
    .expect("upscale video segment");
    eprintln!(
        "upscale video {}x{} {} frames, {:.3}s/frame inference",
        info.width, info.height, info.frames, info.seconds_per_frame
    );
    assert_eq!((info.width, info.height), (320, 240));
    assert!((9..=11).contains(&info.frames), "frames {}", info.frames);
    let probe = std::process::Command::new(strandcut_ai::ffprobe_binary())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&out)
        .output()
        .expect("ffprobe upscale output");
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "aac");
}

/// Estimate frame-to-frame translation of a grayscale
/// frame pair by exhaustive search over +-16 px shifts
/// (mean absolute difference on the overlap). Returns
/// the best (dx, dy).
fn estimate_shift(a: &[u8], b: &[u8], width: u32, height: u32) -> (i32, i32) {
    let gray = |frame: &[u8], x: u32, y: u32| -> i32 {
        frame[(y as usize * width as usize + x as usize) * 4] as i32
    };
    let mut best = (0, 0);
    let mut best_cost = f64::MAX;
    for dy in -16..=16i32 {
        for dx in -16..=16i32 {
            let mut sum = 0u64;
            let mut count = 0u64;
            for y in 20..height - 20 {
                for x in 20..width - 20 {
                    let bx = x as i32 + dx;
                    let by = y as i32 + dy;
                    if bx < 0 || by < 0 || bx >= width as i32 || by >= height as i32 {
                        continue;
                    }
                    sum += (gray(a, x, y) - gray(b, bx as u32, by as u32)).unsigned_abs() as u64;
                    count += 1;
                }
            }
            let cost = sum as f64 / count.max(1) as f64;
            if cost < best_cost {
                best_cost = cost;
                best = (dx, dy);
            }
        }
    }
    best
}

fn frame_shifts(path: &PathBuf, width: u32, height: u32, frames: usize) -> Vec<(i32, i32)> {
    let output = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-vf",
            &format!("scale={width}:{height}"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .output()
        .expect("ffmpeg decode frames");
    assert!(output.status.success());
    let frame_bytes = width as usize * height as usize * 4;
    let decoded = output.stdout.len() / frame_bytes;
    let count = decoded.min(frames);
    (1..count)
        .map(|i| {
            estimate_shift(
                &output.stdout[(i - 1) * frame_bytes..i * frame_bytes],
                &output.stdout[i * frame_bytes..(i + 1) * frame_bytes],
                width,
                height,
            )
        })
        .collect()
}

fn shift_variance(shifts: &[(i32, i32)]) -> f64 {
    let n = shifts.len().max(1) as f64;
    let mean_x = shifts.iter().map(|s| s.0 as f64).sum::<f64>() / n;
    let mean_y = shifts.iter().map(|s| s.1 as f64).sum::<f64>() / n;
    shifts
        .iter()
        .map(|s| (s.0 as f64 - mean_x).powi(2) + (s.1 as f64 - mean_y).powi(2))
        .sum::<f64>()
        / n
}

#[test]
fn vidstab_stabilize_reduces_jitter() {
    let Some(_models) = assets_dir() else { return };
    assert!(vidstab_available(), "ffmpeg vidstab filters missing");
    let cancel = AtomicBool::new(false);
    // Shaky clip: static detailed pattern (testsrc2 first
    // frame looped) cropped with a known sinusoidal
    // offset, plus sine audio.
    let still = temp_out("stab-still.png");
    ffmpeg_ok(
        &[
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=400x300:rate=1",
            "-frames:v",
            "1",
        ],
        &still,
    );
    let shaky = temp_out("stab-shaky.mp4");
    ffmpeg_ok(
        &[
            "-y",
            "-v",
            "error",
            "-loop",
            "1",
            "-i",
            still.to_str().unwrap(),
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-vf",
            "crop=320:240:x='40+12*sin(2*PI*t*1.7)':y='30+9*cos(2*PI*t*2.3)',fps=30",
            "-t",
            "3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ],
        &shaky,
    );
    let before = frame_shifts(&shaky, 320, 240, 60);
    let before_var = shift_variance(&before);
    let out = temp_out("stab-fixed.mp4");
    let info = stabilize_video_segment(
        &shaky,
        &out,
        0.0,
        3.0,
        30.0,
        StabilizeParams {
            strength: 80.0,
            mode: StabilizeMode::Crop,
        },
        &cancel,
        |p| eprintln!("stabilize {p}"),
    )
    .expect("stabilize segment");
    let after = frame_shifts(&out, 320, 240, 60);
    let after_var = shift_variance(&after);
    eprintln!(
        "stabilize {}x{} {} frames; frame-shift variance {before_var:.2} -> \
         {after_var:.2} px^2 (before {before:?} after {after:?})",
        info.width, info.height, info.frames
    );
    assert_eq!((info.width, info.height), (320, 240));
    assert!(
        after_var < before_var * 0.35,
        "jitter variance {before_var:.2} -> {after_var:.2} not reduced enough"
    );
    // Audio kept.
    let probe = std::process::Command::new(strandcut_ai::ffprobe_binary())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&out)
        .output()
        .expect("ffprobe stabilized output");
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "aac");
}
