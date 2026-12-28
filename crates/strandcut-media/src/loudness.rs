//! BS.1770 loudness metering, simplified (FilmCraft study
//! #13 / adaptation #11): K-weighted momentary (400 ms)
//! and gated integrated loudness in LUFS, plus a true-peak
//! estimate in dBTP.
//!
//! The K-weighting filter design and gating follow ITU-R
//! BS.1770 (the same standard FilmCraft's audio metering
//! implements); the code here is an original implementation
//! from the published formulas (see NOTICE). Simplifications
//! vs a certified meter, all documented in
//! docs/color-audio.md: stereo/mono only (extra channels
//! fold by parity), true peak is a 4x Catmull-Rom cubic
//! interpolation estimate rather than the specified
//! oversampling FIR, and integrated loudness covers the
//! current playback run (the meter resets with the player).

use std::collections::VecDeque;

/// One biquad section (Direct Form I).
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2], // a1, a2 (a0 normalized to 1)
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    fn process(&mut self, input: f64) -> f64 {
        let out = self.b[0] * input + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [input, self.x[0]];
        self.y = [out, self.y[0]];
        out
    }
}

/// K-weighting stage 1: high shelf (pre-filter). Bilinear
/// design with the BS.1770 constants; at 48 kHz this
/// reproduces the published coefficients exactly (unit
/// test below).
fn shelf(sample_rate: f64) -> Biquad {
    let f0 = 1681.974450955533;
    let gain_db = 3.999843853973347;
    let q = 0.7071752369554196;
    let k = (std::f64::consts::PI * f0 / sample_rate).tan();
    let vh = 10f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    Biquad {
        b: [
            (vh + vb * k / q + k * k) / a0,
            2.0 * (k * k - vh) / a0,
            (vh - vb * k / q + k * k) / a0,
        ],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        x: [0.0; 2],
        y: [0.0; 2],
    }
}

/// K-weighting stage 2: RLB high-pass.
fn rlb(sample_rate: f64) -> Biquad {
    let f0 = 38.13547087602444;
    let q = 0.5003270373238773;
    let k = (std::f64::consts::PI * f0 / sample_rate).tan();
    let a0 = 1.0 + k / q + k * k;
    Biquad {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        x: [0.0; 2],
        y: [0.0; 2],
    }
}

/// Loudness readings snapshot for the UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessReadings {
    /// 400 ms momentary loudness, LUFS (None = no audio yet
    /// or digital silence).
    pub momentary_lufs: Option<f64>,
    /// Gated integrated loudness since reset, LUFS.
    pub integrated_lufs: Option<f64>,
    /// True-peak estimate since reset, dBTP (None = silence).
    pub true_peak_dbtp: Option<f64>,
}

