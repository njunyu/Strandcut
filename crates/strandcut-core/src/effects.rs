//! Effect definitions as data (FilmCraft study #16 /
//! adaptation #9), RGB curves (study #11) and `.cube` LUT
//! parsing (study #11).
//!
//! The definition table is the single source for effect
//! identity, bilingual labels, categories and parameter
//! schema (key, bilingual label, range, neutral). The GUI
//! inspector, the color workspace sections and the effects
//! browser all render from this table; adding an effect kind
//! means one table row plus its pixel math in
//! `strandcut-media::compose`.
//!
//! Pixel-algorithm provenance: the grade/curve/LUT/vignette/
//! wheels/HSL math in `strandcut-media` follows the standard
//! published formulas for these operations (the same family
//! of transforms FilmCraft's `crates/color` implements; see
//! docs/filmcraft-study.md #10/#11 and the NOTICE file). No
//! FilmCraft code is copied; the implementation is original.

use serde::{Deserialize, Serialize};

use crate::p1::EffectKind;
use crate::{CoreError, Result};

/// Effect browser category (adaptation #9: searchable
/// folders). Order is display order in the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectCategory {
    Color,
    Creative,
    Blur,
}

impl EffectCategory {
    pub const ALL: [EffectCategory; 3] = [
        EffectCategory::Color,
        EffectCategory::Creative,
        EffectCategory::Blur,
    ];

    pub fn id(&self) -> &'static str {
        match self {
            EffectCategory::Color => "color",
            EffectCategory::Creative => "creative",
            EffectCategory::Blur => "blur",
        }
    }

    pub fn label_en(&self) -> &'static str {
        match self {
            EffectCategory::Color => "Color",
            EffectCategory::Creative => "Creative",
            EffectCategory::Blur => "Blur",
        }
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            EffectCategory::Color => "调色",
            EffectCategory::Creative => "创意",
            EffectCategory::Blur => "模糊",
        }
    }
}

/// One numeric parameter of an effect. `Effect::value` is
/// parameter 0; `Effect::params` carries parameters 1.. in
/// table order (missing entries read as `neutral`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamDef {
    pub key: &'static str,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub min: f64,
    pub max: f64,
    pub neutral: f64,
}

const fn param(
    key: &'static str,
    label_en: &'static str,
    label_zh: &'static str,
    min: f64,
    max: f64,
    neutral: f64,
) -> ParamDef {
    ParamDef {
        key,
        label_en,
        label_zh,
        min,
        max,
        neutral,
    }
}

/// One effect kind's definition row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectDef {
    pub kind: EffectKind,
    /// Stable machine id (browser search, future MCP/agent
    /// docs). Never renamed once shipped.
    pub id: &'static str,
    pub category: EffectCategory,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    pub params: &'static [ParamDef],
}

