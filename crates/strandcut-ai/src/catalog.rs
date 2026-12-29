//! AI model catalog: the single source of truth for what can
//! be downloaded, from where, and how it is verified.
//!
//! Speech recognition uses whisper.cpp (MIT) with OpenAI
//! Whisper weights (MIT) converted to ggml format by the
//! whisper.cpp project. Model files are NEVER bundled with
//! Strandcut and never committed to the repository: the user
//! confirms a download, the file lands in the per-user data
//! directory, and its SHA-256 must match the value pinned
//! here before it is used.
//!
//! Pinned sizes/hashes come from the official model host
//! (Hugging Face `ggerganov/whisper.cpp`, the repository the
//! whisper.cpp README and `models/download-ggml-model.sh`
//! point at), read from its file listing API
//! (`/api/models/ggerganov/whisper.cpp/tree/main`, LFS object
//! ids are SHA-256) on 2026-12-27. See docs/ai.md for the
//! engine/model license review behind this choice.
//!
//! Quantized (q5) variants are offered instead of f16: near
//! identical accuracy for captions at roughly a third of the
//! download size, which matters for a first-run download.

/// A downloadable speech-recognition model tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechModel {
    /// Stable id used in CLI flags and preferences.
    pub id: &'static str,
    /// Display name (language-neutral part).
    pub label: &'static str,
    /// File name inside the models directory.
    pub file_name: &'static str,
    /// Official download URL.
    pub url: &'static str,
    /// Exact byte size of the official file.
    pub size_bytes: u64,
    /// SHA-256 of the official file (hex, lowercase).
    pub sha256: &'static str,
    /// Approximate parameter count, for the picker hint.
    pub params: &'static str,
}

const HF_BASE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

pub const SPEECH_MODELS: [SpeechModel; 4] = [
    SpeechModel {
        id: "tiny",
        label: "Tiny",
        file_name: "ggml-tiny-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny-q5_1.bin",
        size_bytes: 32_152_673,
        sha256: "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7",
        params: "39M",
    },
    SpeechModel {
        id: "base",
        label: "Base",
        file_name: "ggml-base-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
        size_bytes: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        params: "74M",
    },
    SpeechModel {
        id: "small",
        label: "Small",
        file_name: "ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        size_bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        params: "244M",
    },
    SpeechModel {
        id: "large-v3-turbo",
        label: "Large v3 Turbo",
        file_name: "ggml-large-v3-turbo-q5_0.bin",
        url:
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        size_bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        params: "809M",
    },
];

/// Default tier preselected in the GUI/CLI: Base balances the
/// first download against usable accuracy; Small is the
/// recommended tier for Chinese (see docs/ai.md).
pub const DEFAULT_MODEL_ID: &str = "base";

pub fn speech_model(id: &str) -> Option<&'static SpeechModel> {
    SPEECH_MODELS.iter().find(|model| model.id == id)
}

/// One file of a multi-file AI model (TTS voices, lexicons,
/// rule FSTs, ...). Same pinning rules as speech models:
/// official source only, exact size + SHA-256 verified after
/// download, never bundled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    /// Path relative to the models directory; may contain a
    /// subdirectory (e.g. `kokoro-int8-multi-lang-v1_1/...`)
    /// so a model's files stay grouped and deletable as one.
    pub file_name: &'static str,
    /// Official download URL.
    pub url: &'static str,
    /// Exact byte size of the official file.
    pub size_bytes: u64,
    /// SHA-256 of the official file (hex, lowercase).
    pub sha256: &'static str,
}

/// A downloadable multi-file model for the TTS / denoise /
/// background-removal pipelines. Speech keeps its own
/// [`SpeechModel`] tiers above; everything else is an
/// `AiModel` made of one or more [`ModelFile`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiModel {
    /// Stable id used in CLI flags and preferences.
    pub id: &'static str,
    /// Display name (language-neutral part).
    pub label: &'static str,
    /// Files that must all be present for the model to run.
    pub files: &'static [ModelFile],
}

impl AiModel {
    /// Total download size across all files.
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|file| file.size_bytes).sum()
    }

    /// Human size for download confirmation ("175 MB";
    /// sub-megabyte models would read "0 MB", so small
    /// totals fall back to KB).
    pub fn size_label(&self) -> String {
        let total = self.total_size();
        if total >= 1_000_000 {
            format!("{:.0} MB", total as f64 / 1_000_000.0)
        } else {
            format!("{:.0} KB", total as f64 / 1_000.0)
        }
    }
}

#[cfg(test)]
const KOKORO_BASE: &str =
    "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main";
#[cfg(test)]
const KOKORO_DIR: &str = "kokoro-int8-multi-lang-v1_1";

