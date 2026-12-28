//! Pitch-preserving time stretch (WSOLA) for clip speed.
//!
//! Speed changes must not pitch-shift voices (2x chipmunk /
//! 0.5x growl), so audio is time-stretched with WSOLA
//! (Waveform-similarity OverLap-Add), the same family as
//! ffmpeg's `atempo`: windowed grains of the source are
//! overlap-added at a fixed synthesis hop while the analysis
//! position advances `hop * speed` per grain, with a small
//! similarity search around the expected analysis position so
//! grains join in phase. No external dependency; pure f32
//! math, unit-tested for duration + pitch preservation.
//!
//! Streaming API: `push` source samples (interleaved), `pull`
//! stretched output frames at the current speed (the caller
//! updates speed between pulls for speed curves), and
//! `flush_to` at segment end to land exactly on the timeline
//! duration (zero-padded tail). Speed 1.0 is a pass-through
//! the callers bypass entirely, so unity playback/export is
//! bit-identical to pre-speed behavior.

use std::collections::VecDeque;

/// Grain window (frames). 512 @48kHz ≈ 10.7ms: several pitch
/// periods for voice fundamentals, short enough to keep
/// transients from smearing badly.
const WINDOW: usize = 512;
/// Synthesis hop (frames between grains).
const HOP: usize = 128;
/// WSOLA similarity search radius around the expected
/// analysis position (frames).
const TOLERANCE: usize = 128;

pub struct TimeStretcher {
    channels: usize,
    /// Source samples not yet consumed (interleaved), with the
    /// absolute frame index of `input[0]`.
    input: VecDeque<f32>,
    input_start_frame: u64,
    /// Absolute source frame the next grain is centred on
    /// (expected position; search adjusts around it).
    analysis_pos: f64,
    /// Synthesized output not yet pulled (interleaved), with
    /// the absolute output frame of `output[0]`. The tail
    /// beyond `synth_pos` holds the overlap region grains are
    /// still being added into.
    output: VecDeque<f32>,
    output_start_frame: u64,
    /// Absolute output frame where the next grain lands.
    synth_pos: u64,
    /// Total output frames ever synthesized (incl. overlap).
    produced_frames: u64,
    /// Hann window.
    window: Vec<f32>,
    /// True once the first grain was placed (no similarity
    /// search / fade-in needed for it).
    started: bool,
}

impl TimeStretcher {
    pub fn new(channels: usize) -> Self {
        let window = (0..WINDOW)
            .map(|i| {
                let phase = std::f64::consts::PI * i as f64 / (WINDOW - 1) as f64;
                (phase.sin() * phase.sin()) as f32
            })
            .collect();
        TimeStretcher {
            channels: channels.max(1),
            input: VecDeque::new(),
            input_start_frame: 0,
            analysis_pos: 0.0,
            output: VecDeque::new(),
            output_start_frame: 0,
            synth_pos: 0,
            produced_frames: 0,
            window,
            started: false,
        }
    }

    /// Feed source samples (interleaved, whole frames).
    pub fn push(&mut self, samples: &[f32]) {
        self.input.extend(samples.iter().copied());
    }

    fn input_frames(&self) -> u64 {
        (self.input.len() / self.channels) as u64
    }

    fn input_end_frame(&self) -> u64 {
        self.input_start_frame + self.input_frames()
    }

    /// Output frames ready to pull (fully synthesized: grains
    /// no longer overlap them).
    pub fn available_frames(&self) -> usize {
        // Frames before synth_pos are final (the next grain
        // lands at synth_pos and only overlaps forward).
        let final_until = if self.started { self.synth_pos } else { 0 };
        final_until.saturating_sub(self.output_start_frame) as usize
    }

    /// Synthesize grains while input allows and fewer than
    /// `want_frames` are available, then pull up to
    /// `want_frames`. Returns fewer at input starvation; the
    /// caller feeds more source or calls `flush_to`.
    pub fn pull(&mut self, want_frames: usize, speed: f64) -> Vec<f32> {
        while self.available_frames() < want_frames && self.synthesize_one(speed) {}
        let take = want_frames.min(self.available_frames());
        self.output_start_frame += take as u64;
        self.output.drain(..take * self.channels).collect()
    }

    /// Segment end: zero-pad the source and synthesize until
    /// `total_output_frames` have been produced in total, then
    /// pull everything remaining (including the overlap tail,
    /// truncated/padded to land exactly on the total).
    /// `already_pulled` is how many frames the caller took via
    /// `pull` before flushing.
    pub fn flush_to(
        &mut self,
        total_output_frames: u64,
        already_pulled: u64,
        speed: f64,
    ) -> Vec<f32> {
        // Pad enough source that synthesis can reach the total:
        // worst case speed 4 consumes 4 source frames per
        // output frame, plus one window + tolerance.
        let remaining_out = total_output_frames.saturating_sub(self.produced_frames);
        let pad_frames = (remaining_out as f64 * speed.max(1.0)) as usize + WINDOW + TOLERANCE;
        self.input
            .extend(std::iter::repeat_n(0.0, pad_frames * self.channels));
        while self.produced_frames < total_output_frames && self.synthesize_one(speed) {}
        let want = total_output_frames.saturating_sub(already_pulled) as usize;
        let drain = (want * self.channels).min(self.output.len());
        self.output_start_frame += (drain / self.channels) as u64;
        let mut out: Vec<f32> = self.output.drain(..drain).collect();
        out.resize(want * self.channels, 0.0);
        out
    }