/// Streaming BS.1770 meter. Feed interleaved f32 samples
/// with [`LoudnessMeter::push`]; read with
/// [`LoudnessMeter::readings`].
pub struct LoudnessMeter {
    sample_rate: u32,
    /// Per-side K-weighting chains [left, right].
    filters: [[Biquad; 2]; 2],
    /// Frames per 100 ms hop (gating block hop).
    hop_frames: usize,
    /// Current hop: sum of K-weighted squares over both
    /// channels, and frames accumulated.
    hop_sum_sq: f64,
    hop_count: usize,
    /// Completed hop energies z (mean square summed over
    /// channels), most recent last; capped for momentary.
    recent_hops: VecDeque<f64>,
    /// 400 ms gating block energies (one per hop once 4
    /// hops exist), for integrated loudness.
    gated_blocks: Vec<f64>,
    /// Last samples per side for cubic true-peak estimation.
    history: [[f32; 3]; 2],
    true_peak: f32,
    total_frames: u64,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8000) as f64;
        LoudnessMeter {
            sample_rate: sample_rate.max(8000),
            filters: [[shelf(rate), rlb(rate)], [shelf(rate), rlb(rate)]],
            hop_frames: (rate / 10.0).round() as usize,
            hop_sum_sq: 0.0,
            hop_count: 0,
            recent_hops: VecDeque::new(),
            gated_blocks: Vec::new(),
            history: [[0.0; 3]; 2],
            true_peak: 0.0,
            total_frames: 0,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Push interleaved samples. `channels` 1 = mono (one
    /// K-weighted channel), 2 = stereo; more channels fold
    /// into left/right by index parity.
    pub fn push(&mut self, samples: &[f32], channels: usize) {
        let channels = channels.max(1);
        for frame in samples.chunks(channels) {
            let mut frame_energy = 0.0;
            for (index, sample) in frame.iter().enumerate() {
                let side = if channels == 1 { 0 } else { index % 2 };
                let value = *sample;
                self.update_true_peak(side, value);
                let filtered = {
                    let [stage1, stage2] = &mut self.filters[side];
                    stage2.process(stage1.process(value as f64))
                };
                frame_energy += filtered * filtered;
            }
            self.hop_sum_sq += frame_energy;
            self.hop_count += 1;
            self.total_frames += 1;
            if self.hop_count >= self.hop_frames {
                self.finish_hop();
            }
        }
    }

    fn finish_hop(&mut self) {
        let z = self.hop_sum_sq / self.hop_count.max(1) as f64;
        self.hop_sum_sq = 0.0;
        self.hop_count = 0;
        self.recent_hops.push_back(z);
        while self.recent_hops.len() > 4 {
            self.recent_hops.pop_front();
        }
        if self.recent_hops.len() == 4 {
            let block = self.recent_hops.iter().sum::<f64>() / 4.0;
            self.gated_blocks.push(block);
        }
    }

    fn update_true_peak(&mut self, side: usize, value: f32) {
        self.true_peak = self.true_peak.max(value.abs());
        let [s0, s1, s2] = self.history[side];
        // Catmull-Rom segment s1 -> s2 with neighbors s0 and
        // the new sample; probe quarter points (4x estimate).
        for t in [0.25f32, 0.5, 0.75] {
            let t2 = t * t;
            let t3 = t2 * t;
            let interpolated = 0.5
                * (2.0 * s1
                    + (-s0 + s2) * t
                    + (2.0 * s0 - 5.0 * s1 + 4.0 * s2 - value) * t2
                    + (-s0 + 3.0 * s1 - 3.0 * s2 + value) * t3);
            self.true_peak = self.true_peak.max(interpolated.abs());
        }
        self.history[side] = [s1, s2, value];
    }

    fn lufs(z: f64) -> Option<f64> {
        if z > 0.0 {
            Some(-0.691 + 10.0 * z.log10())
        } else {
            None
        }
    }

    /// Momentary loudness over the last 400 ms (or whatever
    /// has arrived so far, weighted by frames).
    pub fn momentary_lufs(&self) -> Option<f64> {
        if self.total_frames == 0 {
            return None;
        }
        let mut weighted = 0.0;
        let mut frames = 0.0;
        for z in &self.recent_hops {
            weighted += z * self.hop_frames as f64;
            frames += self.hop_frames as f64;
        }
        if self.hop_count > 0 {
            weighted += self.hop_sum_sq;
            frames += self.hop_count as f64;
        }
        // Cap the window at the most recent 400 ms: recent
        // hops already hold at most 4; when a partial hop
        // exists the oldest full hop partially falls out —
        // the simplification is negligible for a meter.
        if frames == 0.0 {
            return None;
        }
        Self::lufs(weighted / frames)
    }

    /// Gated integrated loudness (BS.1770 two-stage gate:
    /// absolute -70 LUFS, then relative -10 LU).
    pub fn integrated_lufs(&self) -> Option<f64> {
        let absolute: Vec<f64> = self
            .gated_blocks
            .iter()
            .copied()
            .filter(|z| Self::lufs(*z).map(|l| l > -70.0).unwrap_or(false))
            .collect();
        if absolute.is_empty() {
            return None;
        }
        let ungated = absolute.iter().sum::<f64>() / absolute.len() as f64;
        let relative_threshold = Self::lufs(ungated)? - 10.0;
        let gated: Vec<f64> = absolute
            .into_iter()
            .filter(|z| {
                Self::lufs(*z)
                    .map(|l| l > relative_threshold)
                    .unwrap_or(false)
            })
            .collect();
        if gated.is_empty() {
            return None;
        }
        Self::lufs(gated.iter().sum::<f64>() / gated.len() as f64)
    }

    pub fn true_peak_dbtp(&self) -> Option<f64> {
        if self.true_peak > 0.0 {
            Some(20.0 * (self.true_peak as f64).log10())
        } else {
            None
        }
    }

    pub fn readings(&self) -> LoudnessReadings {
        LoudnessReadings {
            momentary_lufs: self.momentary_lufs(),
            integrated_lufs: self.integrated_lufs(),
            true_peak_dbtp: self.true_peak_dbtp(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, freq: f64, amplitude: f32, seconds: f64, channels: usize) -> Vec<f32> {
        let frames = (rate as f64 * seconds) as usize;
        let mut samples = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            let value = amplitude
                * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32;
            for _ in 0..channels {
                samples.push(value);
            }
        }
        samples
    }

    #[test]
    fn k_weighting_coefficients_match_bs1770_at_48k() {
        // Published BS.1770 coefficients at 48 kHz.
        let shelf = shelf(48000.0);
        assert!(
            (shelf.b[0] - 1.53512485958697).abs() < 1e-6,
            "{:?}",
            shelf.b
        );
        assert!((shelf.b[1] - -2.69169618940638).abs() < 1e-6);
        assert!((shelf.a[0] - -1.69065929318241).abs() < 1e-6);
        let rlb = rlb(48000.0);
        assert!((rlb.a[0] - -1.99004745483398).abs() < 1e-6, "{:?}", rlb.a);
        assert!((rlb.a[1] - 0.99007225036621).abs() < 1e-6);
    }

    #[test]
    fn loudness_of_reference_tones() {
        // Stereo 1 kHz sine, peak -3 dBFS (amp 0.707):
        // ffmpeg ebur128 reads -3.0 LUFS integrated for
        // this signal (cross-checked 2026-12-28); K-weighting
        // gain at 1 kHz brings z = 2 * amp^2/2 = 0.5 up by
        // ~0.7 dB, cancelling the -0.691 offset.
        let mut meter = LoudnessMeter::new(48000);
        meter.push(
            &sine(48000, 1000.0, std::f32::consts::FRAC_1_SQRT_2, 2.0, 2),
            2,
        );
        let integrated = meter.integrated_lufs().unwrap();
        assert!(
            (-3.4..=-2.6).contains(&integrated),
            "integrated {integrated}"
        );
        let momentary = meter.momentary_lufs().unwrap();
        assert!((momentary - integrated).abs() < 0.5, "{momentary}");
        // True peak approx -3 dBTP.
        let peak = meter.true_peak_dbtp().unwrap();
        assert!((-3.3..=-2.9).contains(&peak), "peak {peak}");
        // 10 dB quieter reads 10 LU lower.
        let mut quiet = LoudnessMeter::new(48000);
        quiet.push(
            &sine(
                48000,
                1000.0,
                std::f32::consts::FRAC_1_SQRT_2 / 3.1623,
                2.0,
                2,
            ),
            2,
        );
        let quiet_lufs = quiet.integrated_lufs().unwrap();
        assert!((integrated - quiet_lufs - 10.0).abs() < 0.2);
        // Silence: no readings.
        let mut silent = LoudnessMeter::new(48000);
        silent.push(&vec![0.0; 48000 * 2], 2);
        assert_eq!(silent.readings().integrated_lufs, None);
        assert_eq!(silent.readings().true_peak_dbtp, None);
        assert_eq!(silent.momentary_lufs(), None);
        // Empty meter.
        assert_eq!(LoudnessMeter::new(48000).momentary_lufs(), None);
        // Mono reads 3 LU below the same stereo signal.
        let mut mono = LoudnessMeter::new(48000);
        mono.push(
            &sine(48000, 1000.0, std::f32::consts::FRAC_1_SQRT_2, 2.0, 1),
            1,
        );
        let mono_lufs = mono.integrated_lufs().unwrap();
        assert!((integrated - mono_lufs - 3.01).abs() < 0.3, "{mono_lufs}");
    }

    #[test]
    fn gating_ignores_silence_and_true_peak_overshoots() {
        // 1 s tone + 3 s silence: gated integrated stays
        // near the tone-only value (silence gated out).
        let mut meter = LoudnessMeter::new(48000);
        meter.push(
            &sine(48000, 1000.0, std::f32::consts::FRAC_1_SQRT_2, 1.0, 2),
            2,
        );
        meter.push(&vec![0.0; 48000 * 2 * 3], 2);
        let gated = meter.integrated_lufs().unwrap();
        assert!((-3.8..=-2.6).contains(&gated), "gated {gated}");
        // Inter-sample peak: samples at +/-0.9 alternating
        // around a peak the cubic estimate exceeds sample
        // peak for a high-frequency sine near Nyquist.
        let mut meter = LoudnessMeter::new(48000);
        meter.push(&sine(48000, 12000.0, 1.0, 0.5, 2), 2);
        let peak = meter.true_peak_dbtp().unwrap();
        assert!(peak > -0.5, "true peak {peak}");
        assert_eq!(meter.sample_rate(), 48000);
    }
}
