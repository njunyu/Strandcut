//! Tests for upscale (split from upscale.rs to stay under the 1500-line cap).
use super::*;
use crate::catalog::ai_model;

use super::*;

#[test]
fn scale_parse_and_factor() {
    assert_eq!(UpscaleScale::parse("2"), Some(UpscaleScale::X2));
    assert_eq!(UpscaleScale::parse("4x"), Some(UpscaleScale::X4));
    assert_eq!(UpscaleScale::parse("3"), None);
    assert_eq!(UpscaleScale::X2.factor(), 2);
    assert_eq!(UpscaleScale::default(), UpscaleScale::X2);
}

#[test]
fn tile_cores_cover_exactly() {
    // Small frame: one tile.
    assert_eq!(
        tile_cores(320, 240),
        vec![(0, 0, 256, 240), (256, 0, 64, 240)]
    );
    assert_eq!(tile_cores(100, 80), vec![(0, 0, 100, 80)]);
    // 640x480: 3x2 tiles, exact coverage, no overlap
    // in cores.
    let tiles = tile_cores(640, 480);
    assert_eq!(tiles.len(), 6);
    let area: u32 = tiles.iter().map(|t| t.2 * t.3).sum();
    assert_eq!(area, 640 * 480);
    for (x, y, w, h) in &tiles {
        assert!(*w <= TILE_CORE && *h <= TILE_CORE);
        assert!(x + w <= 640 && y + h <= 480);
    }
    assert!(tile_cores(0, 10).is_empty());
}

#[test]
fn feather_weights() {
    // Window 288 wide, core [16, 272): overlap ramps.
    assert!(feather(0, 16, 256, 288) < 0.1);
    assert!((feather(15, 16, 256, 288) - 16.0 / 17.0).abs() < 1e-6);
    assert_eq!(feather(16, 16, 256, 288), 1.0);
    assert_eq!(feather(271, 16, 256, 288), 1.0);
    assert!(feather(287, 16, 256, 288) < 0.1);
    // Frame-edge tile (core starts at 0): no ramp.
    assert_eq!(feather(0, 0, 256, 272), 1.0);
    // Adjacent tiles (640-wide frame: left window
    // [0,272) core [0,256), right window [240,528)
    // core local [16,272)): in the shared overlap
    // 240..272 both weights are positive and the
    // incoming tile's share grows monotonically; the
    // blend normalizes by total weight, so an exact
    // partition of unity is not required.
    let mut previous_share = -1.0f32;
    for pos in 240..272u32 {
        let left = feather(pos, 0, 256, 272);
        let right = feather(pos - 240, 16, 256, 288);
        assert!(left > 0.0 && right > 0.0, "pos {pos}: {left} {right}");
        let share = right / (left + right);
        assert!(share >= previous_share, "pos {pos}: share {share}");
        previous_share = share;
    }
}

#[test]
fn psnr_pure() {
    let a = vec![100u8, 100, 100, 255];
    assert_eq!(psnr_db(&a, &a, 4), f64::INFINITY);
    // Alpha difference is ignored.
    let b = vec![100u8, 100, 100, 0];
    assert_eq!(psnr_db(&a, &b, 4), f64::INFINITY);
    // Off by 255 on every channel: MSE=255^2 -> 0 dB.
    let c = vec![0u8, 0, 0, 255];
    let d = vec![255u8, 255, 255, 255];
    assert!(psnr_db(&c, &d, 4).abs() < 1e-9);
    assert_eq!(psnr_db(&[], &[], 4), f64::INFINITY);
}

#[test]
fn output_cap_explicit() {
    assert!(check_output_cap(1920, 1080, UpscaleScale::X2, 3840).is_ok());
    let err = check_output_cap(1920, 1080, UpscaleScale::X4, 3840).unwrap_err();
    assert!(err.contains("7680x4320"), "{err}");
    assert!(err.contains("cap"), "{err}");
}

#[test]
fn load_missing_model_is_explicit() {
    let err = UpscaleEngine::load(Path::new("/nonexistent-models"))
        .err()
        .expect("missing model must error");
    assert!(err.contains("not downloaded"), "{err}");
}

#[test]
fn scale_parse_variants() {
    assert_eq!(UpscaleScale::parse(" x2 "), Some(UpscaleScale::X2));
    assert_eq!(UpscaleScale::parse("X4"), Some(UpscaleScale::X4));
    assert_eq!(UpscaleScale::parse(""), None);
    assert_eq!(UpscaleScale::X4.factor(), 4);
    // Cap boundary: exactly at cap is allowed.
    assert!(check_output_cap(960, 540, UpscaleScale::X4, 3840).is_ok());
    assert!(check_output_cap(961, 540, UpscaleScale::X4, 3840).is_err());
    // Portrait long side governs.
    let err = check_output_cap(540, 1920, UpscaleScale::X4, 3840).unwrap_err();
    assert!(err.contains("2160x7680"), "{err}");
}

