//! Vocal/accompaniment separation pipeline: 44.1 kHz
//! stereo WAV -> sherpa-onnx source-separation subprocess
//! -> vocals + accompaniment WAVs.
//!
//! Two user-downloaded tiers share the one
//! `sherpa-onnx-offline-source-separation` engine:
//! - [`SeparationTier::Spleeter`]: Spleeter 2stems fp16
//!   (catalog `spleeter-2stems-fp16`, 39 MB). Fast
//!   (measured RTF 0.058 single-thread on a 26 s Chinese
//!   song, 2026-12-29), quality is the weaker of the two.
//! - [`SeparationTier::Uvr`]: UVR-MDX-NET-Voc_FT (catalog
//!   `uvr-mdx-net-voc-ft`, 67 MB). Noticeably cleaner
//!   vocals, but slow and memory-hungry (measured RTF
//!   ~1.15 single-thread; peak RSS ~1.4 GB at 5 s,
//!   ~2.5 GB at 10 s, ~3.7 GB at 16 s — the engine holds
//!   the whole spectrogram, so memory grows ~230 MB per
//!   second of audio and a 26 s file OOM-killed a 6 GB
//!   container).
//!
//! Because peak memory scales with duration for both
//! tiers, long inputs are separated in overlapping chunks
//! (Spleeter 30 s, UVR 8 s, 1 s linear crossfade) and
//! overlap-added back together; short inputs run in one
//! engine pass. Resampling/channel conversion to
//! 44.1 kHz stereo is the caller's job (ffmpeg in the
//! app/CLI/MCP layer); this module validates and errors
//! explicitly instead of letting the engine misprocess.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::catalog::ai_model;
use crate::engines::{find_sherpa_binary, run_child_lines, sherpa_command, SHERPA_MISSING};
use crate::models::{ai_model_file_path, ai_model_status, ModelStatus};
use crate::tts::wav_info;

/// The only sample rate both separation models accept.
pub const SEPARATION_SAMPLE_RATE: u32 = 44_100;
/// Engine binary name (packaged beside the executable).
pub const SEPARATION_BINARY: &str = "sherpa-onnx-offline-source-separation";
/// Crossfade overlap between chunks, in seconds.
const OVERLAP_SECS: f64 = 1.0;

/// Which separation model to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeparationTier {
    /// Spleeter 2stems fp16: fast, weaker quality.
    Spleeter,
    /// UVR-MDX-NET-Voc_FT: slow, high quality.
    Uvr,
}

impl SeparationTier {
    /// Stable id used in CLI flags / MCP arguments / prefs.
    pub fn id(self) -> &'static str {
        match self {
            SeparationTier::Spleeter => "spleeter",
            SeparationTier::Uvr => "uvr",
        }
    }

    pub fn parse(id: &str) -> Option<SeparationTier> {
        match id {
            "spleeter" => Some(SeparationTier::Spleeter),
            "uvr" => Some(SeparationTier::Uvr),
            _ => None,
        }
    }

    /// Catalog id of this tier's downloadable model.
    pub fn model_id(self) -> &'static str {
        match self {
            SeparationTier::Spleeter => "spleeter-2stems-fp16",
            SeparationTier::Uvr => "uvr-mdx-net-voc-ft",
        }
    }

    /// Chunk length bounding engine peak memory (see the
    /// module docs for the measured RSS curve).
    pub fn chunk_secs(self) -> f64 {
        match self {
            SeparationTier::Spleeter => 30.0,
            SeparationTier::Uvr => 8.0,
        }
    }
}