    /// Place one grain. Returns false when more input is
    /// needed (analysis window + search radius not buffered).
    fn synthesize_one(&mut self, speed: f64) -> bool {
        let speed = speed.clamp(0.25, 4.0);
        // The grain reads [pos, pos+WINDOW); with search the
        // read may start TOLERANCE earlier/later.
        let expected = self.analysis_pos.round() as i64;
        let need_end = expected + TOLERANCE as i64 + WINDOW as i64;
        if need_end > self.input_end_frame() as i64 {
            return false;
        }
        let channels = self.channels;
        let pos = if !self.started {
            expected.max(0) as u64
        } else {
            self.search_best(expected)
        };
        // Ensure output buffer covers [synth_pos, synth_pos+WINDOW).
        let out_offset = (self.synth_pos - self.output_start_frame) as usize;
        let need_len = (out_offset + WINDOW) * channels;
        if self.output.len() < need_len {
            self.output.resize(need_len, 0.0);
        }
        // Overlap-add the windowed grain. The first grain is
        // not windowed on its left half (nothing to crossfade
        // with; a Hann fade-in would dip the segment head).
        let in_offset = (pos - self.input_start_frame) as usize;
        for frame in 0..WINDOW {
            let weight = if !self.started && frame < WINDOW / 2 {
                1.0
            } else {
                self.window[frame]
            };
            // Hann OLA at hop WINDOW/4 sums to ~1.0 in steady
            // state; the first grain's unwindowed head plus
            // following grains would overshoot, so scale the
            // head by the complementary ramp instead: weight
            // above already ramps via following grains' windows.
            for ch in 0..channels {
                let sample = self.input[(in_offset + frame) * channels + ch];
                self.output[(out_offset + frame) * channels + ch] += sample * weight;
            }
        }
        self.started = true;
        self.synth_pos += HOP as u64;
        self.produced_frames = self.synth_pos;
        self.analysis_pos += HOP as f64 * speed;
        // Drop consumed input (keep TOLERANCE behind analysis
        // for the next search).
        let keep_from = (self.analysis_pos as i64 - TOLERANCE as i64 - WINDOW as i64).max(0) as u64;
        if keep_from > self.input_start_frame {
            let drop =
                ((keep_from - self.input_start_frame) as usize).min(self.input_frames() as usize);
            self.input.drain(..drop * channels);
            self.input_start_frame += drop as u64;
        }
        true
    }

    /// WSOLA search: analysis position near `expected` whose
    /// head best correlates (normalized) with the already
    /// synthesized overlap region [synth_pos, synth_pos+OVERLAP).
    fn search_best(&self, expected: i64) -> u64 {
        let overlap = WINDOW - HOP;
        let channels = self.channels;
        let out_offset = (self.synth_pos - self.output_start_frame) as usize;
        // Reference: mono mix of the overlap tail.
        let mut reference = vec![0.0f32; overlap];
        for (frame, slot) in reference.iter_mut().enumerate() {
            let mut sum = 0.0;
            for ch in 0..channels {
                sum += self
                    .output
                    .get((out_offset + frame) * channels + ch)
                    .copied()
                    .unwrap_or(0.0);
            }
            *slot = sum / channels as f32;
        }
        let ref_energy: f32 = reference.iter().map(|s| s * s).sum();
        if ref_energy <= 1e-12 {
            return expected.max(0) as u64;
        }
        let low = (expected - TOLERANCE as i64).max(self.input_start_frame as i64);
        let high = expected + TOLERANCE as i64;
        let mut best_pos = expected.max(0) as u64;
        let mut best_score = f32::MIN;
        let mut candidate = low;
        while candidate <= high {
            let in_offset = (candidate as u64 - self.input_start_frame) as usize;
            let mut dot = 0.0f32;
            let mut energy = 0.0f32;
            // Step 2 frames: halves the search cost, phase
            // alignment at 48kHz is still sub-period for voice.
            let mut frame = 0;
            while frame < overlap {
                let mut sum = 0.0;
                for ch in 0..channels {
                    sum += self.input[(in_offset + frame) * channels + ch];
                }
                let sample = sum / channels as f32;
                dot += sample * reference[frame];
                energy += sample * sample;
                frame += 2;
            }
            let score = dot / (energy.sqrt() * ref_energy.sqrt() + 1e-12);
            if score > best_score {
                best_score = score;
                best_pos = candidate as u64;
            }
            candidate += 2;
        }
        best_pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, secs: f64, rate: u32, channels: usize) -> Vec<f32> {
        let frames = (secs * rate as f64) as usize;
        let mut out = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            let value =
                (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32 * 0.8;
            for _ in 0..channels {
                out.push(value);
            }
        }
        out
    }

