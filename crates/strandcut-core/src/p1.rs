//! P1 document model: keyframes, transitions and clip effects
//! (spec sections 3 and 4.4), plus their pure evaluation.
//!
//! Semantics chosen here (documented because every renderer —
//! scrub preview, playback, libav export — must agree):
//!
//! - **Keyframe position is a fraction of clip duration** (0..=1),
//!   per spec section 3 ("关键帧位置以片段长度的分数表示，分割与
//!   裁剪不会让关键帧失联"). Consequences: trimming a clip keeps
//!   fractions, so the animation stretches/compresses with the new
//!   duration; splitting remaps fractions into each half and pins
//!   the evaluated value at the split point as a boundary keyframe
//!   on both sides, so the animation is continuous across the cut.
//! - A property with no keyframes uses its static value (opacity
//!   from `Clip::opacity`, volume from `ClipP1::volume`, scale 1,
//!   offsets 0) — behavior is then identical to pre-P1.
//! - Before the first / after the last keyframe the end value is
//!   held (no extrapolation).
//! - Easing is stored on a keyframe and shapes interpolation FROM
//!   that keyframe to the next one.
//! - **Transition** (`transition_in` on the incoming clip): the
//!   window is the first `duration_secs` of the incoming clip;
//!   total timeline duration is unchanged (overlap-style, not
//!   extending). The outgoing clip keeps rendering into the
//!   window from its source handle (source beyond its trimmed
//!   end); when the source runs out, its last frame freezes
//!   (audio: silence). A transition is only effective when the
//!   previous clip on the same track ends exactly where this clip
//!   starts; otherwise it is inert (kept in the model, ignored by
//!   renderers) so moving clips apart never corrupts the project.
//! - **Effects** are an ordered, toggleable per-clip chain applied
//!   to the layer frame before compositing. Neutral parameters
//!   are an exact pass-through.
//! - **Speed** (`speed` static + `speed` keyframe track, range
//!   0.25..=4): the clip's `duration_secs` is always TIMELINE
//!   duration; the source span consumed is the integral of speed
//!   over the clip (`source_span_secs`). Speed keyframes use the
//!   same duration-fraction coordinate as other properties, so
//!   trimming stretches the curve and splitting remaps it with
//!   the boundary value pinned (source continuity holds because
//!   the right half's `source_in` advances by the left half's
//!   source span, not its timeline duration). Setting a constant
//!   speed from the GUI keeps the source span and rescales the
//!   timeline duration; editing the curve keeps the timeline
//!   duration and changes the source span. Audio is pitch-
//!   preserved time-stretched (WSOLA in strandcut-media), never
//!   pitch-shifted.

use serde::{Deserialize, Serialize};

use crate::{CoreError, Result};

/// Animatable clip properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyframeProperty {
    Opacity,
    Scale,
    OffsetX,
    OffsetY,
    Volume,
    Speed,
}

impl KeyframeProperty {
    /// Legal value range for keyframes (and static values).
    pub fn value_range(&self) -> (f64, f64) {
        match self {
            KeyframeProperty::Opacity => (0.0, 1.0),
            KeyframeProperty::Scale => (0.05, 8.0),
            // Offset is a fraction of canvas width/height.
            KeyframeProperty::OffsetX | KeyframeProperty::OffsetY => (-1.0, 1.0),
            // Linear gain; >1 boosts (soft limiter catches peaks).
            KeyframeProperty::Volume => (0.0, 2.0),
            // Playback speed multiplier (0.25x slow-mo .. 4x).
            KeyframeProperty::Speed => (SPEED_MIN, SPEED_MAX),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            KeyframeProperty::Opacity => "opacity",
            KeyframeProperty::Scale => "scale",
            KeyframeProperty::OffsetX => "offset x",
            KeyframeProperty::OffsetY => "offset y",
            KeyframeProperty::Volume => "volume",
            KeyframeProperty::Speed => "speed",
        }
    }
}

/// Interpolation curve from a keyframe to the next one.
/// `Bezier` uses the keyframe's `bezier` control handles
/// (study #14); without handles it falls back to the CSS
/// ease-in-out handles. `Hold` keeps the value until the
/// next keyframe (step).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    #[default]
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    Hold,
    Bezier,
}

/// Default cubic-bezier handles (x1, y1, x2, y2) in
/// segment-normalized coordinates: CSS ease-in-out.
pub const BEZIER_DEFAULT_HANDLES: [f64; 4] = [0.42, 0.0, 0.58, 1.0];