static BRIGHTNESS_PARAMS: &[ParamDef] = &[param("amount", "Amount", "量", -1.0, 1.0, 0.0)];
static CONTRAST_PARAMS: &[ParamDef] = &[param("amount", "Amount", "量", 0.0, 2.0, 1.0)];
static SATURATION_PARAMS: &[ParamDef] = &[param("amount", "Amount", "量", 0.0, 2.0, 1.0)];
static BLUR_PARAMS: &[ParamDef] = &[param("radius", "Radius", "半径", 0.0, 20.0, 0.0)];
/// Basic correction (study #10): all offsets neutral at 0,
/// exposure in EV stops. Order matches the color workspace
/// "Basic correction" section top-to-bottom.
static GRADE_PARAMS: &[ParamDef] = &[
    param("exposure", "Exposure (EV)", "曝光 (EV)", -2.0, 2.0, 0.0),
    param("contrast", "Contrast", "对比度", -1.0, 1.0, 0.0),
    param("highlights", "Highlights", "高光", -1.0, 1.0, 0.0),
    param("shadows", "Shadows", "阴影", -1.0, 1.0, 0.0),
    param("whites", "Whites", "白色", -1.0, 1.0, 0.0),
    param("blacks", "Blacks", "黑色", -1.0, 1.0, 0.0),
    param("temperature", "Temperature", "色温", -1.0, 1.0, 0.0),
    param("tint", "Tint", "色调", -1.0, 1.0, 0.0),
    param("saturation", "Saturation", "饱和度", -1.0, 1.0, 0.0),
];
static CURVES_PARAMS: &[ParamDef] = &[param("mix", "Intensity", "强度", 0.0, 1.0, 1.0)];
static LUT_PARAMS: &[ParamDef] = &[param("intensity", "Intensity", "强度", 0.0, 1.0, 1.0)];
static VIGNETTE_PARAMS: &[ParamDef] = &[
    param("amount", "Amount", "量", -1.0, 1.0, 0.0),
    param("midpoint", "Midpoint", "中点", 0.0, 1.0, 0.5),
    param("feather", "Feather", "羽化", 0.0, 1.0, 0.5),
];
/// Lift/gamma/gain per channel (the color-wheels section;
/// edited with sliders, not a wheel widget — see
/// docs/color-audio.md).
static WHEELS_PARAMS: &[ParamDef] = &[
    param("lift_r", "Lift R", "暗部 R", -0.5, 0.5, 0.0),
    param("lift_g", "Lift G", "暗部 G", -0.5, 0.5, 0.0),
    param("lift_b", "Lift B", "暗部 B", -0.5, 0.5, 0.0),
    param("gamma_r", "Gamma R", "中间调 R", 0.5, 2.0, 1.0),
    param("gamma_g", "Gamma G", "中间调 G", 0.5, 2.0, 1.0),
    param("gamma_b", "Gamma B", "中间调 B", 0.5, 2.0, 1.0),
    param("gain_r", "Gain R", "亮部 R", 0.5, 2.0, 1.0),
    param("gain_g", "Gain G", "亮部 G", 0.5, 2.0, 1.0),
    param("gain_b", "Gain B", "亮部 B", 0.5, 2.0, 1.0),
];
/// HSL secondary: select a hue band (center/width in turns,
/// 0 = red, 1/3 = green, 2/3 = blue) and shift its hue /
/// saturation / luminance. Neutral when all shifts are 0.
static HSL_PARAMS: &[ParamDef] = &[
    param("hue_center", "Hue center", "色相中心", 0.0, 1.0, 0.0),
    param("hue_width", "Hue width", "色相宽度", 0.02, 0.5, 0.15),
    param("hue_shift", "Hue shift", "色相偏移", -0.5, 0.5, 0.0),
    param("saturation", "Saturation", "饱和度", -1.0, 1.0, 0.0),
    param("luminance", "Luminance", "亮度", -1.0, 1.0, 0.0),
];

static EFFECT_DEFS: &[EffectDef] = &[
    EffectDef {
        kind: EffectKind::Brightness,
        id: "brightness",
        category: EffectCategory::Color,
        label_en: "Brightness",
        label_zh: "亮度",
        params: BRIGHTNESS_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Contrast,
        id: "contrast",
        category: EffectCategory::Color,
        label_en: "Contrast",
        label_zh: "对比度",
        params: CONTRAST_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Saturation,
        id: "saturation",
        category: EffectCategory::Color,
        label_en: "Saturation",
        label_zh: "饱和度",
        params: SATURATION_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Grade,
        id: "grade",
        category: EffectCategory::Color,
        label_en: "Basic correction",
        label_zh: "基础校正",
        params: GRADE_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Curves,
        id: "curves",
        category: EffectCategory::Color,
        label_en: "RGB curves",
        label_zh: "RGB 曲线",
        params: CURVES_PARAMS,
    },
    EffectDef {
        kind: EffectKind::ColorWheels,
        id: "color_wheels",
        category: EffectCategory::Color,
        label_en: "Color wheels (lift/gamma/gain)",
        label_zh: "色轮（暗部/中间调/亮部）",
        params: WHEELS_PARAMS,
    },
    EffectDef {
        kind: EffectKind::HslSecondary,
        id: "hsl_secondary",
        category: EffectCategory::Color,
        label_en: "HSL secondary",
        label_zh: "HSL 二级",
        params: HSL_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Lut,
        id: "lut",
        category: EffectCategory::Creative,
        label_en: "LUT (.cube)",
        label_zh: "LUT（.cube）",
        params: LUT_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Vignette,
        id: "vignette",
        category: EffectCategory::Creative,
        label_en: "Vignette",
        label_zh: "暗角",
        params: VIGNETTE_PARAMS,
    },
    EffectDef {
        kind: EffectKind::Blur,
        id: "blur",
        category: EffectCategory::Blur,
        label_en: "Blur",
        label_zh: "模糊",
        params: BLUR_PARAMS,
    },
];