/// Separate a 44.1 kHz stereo 16-bit WAV into vocals and
/// accompaniment WAVs (same rate/channels/duration).
///
/// `progress` receives percent strings (`"0%"` ..
/// `"100%"`, then `"done"`). Cancel kills the engine
/// subprocess and removes partial outputs.
#[allow(clippy::too_many_arguments)]
pub fn separate_wav(
    models_dir: &Path,
    tier: SeparationTier,
    input: &Path,
    vocals_out: &Path,
    accompaniment_out: &Path,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<(), String> {
    separate_wav_with_binary(
        models_dir,
        tier,
        input,
        vocals_out,
        accompaniment_out,
        find_sherpa_binary(SEPARATION_BINARY).as_deref(),
        (tier.chunk_secs() * SEPARATION_SAMPLE_RATE as f64) as usize,
        (OVERLAP_SECS * SEPARATION_SAMPLE_RATE as f64) as usize,
        cancel,
        progress,
    )
}

/// [`separate_wav`] with engine discovery and chunking
/// injected, hermetic in tests with a fake sherpa script.
#[allow(clippy::too_many_arguments)]
pub(crate) fn separate_wav_with_binary(
    models_dir: &Path,
    tier: SeparationTier,
    input: &Path,
    vocals_out: &Path,
    accompaniment_out: &Path,
    binary: Option<&Path>,
    chunk_frames: usize,
    overlap_frames: usize,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
) -> Result<(), String> {
    let info = wav_info(input)?;
    if info.sample_rate != SEPARATION_SAMPLE_RATE
        || info.channels != 2
        || info.bits_per_sample != 16
    {
        return Err(format!(
            "separation input must be {SEPARATION_SAMPLE_RATE} Hz stereo 16-bit WAV, \
             got {} Hz {}ch {}bit ({}); convert to 44.1 kHz stereo first",
            info.sample_rate,
            info.channels,
            info.bits_per_sample,
            input.display()
        ));
    }
    let model = ai_model(tier.model_id()).expect("catalog contains separation model");
    match ai_model_status(models_dir, model) {
        ModelStatus::Ready => {}
        ModelStatus::Missing => {
            return Err(format!(
                "{} model is not downloaded yet ({}); download it first",
                model.label,
                model.size_label()
            ))
        }
        ModelStatus::Corrupt { .. } => {
            return Err(format!(
                "{} model file is corrupt (size mismatch); delete and re-download",
                model.label
            ))
        }
    }
    let binary = binary.ok_or_else(|| SHERPA_MISSING.to_string())?;
    for output in [vocals_out, accompaniment_out] {
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
    }
    let samples = read_wav_pcm16(input)?;
    let total_frames = samples.len() / 2;
    if total_frames == 0 {
        return Err(format!("{} contains no audio samples", input.display()));
    }
    let ranges = chunk_ranges(total_frames, chunk_frames, overlap_frames);
    let result = if ranges.len() == 1 {
        progress("0%".to_string());
        run_engine(
            models_dir,
            tier,
            binary,
            input,
            vocals_out,
            accompaniment_out,
            cancel,
        )
    } else {
        separate_chunked(
            models_dir,
            tier,
            binary,
            &samples,
            &ranges,
            overlap_frames,
            vocals_out,
            accompaniment_out,
            cancel,
            &mut progress,
        )
    };
    if let Err(message) = result {
        let _ = std::fs::remove_file(vocals_out);
        let _ = std::fs::remove_file(accompaniment_out);
        return Err(message);
    }
    for output in [vocals_out, accompaniment_out] {
        if !output.is_file() {
            let _ = std::fs::remove_file(vocals_out);
            let _ = std::fs::remove_file(accompaniment_out);
            return Err("separation engine produced no output file".to_string());
        }
    }
    progress("100%".to_string());
    progress("done".to_string());
    Ok(())
}

/// One engine invocation: input WAV -> two stem WAVs.
#[allow(clippy::too_many_arguments)]
fn run_engine(
    models_dir: &Path,
    tier: SeparationTier,
    binary: &Path,
    input: &Path,
    vocals_out: &Path,
    accompaniment_out: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let model = ai_model(tier.model_id()).expect("catalog contains separation model");
    let mut command = sherpa_command(binary);
    match tier {
        SeparationTier::Spleeter => {
            command
                .arg(format!(
                    "--spleeter-vocals={}",
                    ai_model_file_path(models_dir, model, "vocals.fp16.onnx").display()
                ))
                .arg(format!(
                    "--spleeter-accompaniment={}",
                    ai_model_file_path(models_dir, model, "accompaniment.fp16.onnx").display()
                ));
        }
        SeparationTier::Uvr => {
            command.arg(format!(
                "--uvr-model={}",
                ai_model_file_path(models_dir, model, "UVR-MDX-NET-Voc_FT.onnx").display()
            ));
        }
    }
    // ORT intra-op threads: capped so a many-core machine
    // does not multiply the (already large) arena footprint.
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(1);
    command
        .arg(format!("--num-threads={threads}"))
        .arg(format!("--input-wav={}", input.display()))
        .arg(format!("--output-vocals-wav={}", vocals_out.display()))
        .arg(format!(
            "--output-accompaniment-wav={}",
            accompaniment_out.display()
        ));
    run_child_lines(command, cancel, "sherpa-onnx separation", &mut |_| {})
}

/// Chunked separation with 1 s linear crossfades,
/// overlap-added in f32 and written back as PCM16.
#[allow(clippy::too_many_arguments)]
fn separate_chunked(
    models_dir: &Path,
    tier: SeparationTier,
    binary: &Path,
    samples: &[i16],
    ranges: &[(usize, usize)],
    overlap_frames: usize,
    vocals_out: &Path,
    accompaniment_out: &Path,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(String),
) -> Result<(), String> {
    let total_frames = samples.len() / 2;
    let mut vocals = vec![0f32; samples.len()];
    let mut accompaniment = vec![0f32; samples.len()];
    let mut weights = vec![0f32; total_frames];
    let tmp = ChunkTempDir::new()?;
    for (index, &(start, end)) in ranges.iter().enumerate() {
        progress(format!("{}%", index * 100 / ranges.len()));
        let chunk_in = tmp.path("in.wav");
        let chunk_vocals = tmp.path("vocals.wav");
        let chunk_acc = tmp.path("acc.wav");
        write_wav_pcm16(&chunk_in, &samples[start * 2..end * 2])?;
        run_engine(
            models_dir,
            tier,
            binary,
            &chunk_in,
            &chunk_vocals,
            &chunk_acc,
            cancel,
        )?;
        let stem_vocals = read_wav_pcm16(&chunk_vocals)?;
        let stem_acc = read_wav_pcm16(&chunk_acc)?;
        let frames = (end - start)
            .min(stem_vocals.len() / 2)
            .min(stem_acc.len() / 2);
        if frames == 0 {
            return Err("separation engine produced an empty chunk".to_string());
        }
        accumulate(
            &mut vocals,
            &mut weights,
            &stem_vocals,
            start,
            frames,
            index > 0,
            index + 1 < ranges.len(),
            overlap_frames,
        );
        // Weights already accumulated once; the second stem
        // shares them, so accumulate into a scratch weight
        // buffer to keep the fade math identical.
        let mut scratch = vec![0f32; total_frames];
        accumulate(
            &mut accompaniment,
            &mut scratch,
            &stem_acc,
            start,
            frames,
            index > 0,
            index + 1 < ranges.len(),
            overlap_frames,
        );
    }
    write_wav_pcm16(vocals_out, &normalize(&vocals, &weights))?;
    write_wav_pcm16(accompaniment_out, &normalize(&accompaniment, &weights))?;
    Ok(())
}

/// Add one chunk's samples into the output buffer with
/// linear fade-in/out over the overlap regions.
#[allow(clippy::too_many_arguments)]
fn accumulate(
    out: &mut [f32],
    weights: &mut [f32],
    chunk: &[i16],
    start_frame: usize,
    frames: usize,
    fade_in: bool,
    fade_out: bool,
    overlap_frames: usize,
) {
    for frame in 0..frames {
        let mut weight = 1.0f32;
        if fade_in && frame < overlap_frames {
            weight *= frame as f32 / overlap_frames as f32;
        }
        if fade_out && frame + overlap_frames >= frames {
            weight *= (frames - frame) as f32 / overlap_frames as f32;
        }
        weights[start_frame + frame] += weight;
        for channel in 0..2 {
            out[(start_frame + frame) * 2 + channel] += chunk[frame * 2 + channel] as f32 * weight;
        }
    }
}

/// Divide accumulated samples by their weights and clamp
/// back to PCM16.
fn normalize(samples: &[f32], weights: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            let weight = weights[index / 2];
            let value = if weight > 0.0 { sample / weight } else { 0.0 };
            value.round().clamp(-32768.0, 32767.0) as i16
        })
        .collect()
}