/// Evaluate a cubic-bezier easing: control points
/// (0,0), (x1,y1), (x2,y2), (1,1); solve x(u) = `u_in` for
/// the curve parameter (Newton with bisection fallback —
/// the standard CSS timing-function evaluation, adapted
/// from the design in FilmCraft's keyframe interpolation,
/// study #14; implementation original), then return y(u).
/// x handles must lie in 0..=1 (validated at edit time);
/// y handles may overshoot 0..=1 for anticipation effects.
pub fn cubic_bezier_ease(handles: [f64; 4], u_in: f64) -> f64 {
    let [x1, y1, x2, y2] = handles;
    let u_in = u_in.clamp(0.0, 1.0);
    if u_in == 0.0 || u_in == 1.0 {
        return u_in;
    }
    let curve = |a: f64, b: f64, t: f64| {
        let inv = 1.0 - t;
        3.0 * inv * inv * t * a + 3.0 * inv * t * t * b + t * t * t
    };
    let derivative = |a: f64, b: f64, t: f64| {
        let inv = 1.0 - t;
        3.0 * inv * inv * a + 6.0 * inv * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    // Newton iterations from t = u_in.
    let mut t = u_in;
    for _ in 0..8 {
        let err = curve(x1, x2, t) - u_in;
        if err.abs() < 1e-9 {
            return curve(y1, y2, t);
        }
        let slope = derivative(x1, x2, t);
        if slope.abs() < 1e-9 {
            break;
        }
        t = (t - err / slope).clamp(0.0, 1.0);
    }
    // Bisection fallback (x(u) is monotone for x handles in
    // 0..=1, so this always converges).
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..48 {
        t = (lo + hi) / 2.0;
        if curve(x1, x2, t) < u_in {
            lo = t;
        } else {
            hi = t;
        }
    }
    curve(y1, y2, (lo + hi) / 2.0)
}

impl Easing {
    /// Shape segment progress `u` (0..=1).
    pub fn apply(&self, u: f64) -> f64 {
        let u = u.clamp(0.0, 1.0);
        match self {
            Easing::Linear => u,
            Easing::EaseIn => u * u * u,
            Easing::EaseOut => 1.0 - (1.0 - u).powi(3),
            Easing::EaseInOut => {
                if u < 0.5 {
                    4.0 * u * u * u
                } else {
                    1.0 - (-2.0 * u + 2.0).powi(3) / 2.0
                }
            }
            Easing::Hold => {
                if u >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            }
            // Handle-less bezier (apply has no keyframe
            // context): default ease-in-out handles.
            // evaluate_track passes the real handles.
            Easing::Bezier => cubic_bezier_ease(BEZIER_DEFAULT_HANDLES, u),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Easing::Linear => "linear",
            Easing::EaseIn => "ease-in",
            Easing::EaseOut => "ease-out",
            Easing::EaseInOut => "ease-in-out",
            Easing::Hold => "hold",
            Easing::Bezier => "bezier",
        }
    }

    /// All easings in UI selector order.
    pub const ALL: [Easing; 6] = [
        Easing::Linear,
        Easing::EaseIn,
        Easing::EaseOut,
        Easing::EaseInOut,
        Easing::Hold,
        Easing::Bezier,
    ];
}

/// One keyframe: `fraction` of clip duration (0..=1), `value`,
/// and the easing toward the next keyframe.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub fraction: f64,
    pub value: f64,
    #[serde(default, skip_serializing_if = "is_linear")]
    pub easing: Easing,
    /// Cubic-bezier control handles (x1, y1, x2, y2) for
    /// `Easing::Bezier`, segment-normalized. Absent in older
    /// project files; skipped when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bezier: Option<[f64; 4]>,
}

fn is_linear(easing: &Easing) -> bool {
    *easing == Easing::Linear
}

impl Keyframe {
    pub fn new(fraction: f64, value: f64) -> Self {
        Keyframe {
            fraction,
            value,
            easing: Easing::Linear,
            bezier: None,
        }
    }
}

pub const SPEED_MIN: f64 = 0.25;
pub const SPEED_MAX: f64 = 4.0;

/// Keyframe tracks per property. Empty track = static value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClipKeyframes {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opacity: Vec<Keyframe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale: Vec<Keyframe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offset_x: Vec<Keyframe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offset_y: Vec<Keyframe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume: Vec<Keyframe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub speed: Vec<Keyframe>,
}

impl ClipKeyframes {
    pub fn track(&self, property: KeyframeProperty) -> &[Keyframe] {
        match property {
            KeyframeProperty::Opacity => &self.opacity,
            KeyframeProperty::Scale => &self.scale,
            KeyframeProperty::OffsetX => &self.offset_x,
            KeyframeProperty::OffsetY => &self.offset_y,
            KeyframeProperty::Volume => &self.volume,
            KeyframeProperty::Speed => &self.speed,
        }
    }

    pub fn track_mut(&mut self, property: KeyframeProperty) -> &mut Vec<Keyframe> {
        match property {
            KeyframeProperty::Opacity => &mut self.opacity,
            KeyframeProperty::Scale => &mut self.scale,
            KeyframeProperty::OffsetX => &mut self.offset_x,
            KeyframeProperty::OffsetY => &mut self.offset_y,
            KeyframeProperty::Volume => &mut self.volume,
            KeyframeProperty::Speed => &mut self.speed,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.opacity.is_empty()
            && self.scale.is_empty()
            && self.offset_x.is_empty()
            && self.offset_y.is_empty()
            && self.volume.is_empty()
            && self.speed.is_empty()
    }

    /// Insert or replace the keyframe at `fraction` (within
    /// 1e-6), keeping the track sorted. Returns the replaced
    /// keyframe, if any.
    pub fn upsert(&mut self, property: KeyframeProperty, keyframe: Keyframe) -> Option<Keyframe> {
        let track = self.track_mut(property);
        if let Some(slot) = track
            .iter_mut()
            .find(|k| (k.fraction - keyframe.fraction).abs() < 1e-6)
        {
            return Some(std::mem::replace(slot, keyframe));
        }
        let pos = track
            .iter()
            .position(|k| k.fraction > keyframe.fraction)
            .unwrap_or(track.len());
        track.insert(pos, keyframe);
        None
    }

    /// Remove the keyframe nearest `fraction` (within 1e-6).
    pub fn remove_at(&mut self, property: KeyframeProperty, fraction: f64) -> Option<Keyframe> {
        let track = self.track_mut(property);
        let pos = track
            .iter()
            .position(|k| (k.fraction - fraction).abs() < 1e-6)?;
        Some(track.remove(pos))
    }

    pub fn validate(&self) -> Result<()> {
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            let track = self.track(property);
            let (min, max) = property.value_range();
            let mut previous: Option<f64> = None;
            for keyframe in track {
                if !keyframe.fraction.is_finite() || !(0.0..=1.0).contains(&keyframe.fraction) {
                    return Err(CoreError::Invalid(format!(
                        "{} keyframe fraction {} out of range 0..=1",
                        property.label(),
                        keyframe.fraction
                    )));
                }
                if !keyframe.value.is_finite() || keyframe.value < min || keyframe.value > max {
                    return Err(CoreError::Invalid(format!(
                        "{} keyframe value {} out of range {min}..={max}",
                        property.label(),
                        keyframe.value
                    )));
                }
                if let Some(handles) = keyframe.bezier {
                    let [x1, y1, x2, y2] = handles;
                    if !handles.iter().all(|v| v.is_finite())
                        || !(0.0..=1.0).contains(&x1)
                        || !(0.0..=1.0).contains(&x2)
                        || !(-1.0..=2.0).contains(&y1)
                        || !(-1.0..=2.0).contains(&y2)
                    {
                        return Err(CoreError::Invalid(format!(
                            "{} keyframe bezier handles {handles:?} out of range                              (x 0..=1, y -1..=2)",
                            property.label()
                        )));
                    }
                }
                if let Some(prev) = previous {
                    if keyframe.fraction <= prev + 1e-9 {
                        return Err(CoreError::Invalid(format!(
                            "{} keyframes must be sorted with unique fractions",
                            property.label()
                        )));
                    }
                }
                previous = Some(keyframe.fraction);
            }
        }
        Ok(())
    }