/// Kokoro int8 multi-language v1.1 (Apache-2.0 weights;
/// sherpa-onnx packaging by the k2-fsa project). Only the
/// files the zh/en pipeline needs are pinned: the GB-English
/// lexicon and espeak data from the full archive are not
/// downloaded. Sizes/hashes pinned 2026-12-27 from the
/// official archive contents.
const KOKORO_FILES: &[ModelFile] = &[
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/model.int8.onnx",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/model.int8.onnx",
        size_bytes: 114_261_456,
        sha256: "6fecfd4acbca77f759df4236dfd67b029942147cc04c033999e794d950cad467",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/voices.bin",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/voices.bin",
        size_bytes: 53_790_720,
        sha256: "e64a5a581d8c2a350d848f51c3121657cd83aa07ed6109172177345874a7244c",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/tokens.txt",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/tokens.txt",
        size_bytes: 1_111,
        sha256: "931ab2df2400cd65d580a22402024c2347ced8ae9ea300e545144b1aacc48e14",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/lexicon-us-en.txt",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/lexicon-us-en.txt",
        size_bytes: 5_956_885,
        sha256: "7daaab53a181be9885b853a8582bf1838186317e5dadacbcef9c426d6fa0da14",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/lexicon-zh.txt",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/lexicon-zh.txt",
        size_bytes: 2_122_145,
        sha256: "b8a5355d282c26b2e6b739c79dcf9a899f92abd7af3361f4039684b384da9486",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/date-zh.fst",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/date-zh.fst",
        size_bytes: 59_154,
        sha256: "eb8aa079ae3cb81d8f4404992f39d61a0cb990947512b5b8d1e54d1f6980e718",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/number-zh.fst",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/number-zh.fst",
        size_bytes: 64_482,
        sha256: "743f402181fcfebf76cc2f0546b71fa26476e626fbe4e460fb7b4c3a7a8bd5bd",
    },
    ModelFile {
        file_name: "kokoro-int8-multi-lang-v1_1/phone-zh.fst",
        url: "https://huggingface.co/csukuangfj/kokoro-int8-multi-lang-v1_1/resolve/main/phone-zh.fst",
        size_bytes: 88_630,
        sha256: "1ac2b6fa56b1442320c4de7db08353bab8963a2b57f365eebcdd3a2d3562f8d7",
    },
];

/// DPDFNet 48 kHz speech enhancement (Ceva-IP; sherpa-onnx
/// `speech-enhancement-models` release asset). One file.
const DPDFNET_FILES: &[ModelFile] = &[ModelFile {
    file_name: "dpdfnet2_48khz_hr.onnx",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speech-enhancement-models/dpdfnet2_48khz_hr.onnx",
    size_bytes: 10_596_848,
    sha256: "0b399f8a58dc4d70d8cd97541f5c39869406145193b957d00a03b66070944928",
}];

/// MODNet portrait matting, int8-quantized ONNX conversion
/// hosted by Xenova (Transformers.js) of the Apache-2.0
/// MODNet weights. One file.
const MODNET_FILES: &[ModelFile] = &[ModelFile {
    file_name: "modnet_quantized.onnx",
    url: "https://huggingface.co/Xenova/modnet/resolve/main/onnx/model_quantized.onnx",
    size_bytes: 6_632_188,
    sha256: "92e49898c3e05a6d7a944fc67a8cb87c4aad754ffb6ebd949528c7d1105fee3a",
}];

/// Real-ESRGAN general-x4v3 (SRVGGNetCompact, 4x)
/// super-resolution, ONNX export of the BSD-3-Clause
/// xinntao/Real-ESRGAN weights. The upstream project
/// publishes only PyTorch checkpoints; this single-file
/// dynamic-shape ONNX conversion is re-hosted by
/// Heliosoph on Hugging Face with the upstream BSD
/// license and IO spec documented (input `input`
/// [1,3,H,W] f32 RGB in [0,1], output 4x). Same
/// third-party-conversion pattern as the Xenova MODNet
/// export above; size + SHA-256 pinned 2026-12-28 from
/// the host's file listing (LFS object id) and verified
/// against a real download.
const REALESRGAN_FILES: &[ModelFile] = &[ModelFile {
    file_name: "realesr-general-x4v3.onnx",
    url: "https://huggingface.co/Heliosoph/realesrgan-onnx/resolve/main/realesr-general-x4v3.onnx",
    size_bytes: 4_871_181,
    sha256: "09b757accd747d7e423c1d352b3e8f23e77cc5742d04bae958d4eb8082b76fa4",
}];

