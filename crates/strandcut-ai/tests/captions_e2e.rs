//! Real-engine integration test, gated on environment so CI
//! without a whisper.cpp build/model/sample stays green:
//!
//! ```sh
//! STRANDCUT_WHISPER_CLI=/path/to/whisper-cli \
//! STRANDCUT_TEST_MODEL=/path/to/ggml-tiny-q5_1.bin \
//! STRANDCUT_TEST_WAV=/path/to/jfk.wav \
//! cargo test -p strandcut-ai --test captions_e2e -- --nocapture
//! ```
//!
//! The sample is whisper.cpp's `samples/jfk.wav` (11s, public
//! domain speech); assertions check recognized keywords,
//! sane timestamps, and SRT serialization of the cues.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use strandcut_ai::{generate_captions, CaptionLanguage, CaptionScope};
use strandcut_core::{
    serialize_subtitles, Clip, ClipKind, MediaItem, MediaKind, Project, SubtitleFormat, Timeline,
    Track,
};

#[test]
fn real_whisper_recognizes_sample_speech() {
    let (Ok(model), Ok(wav)) = (
        std::env::var("STRANDCUT_TEST_MODEL"),
        std::env::var("STRANDCUT_TEST_WAV"),
    ) else {
        eprintln!("skipping: STRANDCUT_TEST_MODEL / STRANDCUT_TEST_WAV not set");
        return;
    };
    if strandcut_ai::find_whisper_cli().is_none() {
        eprintln!("skipping: whisper-cli not found (set STRANDCUT_WHISPER_CLI)");
        return;
    }
    let wav = PathBuf::from(wav);
    let duration = strandcut_ai::captions::wav_duration_secs(&wav).unwrap_or(11.0);

    let mut project = Project::new("e2e");
    project.media.push(MediaItem {
        id: 10,
        path: wav.to_string_lossy().into_owned(),
        kind: MediaKind::Audio,
        duration_secs: Some(duration),
        width: None,
        height: None,
    });
    let mut timeline = Timeline::new(1, "Main", 1920, 1080, 30.0);
    let mut track = Track::new(2, "Track 1");
    let mut clip = Clip::basic(11, ClipKind::Audio, 0.0, duration);
    clip.media_id = Some(10);
    track.clips.push(clip);
    timeline.tracks = vec![track];

    let cancel = AtomicBool::new(false);
    let started = std::time::Instant::now();
    let model_path = PathBuf::from(model);
    let cues = generate_captions(
        &strandcut_ai::CaptionRequest {
            project: &project,
            timeline: &timeline,
            scope: CaptionScope::Timeline,
            media_base: &PathBuf::from("."),
            model_path: &model_path,
            language: CaptionLanguage::En,
        },
        &cancel,
        &mut |phase, pct| eprintln!("{phase} {pct}%"),
    )
    .expect("captions pipeline");
    let elapsed = started.elapsed().as_secs_f64();
    eprintln!(
        "recognized {:.1}s audio in {elapsed:.2}s ({:.1}x realtime): {cues:?}",
        duration,
        duration / elapsed
    );

    assert!(!cues.is_empty());
    let text = cues
        .iter()
        .map(|cue| cue.text.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("country"), "unexpected transcript: {text}");
    assert!(
        text.contains("fellow americans"),
        "unexpected transcript: {text}"
    );
    for cue in &cues {
        assert!(cue.start_secs >= 0.0 && cue.end_secs > cue.start_secs);
        assert!(cue.end_secs <= duration + 1.0, "{cue:?}");
    }
    let srt = serialize_subtitles(&cues, SubtitleFormat::Srt);
    assert!(srt.contains("-->") && srt.to_lowercase().contains("country"));
}