    /// Split remapping: `split_fraction` is where the clip is cut
    /// (0..1 of the original). Returns (left, right) keyframe sets
    /// whose evaluation matches the original on each side, with
    /// the split-point value pinned as a boundary keyframe.
    pub fn split_at(&self, split_fraction: f64) -> (ClipKeyframes, ClipKeyframes) {
        let s = split_fraction.clamp(0.0, 1.0);
        let mut left = ClipKeyframes::default();
        let mut right = ClipKeyframes::default();
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            let track = self.track(property);
            if track.is_empty() {
                continue;
            }
            // Boundary value from the original curve.
            let boundary = evaluate_track(track, s, 0.0);
            let mut left_track: Vec<Keyframe> = track
                .iter()
                .filter(|k| k.fraction < s - 1e-9)
                .map(|k| Keyframe {
                    fraction: if s > 0.0 { k.fraction / s } else { 0.0 },
                    ..*k
                })
                .collect();
            left_track.push(Keyframe::new(1.0, boundary));
            let mut right_track = vec![Keyframe::new(0.0, boundary)];
            right_track.extend(
                track
                    .iter()
                    .filter(|k| k.fraction > s + 1e-9)
                    .map(|k| Keyframe {
                        fraction: if s < 1.0 {
                            (k.fraction - s) / (1.0 - s)
                        } else {
                            1.0
                        },
                        ..*k
                    }),
            );
            *left.track_mut(property) = left_track;
            *right.track_mut(property) = right_track;
        }
        (left, right)
    }
}

/// Evaluate one keyframe track at `fraction`; empty track yields
/// `static_value`, outside the keyed range the end value holds.
pub fn evaluate_track(track: &[Keyframe], fraction: f64, static_value: f64) -> f64 {
    let Some(first) = track.first() else {
        return static_value;
    };
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction <= first.fraction {
        return first.value;
    }
    let last = track.last().unwrap();
    if fraction >= last.fraction {
        return last.value;
    }
    for pair in track.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if fraction >= a.fraction && fraction <= b.fraction {
            let span = b.fraction - a.fraction;
            let u = if span > 0.0 {
                (fraction - a.fraction) / span
            } else {
                0.0
            };
            let shaped = if a.easing == Easing::Bezier {
                cubic_bezier_ease(a.bezier.unwrap_or(BEZIER_DEFAULT_HANDLES), u)
            } else {
                a.easing.apply(u)
            };
            return a.value + (b.value - a.value) * shaped;
        }
    }
    last.value
}

/// Transition kinds (P1 subset; spec 4.4's catalog is larger).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    /// Outgoing and incoming mix linearly (50/50 at midpoint).
    Crossfade,
    /// Outgoing fades to black over the first half, incoming
    /// fades from black over the second half.
    DipToBlack,
}

impl TransitionKind {
    pub fn label(&self) -> &'static str {
        match self {
            TransitionKind::Crossfade => "crossfade",
            TransitionKind::DipToBlack => "dip to black",
        }
    }

    /// (outgoing weight, incoming weight) at window progress
    /// 0..=1: the *audio* weights (crossfade midpoint 50/50),
    /// multiplying each side's evaluated volume.
    pub fn weights(&self, progress: f64) -> (f64, f64) {
        let p = progress.clamp(0.0, 1.0);
        match self {
            TransitionKind::Crossfade => (1.0 - p, p),
            TransitionKind::DipToBlack => {
                if p < 0.5 {
                    (1.0 - 2.0 * p, 0.0)
                } else {
                    (0.0, 2.0 * p - 1.0)
                }
            }
        }
    }

    /// (outgoing, incoming) *video* opacity multipliers. Under
    /// alpha-over compositing a crossfade is the incoming clip
    /// at alpha `p` over the fully opaque outgoing clip, giving
    /// the linear mix `(1-p)*out + p*in` for opaque clips;
    /// scaling both alphas would darken toward the background.
    /// Dip-to-black matches the audio weights.
    pub fn video_weights(&self, progress: f64) -> (f64, f64) {
        match self {
            TransitionKind::Crossfade => (1.0, progress.clamp(0.0, 1.0)),
            TransitionKind::DipToBlack => self.weights(progress),
        }
    }
}

pub const TRANSITION_MIN_SECS: f64 = 0.05;
pub const TRANSITION_MAX_SECS: f64 = 10.0;

/// A transition INTO a clip from the previous clip on the same
/// track. See module docs for the window semantics.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub kind: TransitionKind,
    pub duration_secs: f64,
}

impl Transition {
    pub fn validate(&self, clip_duration_secs: f64) -> Result<()> {
        if !self.duration_secs.is_finite()
            || self.duration_secs < TRANSITION_MIN_SECS
            || self.duration_secs > TRANSITION_MAX_SECS
        {
            return Err(CoreError::Invalid(format!(
                "transition duration {}s out of range {TRANSITION_MIN_SECS}..={TRANSITION_MAX_SECS}",
                self.duration_secs
            )));
        }
        if self.duration_secs > clip_duration_secs + 1e-9 {
            return Err(CoreError::Invalid(format!(
                "transition duration {}s exceeds clip duration {clip_duration_secs}s",
                self.duration_secs
            )));
        }
        Ok(())
    }
}

