//! Effects browser data (FilmCraft adaptation #9): search
//! and category filtering over the core effect definition
//! table (study #16). Pure functions; the GUI renders rows
//! from these and click-to-apply goes through the session.

use strandcut_core::{effect_defs, EffectCategory, EffectDef};

/// Browser category filter: `None` = all categories.
/// Indices: 0 all, then `EffectCategory::ALL` order.
pub fn category_from_index(index: i32) -> Option<EffectCategory> {
    match index {
        1 => Some(EffectCategory::Color),
        2 => Some(EffectCategory::Creative),
        3 => Some(EffectCategory::Blur),
        _ => None,
    }
}

/// Effects matching a search query and category. The query
/// matches (case-insensitively) the stable id, English
/// label, Chinese label and parameter labels, so "曝光",
/// "exposure" and "grade" all find basic correction.
pub fn filter_effects(query: &str, category: Option<EffectCategory>) -> Vec<&'static EffectDef> {
    let query = query.trim().to_lowercase();
    effect_defs()
        .iter()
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
        assert_eq!(filter_effects("", None).len(), effect_defs().len());
        assert_eq!(category_from_index(0), None);
        assert_eq!(category_from_index(1), Some(EffectCategory::Color));
        assert_eq!(category_from_index(99), None);
        let blur = filter_effects("", Some(EffectCategory::Blur));
        assert_eq!(blur.len(), 1);
        assert_eq!(blur[0].kind, EffectKind::Blur);
        // Bilingual + parameter search.
        assert!(filter_effects("曝光", None)
            .iter()
            .any(|d| d.kind == EffectKind::Grade));
        assert!(filter_effects("exposure", None)
            .iter()
            .any(|d| d.kind == EffectKind::Grade));
        assert!(filter_effects("LUT", None)
            .iter()
            .any(|d| d.kind == EffectKind::Lut));
        assert!(filter_effects("曲线", None)
            .iter()
            .any(|d| d.kind == EffectKind::Curves));
        assert!(filter_effects("no-such-effect", None).is_empty());
        // Category + query combine.
        assert!(filter_effects("blur", Some(EffectCategory::Color)).is_empty());
    }
}
