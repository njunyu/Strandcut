//! Color palette definitions, HSV conversion, hex validation,
//! and pixel-buffer helpers for the custom color picker.
//!
//! All hex literals live here (not in `.slint`) so
//! `component_guard::theme_tokens_are_the_only_visual_values`
//! stays strict.

/// One curated quick-pick swatch shown in the 4x8 grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteSwatch {
    pub hex: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
}

/// 32 curated swatches (4 rows x 8 cols): neutrals, high-contrast
/// warm accents, cool film hues, and muted subtitle-bar tones.
pub const SWATCHES: [PaletteSwatch; 32] = [
    // Row 1: Neutrals
    PaletteSwatch {
        hex: "#FFFFFF",
        label_zh: "纯白",
        label_en: "White",
    },
    PaletteSwatch {
        hex: "#F4F4F5",
        label_zh: "云白",
        label_en: "Cloud",
    },
    PaletteSwatch {
        hex: "#D4D4D8",
        label_zh: "银灰",
        label_en: "Silver",
    },
    PaletteSwatch {
        hex: "#A1A1AA",
        label_zh: "中灰",
        label_en: "Gray",
    },
    PaletteSwatch {
        hex: "#71717A",
        label_zh: "石板",
        label_en: "Slate",
    },
    PaletteSwatch {
        hex: "#3F3F46",
        label_zh: "深灰",
        label_en: "Charcoal",
    },
    PaletteSwatch {
        hex: "#18181B",
        label_zh: "炭黑",
        label_en: "Obsidian",
    },
    PaletteSwatch {
        hex: "#000000",
        label_zh: "纯黑",
        label_en: "Black",
    },
    // Row 2: Warm high-contrast
    PaletteSwatch {
        hex: "#FF4D4F",
        label_zh: "珊瑚红",
        label_en: "Coral",
    },
    PaletteSwatch {
        hex: "#E33B3B",
        label_zh: "正红",
        label_en: "Red",
    },
    PaletteSwatch {
        hex: "#FF7A45",
        label_zh: "活力橙",
        label_en: "Orange",
    },
    PaletteSwatch {
        hex: "#FFA940",
        label_zh: "琥珀橙",
        label_en: "Amber",
    },
    PaletteSwatch {
        hex: "#FFCC00",
        label_zh: "醒目黄",
        label_en: "Yellow",
    },
    PaletteSwatch {
        hex: "#FFE58F",
        label_zh: "奶油黄",
        label_en: "Cream",
    },
    PaletteSwatch {
        hex: "#F759AB",
        label_zh: "玫瑰粉",
        label_en: "Rose",
    },
    PaletteSwatch {
        hex: "#FF85C0",
        label_zh: "浅桃粉",
        label_en: "Pink",
    },
    // Row 3: Cool crisp
    PaletteSwatch {
        hex: "#52C41A",
        label_zh: "翠绿",
        label_en: "Green",
    },
    PaletteSwatch {
        hex: "#73D13D",
        label_zh: "青柠绿",
        label_en: "Lime",
    },
    PaletteSwatch {
        hex: "#13C2C2",
        label_zh: "青碧",
        label_en: "Teal",
    },
    PaletteSwatch {
        hex: "#33CCFF",
        label_zh: "天空蓝",
        label_en: "Cyan",
    },
    PaletteSwatch {
        hex: "#1677FF",
        label_zh: "电光蓝",
        label_en: "Blue",
    },
    PaletteSwatch {
        hex: "#597EF7",
        label_zh: "靛蓝",
        label_en: "Indigo",
    },
    PaletteSwatch {
        hex: "#9254DE",
        label_zh: "葡萄紫",
        label_en: "Purple",
    },
    PaletteSwatch {
        hex: "#B37FEB",
        label_zh: "薰衣草",
        label_en: "Lavender",
    },
    // Row 4: Muted subtitle bars
    PaletteSwatch {
        hex: "#F5F0E6",
        label_zh: "奶白",
        label_en: "Ivory",
    },
    PaletteSwatch {
        hex: "#D8C3A5",
        label_zh: "米砂",
        label_en: "Sand",
    },
    PaletteSwatch {
        hex: "#5C4033",
        label_zh: "暖棕",
        label_en: "Brown",
    },
    PaletteSwatch {
        hex: "#2E453C",
        label_zh: "深青绿",
        label_en: "Forest",
    },
    PaletteSwatch {
        hex: "#1E3A5F",
        label_zh: "雾海蓝",
        label_en: "Navy",
    },
    PaletteSwatch {
        hex: "#2B2B3A",
        label_zh: "靛灰",
        label_en: "Ink",
    },
    PaletteSwatch {
        hex: "#5C1D24",
        label_zh: "绛红",
        label_en: "Crimson",
    },
    PaletteSwatch {
        hex: "#3B204A",
        label_zh: "深紫",
        label_en: "Plum",
    },
];

/// Parses `#RRGGBB` or `#RRGGBBAA` (leading `#` optional) into `(r, g, b, a)`.
pub fn parse_hex_rgba(input: &str) -> Option<(u8, u8, u8, u8)> {
    let hex = input.trim().trim_start_matches('#');
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b, 255))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some((r, g, b, a))
        }
        _ => None,
    }
}

