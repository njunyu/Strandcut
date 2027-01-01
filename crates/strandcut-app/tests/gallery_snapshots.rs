#![cfg(feature = "ui-gallery")]
//! Gallery pixel-baseline test (component engineering batch C,
//! feature `ui-gallery`).
//!
//! Renders `ui/gallery-snapshot.slint` offscreen with the Slint
//! software renderer through `i-slint-backend-testing` and compares
//! the captures against `docs/gallery-baseline/gallery-*.png.b64`:
//!
//! - `gallery-rest`: pointer parked, no focus (disabled / selected /
//!   expanded states visible on the board)
//! - `gallery-hover`: pointer moved over the first IconButton
//! - `gallery-pressed`: pointer pressed on the first IconButton
//! - `gallery-focus`: Tab moves keyboard focus to the first FocusScope
//!
//! Determinism: the board is ASCII-only, and the test pins the text
//! font to the vendored Bitstream Vera (`ui/fonts/Vera.ttf.b64`,
//! registered through fontique before the platform initialises), so
//! the same software rasteriser + same font bytes produce the same
//! pixels on Windows and Linux. No display server, Xvfb or ffmpeg is
//! needed.
//!
//! Record baselines (Linux or Windows):
//! `STRANDCUT_UPDATE_GALLERY_BASELINE=1 cargo test -p strandcut-app --features ui-gallery --test gallery_snapshots`

include!(concat!(env!("OUT_DIR"), "/gallery-snapshot.rs"));

use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

const WIDTH: u32 = 960;
const HEIGHT: u32 = 600;
/// Centre of the first IconButton in ui/gallery-snapshot.slint
/// (x=32, y=72, width=150, height=30).
const HOVER_TARGET: (f32, f32) = (107.0, 87.0);
/// Per-pixel channel threshold for the gallery baseline. The board
/// uses the same software rasteriser + pinned font on every OS, so a
/// stricter threshold than the Xvfb visual regression (16) is safe and
/// necessary: `bg-pressed` (#161616) vs the window backdrop (#0a0a0a)
/// differs by only 12 per channel. Tolerance matches the 0.5% gate.
const CHANNEL_THRESHOLD: u8 = 2;
const TOLERANCE: f64 = 0.005;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn baseline_dir() -> PathBuf {
    repo_root().join("docs/gallery-baseline")
}

fn update_mode() -> bool {
    std::env::var("STRANDCUT_UPDATE_GALLERY_BASELINE").as_deref() == Ok("1")
}

fn decode_base64(input: &str) -> Vec<u8> {
    let mut table = [255u8; 256];
    for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[*c as usize] = i as u8;
    }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in input.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        let value = table[c as usize];
        assert!(value != 255, "invalid base64 byte {c}");
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn encode_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for (i, chunk) in data.chunks(3).enumerate() {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let chars = [
            ALPHABET[((n >> 18) & 63) as usize],
            ALPHABET[((n >> 12) & 63) as usize],
            if chunk.len() > 1 {
                ALPHABET[((n >> 6) & 63) as usize]
            } else {
                b'='
            },
            if chunk.len() > 2 {
                ALPHABET[(n & 63) as usize]
            } else {
                b'='
            },
        ];
        if i > 0 && i % 19 == 0 {
            out.push('\n');
        }
        out.push_str(std::str::from_utf8(&chars).expect("ascii"));
    }
    out.push('\n');
    out
}

/// Pin Slint's font collection to the vendored Bitstream Vera face so
/// text rendering does not depend on fonts installed on the host.
fn install_pinned_font() {
    use slint::fontique_012::fontique;
    let font = decode_base64(include_str!("../ui/fonts/Vera.ttf.b64"));
    let mut collection = fontique::Collection::new(fontique::CollectionOptions {
        system_fonts: false,
        ..Default::default()
    });
    let fonts = collection.register_fonts(fontique::Blob::new(Arc::new(font)), None);
    assert!(!fonts.is_empty(), "Vera.ttf.b64 must contain a font face");
    collection.set_generic_families(
        fontique::GenericFamily::SansSerif,
        fonts.iter().map(|(family, _)| *family),
    );
    slint::fontique_012::set_shared_collection(collection)
        .expect("install pinned font collection before Slint initializes");
}

fn install_platform() {
    let backend = i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            mock_time: true,
            threading: false,
            renderer_name: Some("software".into()),
        },
    );
    slint::platform::set_platform(Box::new(backend)).expect("set testing platform");
}

fn dispatch(ui: &GallerySnapshot, events: &[WindowEvent]) {
    let window = ui.window();
    for event in events {
        window.dispatch_event(event.clone());
    }
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(16));
}

fn encode_png(ui: &GallerySnapshot) -> Vec<u8> {
    let snapshot = ui.window().take_snapshot().expect("take_snapshot");
    assert_eq!(
        (snapshot.width(), snapshot.height()),
        (WIDTH, HEIGHT),
        "gallery snapshot board size changed; update WIDTH/HEIGHT and HOVER_TARGET"
    );
    let raw: Vec<u8> = snapshot
        .as_slice()
        .iter()
        .flat_map(|p| [p.r, p.g, p.b, p.a])
        .collect();
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, WIDTH, HEIGHT);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(&raw).expect("png data");
    }
    png
}