/// Every effect definition, in browser display order.
pub fn effect_defs() -> &'static [EffectDef] {
    EFFECT_DEFS
}

impl EffectKind {
    /// This kind's definition row.
    pub fn def(&self) -> &'static EffectDef {
        EFFECT_DEFS
            .iter()
            .find(|def| def.kind == *self)
            .expect("every EffectKind has a definition row")
    }

    /// Definition by stable id (browser/agent lookup).
    pub fn from_id(id: &str) -> Option<EffectKind> {
        EFFECT_DEFS.iter().find(|def| def.id == id).map(|d| d.kind)
    }
}

/// RGB curve control points (study #11): master (luma) plus
/// per-channel curves. An empty channel is the identity;
/// points are `(x, y)` in 0..=1, sorted by unique x. The
/// editor keeps endpoints at x=0 and x=1; evaluation holds
/// the end values flat outside the point range.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CurveSet {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub green: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blue: Vec<(f64, f64)>,
}

/// Curve channel indices used across core/media/UI.
pub const CURVE_MASTER: usize = 0;
pub const CURVE_RED: usize = 1;
pub const CURVE_GREEN: usize = 2;
pub const CURVE_BLUE: usize = 3;

impl CurveSet {
    pub fn channel(&self, index: usize) -> &Vec<(f64, f64)> {
        match index {
            CURVE_RED => &self.red,
            CURVE_GREEN => &self.green,
            CURVE_BLUE => &self.blue,
            _ => &self.master,
        }
    }

    pub fn channel_mut(&mut self, index: usize) -> &mut Vec<(f64, f64)> {
        match index {
            CURVE_RED => &mut self.red,
            CURVE_GREEN => &mut self.green,
            CURVE_BLUE => &mut self.blue,
            _ => &mut self.master,
        }
    }

    /// True when every channel is the identity (empty, or
    /// exactly the diagonal endpoints).
    pub fn is_identity(&self) -> bool {
        [CURVE_MASTER, CURVE_RED, CURVE_GREEN, CURVE_BLUE]
            .iter()
            .all(|&index| channel_is_identity(self.channel(index)))
    }

    pub fn validate(&self) -> Result<()> {
        for index in [CURVE_MASTER, CURVE_RED, CURVE_GREEN, CURVE_BLUE] {
            let points = self.channel(index);
            if points.is_empty() {
                continue;
            }
            if points.len() < 2 {
                return Err(CoreError::Invalid(
                    "curve channel needs at least 2 points".into(),
                ));
            }
            let mut previous_x = f64::NEG_INFINITY;
            for &(x, y) in points {
                if !x.is_finite() || !(0.0..=1.0).contains(&x) {
                    return Err(CoreError::Invalid(format!(
                        "curve point x {x} out of range 0..=1"
                    )));
                }
                if !y.is_finite() || !(0.0..=1.0).contains(&y) {
                    return Err(CoreError::Invalid(format!(
                        "curve point y {y} out of range 0..=1"
                    )));
                }
                if x <= previous_x + 1e-9 {
                    return Err(CoreError::Invalid(
                        "curve points must be sorted with unique x".into(),
                    ));
                }
                previous_x = x;
            }
        }
        Ok(())
    }

    /// Evaluate one channel at `x` (0..=1) with monotone
    /// cubic interpolation; identity channels return `x`.
    pub fn evaluate(&self, channel: usize, x: f64) -> f64 {
        let points = self.channel(channel);
        if channel_is_identity(points) {
            return x.clamp(0.0, 1.0);
        }
        monotone_cubic(points, x)
    }

