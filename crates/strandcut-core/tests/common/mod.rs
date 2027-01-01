//! Shared helpers for the property / fuzz integration tests.
//!
//! Everything here is deterministic: a tiny xorshift64* PRNG with
//! fixed seeds, so a failing case reproduces byte-for-byte on any
//! machine and in CI. That is deliberate — the property and fuzz
//! harnesses add NO new dependencies (no proptest / cargo-fuzz);
//! see docs/quality.md for the rationale and the upgrade path.
//!
//! Times generated here are quantized to quarter seconds (exact
//! binary fractions) unless a test says otherwise, so overlap /
//! ripple arithmetic never depends on floating-point dust.

#![allow(dead_code)]

use strandcut_core::p1::{
    ClipKeyframes, Easing, Effect, EffectKind, Keyframe, KeyframeProperty, Transition,
    TransitionKind,
};
use strandcut_core::{
    Clip, ClipKind, ClipP1, ExportCodec, ExportEncoder, ExportPreferences, ExportResolution,
    MediaItem, MediaKind, Project, SubtitleExportMode, TextAlign, TextStyle, Timeline, TitleAnchor,
    Track,
};

/// xorshift64* — small, fast, good enough for test-case generation.
/// NOT cryptographic; never use outside tests.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // xorshift state must be non-zero; fold a constant in so
        // seed 0 is also usable.
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15 | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform-ish value in `0..n` (modulo bias is irrelevant here).
    pub fn below(&mut self, n: usize) -> usize {
        assert!(n > 0);
        (self.next_u64() % n as u64) as usize
    }

    /// Inclusive integer range.
    pub fn range_i64(&mut self, lo: i64, hi: i64) -> i64 {
        assert!(lo <= hi);
        lo + (self.next_u64() % (hi - lo + 1) as u64) as i64
    }

    /// `true` with probability `pct` percent.
    pub fn chance(&mut self, pct: u32) -> bool {
        self.below(100) < pct as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    /// Quarter-second quantized time: `steps / 4`, steps in range.
    pub fn quarters(&mut self, lo_steps: i64, hi_steps: i64) -> f64 {
        self.range_i64(lo_steps, hi_steps) as f64 / 4.0
    }

    /// Value in `[lo, hi]` rounded to 3 decimals (JSON-friendly,
    /// still not an exact binary fraction in general).
    pub fn rounded(&mut self, lo: f64, hi: f64) -> f64 {
        let unit = (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        ((lo + unit * (hi - lo)) * 1000.0).round() / 1000.0
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i + 1);
            items.swap(i, j);
        }
    }
}

