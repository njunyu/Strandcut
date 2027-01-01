//! Component states gallery (component engineering batch C).
//!
//! Dev-only binary behind the `ui-gallery` feature; it is never part of
//! a shipped package and the default build does not compile it.
//!
//! ```text
//! cargo run -p strandcut-app --features ui-gallery --bin strandcut-ui-gallery
//! STRANDCUT_GALLERY_LANG=en cargo run -p strandcut-app --features ui-gallery --bin strandcut-ui-gallery
//! ```
//!
//! `ui/gallery.slint` instantiates every base component from
//! `ui/components/manifest.json` (guarded by tests/ui_contract.rs).
include!(concat!(env!("OUT_DIR"), "/gallery.rs"));

fn main() -> Result<(), slint::PlatformError> {
    let zh = std::env::var("STRANDCUT_GALLERY_LANG")
        .map(|lang| lang != "en")
        .unwrap_or(true);
    let ui = GalleryWindow::new()?;
    ui.set_is_zh(zh);
    ui.run()
}