    /// 256-entry lookup table for one channel (the media
    /// pipeline applies curves through LUTs, so preview and
    /// export share the exact same mapping).
    pub fn build_lut(&self, channel: usize) -> [u8; 256] {
        let mut lut = [0u8; 256];
        for (i, entry) in lut.iter_mut().enumerate() {
            *entry = (self.evaluate(channel, i as f64 / 255.0) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        lut
    }
}

fn channel_is_identity(points: &[(f64, f64)]) -> bool {
    points.is_empty()
        || (points.len() == 2
            && (points[0].0).abs() < 1e-9
            && (points[0].1).abs() < 1e-9
            && (points[1].0 - 1.0).abs() < 1e-9
            && (points[1].1 - 1.0).abs() < 1e-9)
}

/// Monotone cubic interpolation (Fritsch–Carlson): the curve
/// through the points never overshoots the segment endpoint
/// values, so an S-curve cannot ring past black/white the
/// way a natural spline would. Points must be sorted by
/// unique x (validated); outside the range the end values
/// hold flat.
pub fn monotone_cubic(points: &[(f64, f64)], x: f64) -> f64 {
    if points.is_empty() {
        return x.clamp(0.0, 1.0);
    }
    if x <= points[0].0 {
        return points[0].1;
    }
    let last = points[points.len() - 1];
    if x >= last.0 {
        return last.1;
    }
    // Secant slopes.
    let n = points.len();
    let mut slopes = vec![0.0; n - 1];
    for i in 0..n - 1 {
        let dx = points[i + 1].0 - points[i].0;
        slopes[i] = if dx > 0.0 {
            (points[i + 1].1 - points[i].1) / dx
        } else {
            0.0
        };
    }
    // Tangents: average of adjacent secants, zero at local
    // extrema (Fritsch–Carlson monotonicity condition).
    let mut tangents = vec![0.0; n];
    tangents[0] = slopes[0];
    tangents[n - 1] = slopes[n - 2];
    for i in 1..n - 1 {
        if slopes[i - 1] * slopes[i] <= 0.0 {
            tangents[i] = 0.0;
        } else {
            tangents[i] = (slopes[i - 1] + slopes[i]) / 2.0;
        }
    }
    // Clamp tangents so alpha^2+beta^2 <= 9 per segment.
    for i in 0..n - 1 {
        if slopes[i].abs() < 1e-12 {
            tangents[i] = 0.0;
            tangents[i + 1] = 0.0;
            continue;
        }
        let alpha = tangents[i] / slopes[i];
        let beta = tangents[i + 1] / slopes[i];
        let sum_sq = alpha * alpha + beta * beta;
        if sum_sq > 9.0 {
            let tau = 3.0 / sum_sq.sqrt();
            tangents[i] = tau * alpha * slopes[i];
            tangents[i + 1] = tau * beta * slopes[i];
        }
    }
    // Locate the segment and evaluate the Hermite basis.
    let mut i = 0;
    while i < n - 2 && x > points[i + 1].0 {
        i += 1;
    }
    let (x0, y0) = points[i];
    let (x1, y1) = points[i + 1];
    let h = x1 - x0;
    let t = (x - x0) / h;
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    h00 * y0 + h10 * h * tangents[i] + h01 * y1 + h11 * h * tangents[i + 1]
}

/// A parsed `.cube` LUT (Adobe Cube format): optional 1D
/// shaper table followed by an optional 3D table, with an
/// input domain. Sampling applies domain mapping, then the
/// 1D table per channel, then trilinear 3D interpolation.
#[derive(Debug, Clone, PartialEq)]
pub struct CubeLut {
    pub title: Option<String>,
    pub size_1d: usize,
    pub table_1d: Vec<[f32; 3]>,
    pub size_3d: usize,
    pub table_3d: Vec<[f32; 3]>,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
}

impl Default for CubeLut {
    fn default() -> Self {
        CubeLut {
            title: None,
            size_1d: 0,
            table_1d: Vec::new(),
            size_3d: 0,
            table_3d: Vec::new(),
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
        }
    }
}

/// Parse `.cube` text. Errors name the offending line; a
/// malformed LUT is never partially accepted.
pub fn parse_cube(text: &str) -> std::result::Result<CubeLut, String> {
    let mut lut = CubeLut::default();
    let mut data: Vec<[f32; 3]> = Vec::new();
    for (line_index, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let head = words.next().unwrap_or("");
        let rest: Vec<&str> = words.collect();
        let at = |msg: &str| format!("line {}: {msg}", line_index + 1);
        match head.to_ascii_uppercase().as_str() {
            "TITLE" => {
                let title = line[head.len()..].trim().trim_matches('"').to_string();
                lut.title = Some(title);
            }
            "LUT_1D_SIZE" => {
                let size: usize = rest
                    .first()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| at("LUT_1D_SIZE needs an integer"))?;
                if !(2..=65536).contains(&size) {
                    return Err(at("LUT_1D_SIZE out of range 2..=65536"));
                }
                lut.size_1d = size;
            }
            "LUT_3D_SIZE" => {
                let size: usize = rest
                    .first()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| at("LUT_3D_SIZE needs an integer"))?;
                if !(2..=128).contains(&size) {
                    return Err(at("LUT_3D_SIZE out of range 2..=128"));
                }
                lut.size_3d = size;
            }
            "DOMAIN_MIN" | "DOMAIN_MAX" => {
                if rest.len() != 3 {
                    return Err(at("DOMAIN_MIN/MAX need 3 numbers"));
                }
                let mut values = [0f32; 3];
                for (slot, word) in values.iter_mut().zip(&rest) {
                    *slot = word
                        .parse()
                        .map_err(|_| at("DOMAIN_MIN/MAX need 3 numbers"))?;
                }
                if head.eq_ignore_ascii_case("DOMAIN_MIN") {
                    lut.domain_min = values;
                } else {
                    lut.domain_max = values;
                }
            }
            "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                // Older spelling of the domain; accept and map.
                if rest.len() != 2 {
                    return Err(at("INPUT_RANGE needs 2 numbers"));
                }
                let lo: f32 = rest[0].parse().map_err(|_| at("bad INPUT_RANGE"))?;
                let hi: f32 = rest[1].parse().map_err(|_| at("bad INPUT_RANGE"))?;
                lut.domain_min = [lo; 3];
                lut.domain_max = [hi; 3];
            }
            _ => {
                // Data line: exactly 3 floats.
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() != 3 {
                    return Err(at(&format!(
                        "expected 3 numbers or a keyword, got {line:?}"
                    )));
                }
                let mut rgb = [0f32; 3];
                for (slot, word) in rgb.iter_mut().zip(&parts) {
                    *slot = word
                        .parse::<f32>()
                        .map_err(|_| at(&format!("bad number {word:?}")))?;
                    if !slot.is_finite() {
                        return Err(at("LUT values must be finite"));
                    }
                }
                data.push(rgb);
            }
        }
    }
    if lut.size_1d == 0 && lut.size_3d == 0 {
        return Err("no LUT_1D_SIZE or LUT_3D_SIZE declared".into());
    }
    let expected = lut.size_1d + lut.size_3d * lut.size_3d * lut.size_3d;
    if data.len() != expected {
        return Err(format!(
            "LUT data has {} entries, expected {expected} ({} 1D + {}^3 3D)",
            data.len(),
            lut.size_1d,
            lut.size_3d
        ));
    }
    for channel in 0..3 {
        if lut.domain_max[channel] <= lut.domain_min[channel] {
            return Err("LUT domain max must exceed domain min".into());
        }
    }
    lut.table_3d = data.split_off(lut.size_1d);
    lut.table_1d = data;
    Ok(lut)
}