/// Fuzz iteration count: `STRANDCUT_FUZZ_ITERS` env override,
/// default 2000 per target (CI-friendly, well under a second per
/// target in a debug build). See docs/quality.md for how to run
/// longer campaigns.
pub fn fuzz_iterations() -> usize {
    std::env::var("STRANDCUT_FUZZ_ITERS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(2000)
}

/// Apply 1..=4 random mutations to `seed`: byte flip / set to an
/// "interesting" byte, truncation, token insertion, random-byte
/// insertion, slice deletion, slice duplication. Output is capped
/// so duplication cannot blow up memory over a long campaign.
pub fn mutate(rng: &mut Rng, seed: &[u8], tokens: &[&[u8]]) -> Vec<u8> {
    const INTERESTING: &[u8] = b"{}[]\",:0123456789.eE+-truefalsn\\/ \n\t\x00\xff";
    let mut data = seed.to_vec();
    for _ in 0..=rng.below(4) {
        if data.is_empty() {
            data.extend_from_slice(rng.pick(tokens));
            continue;
        }
        match rng.below(7) {
            0 => {
                let pos = rng.below(data.len());
                data[pos] ^= 1u8 << rng.below(8);
            }
            1 => {
                let pos = rng.below(data.len());
                data[pos] = *rng.pick(INTERESTING);
            }
            2 => {
                let keep = rng.below(data.len());
                data.truncate(keep);
            }
            3 => {
                let pos = rng.below(data.len() + 1);
                let token = *rng.pick(tokens);
                data.splice(pos..pos, token.iter().copied());
            }
            4 => {
                let pos = rng.below(data.len() + 1);
                let count = 1 + rng.below(16);
                let bytes: Vec<u8> = (0..count).map(|_| rng.next_u64() as u8).collect();
                data.splice(pos..pos, bytes);
            }
            5 => {
                let start = rng.below(data.len());
                let end = (start + 1 + rng.below(32)).min(data.len());
                data.drain(start..end);
            }
            _ => {
                let start = rng.below(data.len());
                let end = (start + 1 + rng.below(64)).min(data.len());
                let slice: Vec<u8> = data[start..end].to_vec();
                let pos = rng.below(data.len() + 1);
                data.splice(pos..pos, slice);
            }
        }
        if data.len() > 16_384 {
            data.truncate(16_384);
        }
    }
    data
}

/// Title/subtitle text pool. First lines are short and clean so the
/// command layer's name-sync rule (name = first line, trimmed,
/// 40 chars) is the identity on them — the property test relies on
/// that to demand exact undo restoration.
pub const TEXT_POOL: &[&str] = &[
    "你好世界",
    "标题一\n第二行",
    "Hello Strandcut",
    "第三章 开始",
    "字幕测试\nline two",
    "A",
    "长标题测试文本用于同步名称",
    "结尾\n谢谢观看\nTHE END",
];

pub fn random_text_style(rng: &mut Rng) -> TextStyle {
    TextStyle {
        font_size_px: rng.rounded(6.0, 512.0),
        color: format!("#{:06X}", rng.below(0x1_000_000)),
        align: *rng.pick(&[TextAlign::Left, TextAlign::Center, TextAlign::Right]),
        anchor: *rng.pick(&[TitleAnchor::Top, TitleAnchor::Center, TitleAnchor::Bottom]),
        outline_px: rng.rounded(0.0, 16.0),
        box_background: rng.chance(50),
        background_color: None,
    }
}

/// A valid random P1 state for a clip of `duration_secs`
/// (transition-in never exceeds the clip duration).
pub fn random_p1(rng: &mut Rng, duration_secs: f64) -> ClipP1 {
    let mut keyframes = ClipKeyframes::default();
    for property in [
        KeyframeProperty::Opacity,
        KeyframeProperty::Scale,
        KeyframeProperty::OffsetX,
        KeyframeProperty::OffsetY,
        KeyframeProperty::Volume,
        KeyframeProperty::Speed,
    ] {
        if !rng.chance(30) {
            continue;
        }
        // Sorted unique fractions from a quarter grid.
        let mut fractions = [0.0, 0.25, 0.5, 0.75, 1.0];
        rng.shuffle(&mut fractions);
        let count = 1 + rng.below(3);
        let mut chosen: Vec<f64> = fractions[..count].to_vec();
        chosen.sort_by(|a, b| a.total_cmp(b));
        let (min, max) = property.value_range();
        let track: Vec<Keyframe> = chosen
            .into_iter()
            .map(|fraction| {
                let easing = *rng.pick(&Easing::ALL);
                Keyframe {
                    fraction,
                    value: rng.rounded(min, max),
                    easing,
                    bezier: (easing == Easing::Bezier).then(|| {
                        [
                            rng.rounded(0.0, 1.0),
                            rng.rounded(-0.5, 1.5),
                            rng.rounded(0.0, 1.0),
                            rng.rounded(-0.5, 1.5),
                        ]
                    }),
                }
            })
            .collect();
        *keyframes.track_mut(property) = track;
    }
    let effects = (0..rng.below(3))
        .map(|_| {
            let kind = *rng.pick(&[
                EffectKind::Brightness,
                EffectKind::Contrast,
                EffectKind::Saturation,
                EffectKind::Blur,
                EffectKind::Grade,
                EffectKind::Curves,
                EffectKind::Lut,
                EffectKind::Vignette,
                EffectKind::ColorWheels,
                EffectKind::HslSecondary,
            ]);
            let mut effect = Effect::new(kind);
            effect.enabled = rng.chance(80);
            for (i, def) in kind.def().params.iter().enumerate() {
                if rng.chance(60) {
                    effect.set_param(i, rng.rounded(def.min, def.max));
                }
            }
            if kind == EffectKind::Curves && rng.chance(70) {
                effect.curve = Some(strandcut_core::CurveSet {
                    master: vec![
                        (0.0, rng.rounded(0.0, 0.5)),
                        (0.5, rng.rounded(0.25, 0.75)),
                        (1.0, rng.rounded(0.5, 1.0)),
                    ],
                    ..Default::default()
                });
            }
            if kind == EffectKind::Lut && rng.chance(70) {
                effect.lut_path = Some("/tmp/fuzz.cube".into());
            }
            effect
        })
        .collect();
    let transition_in = if rng.chance(25) && duration_secs >= 0.25 {
        Some(Transition {
            kind: *rng.pick(&[TransitionKind::Crossfade, TransitionKind::DipToBlack]),
            duration_secs: (*rng.pick(&[0.25f64, 0.5, 1.0])).min(duration_secs),
        })
    } else {
        None
    };
    ClipP1 {
        volume: *rng.pick(&[0.0, 0.5, 0.8, 1.0, 1.25, 2.0]),
        speed: *rng.pick(&[0.25, 0.5, 1.0, 1.5, 2.0, 4.0]),
        keyframes,
        effects,
        transition_in,
    }
}

/// A valid random clip at an exact placement. Title/subtitle clips
/// get text with the name already synced to its first line.
pub fn random_clip(
    rng: &mut Rng,
    id: u64,
    start_secs: f64,
    duration_secs: f64,
    media_ids: &[u64],
) -> Clip {
    let kind = *rng.pick(&[
        ClipKind::Video,
        ClipKind::Video,
        ClipKind::Audio,
        ClipKind::Image,
        ClipKind::Text,
        ClipKind::Subtitle,
    ]);
    let mut clip = Clip::basic(id, kind, start_secs, duration_secs);
    clip.opacity = *rng.pick(&[0.0, 0.25, 0.5, 0.75, 0.9, 1.0]);
    clip.source_in_secs = rng.quarters(0, 32);
    if rng.chance(50) {
        clip.p1 = random_p1(rng, duration_secs);
    }
    match kind {
        ClipKind::Text | ClipKind::Subtitle => {
            let text = *rng.pick(TEXT_POOL);
            clip.name = text.lines().next().unwrap_or("").trim().to_string();
            clip.text = Some(text.to_string());
            clip.text_style = if rng.chance(60) {
                Some(random_text_style(rng))
            } else if kind == ClipKind::Subtitle {
                Some(TextStyle::subtitle_default())
            } else {
                None
            };
            clip.source_in_secs = 0.0;
        }
        _ => {
            clip.name = format!("clip-{id}-{}", rng.below(1000));
            if !media_ids.is_empty() && rng.chance(70) {
                clip.media_id = Some(*rng.pick(media_ids));
            }
        }
    }
    clip
}

/// A whole random-but-valid project: 1..=3 timelines, multi-track,
/// non-overlapping clips with gaps, media library, export settings.
/// Built by direct construction (not via commands) so the JSON
/// round-trip property tests serialization, not the editor.
pub fn random_project(rng: &mut Rng) -> Project {
    let mut next_id = 1u64;
    let mut alloc = || {
        let id = next_id;
        next_id += 1;
        id
    };

    let media: Vec<MediaItem> = (0..rng.below(5))
        .map(|i| MediaItem {
            id: alloc(),
            path: format!("素材/clip {i} \"quoted\".mp4"),
            kind: *rng.pick(&[MediaKind::Video, MediaKind::Audio, MediaKind::Image]),
            duration_secs: rng.chance(70).then(|| rng.rounded(0.5, 3600.0)),
            width: rng.chance(70).then(|| 16 + 2 * rng.below(3840) as u32),
            height: rng.chance(70).then(|| 16 + 2 * rng.below(2160) as u32),
        })
        .collect();
    let media_ids: Vec<u64> = media.iter().map(|item| item.id).collect();

    let timeline_count = 1 + rng.below(3);
    let mut timelines = Vec::new();
    for t in 0..timeline_count {
        let mut timeline = Timeline::new(
            alloc(),
            format!("Timeline {} 时间线", t + 1),
            *rng.pick(&[1920, 1080, 1280, 3840, 720]),
            *rng.pick(&[1080, 1920, 720, 2160, 720]),
            *rng.pick(&[24.0, 25.0, 29.97, 30.0, 59.94, 60.0]),
        );
        for track_index in 0..1 + rng.below(4) {
            let mut track = Track::new(alloc(), format!("Track {}", track_index + 1));
            track.visible = rng.chance(85);
            track.muted = rng.chance(20);
            let mut cursor = rng.quarters(0, 8);
            for _ in 0..rng.below(7) {
                let duration = rng.quarters(1, 24);
                let clip = random_clip(rng, alloc(), cursor, duration, &media_ids);
                cursor += duration + rng.quarters(0, 8);
                track.clips.push(clip);
            }
            timeline.tracks.push(track);
        }
        timelines.push(timeline);
    }
    let active_timeline_id = Some(timelines[rng.below(timelines.len())].id);

    Project {
        format_version: 1,
        name: format!("随机项目 {}\n第二行 \"引号\"", rng.below(10_000)),
        media,
        timelines,
        active_timeline_id,
        next_id,
        export_settings: ExportPreferences {
            resolution: *rng.pick(&[
                ExportResolution::Canvas,
                ExportResolution::P720,
                ExportResolution::P1080,
                ExportResolution::P2160,
            ]),
            fps: rng
                .chance(50)
                .then(|| *rng.pick(&[24.0, 29.97, 30.0, 60.0])),
            crf: rng.range_i64(12, 32) as u8,
            encoder: *rng.pick(&[
                ExportEncoder::Software,
                ExportEncoder::Nvenc,
                ExportEncoder::QuickSync,
                ExportEncoder::Amf,
            ]),
            audio_bitrate_kbps: rng.range_i64(32, 512) as u32,
            codec: *rng.pick(&[
                ExportCodec::H264,
                ExportCodec::Hevc,
                ExportCodec::Av1,
                ExportCodec::Vp9,
                ExportCodec::ProRes,
                ExportCodec::Mpeg4,
            ]),
            container: *rng.pick(&strandcut_core::ExportContainer::ALL),
            pixel_format: *rng.pick(&strandcut_core::ExportPixelFormat::ALL),
            subtitles: *rng.pick(&[
                SubtitleExportMode::None,
                SubtitleExportMode::Burn,
                SubtitleExportMode::Embed,
                SubtitleExportMode::Both,
            ]),
        },
    }
}

/// Canonical form for deep comparison: clips sorted by id within
/// each track. Clip storage order is insertion order (see
/// `Track::clips_sorted`); undoing a removal re-appends the clip,
/// so storage order is not part of the document's meaning and must
/// not make an exact undo look like a difference. Everything else
/// (every field of every clip/track/timeline/media item) is
/// compared exactly.
pub fn canonical(mut project: Project) -> Project {
    for timeline in &mut project.timelines {
        for track in &mut timeline.tracks {
            track.clips.sort_by_key(|clip| clip.id);
        }
    }
    project
}