#[test]
fn psnr_channels_and_partial() {
    // RGB (3ch): one channel off by 255 of 3 -> MSE
    // 255^2/3 -> 10*log10(3) dB.
    let psnr = psnr_db(&[0, 0, 0], &[255, 0, 0], 3);
    assert!((psnr - 10.0 * 3.0f64.log10()).abs() < 1e-9, "{psnr}");
    // Single channel, half scale error.
    let psnr = psnr_db(&[0], &[128], 1);
    let expected = 10.0 * (255.0f64 * 255.0 / (128.0 * 128.0)).log10();
    assert!((psnr - expected).abs() < 1e-9, "{psnr}");
    // Unequal lengths compare the common prefix.
    assert_eq!(psnr_db(&[10, 20, 30, 40], &[10, 20, 30], 3), f64::INFINITY);
}

/// Fake 4x tile run: nearest-neighbor replication of
/// the input RGB, as [0,1] planes. Deterministic, so
/// blended output pixels are exactly predictable.
fn nearest_tile(rgba: &[u8], width: u32, height: u32) -> Result<Vec<f32>, String> {
    let (out_w, out_h) = (width * 4, height * 4);
    let mut planes = vec![0.0f32; 3 * (out_w * out_h) as usize];
    for channel in 0..3 {
        for y in 0..out_h {
            for x in 0..out_w {
                let src = ((y / 4) * width + (x / 4)) as usize;
                planes[channel * (out_w * out_h) as usize + (y * out_w + x) as usize] =
                    rgba[src * 4 + channel] as f32 / 255.0;
            }
        }
    }
    Ok(planes)
}

#[test]
fn upscale_rgba_with_fake_tiles() {
    let cancel = AtomicBool::new(false);
    // 8x4: left half red-ish, right half blue-ish,
    // alpha gradient.
    let mut rgba = Vec::new();
    for _y in 0..4 {
        for x in 0..8 {
            if x < 4 {
                rgba.extend_from_slice(&[200, 10, 20, 255]);
            } else {
                rgba.extend_from_slice(&[20, 10, 200, 0]);
            }
        }
    }
    let (out, out_w, out_h) =
        upscale_rgba_with(&rgba, 8, 4, UpscaleScale::X4, &cancel, &mut nearest_tile).unwrap();
    assert_eq!((out_w, out_h), (32, 16));
    assert_eq!(out.len(), 32 * 16 * 4);
    let pixel = |x: u32, y: u32| {
        let i = ((y * out_w + x) * 4) as usize;
        [out[i], out[i + 1], out[i + 2], out[i + 3]]
    };
    assert_eq!(pixel(0, 0), [200, 10, 20, 255]);
    assert_eq!(pixel(31, 15), [20, 10, 200, 0]);
    assert_eq!(pixel(15, 8)[0], 200);
    assert_eq!(pixel(16, 8)[2], 200);

    // 2x is the 4x result downsampled: solid color
    // stays exact, dims double.
    let solid: Vec<u8> = (0..16 * 16).flat_map(|_| [90, 120, 30, 200]).collect();
    let (out, out_w, out_h) =
        upscale_rgba_with(&solid, 16, 16, UpscaleScale::X2, &cancel, &mut nearest_tile).unwrap();
    assert_eq!((out_w, out_h), (32, 32));
    assert!(out.chunks(4).all(|px| px == [90, 120, 30, 200]));

    // Validation errors.
    assert!(
        upscale_rgba_with(&solid, 0, 16, UpscaleScale::X2, &cancel, &mut nearest_tile)
            .unwrap_err()
            .contains("zero dimensions")
    );
    assert!(upscale_rgba_with(
        &solid[..100],
        16,
        16,
        UpscaleScale::X2,
        &cancel,
        &mut nearest_tile
    )
    .unwrap_err()
    .contains("buffer too small"));
    // Tile failure propagates.
    let err = upscale_rgba_with(&solid, 16, 16, UpscaleScale::X4, &cancel, &mut |_, _, _| {
        Err("tile boom".to_string())
    })
    .unwrap_err();
    assert_eq!(err, "tile boom");
    // Preset cancel stops before the first tile.
    let cancelled = AtomicBool::new(true);
    let err = upscale_rgba_with(
        &solid,
        16,
        16,
        UpscaleScale::X4,
        &cancelled,
        &mut nearest_tile,
    )
    .unwrap_err();
    assert_eq!(err, "upscale cancelled");
}