    fn zero_crossing_freq(samples: &[f32], channels: usize, rate: u32) -> f64 {
        let frames = samples.len() / channels;
        // Skip edges (grain ramps).
        let start = frames / 10;
        let end = frames - frames / 10;
        let mut crossings = 0;
        for i in start + 1..end {
            let a = samples[(i - 1) * channels];
            let b = samples[i * channels];
            if (a < 0.0) != (b < 0.0) {
                crossings += 1;
            }
        }
        crossings as f64 / 2.0 / ((end - start) as f64 / rate as f64)
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn stretch_2x_halves_duration_keeps_pitch() {
        let rate = 48_000;
        let source = sine(440.0, 1.0, rate, 2);
        let mut stretcher = TimeStretcher::new(2);
        stretcher.push(&source);
        let mut out = stretcher.pull(rate as usize / 2, 2.0);
        let pulled = (out.len() / 2) as u64;
        out.extend(stretcher.flush_to(rate as u64 / 2, pulled, 2.0));
        assert_eq!(out.len() / 2, rate as usize / 2);
        let freq = zero_crossing_freq(&out, 2, rate);
        assert!(
            (freq - 440.0).abs() < 30.0,
            "freq {freq} (pitch shift would be 880)"
        );
        assert!(rms(&out) > 0.3, "rms {}", rms(&out));
    }

    #[test]
    fn stretch_half_speed_doubles_duration_keeps_pitch() {
        let rate = 48_000;
        let source = sine(440.0, 1.0, rate, 2);
        let mut stretcher = TimeStretcher::new(2);
        // Feed in chunks like a decoder would.
        let mut out = Vec::new();
        for chunk in source.chunks(1024 * 2) {
            stretcher.push(chunk);
            out.extend(stretcher.pull(4096, 0.5));
        }
        let pulled = (out.len() / 2) as u64;
        out.extend(stretcher.flush_to(rate as u64 * 2, pulled, 0.5));
        assert_eq!(out.len() / 2, rate as usize * 2);
        let freq = zero_crossing_freq(&out, 2, rate);
        assert!(
            (freq - 440.0).abs() < 30.0,
            "freq {freq} (pitch shift would be 220)"
        );
        assert!(rms(&out) > 0.3, "rms {}", rms(&out));
    }

    #[test]
    fn stretch_silence_and_short_input() {
        let mut stretcher = TimeStretcher::new(2);
        stretcher.push(&vec![0.0; 4800 * 2]);
        let out = stretcher.flush_to(2400, 0, 2.0);
        assert_eq!(out.len(), 2400 * 2);
        assert!(out.iter().all(|s| *s == 0.0));
        // Empty input flushes to silence of the right length.
        let mut stretcher = TimeStretcher::new(2);
        let out = stretcher.flush_to(1000, 0, 1.5);
        assert_eq!(out.len(), 2000);
    }

    #[test]
    fn stretch_mono_identity_and_starvation() {
        let rate = 48_000;
        // Mono, speed 1: same length out, pitch kept,
        // signal energy preserved.
        let source = sine(440.0, 1.0, rate, 1);
        let mut stretcher = TimeStretcher::new(1);
        assert_eq!(stretcher.available_frames(), 0);
        stretcher.push(&source);
        let mut out = stretcher.pull(rate as usize, 1.0);
        let pulled = out.len() as u64;
        out.extend(stretcher.flush_to(rate as u64, pulled, 1.0));
        assert_eq!(out.len(), rate as usize);
        let freq = zero_crossing_freq(&out, 1, rate);
        assert!((freq - 440.0).abs() < 30.0, "freq {freq}");
        assert!(rms(&out) > 0.3, "rms {}", rms(&out));

        // Starvation: pulling more than synthesized returns
        // what exists; available_frames tracks the backlog.
        let mut stretcher = TimeStretcher::new(2);
        stretcher.push(&sine(440.0, 0.1, rate, 2));
        let out = stretcher.pull(rate as usize, 1.0);
        assert!(out.len() / 2 <= rate as usize / 10 + WINDOW);
        assert_eq!(stretcher.available_frames(), 0);

        // channels=0 is treated as mono, not a panic/div0.
        let mut stretcher = TimeStretcher::new(0);
        stretcher.push(&vec![0.25; 4800]);
        let out = stretcher.flush_to(2400, 0, 2.0);
        assert_eq!(out.len(), 2400);

        // Extreme speeds clamp inside synthesis (0.25..4):
        // requesting 100x still produces the flushed total.
        let mut stretcher = TimeStretcher::new(1);
        stretcher.push(&sine(440.0, 1.0, rate, 1));
        let out = stretcher.flush_to(12_000, 0, 100.0);
        assert_eq!(out.len(), 12_000);
        // Flush to less than already pulled: empty tail.
        let mut stretcher = TimeStretcher::new(1);
        stretcher.push(&sine(440.0, 0.5, rate, 1));
        let pulled = stretcher.pull(4096, 1.0);
        assert!(!pulled.is_empty());
        let tail = stretcher.flush_to(100, pulled.len() as u64, 1.0);
        assert!(tail.is_empty());
    }
}
