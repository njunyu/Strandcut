//! Tests for matte (moved from inline mod tests, engineering batch A).
use super::*;
use crate::catalog::ai_model;

#[test]
fn quality_tiers() {
    assert_eq!(MatteQuality::Fast.short_side(), 256);
    assert_eq!(MatteQuality::Balanced.short_side(), 384);
    assert_eq!(MatteQuality::Quality.short_side(), 512);
    assert_eq!(MatteQuality::parse("fast"), Some(MatteQuality::Fast));
    assert_eq!(MatteQuality::parse("nope"), None);
}

#[test]
fn input_dims_multiple_of_32() {
    // Portrait 640x564 at each tier.
    assert_eq!(matte_input_dims(640, 564, MatteQuality::Fast), (288, 256));
    assert_eq!(
        matte_input_dims(640, 564, MatteQuality::Balanced),
        (448, 384)
    );
    assert_eq!(
        matte_input_dims(640, 564, MatteQuality::Quality),
        (576, 512)
    );
    // Square and extreme panorama (long-side cap).
    assert_eq!(
        matte_input_dims(512, 512, MatteQuality::Quality),
        (512, 512)
    );
    let (w, h) = matte_input_dims(1280, 100, MatteQuality::Quality);
    assert!(w <= 1024 + 32 && w % 32 == 0 && h % 32 == 0, "{w}x{h}");
    // Tiny frames still produce a valid tensor size.
    let (w, h) = matte_input_dims(3, 2, MatteQuality::Fast);
    assert!(w >= 32 && h >= 32 && w % 32 == 0 && h % 32 == 0);
}

#[test]
fn bilinear_resize_pure() {
    // Identity.
    let src = vec![0.0, 1.0, 2.0, 3.0];
    assert_eq!(resize_plane_bilinear(&src, 2, 2, 2, 2), src);
    // 2x2 -> 1x1 samples the center: mean of four.
    let out = resize_plane_bilinear(&src, 2, 2, 1, 1);
    assert!((out[0] - 1.5).abs() < 1e-6, "{out:?}");
    // 1x1 -> 3x3 is constant.
    assert_eq!(resize_plane_bilinear(&[7.0], 1, 1, 3, 3), vec![7.0; 9]);
    // Horizontal gradient upscale keeps endpoints and
    // interpolates the middle.
    let out = resize_plane_bilinear(&[0.0, 10.0], 2, 1, 4, 1);
    assert_eq!(out[0], 0.0);
    assert_eq!(out[3], 10.0);
    assert!(out[1] > 0.0 && out[1] < out[2] && out[2] < 10.0, "{out:?}");
    // Degenerate input yields zeros, not a panic.
    assert_eq!(resize_plane_bilinear(&[], 0, 0, 2, 2), vec![0.0; 4]);
}

#[test]
fn apply_alpha_writes_channel() {
    let mut rgba = vec![10, 20, 30, 255, 40, 50, 60, 255];
    apply_alpha(&mut rgba, &[0, 128]);
    assert_eq!(rgba, vec![10, 20, 30, 0, 40, 50, 60, 128]);
    // Short alpha leaves the rest untouched.
    let mut rgba = vec![1, 2, 3, 255, 5, 6, 7, 255];
    apply_alpha(&mut rgba, &[9]);
    assert_eq!(rgba[3], 9);
    assert_eq!(rgba[7], 255);
}

#[test]
fn capped_dims_rules() {
    assert_eq!(capped_dims(640, 564, 1280, false), (640, 564));
    assert_eq!(capped_dims(3840, 2160, 1280, true), (1280, 720));
    assert_eq!(capped_dims(641, 563, 1280, true), (640, 562));
    assert_eq!(capped_dims(100, 4000, 1280, false), (32, 1280));
}

#[test]
fn load_missing_model_is_explicit() {
    let err = MatteEngine::load(Path::new("/nonexistent-models"))
        .err()
        .expect("missing model must error");
    assert!(err.contains("not downloaded"), "{err}");
}