#[test]
fn upscale_rgba_tiled_blend_and_mid_cancel() {
    // 600x40 crosses tile cores (256) with overlaps:
    // constant tile output must blend to the constant
    // everywhere (feather weights normalize).
    let rgba: Vec<u8> = (0..600 * 40).flat_map(|_| [0, 0, 0, 255]).collect();
    let cancel = AtomicBool::new(false);
    let mut tiles = 0usize;
    let (out, out_w, out_h) = upscale_rgba_with(
        &rgba,
        600,
        40,
        UpscaleScale::X4,
        &cancel,
        &mut |_tile, w, h| {
            tiles += 1;
            Ok(vec![0.5; 3 * (w * 4 * h * 4) as usize])
        },
    )
    .unwrap();
    assert_eq!((out_w, out_h), (2400, 160));
    assert_eq!(tiles, 3, "600 wide = 3 tile cores");
    assert!(out.chunks(4).all(|px| px == [128, 128, 128, 255]));

    // Cancel raised by the first tile stops the next.
    let cancel = AtomicBool::new(false);
    let err = upscale_rgba_with(
        &rgba,
        600,
        40,
        UpscaleScale::X4,
        &cancel,
        &mut |tile, w, h| {
            cancel.store(true, Ordering::Relaxed);
            nearest_tile(tile, w, h)
        },
    )
    .unwrap_err();
    assert_eq!(err, "upscale cancelled");
}

#[test]
fn load_corrupt_and_ready_without_runtime() {
    use crate::test_support::{place_ready_ai_model, sparse_file, temp_dir};
    let dir = temp_dir("upscale-load");
    let model = ai_model(UPSCALE_MODEL_ID).unwrap();
    sparse_file(&dir.join("realesr-general-x4v3.onnx"), 10);
    let err = UpscaleEngine::load_with_runtime(&dir, None)
        .err()
        .expect("corrupt model must error");
    assert!(err.contains("corrupt"), "{err}");
    place_ready_ai_model(&dir, model);
    let err = UpscaleEngine::load_with_runtime(&dir, None)
        .err()
        .expect("missing runtime must error");
    assert_eq!(err, crate::engines::ONNXRUNTIME_MISSING);
    let _ = std::fs::remove_dir_all(&dir);
}

fn nearest_upscaler() -> UpscaleFn {
    Box::new(
        |rgba: &[u8], width: u32, height: u32, scale: UpscaleScale, cancel: &AtomicBool| {
            upscale_rgba_with(rgba, width, height, scale, cancel, &mut nearest_tile)
        },
    )
}