/// Spleeter 2stems fp16 (Deezer; code MIT, weights MIT per
/// the JOSS paper), sherpa-onnx conversion hosted file by
/// file in the k2-fsa project's Hugging Face repo
/// (`csukuangfj/sherpa-onnx-spleeter-2stems-fp16`) so the
/// downloader needs no archive unpacking. Sizes/hashes
/// pinned 2026-12-29 from the repo file listing (LFS object
/// ids) and verified against a real download + separation
/// run (26 s Chinese song, RTF 0.058 single-thread).
const SPLEETER_FILES: &[ModelFile] = &[
    ModelFile {
        file_name: "sherpa-onnx-spleeter-2stems-fp16/vocals.fp16.onnx",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-spleeter-2stems-fp16/resolve/main/vocals.fp16.onnx",
        size_bytes: 19_681_017,
        sha256: "24cef84aedcd1fe87c0b743ef3370ad34dc1fabf6c9014d6128a75a538c7b668",
    },
    ModelFile {
        file_name: "sherpa-onnx-spleeter-2stems-fp16/accompaniment.fp16.onnx",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-spleeter-2stems-fp16/resolve/main/accompaniment.fp16.onnx",
        size_bytes: 19_681_024,
        sha256: "d14cea55793cc531a5875f5f4da08207d1c5ab9292e8e0099a104eecb014fcc0",
    },
];

/// UVR-MDX-NET-Voc_FT (Ultimate Vocal Remover team,
/// Anjok07/aufr33; UVR README declares MIT), the
/// high-quality separation tier. Single native ONNX file
/// from the sherpa-onnx `source-separation-models` release
/// (same official host pattern as DPDFNet). Note the
/// sherpa asset differs slightly from the TRvlvr
/// `all_public_uvr_models` original (66,762,795 vs
/// 66,762,490 bytes); the pinned size/hash are the sherpa
/// asset's, verified against a real download + run
/// 2026-12-29 (RTF ~1.15 single-thread, ~2.5 GB peak RSS
/// for 10 s — the pipeline chunks long audio, see
/// separate.rs).
const UVR_FILES: &[ModelFile] = &[ModelFile {
    file_name: "UVR-MDX-NET-Voc_FT.onnx",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/source-separation-models/UVR-MDX-NET-Voc_FT.onnx",
    size_bytes: 66_762_795,
    sha256: "e411182ce2c53541fefdcc99a8f46f2fe03978eb22038b9497c1d9d95a00fad4",
}];

pub const AI_MODELS: [AiModel; 6] = [
    AiModel {
        id: "kokoro-int8-multi-lang-v1_1",
        label: "Kokoro TTS (zh/en)",
        files: KOKORO_FILES,
    },
    AiModel {
        id: "dpdfnet-48k",
        label: "DPDFNet denoise (48 kHz)",
        files: DPDFNET_FILES,
    },
    AiModel {
        id: "modnet",
        label: "MODNet background removal",
        files: MODNET_FILES,
    },
    AiModel {
        id: "realesr-general-x4v3",
        label: "Real-ESRGAN upscale (4x)",
        files: REALESRGAN_FILES,
    },
    AiModel {
        id: "spleeter-2stems-fp16",
        label: "Spleeter separation (fast)",
        files: SPLEETER_FILES,
    },
    AiModel {
        id: "uvr-mdx-net-voc-ft",
        label: "UVR MDX-Net separation (high quality)",
        files: UVR_FILES,
    },
];

pub fn ai_model(id: &str) -> Option<&'static AiModel> {
    AI_MODELS.iter().find(|model| model.id == id)
}

impl SpeechModel {
    /// Human size for download confirmation ("57 MB").
    pub fn size_label(&self) -> String {
        format!("{:.0} MB", self.size_bytes as f64 / 1_000_000.0)
    }