/// Clip effect kinds. Parameter schema (labels, ranges,
/// neutrals) lives in the definition table
/// (`crate::effects::effect_defs`, study #16); this enum is
/// only the identity. The first four are the P1 basic pack;
/// Grade/Curves/Lut/Vignette/ColorWheels/HslSecondary are
/// the color workspace sections (study #10/#11, adaptation
/// #6/#7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Brightness,
    Contrast,
    Saturation,
    Blur,
    /// Basic correction: exposure/contrast/highlights/
    /// shadows/whites/blacks/temperature/tint/saturation.
    Grade,
    /// RGB curves (master + per-channel, monotone cubic).
    Curves,
    /// `.cube` LUT input (path in `Effect::lut_path`).
    Lut,
    Vignette,
    /// Lift/gamma/gain per channel.
    ColorWheels,
    /// Hue-band secondary correction.
    HslSecondary,
}

impl EffectKind {
    /// Machine label (kept stable; bilingual display labels
    /// come from the definition table).
    pub fn label(&self) -> &'static str {
        self.def().id
    }

    /// Neutral value of parameter 0 (`Effect::value`).
    pub fn neutral_value(&self) -> f64 {
        self.def().params[0].neutral
    }

    /// Legal range of parameter 0.
    pub fn value_range(&self) -> (f64, f64) {
        let p = &self.def().params[0];
        (p.min, p.max)
    }
}

/// One effect in a clip's chain. Order is significant;
/// disabled or neutral effects pass through untouched.
/// `value` is parameter 0 (the pre-batch-6 field, kept so
/// old project files load unchanged); `params` carries
/// parameters 1.. in definition-table order, missing
/// entries reading as their neutral. `curve` is only for
/// Curves, `lut_path` only for Lut.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub kind: EffectKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<crate::effects::CurveSet>,
    /// `.cube` file path as chosen in the file dialog
    /// (absolute in practice; stored verbatim like media
    /// paths, so a relative path resolves against the
    /// process working directory — documented limitation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lut_path: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Effect {
    pub fn new(kind: EffectKind) -> Self {
        Effect {
            kind,
            enabled: true,
            value: kind.neutral_value(),
            params: Vec::new(),
            curve: if kind == EffectKind::Curves {
                Some(crate::effects::CurveSet::default())
            } else {
                None
            },
            lut_path: None,
        }
    }

    /// Parameter `index` (0 = `value`); missing entries read
    /// as the definition neutral. Out-of-table indices read
    /// as 0.
    pub fn param(&self, index: usize) -> f64 {
        if index == 0 {
            return self.value;
        }
        match self.params.get(index - 1) {
            Some(value) => *value,
            None => self
                .kind
                .def()
                .params
                .get(index)
                .map(|p| p.neutral)
                .unwrap_or(0.0),
        }
    }

    /// Set parameter `index`, extending `params` with
    /// neutrals as needed and trimming trailing neutrals so
    /// equal states compare (and serialize) equal.
    pub fn set_param(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.value = value;
            return;
        }
        let defs = self.kind.def().params;
        if index >= defs.len() {
            return;
        }
        while self.params.len() < index {
            let neutral = defs[self.params.len() + 1].neutral;
            self.params.push(neutral);
        }
        self.params[index - 1] = value;
        while let Some(last) = self.params.last() {
            let neutral = defs[self.params.len()].neutral;
            if (*last - neutral).abs() <= 1e-12 {
                self.params.pop();
            } else {
                break;
            }
        }
    }

    /// All parameters in table order (neutrals filled in).
    pub fn all_params(&self) -> Vec<f64> {
        (0..self.kind.def().params.len())
            .map(|i| self.param(i))
            .collect()
    }

    /// True when this effect changes pixels (enabled and
    /// non-neutral). Neutral/disabled = exact pass-through.
    /// Curves/Lut activity is structural: a non-identity
    /// curve at mix > 0, a chosen LUT file at intensity > 0.
    pub fn is_active(&self) -> bool {
        if !self.enabled {
            return false;
        }
        match self.kind {
            EffectKind::Curves => {
                self.value > 1e-9
                    && self
                        .curve
                        .as_ref()
                        .map(|curve| !curve.is_identity())
                        .unwrap_or(false)
            }
            EffectKind::Lut => {
                self.value > 1e-9
                    && self
                        .lut_path
                        .as_deref()
                        .map(|path| !path.trim().is_empty())
                        .unwrap_or(false)
            }
            _ => self
                .kind
                .def()
                .params
                .iter()
                .enumerate()
                .any(|(i, p)| (self.param(i) - p.neutral).abs() > 1e-9),
        }
    }

    pub fn validate(&self) -> Result<()> {
        let def = self.kind.def();
        if self.params.len() + 1 > def.params.len() {
            return Err(CoreError::Invalid(format!(
                "{} effect has {} parameters, definition has {}",
                def.id,
                self.params.len() + 1,
                def.params.len()
            )));
        }
        for (i, p) in def.params.iter().enumerate() {
            let value = self.param(i);
            if !value.is_finite() || value < p.min || value > p.max {
                return Err(CoreError::Invalid(format!(
                    "{} {} value {} out of range {}..={}",
                    def.id, p.key, value, p.min, p.max
                )));
            }
        }
        if let Some(curve) = &self.curve {
            if self.kind != EffectKind::Curves {
                return Err(CoreError::Invalid(format!(
                    "{} effect must not carry curve points",
                    def.id
                )));
            }
            curve.validate()?;
        }
        if let Some(path) = &self.lut_path {
            if self.kind != EffectKind::Lut {
                return Err(CoreError::Invalid(format!(
                    "{} effect must not carry a LUT path",
                    def.id
                )));
            }
            if path.trim().is_empty() {
                return Err(CoreError::Invalid("LUT path is empty".into()));
            }
        }
        Ok(())
    }
}

/// All P1 per-clip state, flattened into the clip's JSON object
/// (so project files read `volume`, `keyframes`, `effects`,
/// `transition_in` at clip level; every field defaults/skips so
/// pre-P1 files load unchanged and untouched clips round-trip).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipP1 {
    /// Static linear audio gain (1.0 = unity). Keyframed volume
    /// overrides this where keyed.
    #[serde(default = "default_volume", skip_serializing_if = "is_unity")]
    pub volume: f64,
    /// Static playback speed multiplier (1.0 = realtime).
    /// Keyframed speed overrides this where keyed. See module
    /// docs for the timeline/source mapping semantics.
    #[serde(default = "default_volume", skip_serializing_if = "is_unity")]
    pub speed: f64,
    #[serde(default, skip_serializing_if = "ClipKeyframes::is_empty")]
    pub keyframes: ClipKeyframes,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<Effect>,
    /// Transition from the previous clip on the same track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_in: Option<Transition>,
}