#[test]
fn quality_parse_variants_and_default() {
    assert_eq!(MatteQuality::default(), MatteQuality::Balanced);
    assert_eq!(
        MatteQuality::parse(" Balanced "),
        Some(MatteQuality::Balanced)
    );
    assert_eq!(MatteQuality::parse("QUALITY"), Some(MatteQuality::Quality));
    assert_eq!(MatteQuality::parse(""), None);
    assert_eq!(ffprobe_binary_from(None), PathBuf::from("ffprobe"));
    assert_eq!(
        ffprobe_binary_from(Some("/opt/ff/ffprobe".into())),
        PathBuf::from("/opt/ff/ffprobe")
    );
}

#[test]
fn resize_and_alpha_more_cases() {
    // Downscale 4x1 -> 2x1 averages pairs (half-pixel).
    let out = resize_plane_bilinear(&[0.0, 10.0, 20.0, 30.0], 4, 1, 2, 1);
    assert_eq!(out, vec![5.0, 25.0]);
    // Short source buffer yields zeros of dst size.
    assert_eq!(resize_plane_bilinear(&[1.0], 4, 4, 2, 2), vec![0.0; 4]);
    // Zero dst yields empty.
    assert!(resize_plane_bilinear(&[1.0], 1, 1, 0, 3).is_empty());
    // Extra alpha bytes ignored; trailing partial pixel
    // untouched.
    let mut rgba = vec![1, 2, 3, 255, 9];
    apply_alpha(&mut rgba, &[7, 8, 9]);
    assert_eq!(rgba, vec![1, 2, 3, 7, 9]);
    // capped_dims: even rounding never below 2, portrait cap.
    assert_eq!(capped_dims(3, 3, 1280, true), (2, 2));
    assert_eq!(capped_dims(100, 4000, 1280, true), (32, 1280));
    assert_eq!(capped_dims(0, 0, 1280, false), (1, 1));
    // check_cancel both ways.
    assert!(check_cancel(&AtomicBool::new(false), "job").is_ok());
    assert_eq!(
        check_cancel(&AtomicBool::new(true), "job").unwrap_err(),
        "job cancelled"
    );
}

#[test]
fn matte_alpha_with_fake_network() {
    // 64x64 solid (255, 0, 127): input dims for Fast
    // are 256x256; capture the normalized tensor.
    let rgba: Vec<u8> = (0..64 * 64).flat_map(|_| [255, 0, 127, 42]).collect();
    let mut seen: Option<(usize, u32, u32, f32, f32, f32)> = None;
    let alpha = matte_alpha_with(
        &rgba,
        64,
        64,
        MatteQuality::Fast,
        &mut |input, input_w, input_h| {
            let plane = (input_w * input_h) as usize;
            seen = Some((
                input.len(),
                input_w,
                input_h,
                input[0],
                input[plane],
                input[2 * plane],
            ));
            Ok(vec![0.5; plane])
        },
    )
    .unwrap();
    let (len, input_w, input_h, r, g, b) = seen.unwrap();
    assert_eq!((input_w, input_h), (256, 256));
    assert_eq!(len, 3 * 256 * 256);
    // (pixel - 127.5) / 127.5 normalization.
    assert!((r - 1.0).abs() < 1e-6, "{r}");
    assert!((g + 1.0).abs() < 1e-6, "{g}");
    assert!((b - (-0.5 / 127.5)).abs() < 1e-6, "{b}");
    // Constant 0.5 alpha -> 128 everywhere, frame size.
    assert_eq!(alpha.len(), 64 * 64);
    assert!(alpha.iter().all(|a| *a == 128));

    // Out-of-range network output clamps to 0/255.
    let alpha = matte_alpha_with(&rgba, 64, 64, MatteQuality::Fast, &mut |_, w, h| {
        let mut plane = vec![2.0; (w * h) as usize];
        plane[0] = -1.0;
        Ok(plane)
    })
    .unwrap();
    assert!(alpha.iter().all(|a| *a == 255 || *a == 0));

    // Validation and network errors are explicit.
    let mut run = |_: &[f32], _: u32, _: u32| Ok(vec![0.0; 4]);
    assert!(matte_alpha_with(&rgba, 0, 64, MatteQuality::Fast, &mut run)
        .unwrap_err()
        .contains("zero dimensions"));
    assert!(
        matte_alpha_with(&rgba[..100], 64, 64, MatteQuality::Fast, &mut run)
            .unwrap_err()
            .contains("buffer too small")
    );
    // Wrong-size output plane.
    let err = matte_alpha_with(&rgba, 64, 64, MatteQuality::Fast, &mut run).unwrap_err();
    assert!(err.contains("MODNet output has 4 values"), "{err}");
    // Inference failure propagates verbatim.
    let err = matte_alpha_with(&rgba, 64, 64, MatteQuality::Fast, &mut |_, _, _| {
        Err("MODNet inference failed: boom".to_string())
    })
    .unwrap_err();
    assert_eq!(err, "MODNet inference failed: boom");
}