/// Formats `(r, g, b)` as uppercase `#RRGGBB`.
pub fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Formats `(r, g, b, a)` as uppercase `#RRGGBBAA` when `a < 255`,
/// or `#RRGGBB` when fully opaque.
pub fn format_hex_rgba(r: u8, g: u8, b: u8, a: u8) -> String {
    if a == 255 {
        format_hex_rgb(r, g, b)
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

/// Converts HSV (`h` in `[0, 360)`, `s` and `v` in `[0, 1]`) to `(r, g, b)`.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Converts `(r, g, b)` to HSV (`h` in `[0, 360)`, `s` and `v` in `[0, 1]`).
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let h = if delta <= f32::EPSILON {
        0.0
    } else if (max - rf).abs() <= f32::EPSILON {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() <= f32::EPSILON {
        60.0 * ((bf - rf) / delta + 2.0)
    } else {
        60.0 * ((rf - gf) / delta + 4.0)
    };
    let s = if max <= f32::EPSILON {
        0.0
    } else {
        delta / max
    };
    (h, s, max)
}

/// Generates an RGBA8 pixel buffer for the horizontal rainbow Hue bar (`width x 1`).
pub fn build_hue_bar_pixels(width: usize) -> Vec<u8> {
    let w = width.max(2);
    let mut out = Vec::with_capacity(w * 4);
    for x in 0..w {
        let h = (x as f32 / (w - 1) as f32) * 360.0;
        let (r, g, b) = hsv_to_rgb(h, 1.0, 1.0);
        out.extend_from_slice(&[r, g, b, 255]);
    }
    out
}

/// Generates an RGBA8 pixel buffer for the 2D Saturation-Value square (`size x size`).
/// X axis = saturation `[0, 1]`, Y axis = value `[1, 0]`.
pub fn build_sv_square_pixels(hue: f32, size: usize) -> Vec<u8> {
    let n = size.max(2);
    let denom = (n - 1) as f32;
    let mut out = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        let v = 1.0 - (y as f32 / denom);
        for x in 0..n {
            let s = x as f32 / denom;
            let (r, g, b) = hsv_to_rgb(hue, s, v);
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    out
}

/// Normalizes a user-typed hex string (`RRGGBB`, `#RRGGBB`, `#RRGGBBAA`).
/// Returns `None` if invalid.
pub fn normalize_hex(input: &str, force_alpha: Option<u8>) -> Option<String> {
    let (r, g, b, a) = parse_hex_rgba(input)?;
    let out_a = force_alpha.unwrap_or(a);
    Some(format_hex_rgba(r, g, b, out_a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swatches_are_all_valid_hex() {
        assert_eq!(SWATCHES.len(), 32);
        for sw in SWATCHES {
            assert!(parse_hex_rgba(sw.hex).is_some(), "invalid {}", sw.hex);
        }
    }

    #[test]
    fn parse_and_format_hex_round_trip() {
        assert_eq!(parse_hex_rgba("#FFCC00"), Some((255, 204, 0, 255)));
        assert_eq!(parse_hex_rgba("00000080"), Some((0, 0, 0, 128)));
        assert_eq!(parse_hex_rgba("#12345"), None);
        assert_eq!(parse_hex_rgba("#GGGGGG"), None);
        assert_eq!(format_hex_rgb(255, 204, 0), "#FFCC00");
        assert_eq!(format_hex_rgba(0, 0, 0, 255), "#000000");
        assert_eq!(format_hex_rgba(0, 0, 0, 128), "#00000080");
        assert_eq!(normalize_hex("ffcc00", None).as_deref(), Some("#FFCC00"));
        assert_eq!(
            normalize_hex("#ffcc00", Some(128)).as_deref(),
            Some("#FFCC0080")
        );
    }

    #[test]
    fn hsv_rgb_round_trip() {
        for &(r, g, b) in &[
            (255, 0, 0),
            (0, 255, 0),
            (0, 0, 255),
            (255, 204, 0),
            (255, 255, 255),
            (0, 0, 0),
            (120, 80, 200),
        ] {
            let (h, s, v) = rgb_to_hsv(r, g, b);
            let (rr, gg, bb) = hsv_to_rgb(h, s, v);
            assert!(r.abs_diff(rr) <= 1 && g.abs_diff(gg) <= 1 && b.abs_diff(bb) <= 1);
        }
    }

    #[test]
    fn pixel_buffers_have_expected_sizes() {
        let hue = build_hue_bar_pixels(64);
        assert_eq!(hue.len(), 64 * 4);
        let sv = build_sv_square_pixels(120.0, 16);
        assert_eq!(sv.len(), 16 * 16 * 4);
        // Top-left is white, bottom row is black.
        assert_eq!(&sv[0..4], &[255, 255, 255, 255]);
        let last_row = (15 * 16) * 4;
        assert_eq!(&sv[last_row..last_row + 4], &[0, 0, 0, 255]);
    }
}