fn default_volume() -> f64 {
    1.0
}

fn is_unity(volume: &f64) -> bool {
    *volume == 1.0
}

impl Default for ClipP1 {
    fn default() -> Self {
        ClipP1 {
            volume: 1.0,
            speed: 1.0,
            keyframes: ClipKeyframes::default(),
            effects: Vec::new(),
            transition_in: None,
        }
    }
}

impl ClipP1 {
    pub fn validate(&self, clip_duration_secs: f64) -> Result<()> {
        let (min, max) = KeyframeProperty::Volume.value_range();
        if !self.volume.is_finite() || self.volume < min || self.volume > max {
            return Err(CoreError::Invalid(format!(
                "clip volume {} out of range {min}..={max}",
                self.volume
            )));
        }
        if !self.speed.is_finite() || !(SPEED_MIN..=SPEED_MAX).contains(&self.speed) {
            return Err(CoreError::Invalid(format!(
                "clip speed {} out of range {SPEED_MIN}..={SPEED_MAX}",
                self.speed
            )));
        }
        self.keyframes.validate()?;
        for effect in &self.effects {
            effect.validate()?;
        }
        if let Some(transition) = &self.transition_in {
            transition.validate(clip_duration_secs)?;
        }
        Ok(())
    }

    /// True when speed (static or keyframed) retimes the clip.
    pub fn has_active_speed(&self) -> bool {
        (self.speed - 1.0).abs() > 1e-9 || !self.keyframes.speed.is_empty()
    }

    /// True when speed varies over the clip (curve); constant
    /// speed can be mapped to ffmpeg setpts/atempo by the
    /// subprocess exporter, a curve cannot.
    pub fn has_speed_curve(&self) -> bool {
        !self.keyframes.speed.is_empty()
    }

    /// Speed multiplier at clip fraction `fraction` (0..=1).
    pub fn speed_at_fraction(&self, fraction: f64) -> f64 {
        evaluate_track(&self.keyframes.speed, fraction, self.speed).clamp(SPEED_MIN, SPEED_MAX)
    }

    /// Source seconds consumed from clip start to `fraction`:
    /// duration * integral of speed over [0, fraction]. The
    /// integral is computed per keyframe segment with Simpson's
    /// rule (exact for the cubic easings up to float error).
    pub fn source_offset_at_fraction(&self, duration_secs: f64, fraction: f64) -> f64 {
        let fraction = fraction.clamp(0.0, 1.0);
        if self.keyframes.speed.is_empty() {
            return duration_secs * fraction * self.speed;
        }
        // Breakpoints: 0, keyframe fractions inside, fraction.
        let mut points = vec![0.0];
        for keyframe in &self.keyframes.speed {
            if keyframe.fraction > 0.0 && keyframe.fraction < fraction {
                points.push(keyframe.fraction);
            }
        }
        points.push(fraction);
        let mut integral = 0.0;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if b <= a {
                continue;
            }
            // Simpson with 8 subintervals per segment.
            let n = 8;
            let h = (b - a) / n as f64;
            let mut sum = self.speed_at_fraction(a) + self.speed_at_fraction(b);
            for i in 1..n {
                let weight = if i % 2 == 1 { 4.0 } else { 2.0 };
                sum += weight * self.speed_at_fraction(a + h * i as f64);
            }
            integral += sum * h / 3.0;
        }
        duration_secs * integral
    }

    /// Total source span the clip consumes.
    pub fn source_span_secs(&self, duration_secs: f64) -> f64 {
        self.source_offset_at_fraction(duration_secs, 1.0)
    }

    /// Inverse mapping: clip fraction at which `source_offset`
    /// source seconds have been consumed (bisection; the offset
    /// function is monotonic because speed > 0). Offsets past
    /// the span extrapolate at the end speed (transition ghost
    /// handle), negative offsets at the start speed.
    pub fn fraction_at_source_offset(&self, duration_secs: f64, source_offset: f64) -> f64 {
        if duration_secs <= 0.0 {
            return 0.0;
        }
        if source_offset <= 0.0 {
            return source_offset / (duration_secs * self.speed_at_fraction(0.0));
        }
        let span = self.source_span_secs(duration_secs);
        if source_offset >= span {
            return 1.0 + (source_offset - span) / (duration_secs * self.speed_at_fraction(1.0));
        }
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..48 {
            let mid = (lo + hi) / 2.0;
            if self.source_offset_at_fraction(duration_secs, mid) < source_offset {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) / 2.0
    }

    /// True when any P1 feature would change rendering vs the
    /// pre-P1 model. The default-build subprocess exporter uses
    /// this to refuse explicitly instead of silently dropping
    /// keyframes/transitions/effects/volume.
    pub fn has_active_features(&self) -> bool {
        !self.keyframes.is_empty()
            || self.effects.iter().any(Effect::is_active)
            || self.transition_in.is_some()
            || (self.volume - 1.0).abs() > 1e-9
            || self.has_active_speed()
    }
}

/// The effective transition into `clip` from the previous clip
/// on the same track: present only when a previous clip ends
/// exactly where `clip` starts (within 1ms) and the duration
/// fits both clips. Otherwise the stored transition is inert.
/// `track_clips_sorted` is the track's clips sorted by start.
pub fn effective_transition(
    track_clips_sorted: &[&crate::model::Clip],
    clip: &crate::model::Clip,
) -> Option<Transition> {
    let transition = clip.p1.transition_in?;
    let previous = track_clips_sorted
        .iter()
        .filter(|c| c.id != clip.id && c.end_secs() <= clip.start_secs + 0.001)
        .max_by(|a, b| a.end_secs().total_cmp(&b.end_secs()))?;
    if (previous.end_secs() - clip.start_secs).abs() > 0.001 {
        return None;
    }
    if transition.duration_secs > previous.duration_secs + 1e-9
        || transition.duration_secs > clip.duration_secs + 1e-9
    {
        return None;
    }
    Some(transition)
}

