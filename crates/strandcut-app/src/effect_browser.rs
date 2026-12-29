//! Effects browser data (FilmCraft adaptation #9): search
//! and category filtering over the core effect definition
//! table (study #16). Pure functions; the GUI renders rows
//! from these and click-to-apply goes through the session.
//!
//! Single-entry #14: the Color workspace is the canonical
//! home for color correction, so the browser no longer
//! offers the seven Color-category entries. Four of them
//! (grade / curves / color wheels / HSL secondary) are
//! exactly the color sections; the other three
//! (brightness / contrast / saturation) are basic
//! correction already covered by the grade section's
//! exposure / contrast / saturation parameters. What
//! remains is the creative/blur apply list: LUT, vignette,
//! blur. This only filters the browser list — the effect
//! kinds stay in the definition table, so old projects
//! carrying color effects keep them in the inspector chain
//! (adjust / enable / remove) and in the color sections.

use strandcut_core::{effect_defs, EffectCategory, EffectDef};

/// Browser category filter: `None` = all categories the
/// browser offers. Indices: 0 all, 1 creative, 2 blur.
/// (Color has no chip any more; see module docs.)
pub fn category_from_index(index: i32) -> Option<EffectCategory> {
    match index {
        1 => Some(EffectCategory::Creative),
        2 => Some(EffectCategory::Blur),
        _ => None,
    }
}

/// Whether the browser offers this definition at all
/// (single-entry #14: color correction lives in the Color
/// workspace, not in the apply list).
pub fn browser_offers(def: &EffectDef) -> bool {
    def.category != EffectCategory::Color
}

/// Effects matching a search query and category. The query
/// matches (case-insensitively) the stable id, English
/// label, Chinese label and parameter labels, so "blur",
/// "模糊" and "LUT" find their entries; color terms such
/// as "曝光" / "exposure" intentionally match nothing here
/// (the Color workspace owns them).
pub fn filter_effects(query: &str, category: Option<EffectCategory>) -> Vec<&'static EffectDef> {
    let query = query.trim().to_lowercase();
    effect_defs()
        .iter()
        .filter(|def| browser_offers(def))
        .filter(|def| category.map(|c| def.category == c).unwrap_or(true))
        .filter(|def| {
            query.is_empty()
                || def.id.contains(&query)
                || def.label_en.to_lowercase().contains(&query)
                || def.label_zh.contains(&query)
                || def.params.iter().any(|p| {
                    p.key.contains(&query)
                        || p.label_en.to_lowercase().contains(&query)
                        || p.label_zh.contains(&query)
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use strandcut_core::EffectKind;

    #[test]
    fn browser_search_and_categories() {
        // Single-entry #14: only the creative/blur entries
        // remain (LUT / vignette / blur), in table order.
        let all = filter_effects("", None);
        assert_eq!(
            all.iter().map(|d| d.kind).collect::<Vec<_>>(),
            vec![EffectKind::Lut, EffectKind::Vignette, EffectKind::Blur]
        );
        assert_eq!(category_from_index(0), None);
        assert_eq!(category_from_index(1), Some(EffectCategory::Creative));
        assert_eq!(category_from_index(2), Some(EffectCategory::Blur));
        assert_eq!(category_from_index(99), None);
        let blur = filter_effects("", Some(EffectCategory::Blur));
        assert_eq!(blur.len(), 1);
        assert_eq!(blur[0].kind, EffectKind::Blur);
        let creative = filter_effects("", Some(EffectCategory::Creative));
        assert_eq!(creative.len(), 2);
        // Bilingual + parameter search over what remains.
        assert!(filter_effects("LUT", None)
            .iter()
            .any(|d| d.kind == EffectKind::Lut));
        assert!(filter_effects("模糊", None)
            .iter()
            .any(|d| d.kind == EffectKind::Blur));
        assert!(filter_effects("暗角", None)
            .iter()
            .any(|d| d.kind == EffectKind::Vignette));
        // Color correction is not findable here any more,
        // by label, id or parameter, in either language.
        for query in [
            "曝光",
            "exposure",
            "亮度",
            "brightness",
            "对比度",
            "contrast",
            "饱和度",
            "saturation",
            "基础校正",
            "grade",
            "曲线",
            "curves",
            "色轮",
            "color_wheels",
            "HSL",
            "hsl_secondary",
        ] {
            assert!(
                filter_effects(query, None).is_empty(),
                "browser must not offer {query}"
            );
        }
        // Even an explicit Color filter yields nothing.
        assert!(filter_effects("", Some(EffectCategory::Color)).is_empty());
        assert!(filter_effects("no-such-effect", None).is_empty());
        // Category + query combine.
        assert!(filter_effects("blur", Some(EffectCategory::Creative)).is_empty());
    }
}