/// Split `total_frames` into `[start, end)` chunk ranges
/// of at most `chunk_frames`, consecutive chunks sharing
/// `overlap_frames`. A single range when it fits.
pub(crate) fn chunk_ranges(
    total_frames: usize,
    chunk_frames: usize,
    overlap_frames: usize,
) -> Vec<(usize, usize)> {
    if total_frames <= chunk_frames || chunk_frames <= overlap_frames {
        return vec![(0, total_frames)];
    }
    let hop = chunk_frames - overlap_frames;
    let mut ranges = Vec::new();
    let mut start = 0;
    while start + chunk_frames < total_frames {
        ranges.push((start, start + chunk_frames));
        start += hop;
    }
    ranges.push((start, total_frames));
    ranges
}

/// Read a stereo PCM16 WAV's interleaved samples. Walks
/// RIFF chunks like `wav_info_from_bytes`; anything that
/// is not PCM16 stereo is an explicit error.
pub(crate) fn read_wav_pcm16(path: &Path) -> Result<Vec<i16>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_wav_pcm16(&bytes).ok_or_else(|| {
        format!(
            "{} is not a readable stereo 16-bit PCM WAV file",
            path.display()
        )
    })
}

fn parse_wav_pcm16(bytes: &[u8]) -> Option<Vec<i16>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12usize;
    let mut fmt_ok = false;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().ok()?) as usize;
        let body = offset + 8;
        match chunk_id {
            b"fmt " => {
                if chunk_size < 16 || body + 16 > bytes.len() {
                    return None;
                }
                let format = u16::from_le_bytes(bytes[body..body + 2].try_into().ok()?);
                let channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().ok()?);
                let bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().ok()?);
                // 1 = PCM, 65534 = WAVE_FORMAT_EXTENSIBLE
                // (ffmpeg/sherpa write plain PCM; accept the
                // extensible wrapper too, subformat is PCM
                // for every file our pipeline produces).
                if !(format == 1 || format == 65534) || channels != 2 || bits != 16 {
                    return None;
                }
                fmt_ok = true;
            }
            b"data" => {
                if !fmt_ok {
                    return None;
                }
                let available = bytes.len().saturating_sub(body);
                let len = chunk_size.min(available) & !1;
                let mut samples = Vec::with_capacity(len / 2);
                for pair in bytes[body..body + len].as_chunks::<2>().0 {
                    samples.push(i16::from_le_bytes([pair[0], pair[1]]));
                }
                return Some(samples);
            }
            _ => {}
        }
        offset = body + chunk_size + (chunk_size % 2);
    }
    None
}