/// Evaluated animatable properties at one timeline instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvaluatedProps {
    pub opacity: f64,
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub volume: f64,
    pub speed: f64,
}

impl EvaluatedProps {
    /// Evaluate a clip's properties at timeline time `t`.
    /// `static_opacity` is `Clip::opacity` (kept outside ClipP1
    /// because it predates P1).
    pub fn evaluate(
        p1: &ClipP1,
        static_opacity: f64,
        clip_start_secs: f64,
        clip_duration_secs: f64,
        t: f64,
    ) -> Self {
        let fraction = if clip_duration_secs > 0.0 {
            ((t - clip_start_secs) / clip_duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let kf = &p1.keyframes;
        EvaluatedProps {
            opacity: evaluate_track(&kf.opacity, fraction, static_opacity).clamp(0.0, 1.0),
            scale: evaluate_track(&kf.scale, fraction, 1.0),
            offset_x: evaluate_track(&kf.offset_x, fraction, 0.0),
            offset_y: evaluate_track(&kf.offset_y, fraction, 0.0),
            volume: evaluate_track(&kf.volume, fraction, p1.volume),
            speed: p1.speed_at_fraction(fraction),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kf(fraction: f64, value: f64) -> Keyframe {
        Keyframe::new(fraction, value)
    }

    #[test]
    fn evaluate_track_linear_easing_and_end_hold() {
        // Empty: static.
        assert_eq!(evaluate_track(&[], 0.5, 0.7), 0.7);
        let track = vec![kf(0.25, 0.0), kf(0.75, 1.0)];
        // End hold outside the keyed range.
        assert_eq!(evaluate_track(&track, 0.0, 9.0), 0.0);
        assert_eq!(evaluate_track(&track, 1.0, 9.0), 1.0);
        // Linear midpoint.
        assert!((evaluate_track(&track, 0.5, 9.0) - 0.5).abs() < 1e-9);
        // Ease-in is below linear mid-segment, ease-out above,
        // ease-in-out passes through the midpoint.
        let mut eased = track.clone();
        eased[0].easing = Easing::EaseIn;
        assert!(evaluate_track(&eased, 0.5, 0.0) < 0.5);
        eased[0].easing = Easing::EaseOut;
        assert!(evaluate_track(&eased, 0.5, 0.0) > 0.5);
        eased[0].easing = Easing::EaseInOut;
        assert!((evaluate_track(&eased, 0.5, 0.0) - 0.5).abs() < 1e-9);
        // Easing endpoints are exact.
        for easing in Easing::ALL {
            if easing == Easing::Hold {
                continue; // hold jumps at u=1 by design
            }
            assert_eq!(easing.apply(0.0), 0.0);
            assert_eq!(easing.apply(1.0), 1.0);
        }
    }

    #[test]
    fn evaluated_props_static_without_keyframes() {
        let p1 = ClipP1::default();
        let props = EvaluatedProps::evaluate(&p1, 0.6, 2.0, 4.0, 3.0);
        assert_eq!(
            props,
            EvaluatedProps {
                opacity: 0.6,
                scale: 1.0,
                offset_x: 0.0,
                offset_y: 0.0,
                volume: 1.0,
                speed: 1.0,
            }
        );
        // Keyframed opacity overrides static; volume static base.
        let mut p1 = ClipP1 {
            volume: 0.5,
            ..Default::default()
        };
        p1.keyframes.opacity = vec![kf(0.0, 0.0), kf(1.0, 1.0)];
        let props = EvaluatedProps::evaluate(&p1, 0.6, 2.0, 4.0, 4.0);
        assert!((props.opacity - 0.5).abs() < 1e-9);
        assert_eq!(props.volume, 0.5);
    }

    #[test]
    fn split_remap_keeps_animation_continuous() {
        let keyframes = ClipKeyframes {
            opacity: vec![kf(0.0, 0.0), kf(1.0, 1.0)],
            scale: vec![kf(0.8, 2.0)],
            ..Default::default()
        };
        // Cut at 25% of the clip.
        let (left, right) = keyframes.split_at(0.25);
        // Left: 0 -> 0, boundary 0.25 pinned at fraction 1.
        assert!((evaluate_track(&left.opacity, 0.0, 9.0) - 0.0).abs() < 1e-9);
        assert!((evaluate_track(&left.opacity, 1.0, 9.0) - 0.25).abs() < 1e-9);
        assert!((evaluate_track(&left.opacity, 0.5, 9.0) - 0.125).abs() < 1e-9);
        // Right: boundary at 0, original end at 1; mid matches
        // original fraction 0.25 + 0.5*0.75 = 0.625.
        assert!((evaluate_track(&right.opacity, 0.0, 9.0) - 0.25).abs() < 1e-9);
        assert!((evaluate_track(&right.opacity, 0.5, 9.0) - 0.625).abs() < 1e-9);
        assert!((evaluate_track(&right.opacity, 1.0, 9.0) - 1.0).abs() < 1e-9);
        // Scale key at 0.8 lives only on the right, remapped to
        // (0.8-0.25)/0.75; left holds the boundary value (the
        // original curve at 0.25 is the end-hold 2.0).
        assert!((evaluate_track(&left.scale, 0.5, 9.0) - 2.0).abs() < 1e-9);
        let remapped = (0.8 - 0.25) / 0.75;
        assert!((right.scale[1].fraction - remapped).abs() < 1e-9);
        left.validate().unwrap();
        right.validate().unwrap();
    }

    #[test]
    fn upsert_remove_and_validation() {
        let mut keyframes = ClipKeyframes::default();
        keyframes.upsert(KeyframeProperty::Opacity, kf(0.5, 0.5));
        keyframes.upsert(KeyframeProperty::Opacity, kf(0.0, 0.0));
        // Replace at same fraction.
        let replaced = keyframes.upsert(KeyframeProperty::Opacity, kf(0.5, 0.8));
        assert_eq!(replaced.unwrap().value, 0.5);
        assert_eq!(keyframes.opacity.len(), 2);
        assert_eq!(keyframes.opacity[0].fraction, 0.0); // sorted
        assert!(keyframes
            .remove_at(KeyframeProperty::Opacity, 0.5)
            .is_some());
        assert!(keyframes
            .remove_at(KeyframeProperty::Opacity, 0.5)
            .is_none());
        keyframes.validate().unwrap();

        // Out-of-range value / fraction / unsorted all rejected.
        let mut bad = ClipKeyframes {
            opacity: vec![kf(0.0, 1.5)],
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        bad.opacity = vec![kf(1.2, 0.5)];
        assert!(bad.validate().is_err());
        bad.opacity = vec![kf(0.6, 0.5), kf(0.4, 0.5)];
        assert!(bad.validate().is_err());
        bad.opacity = vec![kf(0.5, 0.5), kf(0.5, 0.6)];
        assert!(bad.validate().is_err());
    }

    #[test]
    fn transition_weights_endpoints_and_midpoint() {
        let (out, inn) = TransitionKind::Crossfade.weights(0.0);
        assert_eq!((out, inn), (1.0, 0.0));
        let (out, inn) = TransitionKind::Crossfade.weights(0.5);
        assert_eq!((out, inn), (0.5, 0.5));
        let (out, inn) = TransitionKind::Crossfade.weights(1.0);
        assert_eq!((out, inn), (0.0, 1.0));
        // Dip: black at midpoint, pure sides at endpoints.
        assert_eq!(TransitionKind::Crossfade.video_weights(0.5), (1.0, 0.5));
        assert_eq!(TransitionKind::DipToBlack.video_weights(0.5), (0.0, 0.0));
        assert_eq!(TransitionKind::DipToBlack.weights(0.0), (1.0, 0.0));
        assert_eq!(TransitionKind::DipToBlack.weights(0.5), (0.0, 0.0));
        assert_eq!(TransitionKind::DipToBlack.weights(1.0), (0.0, 1.0));
        let (out, inn) = TransitionKind::DipToBlack.weights(0.25);
        assert!((out - 0.5).abs() < 1e-9 && inn == 0.0);

        let transition = Transition {
            kind: TransitionKind::Crossfade,
            duration_secs: 1.0,
        };
        assert!(transition.validate(4.0).is_ok());
        assert!(transition.validate(0.5).is_err()); // longer than clip
        assert!(Transition {
            duration_secs: 0.01,
            ..transition
        }
        .validate(4.0)
        .is_err());
    }

    #[test]
    fn effect_neutral_and_ranges() {
        for kind in [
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
        ] {
            let effect = Effect::new(kind);
            assert!(!effect.is_active(), "{kind:?} neutral must be inactive");
            effect.validate().unwrap();
        }
        let mut effect = Effect::new(EffectKind::Saturation);
        effect.value = 0.0;
        assert!(effect.is_active());
        effect.enabled = false;
        assert!(!effect.is_active());
        effect.value = 3.0;
        assert!(effect.validate().is_err());
    }

    #[test]
    fn clip_p1_default_is_inactive_and_serializes_empty() {
        let p1 = ClipP1::default();
        assert!(!p1.has_active_features());
        p1.validate(4.0).unwrap();
        // Flattened into a clip object, defaults write nothing.
        #[derive(Serialize)]
        struct Holder {
            id: u64,
            #[serde(flatten)]
            p1: ClipP1,
        }
        let json = serde_json::to_string(&Holder { id: 1, p1 }).unwrap();
        assert_eq!(json, "{\"id\":1}");
        // And a pre-P1 object (no P1 fields) loads as default.
        #[derive(Deserialize)]
        struct HolderIn {
            #[allow(dead_code)]
            id: u64,
            #[serde(flatten)]
            p1: ClipP1,
        }
        let back: HolderIn = serde_json::from_str("{\"id\":1}").unwrap();
        assert_eq!(back.p1, ClipP1::default());
    }

    #[test]
    fn speed_mapping_constant_curve_and_inverse() {
        // Constant 2x: 4s timeline consumes 8s source.
        let p1 = ClipP1 {
            speed: 2.0,
            ..Default::default()
        };
        assert!(p1.has_active_speed() && !p1.has_speed_curve());
        assert_eq!(p1.source_span_secs(4.0), 8.0);
        assert_eq!(p1.source_offset_at_fraction(4.0, 0.25), 2.0);
        assert!((p1.fraction_at_source_offset(4.0, 6.0) - 0.75).abs() < 1e-9);
        // Ghost extrapolation past the end at end speed.
        assert!((p1.fraction_at_source_offset(4.0, 10.0) - 1.25).abs() < 1e-9);

        // Curve 1x -> 3x linear over 4s: average 2x, span 8s;
        // offset at fraction f = 4*(f + f^2) (integral of 1+2f).
        let mut p1 = ClipP1::default();
        p1.keyframes.speed = vec![kf(0.0, 1.0), kf(1.0, 3.0)];
        assert!(p1.has_speed_curve());
        assert!((p1.source_span_secs(4.0) - 8.0).abs() < 1e-9);
        assert!((p1.source_offset_at_fraction(4.0, 0.5) - 3.0).abs() < 1e-9);
        assert!((p1.fraction_at_source_offset(4.0, 3.0) - 0.5).abs() < 1e-6);
        assert!((p1.speed_at_fraction(0.5) - 2.0).abs() < 1e-9);
        // Round-trip at several fractions.
        for f in [0.1, 0.33, 0.7, 0.99] {
            let offset = p1.source_offset_at_fraction(4.0, f);
            assert!((p1.fraction_at_source_offset(4.0, offset) - f).abs() < 1e-6);
        }
        // Eased curve still integrates monotonically and the
        // inverse round-trips.
        p1.keyframes.speed[0].easing = Easing::EaseInOut;
        let mut previous = -1.0;
        for i in 0..=10 {
            let offset = p1.source_offset_at_fraction(4.0, i as f64 / 10.0);
            assert!(offset > previous);
            previous = offset;
        }
        let offset = p1.source_offset_at_fraction(4.0, 0.4);
        assert!((p1.fraction_at_source_offset(4.0, offset) - 0.4).abs() < 1e-6);
        // Validation range.
        assert!(ClipP1 {
            speed: 0.1,
            ..Default::default()
        }
        .validate(4.0)
        .is_err());
        assert!(ClipP1 {
            speed: 5.0,
            ..Default::default()
        }
        .validate(4.0)
        .is_err());
        p1.validate(4.0).unwrap();
    }
    #[test]
    fn bezier_and_hold_easing_evaluation() {
        // Hold: value stays until the next keyframe.
        let mut track = vec![kf(0.0, 0.0), kf(1.0, 1.0)];
        track[0].easing = Easing::Hold;
        assert_eq!(evaluate_track(&track, 0.99, 9.0), 0.0);
        assert_eq!(evaluate_track(&track, 1.0, 9.0), 1.0);
        assert_eq!(Easing::Hold.apply(0.5), 0.0);
        assert_eq!(Easing::Hold.apply(1.0), 1.0);
        // Bezier with linear handles (1/3,1/3,2/3,2/3) is
        // the identity; ease-in-out handles pass midpoint
        // and stay monotone; overshoot handles exceed 1.
        for u in [0.1, 0.3, 0.5, 0.7, 0.9] {
            let y = cubic_bezier_ease([1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0], u);
            assert!((y - u).abs() < 1e-6, "u={u} y={y}");
        }
        assert!((cubic_bezier_ease(BEZIER_DEFAULT_HANDLES, 0.5) - 0.5).abs() < 1e-9);
        assert!(cubic_bezier_ease([0.5, 1.8, 0.5, 1.8], 0.5) > 1.0);
        assert_eq!(cubic_bezier_ease(BEZIER_DEFAULT_HANDLES, 0.0), 0.0);
        assert_eq!(cubic_bezier_ease(BEZIER_DEFAULT_HANDLES, 1.0), 1.0);
        // Track evaluation uses the keyframe's handles.
        track[0].easing = Easing::Bezier;
        track[0].bezier = Some([0.0, 0.0, 0.0, 1.0]); // strong ease-out
        assert!(evaluate_track(&track, 0.5, 9.0) > 0.8);
        // No handles: default ease-in-out.
        track[0].bezier = None;
        assert!((evaluate_track(&track, 0.5, 9.0) - 0.5).abs() < 1e-9);
        // Validation: x handles outside 0..=1 rejected.
        let mut keyframes = ClipKeyframes::default();
        let mut bad = kf(0.0, 0.0);
        bad.easing = Easing::Bezier;
        bad.bezier = Some([1.5, 0.0, 0.5, 1.0]);
        keyframes.opacity = vec![bad];
        assert!(keyframes.validate().is_err());
        keyframes.opacity[0].bezier = Some([0.5, 2.5, 0.5, 1.0]);
        assert!(keyframes.validate().is_err());
        keyframes.opacity[0].bezier = Some([0.5, 1.5, 0.5, 1.0]);
        keyframes.validate().unwrap();
        // Labels stable.
        assert_eq!(Easing::Hold.label(), "hold");
        assert_eq!(Easing::Bezier.label(), "bezier");
    }

    #[test]
    fn multi_param_effect_params_and_activity() {
        // Grade: param 0 is exposure (value), rest in params.
        let mut grade = Effect::new(EffectKind::Grade);
        assert!(!grade.is_active());
        assert_eq!(grade.all_params().len(), 9);
        grade.set_param(0, 0.5);
        grade.set_param(6, -0.25); // temperature
        assert_eq!(grade.value, 0.5);
        assert_eq!(grade.param(6), -0.25);
        assert_eq!(grade.param(3), 0.0); // neutral fill
        assert!(grade.is_active());
        grade.validate().unwrap();
        // Trailing neutrals trim back to the empty form.
        grade.set_param(0, 0.0);
        grade.set_param(6, 0.0);
        assert!(grade.params.is_empty());
        assert_eq!(grade, Effect::new(EffectKind::Grade));
        // Out-of-range / too many params rejected.
        grade.set_param(1, 5.0);
        assert!(grade.validate().is_err());
        let mut bad = Effect::new(EffectKind::Blur);
        bad.params = vec![1.0];
        assert!(bad.validate().is_err());
        // Curves activity is structural.
        let mut curves = Effect::new(EffectKind::Curves);
        assert!(!curves.is_active());
        curves.curve.as_mut().unwrap().master = vec![(0.0, 0.0), (0.5, 0.7), (1.0, 1.0)];
        assert!(curves.is_active());
        curves.set_param(0, 0.0); // mix 0
        assert!(!curves.is_active());
        curves.set_param(0, 1.0);
        curves.validate().unwrap();
        // LUT activity needs a path.
        let mut lut = Effect::new(EffectKind::Lut);
        assert!(!lut.is_active());
        lut.lut_path = Some("/tmp/look.cube".into());
        assert!(lut.is_active());
        lut.validate().unwrap();
        lut.lut_path = Some("  ".into());
        assert!(lut.validate().is_err());
        // Curve/LUT payloads on wrong kinds rejected.
        let mut wrong = Effect::new(EffectKind::Brightness);
        wrong.lut_path = Some("/tmp/x.cube".into());
        assert!(wrong.validate().is_err());
        wrong.lut_path = None;
        wrong.curve = Some(crate::effects::CurveSet::default());
        assert!(wrong.validate().is_err());
        // Old JSON (kind/enabled/value only) loads; neutral
        // new effects serialize without params/curve/lut_path.
        let old: Effect =
            serde_json::from_str(r#"{"kind":"brightness","enabled":true,"value":0.2}"#).unwrap();
        assert_eq!(old.param(0), 0.2);
        let json = serde_json::to_string(&Effect::new(EffectKind::Grade)).unwrap();
        assert!(!json.contains("params"), "{json}");
        let mut grade = Effect::new(EffectKind::Grade);
        grade.set_param(8, -1.0);
        let json = serde_json::to_string(&grade).unwrap();
        let back: Effect = serde_json::from_str(&json).unwrap();
        assert_eq!(back, grade);
    }
}