impl CubeLut {
    /// Sample the LUT at `rgb` (0..=1 nominal; values outside
    /// the domain clamp). Output is unclamped (callers clamp
    /// when writing 8-bit pixels) so intensity blending can
    /// extrapolate honestly.
    pub fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
        let mut mapped = [0f32; 3];
        for channel in 0..3 {
            let span = self.domain_max[channel] - self.domain_min[channel];
            mapped[channel] = ((rgb[channel] - self.domain_min[channel]) / span).clamp(0.0, 1.0);
        }
        if self.size_1d >= 2 {
            for channel in 0..3 {
                let pos = mapped[channel] * (self.size_1d - 1) as f32;
                let lo = pos.floor() as usize;
                let hi = (lo + 1).min(self.size_1d - 1);
                let frac = pos - lo as f32;
                mapped[channel] =
                    self.table_1d[lo][channel] * (1.0 - frac) + self.table_1d[hi][channel] * frac;
            }
        }
        if self.size_3d < 2 {
            return mapped;
        }
        // Trilinear interpolation; .cube 3D order is red
        // fastest, then green, then blue.
        let n = self.size_3d;
        let mut base = [0usize; 3];
        let mut frac = [0f32; 3];
        for channel in 0..3 {
            let pos = mapped[channel].clamp(0.0, 1.0) * (n - 1) as f32;
            base[channel] = (pos.floor() as usize).min(n - 2);
            frac[channel] = pos - base[channel] as f32;
        }
        let at = |r: usize, g: usize, b: usize| self.table_3d[(b * n + g) * n + r];
        let mut out = [0f32; 3];
        for corner in 0..8 {
            let dr = corner & 1;
            let dg = (corner >> 1) & 1;
            let db = (corner >> 2) & 1;
            let weight = (if dr == 1 { frac[0] } else { 1.0 - frac[0] })
                * (if dg == 1 { frac[1] } else { 1.0 - frac[1] })
                * (if db == 1 { frac[2] } else { 1.0 - frac[2] });
            let value = at(base[0] + dr, base[1] + dg, base[2] + db);
            for channel in 0..3 {
                out[channel] += value[channel] * weight;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defs_cover_every_kind_with_bilingual_labels() {
        assert_eq!(effect_defs().len(), 10);
        for def in effect_defs() {
            assert_eq!(def.kind.def().id, def.id);
            assert_eq!(EffectKind::from_id(def.id), Some(def.kind));
            assert!(!def.label_en.is_empty() && !def.label_zh.is_empty());
            assert!(!def.params.is_empty(), "{} needs params", def.id);
            for p in def.params {
                assert!(p.min < p.max, "{}:{}", def.id, p.key);
                assert!(
                    p.neutral >= p.min && p.neutral <= p.max,
                    "{}:{} neutral outside range",
                    def.id,
                    p.key
                );
                assert!(!p.label_en.is_empty() && !p.label_zh.is_empty());
            }
        }
        assert_eq!(EffectKind::from_id("nope"), None);
        for category in EffectCategory::ALL {
            assert!(effect_defs().iter().any(|d| d.category == category));
            assert!(!category.label_en().is_empty());
            assert!(!category.label_zh().is_empty());
            assert!(!category.id().is_empty());
        }
    }

    #[test]
    fn monotone_cubic_no_overshoot_and_endpoints() {
        // S-curve points: monotone input stays monotone and
        // inside [0,1] everywhere (no spline ringing).
        let points = vec![(0.0, 0.0), (0.25, 0.1), (0.5, 0.5), (0.75, 0.9), (1.0, 1.0)];
        let mut previous = -1.0;
        for i in 0..=100 {
            let y = monotone_cubic(&points, i as f64 / 100.0);
            assert!((0.0..=1.0).contains(&y), "y={y} at {i}");
            assert!(y >= previous - 1e-12, "not monotone at {i}");
            previous = y;
        }
        // Passes through control points.
        for &(x, y) in &points {
            assert!((monotone_cubic(&points, x) - y).abs() < 1e-9);
        }
        // Flat segment stays flat; ends hold outside range.
        let flat = vec![(0.2, 0.3), (0.8, 0.3)];
        assert!((monotone_cubic(&flat, 0.5) - 0.3).abs() < 1e-9);
        assert_eq!(monotone_cubic(&flat, 0.0), 0.3);
        assert_eq!(monotone_cubic(&flat, 1.0), 0.3);
        assert_eq!(monotone_cubic(&[], 0.4), 0.4);
        // Steep-then-flat does not overshoot the plateau.
        let steep = vec![(0.0, 0.0), (0.1, 0.9), (1.0, 1.0)];
        for i in 0..=100 {
            let y = monotone_cubic(&steep, i as f64 / 100.0);
            assert!((0.0..=1.0).contains(&y), "overshoot y={y} at {i}");
        }
    }

    #[test]
    fn curve_set_identity_validate_and_lut() {
        let identity = CurveSet::default();
        assert!(identity.is_identity());
        assert_eq!(identity.evaluate(CURVE_RED, 0.3), 0.3);
        assert_eq!(identity.build_lut(CURVE_MASTER)[128], 128);
        let mut curves = CurveSet {
            master: vec![(0.0, 0.0), (1.0, 1.0)],
            ..Default::default()
        };
        assert!(curves.is_identity());
        curves.red = vec![(0.0, 0.1), (0.5, 0.6), (1.0, 0.9)];
        assert!(!curves.is_identity());
        curves.validate().unwrap();
        assert!((curves.evaluate(CURVE_RED, 0.5) - 0.6).abs() < 1e-9);
        assert_eq!(curves.channel(CURVE_GREEN).len(), 0);
        assert_eq!(curves.channel(99).len(), 2); // falls back to master
        curves.channel_mut(CURVE_BLUE).push((0.0, 0.0));
        assert!(curves.validate().is_err()); // single point
        curves.blue = vec![(0.5, 0.5), (0.4, 0.4)];
        assert!(curves.validate().is_err()); // unsorted
        curves.blue = vec![(0.0, 1.5), (1.0, 1.0)];
        assert!(curves.validate().is_err()); // y out of range
        curves.blue = vec![(-0.1, 0.0), (1.0, 1.0)];
        assert!(curves.validate().is_err()); // x out of range
                                             // LUT is monotone for a monotone curve.
        let lut = curves.build_lut(CURVE_RED);
        assert!(lut.windows(2).all(|w| w[1] >= w[0]));
    }

    fn identity_cube(size: usize) -> String {
        let mut text = format!("TITLE \"identity\"\nLUT_3D_SIZE {size}\n");
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let f = |i: usize| i as f64 / (size - 1) as f64;
                    text.push_str(&format!("{} {} {}\n", f(r), f(g), f(b)));
                }
            }
        }
        text
    }

    #[test]
    fn cube_parse_and_sample_identity_and_swap() {
        let lut = parse_cube(&identity_cube(4)).unwrap();
        assert_eq!(lut.title.as_deref(), Some("identity"));
        for rgb in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.2, 0.5, 0.9]] {
            let out = lut.sample(rgb);
            for c in 0..3 {
                assert!((out[c] - rgb[c]).abs() < 1e-6, "{rgb:?} -> {out:?}");
            }
        }
        // Channel-swap 2^3 LUT: red<->blue.
        let mut text = String::from("# comment\nLUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    text.push_str(&format!("{b} {g} {r}\n"));
                }
            }
        }
        let lut = parse_cube(&text).unwrap();
        assert_eq!(lut.sample([1.0, 0.25, 0.0]), [0.0, 0.25, 1.0]);
        // 1D shaper only: invert.
        let lut = parse_cube("LUT_1D_SIZE 2\n1 1 1\n0 0 0\n").unwrap();
        let out = lut.sample([0.25, 0.5, 0.75]);
        assert!((out[0] - 0.75).abs() < 1e-6 && (out[2] - 0.25).abs() < 1e-6);
        // Domain mapping.
        let lut = parse_cube("LUT_1D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 2 2 2\n0 0 0\n1 1 1\n")
            .unwrap();
        assert!((lut.sample([1.0, 1.0, 1.0])[0] - 0.5).abs() < 1e-6);
        let lut = parse_cube("LUT_3D_INPUT_RANGE 0 2\nLUT_1D_SIZE 2\n0 0 0\n1 1 1\n").unwrap();
        assert!((lut.sample([2.0, 0.0, 0.0])[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cube_parse_errors_are_explicit() {
        assert!(parse_cube("").is_err());
        assert!(parse_cube("LUT_3D_SIZE 2\n0 0 0\n").is_err()); // short data
        assert!(parse_cube("LUT_3D_SIZE 1\n0 0 0\n").is_err()); // size range
        assert!(parse_cube("LUT_1D_SIZE x\n").is_err());
        assert!(parse_cube("LUT_1D_SIZE 2\n0 0\n1 1 1\n").is_err()); // 2 numbers
        assert!(parse_cube("LUT_1D_SIZE 2\n0 0 nope\n1 1 1\n").is_err());
        assert!(parse_cube("DOMAIN_MIN 0 0\nLUT_1D_SIZE 2\n0 0 0\n1 1 1\n").is_err());
        assert!(
            parse_cube("DOMAIN_MIN 1 1 1\nDOMAIN_MAX 1 1 1\nLUT_1D_SIZE 2\n0 0 0\n1 1 1\n")
                .is_err()
        );
        assert!(parse_cube("LUT_1D_SIZE 2\n0 0 inf\n1 1 1\n").is_err());
    }
}
