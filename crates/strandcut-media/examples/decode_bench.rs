//! Headless decode benchmark: original vs proxy preview cost.
//!
//! Usage:
//!   cargo run --release -p strandcut-media --features libav \
//!       --example decode_bench -- <source.mp4>
//!
//! Measures, for the source and for a freshly generated proxy:
//! - sequential decode throughput (frames/sec, ms/frame) of the
//!   exact path preview/playback uses (libav decode + swscale to
//!   <=960px RGBA);
//! - frame-exact seek latency (`frame_at`) at several positions
//!   (the scrub path).
//!
//! Numbers are only meaningful for the machine that ran them
//! (CPU model/cores, software decode, no hardware acceleration).
//! The decode thread does not change raw decode throughput — it
//! moves this cost off the UI tick; the proxy reduces the cost
//! itself. Both effects are reported separately in the README.

use std::path::{Path, PathBuf};
use std::time::Instant;

use strandcut_media::proxy::{generate_proxy, proxy_dimensions};
use strandcut_media::{probe_file, LibavDecoder};

fn sequential_decode(path: &Path) -> (usize, f64) {
    let mut decoder = LibavDecoder::open(path).expect("open decoder");
    let started = Instant::now();
    let mut frames = 0usize;
    while let Some(_frame) = decoder.next_video_frame().expect("decode") {
        frames += 1;
    }
    (frames, started.elapsed().as_secs_f64())
}

fn seek_latencies(path: &Path, duration: f64) -> Vec<f64> {
    let mut decoder = LibavDecoder::open(path).expect("open decoder");
    let mut latencies = Vec::new();
    for fraction in [0.1, 0.35, 0.6, 0.85] {
        let target = duration * fraction;
        let started = Instant::now();
        let frame = decoder.frame_at(target).expect("frame_at");
        assert!(frame.is_some(), "no frame at {target}");
        latencies.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    latencies
}

fn report(label: &str, path: &Path, duration: f64) {
    // Warm-up pass (page cache, decoder init) not counted.
    let _ = sequential_decode(path);
    let (frames, secs) = sequential_decode(path);
    let fps = frames as f64 / secs;
    let ms_per_frame = secs * 1000.0 / frames.max(1) as f64;
    let seeks = seek_latencies(path, duration);
    let seek_avg = seeks.iter().sum::<f64>() / seeks.len() as f64;
    println!(
        "{label}: {frames} frames in {secs:.2}s = {fps:.1} fps ({ms_per_frame:.1} ms/frame); \
         seek frame_at avg {seek_avg:.1} ms (samples {})",
        seeks
            .iter()
            .map(|ms| format!("{ms:.0}"))
            .collect::<Vec<_>>()
            .join("/")
    );
}

fn main() {
    let source = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .expect("usage: decode_bench <source.mp4>");
    let info = probe_file(&source).expect("probe source");
    let (width, height) = (info.width.unwrap_or(0), info.height.unwrap_or(0));
    let duration = info.duration_secs.unwrap_or(0.0);
    println!(
        "source: {} {width}x{height} {duration:.2}s fps={:?}",
        source.display(),
        info.fps
    );

    report("original", &source, duration);

    match proxy_dimensions(width, height) {
        Some((proxy_w, proxy_h)) => {
            let proxy = std::env::temp_dir().join("strandcut-decode-bench-proxy.mp4");
            let started = Instant::now();
            generate_proxy(&source, proxy_w, proxy_h, &proxy).expect("generate proxy");
            println!(
                "proxy: {proxy_w}x{proxy_h} generated in {:.2}s ({:.1}x realtime)",
                started.elapsed().as_secs_f64(),
                duration / started.elapsed().as_secs_f64()
            );
            report("proxy   ", &proxy, duration);
            let _ = std::fs::remove_file(&proxy);
        }
        None => println!("proxy: not needed at this resolution"),
    }
}