struct RgbaImage {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 4]>,
}

fn decode_png(bytes: &[u8]) -> RgbaImage {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png info");
    let size = reader.output_buffer_size().expect("png buffer size");
    let mut buffer = vec![0u8; size];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    assert_eq!(info.color_type, png::ColorType::Rgba, "expected RGBA png");
    assert_eq!(info.bit_depth, png::BitDepth::Eight, "expected 8-bit png");
    buffer.truncate(info.buffer_size());
    RgbaImage {
        width: info.width,
        height: info.height,
        pixels: buffer.as_chunks::<4>().0.to_vec(),
    }
}

fn count_differing(a: &RgbaImage, b: &RgbaImage) -> usize {
    a.pixels
        .iter()
        .zip(b.pixels.iter())
        .filter(|(p, q)| {
            p.iter()
                .zip(q.iter())
                .any(|(x, y)| x.abs_diff(*y) > CHANNEL_THRESHOLD)
        })
        .count()
}

fn position(x: f32, y: f32) -> LogicalPosition {
    LogicalPosition::new(x, y)
}

#[test]
fn gallery_states_match_the_pixel_baseline() {
    install_pinned_font();
    install_platform();
    let ui = GallerySnapshot::new().expect("create gallery snapshot board");
    ui.show().expect("show snapshot board");

    let target = position(HOVER_TARGET.0, HOVER_TARGET.1);

    // Rest: park the pointer away from every interactive element.
    dispatch(
        &ui,
        &[WindowEvent::PointerMoved {
            position: position(1.0, 1.0),
        }],
    );
    let rest = encode_png(&ui);

    // Hover over the first IconButton.
    dispatch(&ui, &[WindowEvent::PointerMoved { position: target }]);
    let hover = encode_png(&ui);

    // Pressed on the same button (no release yet).
    dispatch(
        &ui,
        &[
            WindowEvent::PointerMoved { position: target },
            WindowEvent::PointerPressed {
                position: target,
                button: PointerEventButton::Left,
            },
        ],
    );
    let pressed = encode_png(&ui);

    // Release, park the pointer again, then Tab to the first FocusScope
    // (the same IconButton). Mouse clicks never steal focus.
    dispatch(
        &ui,
        &[
            WindowEvent::PointerReleased {
                position: target,
                button: PointerEventButton::Left,
            },
            WindowEvent::PointerMoved {
                position: position(1.0, 1.0),
            },
            WindowEvent::KeyPressed { text: "\t".into() },
            WindowEvent::KeyReleased { text: "\t".into() },
        ],
    );
    let focus = encode_png(&ui);

    let scenarios = [
        ("gallery-rest", &rest),
        ("gallery-hover", &hover),
        ("gallery-pressed", &pressed),
        ("gallery-focus", &focus),
    ];

    // Self-check: the driven states must actually change pixels
    // compared to the rest capture.
    let rest_pixels = decode_png(&rest);
    for (name, png) in [("hover", &hover), ("pressed", &pressed), ("focus", &focus)] {
        let current = decode_png(png);
        let changed = count_differing(&rest_pixels, &current);
        assert!(
            changed > 0,
            "{name} capture is identical to rest — the state driver did not take effect"
        );
    }

    let out_dir = repo_root().join("target/gallery-snapshots");
    fs::create_dir_all(&out_dir).expect("create target/gallery-snapshots");
    let mut failures = Vec::new();
    for (name, png) in scenarios {
        fs::write(out_dir.join(format!("{name}.png")), png).expect("write current snapshot");
        let baseline_path = baseline_dir().join(format!("{name}.png.b64"));
        if update_mode() {
            fs::create_dir_all(baseline_dir()).expect("create docs/gallery-baseline");
            fs::write(&baseline_path, encode_base64(png)).expect("write gallery baseline");
            continue;
        }
        let encoded = fs::read_to_string(&baseline_path).unwrap_or_else(|e| {
            panic!(
                "missing gallery baseline {}: {e}; record it with \
                 STRANDCUT_UPDATE_GALLERY_BASELINE=1 cargo test -p strandcut-app \
                 --features ui-gallery --test gallery_snapshots",
                baseline_path.display()
            )
        });
        let baseline_bytes = decode_base64(&encoded);
        let baseline = decode_png(&baseline_bytes);
        let current = decode_png(png);
        if (baseline.width, baseline.height) != (current.width, current.height) {
            failures.push(format!(
                "{name}: size {}x{} != baseline {}x{}",
                current.width, current.height, baseline.width, baseline.height
            ));
            continue;
        }
        let diff = count_differing(&baseline, &current);
        let ratio = diff as f64 / f64::from(WIDTH * HEIGHT);
        if ratio > TOLERANCE {
            failures.push(format!(
                "{name}: differing pixels {diff} ({ratio:.4}%), tolerance {TOLERANCE:.1}% \
                 — current capture written to target/gallery-snapshots/{name}.png"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "gallery pixel baseline mismatch:\n{}\nReview target/gallery-snapshots/*.png; \
         if the change is intentional, re-record with \
         STRANDCUT_UPDATE_GALLERY_BASELINE=1 cargo test -p strandcut-app \
         --features ui-gallery --test gallery_snapshots",
        failures.join("\n")
    );
}