/// Write interleaved stereo PCM16 samples as a canonical
/// 44.1 kHz WAV.
pub(crate) fn write_wav_pcm16(path: &Path, samples: &[i16]) -> Result<(), String> {
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&2u16.to_le_bytes()); // stereo
    bytes.extend_from_slice(&SEPARATION_SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SEPARATION_SAMPLE_RATE * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Unique temp directory for chunk files, removed on drop.
struct ChunkTempDir(PathBuf);

impl ChunkTempDir {
    fn new() -> Result<ChunkTempDir, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "strandcut-separate-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(ChunkTempDir(dir))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for ChunkTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{place_ready_ai_model, temp_dir, wav_bytes};

    fn stereo_wav(frames: usize, value: i16) -> Vec<u8> {
        let mut bytes = wav_bytes(SEPARATION_SAMPLE_RATE, 2, 16, frames * 4);
        for index in 0..frames * 2 {
            bytes[44 + index * 2..46 + index * 2].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn tier_ids_models_and_chunks() {
        assert_eq!(SeparationTier::Spleeter.id(), "spleeter");
        assert_eq!(SeparationTier::Uvr.id(), "uvr");
        assert_eq!(
            SeparationTier::parse("spleeter"),
            Some(SeparationTier::Spleeter)
        );
        assert_eq!(SeparationTier::parse("uvr"), Some(SeparationTier::Uvr));
        assert_eq!(SeparationTier::parse("demucs"), None);
        for tier in [SeparationTier::Spleeter, SeparationTier::Uvr] {
            assert!(ai_model(tier.model_id()).is_some(), "{}", tier.id());
        }
        assert!(SeparationTier::Uvr.chunk_secs() < SeparationTier::Spleeter.chunk_secs());
    }

    #[test]
    fn chunk_ranges_plan() {
        assert_eq!(chunk_ranges(100, 100, 10), vec![(0, 100)]);
        assert_eq!(chunk_ranges(50, 100, 10), vec![(0, 50)]);
        // Degenerate chunk <= overlap: single range.
        assert_eq!(chunk_ranges(500, 10, 10), vec![(0, 500)]);
        assert_eq!(
            chunk_ranges(250, 100, 10),
            vec![(0, 100), (90, 190), (180, 250)]
        );
        // Exactly chunk+1: two ranges, tail longer than overlap.
        assert_eq!(chunk_ranges(101, 100, 10), vec![(0, 100), (90, 101)]);
    }

    #[test]
    fn wav_pcm16_roundtrip_and_rejects() {
        let dir = temp_dir("separate-wav");
        let path = dir.join("a.wav");
        write_wav_pcm16(&path, &[0, 1000, -1000, 32767, -32768, 42]).unwrap();
        assert_eq!(
            read_wav_pcm16(&path).unwrap(),
            vec![0, 1000, -1000, 32767, -32768, 42]
        );
        let info = wav_info(&path).unwrap();
        assert_eq!(info.sample_rate, SEPARATION_SAMPLE_RATE);
        assert_eq!(info.channels, 2);
        // Non-WAV, mono, 8-bit, truncated fmt, data-before-fmt.
        std::fs::write(&path, b"not a wav file at all......").unwrap();
        assert!(read_wav_pcm16(&path).is_err());
        std::fs::write(&path, wav_bytes(44_100, 1, 16, 4)).unwrap();
        assert!(read_wav_pcm16(&path).is_err());
        std::fs::write(&path, wav_bytes(44_100, 2, 8, 4)).unwrap();
        assert!(read_wav_pcm16(&path).is_err());
        let mut truncated = stereo_wav(4, 7);
        truncated.truncate(20);
        std::fs::write(&path, &truncated).unwrap();
        assert!(read_wav_pcm16(&path).is_err());
        // Extra odd-sized chunk before data is skipped.
        let mut with_list = Vec::new();
        let base = stereo_wav(2, 9);
        with_list.extend_from_slice(&base[..36]);
        with_list.extend_from_slice(b"LIST");
        with_list.extend_from_slice(&3u32.to_le_bytes());
        with_list.extend_from_slice(b"abc\0");
        with_list.extend_from_slice(&base[36..]);
        std::fs::write(&path, &with_list).unwrap();
        assert_eq!(read_wav_pcm16(&path).unwrap(), vec![9, 9, 9, 9]);
        // Missing file.
        assert!(read_wav_pcm16(&dir.join("nope.wav")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accumulate_crossfade_identity() {
        // Two overlapping identity chunks reconstruct the
        // original exactly after normalization.
        let frames = 100usize;
        let overlap = 10usize;
        let original: Vec<i16> = (0..frames * 2).map(|i| (i as i16) * 10 - 500).collect();
        let mut out = vec![0f32; frames * 2];
        let mut weights = vec![0f32; frames];
        let ranges = chunk_ranges(frames, 60, overlap);
        assert_eq!(ranges, vec![(0, 60), (50, 100)]);
        for (index, &(start, end)) in ranges.iter().enumerate() {
            accumulate(
                &mut out,
                &mut weights,
                &original[start * 2..end * 2],
                start,
                end - start,
                index > 0,
                index + 1 < ranges.len(),
                overlap,
            );
        }
        assert_eq!(normalize(&out, &weights), original);
        // Zero weight normalizes to silence, clamping works.
        assert_eq!(normalize(&[1e9, -1e9], &[0.0]), vec![0, 0]);
        assert_eq!(normalize(&[1e9, -1e9], &[1.0]), vec![32767, -32768]);
    }

    #[test]
    fn validation_errors_are_explicit() {
        let dir = temp_dir("separate-validation");
        let cancel = AtomicBool::new(false);
        let vocals = dir.join("v.wav");
        let acc = dir.join("a.wav");
        // Wrong rate.
        let input = dir.join("in48.wav");
        std::fs::write(&input, wav_bytes(48_000, 2, 16, 400)).unwrap();
        let err = separate_wav_with_binary(
            &dir,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            None,
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("44100 Hz stereo"), "{err}");
        // Mono.
        std::fs::write(&input, wav_bytes(44_100, 1, 16, 400)).unwrap();
        let err = separate_wav_with_binary(
            &dir,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            None,
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("1ch"), "{err}");
        // Missing model (valid input).
        std::fs::write(&input, stereo_wav(100, 5)).unwrap();
        let err = separate_wav_with_binary(
            &dir.join("no-models"),
            SeparationTier::Uvr,
            &input,
            &vocals,
            &acc,
            None,
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("not downloaded"), "{err}");
        assert!(err.contains("67 MB"), "{err}");
        // Corrupt model.
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model("spleeter-2stems-fp16").unwrap());
        crate::test_support::sparse_file(
            &models.join("sherpa-onnx-spleeter-2stems-fp16/vocals.fp16.onnx"),
            10,
        );
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            None,
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("corrupt"), "{err}");
        // Ready model, missing engine.
        place_ready_ai_model(&models, ai_model("spleeter-2stems-fp16").unwrap());
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            None,
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, SHERPA_MISSING);
        // Empty audio.
        std::fs::write(&input, stereo_wav(0, 0)).unwrap();
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            Some(Path::new("/bin/true")),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("no audio samples"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn separate_with_fake_sherpa_both_tiers_and_chunked() {
        use crate::test_support::write_script;
        let dir = temp_dir("separate-fake");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model("spleeter-2stems-fp16").unwrap());
        place_ready_ai_model(&models, ai_model("uvr-mdx-net-voc-ft").unwrap());
        let input = dir.join("in.wav");
        std::fs::write(&input, stereo_wav(250, 1234)).unwrap();
        let cancel = AtomicBool::new(false);
        let args_file = dir.join("args.txt");
        // Fake engine: identity copy input -> both stems.
        let fake = write_script(
            &dir,
            "sherpa-onnx-offline-source-separation",
            &format!(
                "echo \"$@\" >> {}\n\
                 in=''; v=''; a=''\n\
                 for x in \"$@\"; do case \"$x\" in --input-wav=*) in=\"${{x#--input-wav=}}\";; --output-vocals-wav=*) v=\"${{x#--output-vocals-wav=}}\";; --output-accompaniment-wav=*) a=\"${{x#--output-accompaniment-wav=}}\";; esac; done\n\
                 cp \"$in\" \"$v\"; cp \"$in\" \"$a\"",
                args_file.display()
            ),
        );
        // Single pass, Spleeter args.
        let vocals = dir.join("nested/v.wav");
        let acc = dir.join("nested/a.wav");
        let mut progress = Vec::new();
        separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            Some(&fake),
            1000,
            100,
            &cancel,
            |stage| progress.push(stage),
        )
        .unwrap();
        assert_eq!(
            progress,
            vec!["0%".to_string(), "100%".to_string(), "done".to_string()]
        );
        assert_eq!(read_wav_pcm16(&vocals).unwrap().len(), 500);
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("--spleeter-vocals="), "{args}");
        assert!(args.contains("vocals.fp16.onnx"), "{args}");
        assert!(args.contains("--spleeter-accompaniment="), "{args}");
        assert!(args.contains("--num-threads="), "{args}");
        // Chunked UVR: 250 frames, chunk 100, overlap 10 ->
        // 3 engine calls, identity reconstruction.
        std::fs::write(&args_file, "").unwrap();
        let mut progress = Vec::new();
        separate_wav_with_binary(
            &models,
            SeparationTier::Uvr,
            &input,
            &vocals,
            &acc,
            Some(&fake),
            100,
            10,
            &cancel,
            |stage| progress.push(stage),
        )
        .unwrap();
        assert_eq!(
            progress,
            vec![
                "0%".to_string(),
                "33%".to_string(),
                "66%".to_string(),
                "100%".to_string(),
                "done".to_string()
            ]
        );
        let expected = vec![1234i16; 500];
        assert_eq!(read_wav_pcm16(&vocals).unwrap(), expected);
        assert_eq!(read_wav_pcm16(&acc).unwrap(), expected);
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert_eq!(args.matches("--uvr-model=").count(), 3, "{args}");
        assert!(args.contains("UVR-MDX-NET-Voc_FT.onnx"), "{args}");

        // Engine failure removes partial outputs.
        std::fs::write(&vocals, b"partial").unwrap();
        let failing = write_script(&dir, "sep-fail", "echo 'model load failed' >&2; exit 1");
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            Some(&failing),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("sherpa-onnx separation failed"), "{err}");
        assert!(err.contains("model load failed"), "{err}");
        assert!(!vocals.exists());
        assert!(!acc.exists());

        // Engine produces no file.
        let silent = write_script(&dir, "sep-silent", "exit 0");
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            Some(&silent),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("produced no output"), "{err}");

        // Cancel kills a hung engine.
        let slow = write_script(&dir, "sep-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Uvr,
            &input,
            &vocals,
            &acc,
            Some(&slow),
            1000,
            100,
            &cancelled,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "sherpa-onnx separation cancelled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn separate_output_parent_blocker() {
        let dir = temp_dir("separate-blocker");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model("uvr-mdx-net-voc-ft").unwrap());
        let input = dir.join("in.wav");
        std::fs::write(&input, stereo_wav(100, 5)).unwrap();
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let cancel = AtomicBool::new(false);
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Uvr,
            &input,
            &blocker.join("v.wav"),
            &dir.join("a.wav"),
            Some(Path::new("/bin/true")),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cannot create"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn separate_engine_error_and_cleanup_paths() {
        use crate::test_support::write_script;
        let dir = temp_dir("separate-engine-errors");
        let models = dir.join("models");
        place_ready_ai_model(&models, ai_model("spleeter-2stems-fp16").unwrap());
        place_ready_ai_model(&models, ai_model("uvr-mdx-net-voc-ft").unwrap());
        let input = dir.join("in.wav");
        std::fs::write(&input, stereo_wav(250, 1234)).unwrap();
        let vocals = dir.join("v.wav");
        let acc = dir.join("a.wav");
        let cancel = AtomicBool::new(false);
        // Engine succeeds but writes no output files.
        let silent = write_script(&dir, "sherpa-noop", "exit 0");
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            Some(&silent),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("no output file"), "{err}");
        // Engine fails on the single-pass path.
        let failing = write_script(&dir, "sherpa-fail", "echo 'model load failed' >&2; exit 1");
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &input,
            &vocals,
            &acc,
            Some(&failing),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("model load failed"), "{err}");
        assert!(!vocals.exists() && !acc.exists());
        // Engine fails on the first chunk of a chunked run.
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Uvr,
            &input,
            &vocals,
            &acc,
            Some(&failing),
            100,
            10,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("model load failed"), "{err}");
        // Engine produces zero-frame stems for a chunk.
        // Use a valid 0-frame WAV so read_wav_pcm16 succeeds
        // and the explicit empty-chunk check is reached.
        let empty_wav = dir.join("empty.wav");
        std::fs::write(&empty_wav, stereo_wav(0, 0)).unwrap();
        let empty = write_script(
            &dir,
            "sherpa-empty",
            &format!(
                "for x in \"$@\"; do case \"$x\" in --output-*wav=*) cp {} \"${{x#*=}}\";; esac; done",
                empty_wav.display()
            ),
        );
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Uvr,
            &input,
            &vocals,
            &acc,
            Some(&empty),
            100,
            10,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("empty chunk"), "{err}");
        // Empty WAV input is rejected explicitly.
        let err = separate_wav_with_binary(
            &models,
            SeparationTier::Spleeter,
            &empty_wav,
            &vocals,
            &acc,
            Some(&silent),
            1000,
            100,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("no audio samples"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
