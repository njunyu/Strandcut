//! Fuzz harness (deterministic mutation, fixed seeds — see
//! tests/common/mod.rs and docs/quality.md).
//!
//! Targets are the parsers that consume untrusted bytes:
//! SRT/WebVTT subtitle text and the project JSON loader. The
//! contract under test is "never panic": malformed input may be
//! rejected or partially skipped, but must not crash, hang, or
//! produce cues/projects that violate basic invariants.
//!
//! Iteration count per target: `STRANDCUT_FUZZ_ITERS` env var,
//! default 2000. Longer campaigns:
//! `STRANDCUT_FUZZ_ITERS=200000 cargo test -p strandcut-core fuzz_`

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

mod common;

use common::{fuzz_iterations, mutate, random_project, Rng};
use strandcut_core::subtitle::{clean_cue_text, parse_srt, parse_vtt};
use strandcut_core::{
    load_project, parse_subtitles, serialize_subtitles, ParsedSubtitles, Project, SubtitleCue,
    SubtitleFormat,
};

const SRT_SEED: &str = "1\n00:00:01,000 --> 00:00:03,500\n你好，世界\n第二行\n\n\
                        2\n00:00:04.000 --> 00:00:06.250\n<i>斜体</i> &amp; 符号\n\n\
                        00:01:00,000 --> 00:01:02,000\n无序号 {\\an8}定位\n";
const VTT_SEED: &str = "\u{feff}WEBVTT - title\n\nNOTE\ncomment\n\n\
                        cue-1\n00:00:01.000 --> 00:00:03.000 align:start\n\
                        <c.yellow>黄色</c> <00:00:02.000>逐字\n\n\
                        00:04.500 --> 00:06.000\n{\\an8}顶部\n";

const SUBTITLE_TOKENS: &[&[u8]] = &[
    b"-->",
    b"WEBVTT",
    b"NOTE",
    b"\n\n",
    b"\r\n\r\n",
    b"00:00:01,000",
    b"99:99:99.999",
    b"999999999999999999999:00:00,000",
    b"<i>",
    b"</font>",
    b"{\\an8}",
    b"&amp;",
    b"&nbsp;",
    b"inf",
    b"NaN",
    b"-1",
    b"1e999",
    b"\xef\xbb\xbf",
    "字幕🎬".as_bytes(),
];

fn assert_cue_invariants(parsed: &ParsedSubtitles, context: &str) {
    let mut previous_start = f64::NEG_INFINITY;
    for cue in &parsed.cues {
        assert!(
            cue.start_secs.is_finite() && cue.end_secs.is_finite(),
            "{context}: non-finite cue time {cue:?}"
        );
        assert!(
            cue.start_secs >= 0.0 && cue.end_secs > cue.start_secs,
            "{context}: cue time order violated {cue:?}"
        );
        assert!(
            !cue.text.trim().is_empty(),
            "{context}: empty cue text kept {cue:?}"
        );
        assert!(
            cue.start_secs >= previous_start,
            "{context}: cues not sorted by start"
        );
        previous_start = cue.start_secs;
    }
}

#[test]
fn fuzz_subtitle_parsers_never_panic() {
    let iterations = fuzz_iterations();
    let mut rng = Rng::new(0x5EED_0001);
    for iteration in 0..iterations {
        let seed = if rng.chance(50) { SRT_SEED } else { VTT_SEED };
        let mutated = mutate(&mut rng, seed.as_bytes(), SUBTITLE_TOKENS);
        // The real entry point takes &str (the GUI reads the file
        // as UTF-8 first); lossy conversion is the harshest
        // realistic input. Pure random bytes go through the same
        // path every 16th iteration.
        let text = if iteration % 16 == 15 {
            let bytes: Vec<u8> = (0..rng.below(512)).map(|_| rng.next_u64() as u8).collect();
            String::from_utf8_lossy(&bytes).into_owned()
        } else {
            String::from_utf8_lossy(&mutated).into_owned()
        };
        let context = format!("iteration {iteration}, input {text:?}");
        for parsed in [parse_subtitles(&text), parse_srt(&text), parse_vtt(&text)] {
            assert_cue_invariants(&parsed, &context);
            // Whatever survived parsing must serialize and
            // re-parse without panicking.
            for format in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
                let serialized = serialize_subtitles(&parsed.cues, format);
                let reparsed = parse_subtitles(&serialized);
                assert_cue_invariants(&reparsed, &context);
            }
        }
        let _ = clean_cue_text(&text);
    }
}

#[test]
fn fuzz_subtitle_serialize_extreme_times_never_panic() {
    // Cues constructed by hand (or from a mutated project file)
    // can carry non-finite / absurd times into the serializer.
    let iterations = fuzz_iterations();
    let mut rng = Rng::new(0x5EED_0002);
    let extremes = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -1.0,
        -0.0,
        0.0,
        1e300,
        f64::MAX,
        86_400.0 * 365.0,
    ];
    for _ in 0..iterations {
        let pick_time = |rng: &mut Rng| {
            if rng.chance(50) {
                *rng.pick(&extremes)
            } else {
                f64::from_bits(rng.next_u64())
            }
        };
        let cue = SubtitleCue {
            start_secs: pick_time(&mut rng),
            end_secs: pick_time(&mut rng),
            text: "极端时间".to_string(),
        };
        for format in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
            let serialized = serialize_subtitles(std::slice::from_ref(&cue), format);
            let reparsed = parse_subtitles(&serialized);
            assert_cue_invariants(&reparsed, &format!("cue {cue:?} -> {serialized:?}"));
        }
    }
}

const JSON_TOKENS: &[&[u8]] = &[
    b"null",
    b"true",
    b"{}",
    b"[]",
    b"\"",
    b"\\u00",
    b"1e999",
    b"-0",
    b"99999999999999999999999999",
    b"[[[[[[[[[[",
    b"]]]]]]]]]]",
    b"\"format_version\":999,",
    b"\"kind\":\"bogus\",",
    b",,,",
    b"\x00",
    "项目🎬".as_bytes(),
];

#[test]
fn fuzz_project_json_load_never_panic() {
    let iterations = fuzz_iterations();
    let mut rng = Rng::new(0x5EED_0003);
    // Seed: a rich valid project (pretty JSON, as saved on disk).
    let seed_project = random_project(&mut Rng::new(7));
    let seed_json = serde_json::to_string_pretty(&seed_project).expect("seed serializes");

    // The file path is exercised too (UTF-8 errors, version
    // check, migration), with a per-process unique temp file.
    let dir = std::env::temp_dir().join(format!("strandcut-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("mutated.strandcut.json");

    for iteration in 0..iterations {
        let mutated = mutate(&mut rng, seed_json.as_bytes(), JSON_TOKENS);
        let text = String::from_utf8_lossy(&mutated);
        // Serde path: Err is fine, panic is not. A mutated input
        // that still parses must re-serialize without panicking
        // (it may contain values JSON cannot represent back, e.g.
        // an overflowing exponent, so no equality demand here).
        if let Ok(project) = serde_json::from_str::<Project>(&text) {
            let _ = serde_json::to_string(&project);
            let _ = serde_json::to_string_pretty(&project);
        }
        // File path every 10th iteration (raw bytes, so invalid
        // UTF-8 reaches read_to_string exactly as on disk).
        if iteration % 10 == 0 {
            std::fs::write(&path, &mutated).expect("write mutated project");
            let _ = load_project(&path);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