    pub fn url_is_official(&self) -> bool {
        self.url.starts_with(HF_BASE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_pinned_and_official() {
        assert!(speech_model(DEFAULT_MODEL_ID).is_some());
        for model in &SPEECH_MODELS {
            assert!(model.url_is_official(), "{}", model.id);
            assert!(model.url.ends_with(model.file_name), "{}", model.id);
            assert_eq!(model.sha256.len(), 64, "{}", model.id);
            assert!(
                model
                    .sha256
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "{}",
                model.id
            );
            assert!(model.size_bytes > 1_000_000, "{}", model.id);
        }
        // Tiers strictly grow so the picker order makes sense.
        for pair in SPEECH_MODELS.windows(2) {
            assert!(pair[0].size_bytes < pair[1].size_bytes);
        }
        assert_eq!(speech_model("base").unwrap().size_label(), "60 MB");
        assert!(speech_model("nope").is_none());
    }

    #[test]
    fn ai_models_are_pinned_and_official() {
        // Official hosts only: the sherpa-onnx/Kokoro/MODNet
        // publishers' own Hugging Face repos and the
        // k2-fsa GitHub release. No mirrors, no bundling.
        const OFFICIAL_PREFIXES: [&str; 6] = [
            KOKORO_BASE,
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/speech-enhancement-models/",
            "https://huggingface.co/Xenova/modnet/resolve/main/",
            "https://huggingface.co/Heliosoph/realesrgan-onnx/resolve/main/",
            "https://huggingface.co/csukuangfj/sherpa-onnx-spleeter-2stems-fp16/resolve/main/",
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/source-separation-models/",
        ];
        assert_eq!(AI_MODELS.len(), 6);
        for model in &AI_MODELS {
            assert!(!model.files.is_empty(), "{}", model.id);
            assert!(model.total_size() > 1_000_000, "{}", model.id);
            for file in model.files {
                assert!(
                    OFFICIAL_PREFIXES.iter().any(|p| file.url.starts_with(p)),
                    "{} {}",
                    model.id,
                    file.url
                );
                assert_eq!(file.sha256.len(), 64, "{}", file.file_name);
                assert!(
                    file.sha256
                        .chars()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                    "{}",
                    file.file_name
                );
                assert!(file.size_bytes > 0, "{}", file.file_name);
                // Relative paths only: a model file must
                // never escape the models directory.
                assert!(!file.file_name.starts_with('/'), "{}", file.file_name);
                assert!(!file.file_name.contains(".."), "{}", file.file_name);
            }
        }
        // Kokoro files group under their own subdirectory
        // and the URL basename matches the stored basename.
        let kokoro = ai_model("kokoro-int8-multi-lang-v1_1").unwrap();
        assert_eq!(kokoro.files.len(), 8);
        for file in kokoro.files {
            assert!(file.file_name.starts_with(KOKORO_DIR), "{}", file.file_name);
            let base = file.file_name.rsplit('/').next().unwrap();
            assert!(file.url.ends_with(base), "{}", file.url);
        }
        assert_eq!(kokoro.total_size(), 176_344_583);
        assert_eq!(kokoro.size_label(), "176 MB");
        assert_eq!(ai_model("dpdfnet-48k").unwrap().size_label(), "11 MB");
        assert_eq!(ai_model("modnet").unwrap().size_label(), "7 MB");
        assert_eq!(
            ai_model("realesr-general-x4v3").unwrap().size_label(),
            "5 MB"
        );
        // Separation tiers: Spleeter two grouped files,
        // UVR one file; fast tier is the smaller download.
        let spleeter = ai_model("spleeter-2stems-fp16").unwrap();
        assert_eq!(spleeter.files.len(), 2);
        assert_eq!(spleeter.total_size(), 39_362_041);
        assert_eq!(spleeter.size_label(), "39 MB");
        for file in spleeter.files {
            assert!(
                file.file_name
                    .starts_with("sherpa-onnx-spleeter-2stems-fp16/"),
                "{}",
                file.file_name
            );
            let base = file.file_name.rsplit('/').next().unwrap();
            assert!(file.url.ends_with(base), "{}", file.url);
        }
        let uvr = ai_model("uvr-mdx-net-voc-ft").unwrap();
        assert_eq!(uvr.files.len(), 1);
        assert_eq!(uvr.total_size(), 66_762_795);
        assert_eq!(uvr.size_label(), "67 MB");
        assert!(spleeter.total_size() < uvr.total_size());
        assert!(ai_model("nope").is_none());
    }

    #[test]
    fn size_labels_small_and_lookups() {
        // Sub-megabyte totals read as KB, not "0 MB".
        let small = AiModel {
            id: "small",
            label: "Small",
            files: &[ModelFile {
                file_name: "a.bin",
                url: "https://example.invalid/a.bin",
                size_bytes: 12_345,
                sha256: "",
            }],
        };
        assert_eq!(small.total_size(), 12_345);
        assert_eq!(small.size_label(), "12 KB");
        let empty = AiModel {
            id: "empty",
            label: "Empty",
            files: &[],
        };
        assert_eq!(empty.total_size(), 0);
        assert_eq!(empty.size_label(), "0 KB");
        // Every catalog id resolves; labels are present.
        for id in [
            "kokoro-int8-multi-lang-v1_1",
            "dpdfnet-48k",
            "modnet",
            "realesr-general-x4v3",
            "spleeter-2stems-fp16",
            "uvr-mdx-net-voc-ft",
        ] {
            let model = ai_model(id).unwrap();
            assert_eq!(model.id, id);
            assert!(!model.label.is_empty());
        }
        for id in ["tiny", "base", "small", "large-v3-turbo"] {
            assert_eq!(speech_model(id).unwrap().id, id);
        }
        assert_eq!(speech_model("tiny").unwrap().size_label(), "32 MB");
        assert!(!SpeechModel {
            id: "x",
            label: "X",
            file_name: "x.bin",
            url: "https://mirror.example/x.bin",
            size_bytes: 1,
            sha256: "",
            params: "0",
        }
        .url_is_official());
    }
}