#[test]
fn upscale_image_file_fake_engine_real_ffmpeg() {
    use crate::test_support::{ffmpeg_available, make_png, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("upscale-image");
    let input = make_png(&dir, "in.png", 40, 30);
    let cancel = AtomicBool::new(false);
    let mut stages = Vec::new();
    let output = dir.join("nested/out.png");
    let (out_w, out_h) = upscale_image_file_with(
        &input,
        &output,
        UpscaleScale::X2,
        &cancel,
        |stage| stages.push(stage),
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap();
    assert_eq!((out_w, out_h), (80, 60));
    assert_eq!(stages, vec!["decoding", "upscaling", "encoding", "done"]);
    let probe = crate::matte::probe_media(&output).unwrap();
    assert_eq!((probe.width, probe.height), (80, 60));

    // Loader / upscaler failures propagate.
    let err = upscale_image_file_with(
        &input,
        &dir.join("x.png"),
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Err("model missing".to_string()),
    )
    .unwrap_err();
    assert_eq!(err, "model missing");
    let err = upscale_image_file_with(
        &input,
        &dir.join("x.png"),
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || {
            Ok(Box::new(
                |_: &[u8], _: u32, _: u32, _: UpscaleScale, _: &AtomicBool| {
                    Err("upscale boom".to_string())
                },
            ) as UpscaleFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "upscale boom");

    // Output cap: 2100px at 4x exceeds the image cap,
    // refused before decoding/upscaling.
    let wide = make_png(&dir, "wide.png", 2100, 40);
    let err = upscale_image_file_with(
        &wide,
        &dir.join("x.png"),
        UpscaleScale::X4,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("8400x160"), "{err}");
    assert!(err.contains("8192px cap"), "{err}");

    // Cancel preset + missing model via public entry.
    let cancelled = AtomicBool::new(true);
    let err = upscale_image_file_with(
        &input,
        &dir.join("x.png"),
        UpscaleScale::X2,
        &cancelled,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert_eq!(err, "upscale cancelled");
    let err = upscale_image_file(
        &dir.join("no-models"),
        &input,
        &dir.join("x.png"),
        UpscaleScale::X2,
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("not downloaded"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upscale_video_segment_fake_engine_real_ffmpeg() {
    use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("upscale-video");
    let cancel = AtomicBool::new(false);
    let input = make_mp4(&dir, "in.mp4", 80, 60, 10, 0.5, true);
    let output = dir.join("out.mp4");
    let mut progress = Vec::new();
    let info = upscale_video_segment_with(
        &input,
        &output,
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |percent| progress.push(percent),
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap();
    assert_eq!((info.width, info.height), (160, 120));
    assert!(info.frames >= 4, "frames {}", info.frames);
    assert_eq!(progress.last().map(String::as_str), Some("100%"));
    let probe = crate::matte::probe_media(&output).unwrap();
    assert_eq!((probe.width, probe.height), (160, 120));
    assert!(probe.has_audio);

    // No-audio source.
    let silent = make_mp4(&dir, "silent.mp4", 64, 64, 10, 0.4, false);
    let silent_out = dir.join("silent.mp4");
    let info = upscale_video_segment_with(
        &silent,
        &silent_out,
        0.0,
        0.4,
        10.0,
        UpscaleScale::X4,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap();
    assert_eq!((info.width, info.height), (256, 256));
    assert!(!crate::matte::probe_media(&silent_out).unwrap().has_audio);

    // Upscaler failure deletes partial output.
    let fail_out = dir.join("fail.mp4");
    let err = upscale_video_segment_with(
        &input,
        &fail_out,
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || {
            Ok(Box::new(
                |_: &[u8], _: u32, _: u32, _: UpscaleScale, _: &AtomicBool| {
                    Err("frame boom".to_string())
                },
            ) as UpscaleFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "frame boom");
    assert!(!fail_out.exists());

    // Video cap: 1000px wide at 4x exceeds 3840.
    let wide = make_mp4(&dir, "wide.mp4", 1000, 100, 10, 0.3, false);
    let err = upscale_video_segment_with(
        &wide,
        &dir.join("x.mp4"),
        0.0,
        0.3,
        10.0,
        UpscaleScale::X4,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("3840px cap"), "{err}");

    // Beyond-media segment errors, no output left.
    let beyond_out = dir.join("beyond.mp4");
    let err = upscale_video_segment_with(
        &input,
        &beyond_out,
        30.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(
        err.contains("no frames") || err.contains("decode failed"),
        "{err}"
    );
    assert!(!beyond_out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upscale_video_parameter_validation() {
    let cancel = AtomicBool::new(false);
    for (start, duration, fps, needle) in [
        (-1.0, 1.0, 30.0, "start must be >= 0"),
        (0.0, 0.0, 30.0, "duration must be > 0"),
        (0.0, f64::NAN, 30.0, "duration must be > 0"),
        (0.0, 1.0, 0.0, "fps must be in (0, 120]"),
        (0.0, 1.0, 121.0, "fps must be in (0, 120]"),
    ] {
        let err = upscale_video_segment(
            Path::new("/nonexistent-models"),
            Path::new("/nonexistent.mp4"),
            Path::new("/nonexistent-out.mp4"),
            start,
            duration,
            fps,
            UpscaleScale::X2,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains(needle), "{err}");
    }
    let cancelled = AtomicBool::new(true);
    let err = upscale_video_segment_with(
        Path::new("/nonexistent.mp4"),
        Path::new("/nonexistent-out.mp4"),
        0.0,
        1.0,
        30.0,
        UpscaleScale::X2,
        &cancelled,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert_eq!(err, "upscale cancelled");
}

#[test]
fn upscale_more_failure_paths() {
    use crate::test_support::{ffmpeg_available, make_mp4, make_png, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("upscale-failures");
    let cancel = AtomicBool::new(false);
    let image = make_png(&dir, "in.png", 40, 30);
    // Encode failure: output path is a directory.
    let out_dir = dir.join("out.png");
    std::fs::create_dir_all(&out_dir).unwrap();
    let err = upscale_image_file_with(
        &image,
        &out_dir,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("ffmpeg PNG encode failed"), "{err}");
    // Output parent is a regular file.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let err = upscale_image_file_with(
        &image,
        &blocker.join("out.png"),
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("cannot create"), "{err}");

    let video = make_mp4(&dir, "in.mp4", 80, 60, 10, 0.5, false);
    // Public video entry with missing model.
    let err = upscale_video_segment(
        &dir.join("no-models"),
        &video,
        &dir.join("out.mp4"),
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("not downloaded"), "{err}");
    // Video output parent is a file.
    let err = upscale_video_segment_with(
        &video,
        &blocker.join("out.mp4"),
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("cannot create"), "{err}");
    // Cancel raised mid-stream by the upscaler.
    let cancel_mid = std::sync::Arc::new(AtomicBool::new(false));
    let cancel_flag = std::sync::Arc::clone(&cancel_mid);
    let out = dir.join("cancel-mid.mp4");
    let err = upscale_video_segment_with(
        &video,
        &out,
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel_mid,
        |_| {},
        &mut || {
            let flag = std::sync::Arc::clone(&cancel_flag);
            let mut inner = nearest_upscaler();
            Ok(Box::new(
                move |rgba: &[u8],
                      width: u32,
                      height: u32,
                      scale: UpscaleScale,
                      cancel: &AtomicBool| {
                    flag.store(true, Ordering::Relaxed);
                    inner(rgba, width, height, scale, cancel)
                },
            ) as UpscaleFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "upscale cancelled");
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upscale_video_encoder_dies_early() {
    use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("upscale-encoder-died");
    let video = make_mp4(&dir, "in.mp4", 80, 60, 10, 0.5, false);
    let out_dir = dir.join("out.mp4");
    std::fs::create_dir_all(&out_dir).unwrap();
    let cancel = AtomicBool::new(false);
    let err = upscale_video_segment_with(
        &video,
        &out_dir,
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || {
            let mut inner = nearest_upscaler();
            Ok(Box::new(
                move |rgba: &[u8],
                      width: u32,
                      height: u32,
                      scale: UpscaleScale,
                      cancel: &AtomicBool| {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    inner(rgba, width, height, scale, cancel)
                },
            ) as UpscaleFn)
        },
    )
    .unwrap_err();
    assert!(
        err.contains("encode failed") || err.contains("pipe broke"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upscale_validation_and_engine_errors() {
    use crate::test_support::{ffmpeg_available, make_mp4, make_png, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("upscale-validation-engine");
    let cancel = AtomicBool::new(false);
    let image = make_png(&dir, "in.png", 40, 30);
    let video = make_mp4(&dir, "in.mp4", 80, 60, 10, 0.5, false);
    let out_mp4 = dir.join("out.mp4");
    // Parameter validation runs before probing or spawning ffmpeg.
    for (start, duration, fps, needle) in [
        (-1.0, 0.5, 10.0, "start must be >= 0"),
        (f64::NAN, 0.5, 10.0, "start must be >= 0"),
        (0.0, 0.0, 10.0, "duration must be > 0"),
        (0.0, f64::INFINITY, 10.0, "duration must be > 0"),
        (0.0, 0.5, 0.0, "fps must be in"),
        (0.0, 0.5, 121.0, "fps must be in"),
        (0.0, 0.5, f64::NAN, "fps must be in"),
    ] {
        let err = upscale_video_segment_with(
            &video,
            &out_mp4,
            start,
            duration,
            fps,
            UpscaleScale::X2,
            &cancel,
            |_| {},
            &mut || Ok(nearest_upscaler()),
        )
        .unwrap_err();
        assert!(err.contains(needle), "{err}");
    }
    // Engine loader errors propagate from both entries.
    let err = upscale_image_file_with(
        &image,
        &dir.join("out.png"),
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Err("no engine".to_string()),
    )
    .unwrap_err();
    assert_eq!(err, "no engine");
    let err = upscale_video_segment_with(
        &video,
        &out_mp4,
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Err("no engine".to_string()),
    )
    .unwrap_err();
    assert_eq!(err, "no engine");
    // Engine failure on the first frame cleans up output.
    let engine_err = dir.join("engine-err.mp4");
    let err = upscale_video_segment_with(
        &video,
        &engine_err,
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || {
            Ok(Box::new(
                |_: &[u8], _: u32, _: u32, _: UpscaleScale, _: &AtomicBool| {
                    Err("engine exploded".to_string())
                },
            ) as UpscaleFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "engine exploded");
    assert!(!engine_err.exists());
    // Pre-cancelled segment stops before decoding.
    let cancelled = AtomicBool::new(true);
    let err = upscale_video_segment_with(
        &video,
        &dir.join("cancelled.mp4"),
        0.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancelled,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    // Segment past the media end decodes zero frames.
    let err = upscale_video_segment_with(
        &video,
        &dir.join("past-end.mp4"),
        5.0,
        0.5,
        10.0,
        UpscaleScale::X2,
        &cancel,
        |_| {},
        &mut || Ok(nearest_upscaler()),
    )
    .unwrap_err();
    assert!(err.contains("no frames decoded"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
