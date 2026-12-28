//! CPU compositing benchmark: two 960x540 layers (the preview
//! decode size for 1080p sources) alpha-over composited into a
//! 960x540 canvas, top layer at 0.5 opacity.
//!
//! Run: cargo run --release -p strandcut-media --example compose_bench
//! Numbers are this machine only (soft decode/composite, no GPU).

use std::time::Instant;

use strandcut_core::{Effect, EffectKind};
use strandcut_media::compose::{apply_effects, composite, Layer};
use strandcut_media::decode::RgbaFrame;

fn gradient(width: u32, height: u32, seed: u8) -> RgbaFrame {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&[
                ((x + seed as u32) % 256) as u8,
                ((y + seed as u32) % 256) as u8,
                ((x + y) % 256) as u8,
                255,
            ]);
        }
    }
    RgbaFrame {
        width,
        height,
        data,
        pts_secs: 0.0,
    }
}

fn main() {
    let bottom = gradient(960, 540, 0);
    let top = gradient(960, 540, 90);
    let layers = [Layer::new(&bottom, 1.0), Layer::new(&top, 0.5)];
    // Warm up, then time.
    let mut checksum = 0u64;
    for _ in 0..10 {
        checksum += composite(960, 540, &layers).data[1000] as u64;
    }
    let frames = 300;
    let started = Instant::now();
    for _ in 0..frames {
        let out = composite(960, 540, &layers);
        checksum += out.data[1000] as u64;
    }
    let elapsed = started.elapsed();
    println!(
        "two-layer 960x540 composite: {:.2} ms/frame ({:.0} fps), checksum {checksum}",
        elapsed.as_secs_f64() * 1000.0 / frames as f64,
        frames as f64 / elapsed.as_secs_f64()
    );

    // P1 effects: brightness + saturation + blur stacked on one
    // 960x540 layer frame.
    let effects = [
        Effect {
            value: 0.1,
            ..Effect::new(EffectKind::Brightness)
        },
        Effect {
            value: 1.4,
            ..Effect::new(EffectKind::Saturation)
        },
        Effect {
            value: 4.0,
            ..Effect::new(EffectKind::Blur)
        },
    ];
    for _ in 0..10 {
        checksum += apply_effects(&top, &effects).unwrap().data[1000] as u64;
    }
    let started = Instant::now();
    for _ in 0..frames {
        let out = apply_effects(&top, &effects).unwrap();
        checksum += out.data[1000] as u64;
    }
    let elapsed = started.elapsed();
    println!(
        "three-effect 960x540 chain: {:.2} ms/frame ({:.0} fps), checksum {checksum}",
        elapsed.as_secs_f64() * 1000.0 / frames as f64,
        frames as f64 / elapsed.as_secs_f64()
    );
}