#[test]
fn load_corrupt_and_ready_without_runtime() {
    use crate::test_support::{place_ready_ai_model, sparse_file, temp_dir};
    let dir = temp_dir("matte-load");
    let model = ai_model(MATTE_MODEL_ID).unwrap();
    // Corrupt: present but wrong size.
    sparse_file(&dir.join("modnet_quantized.onnx"), 10);
    let err = MatteEngine::load_with_runtime(&dir, None)
        .err()
        .expect("corrupt model must error");
    assert!(err.contains("corrupt"), "{err}");
    // Ready model but no ONNX Runtime: explicit
    // placement error, before any session attempt.
    place_ready_ai_model(&dir, model);
    let err = MatteEngine::load_with_runtime(&dir, None)
        .err()
        .expect("missing runtime must error");
    assert_eq!(err, crate::engines::ONNXRUNTIME_MISSING);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn probe_media_with_fake_ffprobe() {
    use crate::test_support::{temp_dir, write_script};
    let dir = temp_dir("probe");
    let input = dir.join("in.mp4");
    std::fs::write(&input, b"fake").unwrap();
    // Rotation side-data swaps dimensions; audio present.
    let rotated = write_script(
            &dir,
            "ffprobe-rot",
            "case \"$*\" in *stream=index*) echo 1;; *) printf 'width=1920\\nheight=1080\\nrotation=-90\\n';; esac",
        );
    let probe = probe_media_with(&input, &rotated).unwrap();
    assert_eq!((probe.width, probe.height), (1080, 1920));
    assert!(probe.has_audio);
    // Legacy rotate tag, no audio stream.
    let tagged = write_script(
            &dir,
            "ffprobe-tag",
            "case \"$*\" in *stream=index*) ;; *) printf 'width=640\\nheight=480\\nTAG:rotate=90\\n';; esac",
        );
    let probe = probe_media_with(&input, &tagged).unwrap();
    assert_eq!((probe.width, probe.height), (480, 640));
    assert!(!probe.has_audio);
    // 180 rotation keeps dimensions; first width wins.
    let flat = write_script(
            &dir,
            "ffprobe-flat",
            "case \"$*\" in *stream=index*) echo 1;; *) printf 'width=640\\nwidth=999\\nheight=480\\nrotation=180\\n';; esac",
        );
    let probe = probe_media_with(&input, &flat).unwrap();
    assert_eq!((probe.width, probe.height), (640, 480));
    // No video stream / zero dims.
    let audio_only = write_script(
        &dir,
        "ffprobe-audio",
        "case \"$*\" in *stream=index*) echo 0;; *) printf 'codec_type=audio\\n';; esac",
    );
    let err = probe_media_with(&input, &audio_only).err().unwrap();
    assert!(err.contains("no video stream"), "{err}");
    // ffprobe failure carries stderr; missing binary too.
    let failing = write_script(&dir, "ffprobe-fail", "echo 'Invalid data' >&2; exit 1");
    let err = probe_media_with(&input, &failing).err().unwrap();
    assert!(err.contains("ffprobe cannot read"), "{err}");
    assert!(err.contains("Invalid data"), "{err}");
    let err = probe_media_with(&input, &dir.join("no-ffprobe"))
        .err()
        .unwrap();
    assert!(err.contains("cannot start ffprobe"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_media_real_files() {
    use crate::test_support::{ffmpeg_available, make_mp4, make_png, make_wav, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("probe-real");
    let video = make_mp4(&dir, "v.mp4", 160, 120, 10, 0.5, true);
    let probe = probe_media(&video).unwrap();
    assert_eq!((probe.width, probe.height), (160, 120));
    assert!(probe.has_audio);
    let silent = make_mp4(&dir, "s.mp4", 160, 120, 10, 0.5, false);
    assert!(!probe_media(&silent).unwrap().has_audio);
    let image = make_png(&dir, "i.png", 64, 48);
    let probe = probe_media(&image).unwrap();
    assert_eq!((probe.width, probe.height), (64, 48));
    // Audio-only and corrupt inputs error explicitly.
    let wav = make_wav(&dir, "a.wav", 44_100, 0.5);
    assert!(probe_media(&wav).is_err());
    let corrupt = dir.join("c.mp4");
    std::fs::write(&corrupt, b"not media at all").unwrap();
    assert!(probe_media(&corrupt).is_err());
    assert!(probe_media(&dir.join("gone.mp4")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn ffmpeg_pipe_helpers_with_fake_scripts() {
    use crate::test_support::{temp_dir, write_script};
    let dir = temp_dir("ffmpeg-pipes");
    let cancel = AtomicBool::new(false);
    // Stdout capture success + failure tail + cancel.
    let ok = write_script(&dir, "ff-ok", "printf 'raw-bytes'; echo note >&2");
    let bytes = run_ffmpeg_stdout(Command::new(&ok), &cancel, "decode").unwrap();
    assert_eq!(bytes, b"raw-bytes");
    let fail = write_script(&dir, "ff-fail", "echo 'codec missing' >&2; exit 2");
    let err = run_ffmpeg_stdout(Command::new(&fail), &cancel, "decode").unwrap_err();
    assert!(err.contains("decode failed"), "{err}");
    assert!(err.contains("codec missing"), "{err}");
    let slow = write_script(&dir, "ff-slow", "exec sleep 30");
    let cancelled = AtomicBool::new(true);
    let err = run_ffmpeg_stdout(Command::new(&slow), &cancelled, "decode").unwrap_err();
    assert_eq!(err, "decode cancelled");
    let err = run_ffmpeg_stdout(Command::new(dir.join("no-ff")), &cancel, "decode").unwrap_err();
    assert!(err.contains("cannot start decode"), "{err}");

    // Stdin feeding: script echoes what it received to
    // a file; failure and cancel paths mirror stdout.
    let sink = dir.join("sink.bin");
    let cat = write_script(&dir, "ff-cat", &format!("cat > {}", sink.display()));
    run_ffmpeg_stdin(Command::new(&cat), b"payload-123", &cancel, "encode").unwrap();
    assert_eq!(std::fs::read(&sink).unwrap(), b"payload-123");
    let err = run_ffmpeg_stdin(Command::new(&fail), b"x", &cancel, "encode").unwrap_err();
    assert!(err.contains("encode failed"), "{err}");
    let err = run_ffmpeg_stdin(Command::new(&slow), b"x", &cancelled, "encode").unwrap_err();
    assert_eq!(err, "encode cancelled");
    let err =
        run_ffmpeg_stdin(Command::new(dir.join("no-ff")), b"x", &cancel, "encode").unwrap_err();
    assert!(err.contains("cannot start encode"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn const_alpha(value: u8) -> AlphaFn {
    Box::new(
        move |_rgba: &[u8], width: u32, height: u32, _quality: MatteQuality| {
            Ok(vec![value; width as usize * height as usize])
        },
    )
}

#[test]
fn matte_image_file_fake_alpha_real_ffmpeg() {
    use crate::test_support::{ffmpeg_available, make_png, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("matte-image");
    let input = make_png(&dir, "in.png", 80, 60);
    let output = dir.join("nested/out.png");
    let cancel = AtomicBool::new(false);
    let mut stages = Vec::new();
    let (width, height) = matte_image_file_with(
        &input,
        &output,
        MatteQuality::Fast,
        &cancel,
        |stage| stages.push(stage),
        &mut || Ok(const_alpha(128)),
    )
    .unwrap();
    assert_eq!((width, height), (80, 60));
    assert_eq!(stages, vec!["decoding", "matting", "encoding", "done"]);
    // Output PNG decodes with the matted alpha applied.
    let probe = probe_media(&output).unwrap();
    assert_eq!((probe.width, probe.height), (80, 60));
    let decoded = Command::new(crate::captions::ffmpeg_binary())
        .args(["-v", "error", "-i"])
        .arg(&output)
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
        .unwrap();
    assert!(decoded.status.success());
    assert_eq!(decoded.stdout.len(), 80 * 60 * 4);
    assert!(
        decoded.stdout.chunks(4).all(|px| px[3] == 128),
        "alpha 128 applied to every pixel"
    );

    // Alpha failure propagates; loader failure too.
    let err = matte_image_file_with(
        &input,
        &dir.join("x.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || {
            Ok(Box::new(|_: &[u8], _: u32, _: u32, _: MatteQuality| {
                Err("inference boom".to_string())
            }) as AlphaFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "inference boom");
    let err = matte_image_file_with(
        &input,
        &dir.join("x.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Err("model missing".to_string()),
    )
    .unwrap_err();
    assert_eq!(err, "model missing");

    // Cancel before start, corrupt input, missing model
    // through the public entry.
    let cancelled = AtomicBool::new(true);
    let err = matte_image_file_with(
        &input,
        &dir.join("x.png"),
        MatteQuality::Fast,
        &cancelled,
        |_| {},
        &mut || Ok(const_alpha(0)),
    )
    .unwrap_err();
    assert_eq!(err, "background removal cancelled");
    let corrupt = dir.join("bad.png");
    std::fs::write(&corrupt, b"not a png").unwrap();
    assert!(matte_image_file_with(
        &corrupt,
        &dir.join("x.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(0)),
    )
    .is_err());
    let err = matte_image_file(
        &dir.join("no-models"),
        &input,
        &dir.join("x.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("not downloaded"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matte_video_segment_fake_alpha_real_ffmpeg() {
    use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("matte-video");
    let cancel = AtomicBool::new(false);
    // With audio: 0.5s at 10fps, odd-ish dims evened.
    let input = make_mp4(&dir, "in.mp4", 160, 120, 10, 0.5, true);
    let output = dir.join("out.webm");
    let mut progress = Vec::new();
    let info = matte_video_segment_with(
        &input,
        &output,
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |percent| progress.push(percent),
        &mut || Ok(const_alpha(200)),
    )
    .unwrap();
    assert_eq!((info.width, info.height), (160, 120));
    assert!(info.frames >= 4, "frames {}", info.frames);
    assert!(info.seconds_per_frame >= 0.0);
    assert_eq!(progress.last().map(String::as_str), Some("100%"));
    assert!(output.is_file() && std::fs::metadata(&output).unwrap().len() > 0);
    let probe = probe_media(&output).unwrap();
    assert_eq!((probe.width, probe.height), (160, 120));
    assert!(probe.has_audio, "source audio muxed into WebM");

    // Without audio.
    let silent = make_mp4(&dir, "silent.mp4", 96, 96, 10, 0.4, false);
    let silent_out = dir.join("silent.webm");
    let info = matte_video_segment_with(
        &silent,
        &silent_out,
        0.0,
        0.4,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(255)),
    )
    .unwrap();
    assert!(info.frames >= 3);
    assert!(!probe_media(&silent_out).unwrap().has_audio);

    // Alpha failure mid-stream deletes partial output.
    let fail_out = dir.join("fail.webm");
    let err = matte_video_segment_with(
        &input,
        &fail_out,
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || {
            Ok(
                Box::new(|_: &[u8], _: u32, _: u32, _: MatteQuality| Err("alpha boom".to_string()))
                    as AlphaFn,
            )
        },
    )
    .unwrap_err();
    assert_eq!(err, "alpha boom");
    assert!(!fail_out.exists());

    // Segment beyond the media: no frames error.
    let err = matte_video_segment_with(
        &input,
        &dir.join("beyond.webm"),
        30.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(0)),
    )
    .unwrap_err();
    assert!(
        err.contains("no frames") || err.contains("decode failed"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matte_video_parameter_validation() {
    let cancel = AtomicBool::new(false);
    for (start, duration, fps, needle) in [
        (-1.0, 1.0, 30.0, "start must be >= 0"),
        (f64::NAN, 1.0, 30.0, "start must be >= 0"),
        (0.0, 0.0, 30.0, "duration must be > 0"),
        (0.0, -1.0, 30.0, "duration must be > 0"),
        (0.0, 1.0, 0.0, "fps must be in (0, 120]"),
        (0.0, 1.0, 121.0, "fps must be in (0, 120]"),
        (0.0, 1.0, f64::INFINITY, "fps must be in (0, 120]"),
    ] {
        let err = matte_video_segment(
            Path::new("/nonexistent-models"),
            Path::new("/nonexistent.mp4"),
            Path::new("/nonexistent.webm"),
            start,
            duration,
            fps,
            MatteQuality::Fast,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains(needle), "{err}");
    }
    // Cancelled before probe.
    let cancelled = AtomicBool::new(true);
    let err = matte_video_segment_with(
        Path::new("/nonexistent.mp4"),
        Path::new("/nonexistent.webm"),
        0.0,
        1.0,
        30.0,
        MatteQuality::Fast,
        &cancelled,
        |_| {},
        &mut || Ok(const_alpha(0)),
    )
    .unwrap_err();
    assert_eq!(err, "background removal cancelled");
}

#[test]
fn matte_more_failure_paths() {
    use crate::test_support::{ffmpeg_available, make_mp4, make_png, temp_dir};
    assert!(!ffprobe_binary().as_os_str().is_empty());
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("matte-failures");
    let cancel = AtomicBool::new(false);
    let image = make_png(&dir, "in.png", 64, 48);
    // Encode failure: output path is a directory.
    let out_dir = dir.join("out.png");
    std::fs::create_dir_all(&out_dir).unwrap();
    let err = matte_image_file_with(
        &image,
        &out_dir,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(128)),
    )
    .unwrap_err();
    assert!(err.contains("ffmpeg PNG encode failed"), "{err}");
    // Output parent is a regular file: create_dir_all
    // failure is explicit.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let err = matte_image_file_with(
        &image,
        &blocker.join("out.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(128)),
    )
    .unwrap_err();
    assert!(err.contains("cannot create"), "{err}");

    let video = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.5, false);
    // Public video entry with missing model.
    let err = matte_video_segment(
        &dir.join("no-models"),
        &video,
        &dir.join("out.webm"),
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("not downloaded"), "{err}");
    // Video output parent is a file.
    let err = matte_video_segment_with(
        &video,
        &blocker.join("out.webm"),
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(0)),
    )
    .unwrap_err();
    assert!(err.contains("cannot create"), "{err}");
    // Cancel raised mid-stream by the alpha function:
    // partial output deleted, explicit cancel error.
    let cancel_mid = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancel_mid);
    let out = dir.join("cancel-mid.webm");
    let err = matte_video_segment_with(
        &video,
        &out,
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel_mid,
        |_| {},
        &mut || {
            let flag = Arc::clone(&cancel_flag);
            Ok(Box::new(
                move |_rgba: &[u8], width: u32, height: u32, _q: MatteQuality| {
                    flag.store(true, Ordering::Relaxed);
                    Ok(vec![0u8; width as usize * height as usize])
                },
            ) as AlphaFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "background removal cancelled");
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn ffmpeg_pipe_helpers_slow_child() {
    use crate::test_support::{temp_dir, write_script};
    let dir = temp_dir("ffmpeg-pipes-slow");
    let cancel = AtomicBool::new(false);
    let slow = write_script(&dir, "ff-slow-ok", "sleep 0.3; printf 'done'");
    let bytes = run_ffmpeg_stdout(Command::new(&slow), &cancel, "decode").unwrap();
    assert_eq!(bytes, b"done");
    let sink = dir.join("sink.bin");
    let slow_cat = write_script(
        &dir,
        "ff-slow-cat",
        &format!("sleep 0.3; cat > {}", sink.display()),
    );
    run_ffmpeg_stdin(Command::new(&slow_cat), b"payload", &cancel, "encode").unwrap();
    assert_eq!(std::fs::read(&sink).unwrap(), b"payload");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matte_video_encoder_dies_early() {
    use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("matte-encoder-died");
    let video = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.5, false);
    // Output path is a directory: the VP9 encoder
    // exits immediately; a slow alpha function lets
    // the frame loop observe the dead encoder (or the
    // broken pipe) instead of hanging.
    let out_dir = dir.join("out.webm");
    std::fs::create_dir_all(&out_dir).unwrap();
    let cancel = AtomicBool::new(false);
    let err = matte_video_segment_with(
        &video,
        &out_dir,
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || {
            Ok(
                Box::new(|_rgba: &[u8], width: u32, height: u32, _q: MatteQuality| {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    Ok(vec![0u8; width as usize * height as usize])
                }) as AlphaFn,
            )
        },
    )
    .unwrap_err();
    assert!(
        err.contains("VP9 encode failed") || err.contains("pipe broke"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn matte_validation_and_load_errors() {
    use crate::test_support::{ffmpeg_available, make_mp4, make_png, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("matte-validation-load");
    let cancel = AtomicBool::new(false);
    let image = make_png(&dir, "in.png", 40, 30);
    let video = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.5, false);
    let out_webm = dir.join("out.webm");
    // Video parameter validation runs before probing or spawning ffmpeg.
    for (start, duration, fps, needle) in [
        (-1.0, 0.5, 10.0, "start must be >= 0"),
        (f64::NAN, 0.5, 10.0, "start must be >= 0"),
        (0.0, 0.0, 10.0, "duration must be > 0"),
        (0.0, f64::INFINITY, 10.0, "duration must be > 0"),
        (0.0, 0.5, 0.0, "fps must be in"),
        (0.0, 0.5, 121.0, "fps must be in"),
        (0.0, 0.5, f64::NAN, "fps must be in"),
    ] {
        let err = matte_video_segment_with(
            &video,
            &out_webm,
            start,
            duration,
            fps,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(255)),
        )
        .unwrap_err();
        assert!(err.contains(needle), "{err}");
    }
    // Model loader error propagates from both entries.
    let err = matte_image_file_with(
        &image,
        &dir.join("out.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Err("no alpha engine".to_string()),
    )
    .unwrap_err();
    assert_eq!(err, "no alpha engine");
    let err = matte_video_segment_with(
        &video,
        &out_webm,
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Err("no alpha engine".to_string()),
    )
    .unwrap_err();
    assert_eq!(err, "no alpha engine");
    // Alpha inference error on the first frame cleans up output.
    let fail_out = dir.join("fail.webm");
    let err = matte_video_segment_with(
        &video,
        &fail_out,
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || {
            Ok(Box::new(|_: &[u8], _: u32, _: u32, _: MatteQuality| {
                Err("alpha exploded".to_string())
            }) as AlphaFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "alpha exploded");
    assert!(!fail_out.exists());
    let err = matte_image_file_with(
        &image,
        &dir.join("fail.png"),
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || {
            Ok(Box::new(|_: &[u8], _: u32, _: u32, _: MatteQuality| {
                Err("alpha exploded".to_string())
            }) as AlphaFn)
        },
    )
    .unwrap_err();
    assert_eq!(err, "alpha exploded");
    // Pre-cancelled segment stops before probing/spawning.
    let cancelled = AtomicBool::new(true);
    let err = matte_video_segment_with(
        &video,
        &dir.join("cancel.webm"),
        0.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancelled,
        |_| {},
        &mut || Ok(const_alpha(255)),
    )
    .unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    // Segment past the media end decodes zero frames.
    let err = matte_video_segment_with(
        &video,
        &dir.join("past-end.webm"),
        5.0,
        0.5,
        10.0,
        MatteQuality::Fast,
        &cancel,
        |_| {},
        &mut || Ok(const_alpha(255)),
    )
    .unwrap_err();
    assert!(err.contains("no frames decoded"), "{err}");
    // ffprobe_binary_from mirrors the STRANDCUT_FFPROBE override.
    assert_eq!(
        ffprobe_binary_from(Some(std::ffi::OsString::from("my-ffprobe"))),
        PathBuf::from("my-ffprobe")
    );
    assert_eq!(ffprobe_binary_from(None), ffprobe_binary());
    let _ = std::fs::remove_dir_all(&dir);
}
