//! Model storage and download management, shared by every
//! local-AI feature (speech today; TTS/denoise/background
//! removal later — see docs/ai.md). Models live in the
//! per-user data directory, never in the repository or the
//! install bundle, and are only fetched after explicit user
//! confirmation (the GUI panel / CLI `--download` flag).
//!
//! Download state machine: `Missing -> Downloading(.part) ->
//! Verifying(SHA-256) -> Ready`, with any failure or cancel
//! deleting the `.part` file and returning to `Missing`.
//! A file whose size does not match the catalog is treated
//! as corrupt, never handed to an engine.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::catalog::{AiModel, SpeechModel};
use crate::sha256::Sha256;

/// Per-user data directory (mirrors the app autosave rules):
/// Windows `%APPDATA%\Strandcut`, macOS
/// `~/Library/Application Support/Strandcut`, Linux
/// `$XDG_DATA_HOME/strandcut` or `~/.local/share/strandcut`.
/// Pure over the environment values passed in.
pub fn user_data_dir_from(
    os: &str,
    appdata: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    match os {
        "windows" => appdata
            .filter(|s| !s.is_empty())
            .map(|appdata| PathBuf::from(appdata).join("Strandcut")),
        "macos" => home
            .filter(|s| !s.is_empty())
            .map(|home| PathBuf::from(home).join("Library/Application Support/Strandcut")),
        _ => {
            if let Some(xdg) = xdg_data_home.filter(|s| !s.is_empty()) {
                Some(PathBuf::from(xdg).join("strandcut"))
            } else {
                home.filter(|s| !s.is_empty())
                    .map(|home| PathBuf::from(home).join(".local/share/strandcut"))
            }
        }
    }
}

/// Directory downloaded models live in.
/// `STRANDCUT_MODELS_DIR` overrides (tests, portable installs).
pub fn models_dir() -> Option<PathBuf> {
    let override_dir = strandcut_core::diag::env_var("STRANDCUT_MODELS_DIR");
    if override_dir.as_deref().is_some_and(|d| !d.is_empty()) {
        return models_dir_from(override_dir.as_deref(), "", None, None, None);
    }
    // Rename policy: if only the pre-rename (Scrubline) data dir
    // exists, keep using it so downloaded models stay valid.
    let home = std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok());
    user_data_dir_from(
        std::env::consts::OS,
        std::env::var("APPDATA").ok().as_deref(),
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        home.as_deref(),
    )
    .map(strandcut_core::diag::prefer_existing_user_dir)
    .map(|data| data.join("models"))
}

/// [`models_dir`] over injected environment values.
pub fn models_dir_from(
    override_dir: Option<&str>,
    os: &str,
    appdata: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let data = user_data_dir_from(os, appdata, xdg_data_home, home)?;
    Some(data.join("models"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelStatus {
    /// Not downloaded (or a leftover `.part` only).
    Missing,
    /// Present with the exact catalog size. The SHA-256 was
    /// verified when the download completed.
    Ready,
    /// Present but wrong size: interrupted copy, disk issue,
    /// or tampering. Must be re-downloaded, never used.
    Corrupt { actual_bytes: u64 },
}

pub fn model_path(dir: &Path, model: &SpeechModel) -> PathBuf {
    dir.join(model.file_name)
}

pub fn model_status(dir: &Path, model: &SpeechModel) -> ModelStatus {
    match std::fs::metadata(model_path(dir, model)) {
        Ok(meta) if meta.len() == model.size_bytes => ModelStatus::Ready,
        Ok(meta) => ModelStatus::Corrupt {
            actual_bytes: meta.len(),
        },
        Err(_) => ModelStatus::Missing,
    }
}

/// Full SHA-256 re-verification of a downloaded model
/// (streaming; used after download and available for a
/// "verify" action). Returns the actual hex digest.
pub fn verify_model_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize_hex())
}

/// Delete a downloaded model (and any partial). Missing is
/// fine; other IO errors are reported.
pub fn delete_model(dir: &Path, model: &SpeechModel) -> Result<(), String> {
    for path in [model_path(dir, model), part_path(dir, model)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot delete {}: {e}", path.display())),
        }
    }
    Ok(())
}

fn part_path(dir: &Path, model: &SpeechModel) -> PathBuf {
    dir.join(format!("{}.part", model.file_name))
}

/// `<target>.part` next to the final file, so the rename
/// into place is atomic on the same filesystem.
fn part_path_for(target: &Path) -> PathBuf {
    let mut name = target
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".part");
    target.with_file_name(name)
}

/// On-disk path of one file of a multi-file model.
/// `file_name` may be the catalog relative path
/// (`kokoro-int8-multi-lang-v1_1/model.int8.onnx`) or just
/// the basename (`model.int8.onnx`), which is resolved
/// against the model's file list.
pub fn ai_model_file_path(dir: &Path, model: &AiModel, file_name: &str) -> PathBuf {
    if let Some(file) = model.files.iter().find(|file| {
        file.file_name == file_name || file.file_name.rsplit('/').next() == Some(file_name)
    }) {
        return dir.join(file.file_name);
    }
    dir.join(file_name)
}

/// Status of a multi-file model: `Ready` only when every
/// file is present with its exact catalog size. Any
/// present-but-wrong-size file makes the model `Corrupt`
/// (reported with that file's actual size) even if other
/// files are still missing — corruption is the stronger
/// signal; otherwise any missing file is `Missing`.
pub fn ai_model_status(dir: &Path, model: &AiModel) -> ModelStatus {
    let mut missing = false;
    for file in model.files {
        match std::fs::metadata(dir.join(file.file_name)) {
            Ok(meta) if meta.len() == file.size_bytes => {}
            Ok(meta) => {
                return ModelStatus::Corrupt {
                    actual_bytes: meta.len(),
                }
            }
            Err(_) => missing = true,
        }
    }
    if missing {
        ModelStatus::Missing
    } else {
        ModelStatus::Ready
    }
}

/// Delete every file of a multi-file model (and partials),
/// plus its subdirectory when that leaves it empty.
/// Missing files are fine; other IO errors are reported.
pub fn delete_ai_model(dir: &Path, model: &AiModel) -> Result<(), String> {
    for file in model.files {
        let target = dir.join(file.file_name);
        for path in [target.clone(), part_path_for(&target)] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot delete {}: {e}", path.display())),
            }
        }
        if let Some(parent) = target.parent() {
            if parent != dir {
                // Best effort: only succeeds when empty.
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
    Ok(())
}

/// Download progress callback payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadPhase {
    Downloading { received: u64, total: u64 },
    Verifying,
}

/// Download `model` into `dir` with progress + cancel.
///
/// Writes `<file>.part`, verifies size and SHA-256 against
/// the catalog, then atomically renames into place. Any
/// failure (network, cancel, hash mismatch) removes the
/// partial file and returns an explicit error — offline use
/// fails loudly, never silently.
pub fn download_model(
    dir: &Path,
    model: &SpeechModel,
    cancel: &AtomicBool,
    mut progress: impl FnMut(DownloadPhase),
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create models dir {}: {e}", dir.display()))?;
    let target = model_path(dir, model);
    download_verified_file(
        &target,
        model.file_name,
        model.url,
        model.size_bytes,
        model.sha256,
        cancel,
        &mut progress,
        0,
        model.size_bytes,
    )?;
    Ok(target)
}

/// Download every file of a multi-file model into `dir`.
///
/// Files already present with the exact catalog size are
/// skipped (their bytes still count toward progress), so
/// re-running after an interruption only fetches what is
/// missing or corrupt. Progress is reported against the
/// model's total byte size; `Verifying` fires once per
/// file before its SHA-256 check. Any failure or cancel
/// removes that file's `.part` and stops — files already
/// completed stay, and the model simply remains `Missing`
/// until a later run finishes it.
pub fn download_ai_model(
    dir: &Path,
    model: &AiModel,
    cancel: &AtomicBool,
    mut progress: impl FnMut(DownloadPhase),
) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create models dir {}: {e}", dir.display()))?;
    let total = model.total_size();
    let mut received_base: u64 = 0;
    for file in model.files {
        let target = dir.join(file.file_name);
        let ready = std::fs::metadata(&target)
            .map(|meta| meta.len() == file.size_bytes)
            .unwrap_or(false);
        if ready {
            received_base += file.size_bytes;
            progress(DownloadPhase::Downloading {
                received: received_base,
                total,
            });
            continue;
        }
        download_verified_file(
            &target,
            file.file_name,
            file.url,
            file.size_bytes,
            file.sha256,
            cancel,
            &mut progress,
            received_base,
            total,
        )?;
        received_base += file.size_bytes;
    }
    Ok(())
}

/// Shared download core for speech and multi-file models:
/// stream `url` to `<target>.part`, verify size + SHA-256
/// against the catalog pin, atomically rename into place.
/// `received_base`/`total` let multi-file progress span
/// the whole model instead of one file.
#[allow(clippy::too_many_arguments)]
fn download_verified_file(
    target: &Path,
    display_name: &str,
    url: &str,
    size_bytes: u64,
    sha256: &str,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(DownloadPhase),
    received_base: u64,
    total: u64,
) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create models dir {}: {e}", parent.display()))?;
    }
    let part = part_path_for(target);
    let result = download_to_part(
        &part,
        display_name,
        url,
        size_bytes,
        cancel,
        progress,
        received_base,
        total,
    )
    .and_then(|()| {
        progress(DownloadPhase::Verifying);
        let digest = verify_model_file(&part)?;
        if digest != sha256 {
            return Err(format!(
                "downloaded {display_name} failed SHA-256 verification \
                 (expected {sha256}, got {digest}); the partial file was deleted"
            ));
        }
        std::fs::rename(&part, target)
            .map_err(|e| format!("cannot move model into place {}: {e}", target.display()))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn download_to_part(
    part: &Path,
    display_name: &str,
    url: &str,
    size_bytes: u64,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(DownloadPhase),
    received_base: u64,
    total: u64,
) -> Result<(), String> {
    // Platform verifier (OS certificate store) instead of
    // bundled webpki roots: corporate/egress proxies with a
    // locally installed CA keep working, as with browsers.
    // Proxy settings come from the environment when present.
    let agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .proxy(ureq::Proxy::try_from_env())
        .build()
        .new_agent();
    let mut response = agent
        .get(url)
        .call()
        .map_err(|e| format!("model download failed (offline?): {e}"))?;
    let mut reader = response.body_mut().with_config().limit(u64::MAX).reader();
    let mut file = std::fs::File::create(part)
        .map_err(|e| format!("cannot create {}: {e}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("model download cancelled".to_string());
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|e| format!("model download interrupted: {e}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        hasher.update(&buffer[..read]);
        received += read as u64;
        if received > size_bytes {
            return Err(format!(
                "downloaded more than the catalog size for {} ({} > {} bytes); aborting",
                display_name, received, size_bytes
            ));
        }
        progress(DownloadPhase::Downloading {
            received: received_base + received,
            total,
        });
    }
    file.flush()
        .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    drop(file);
    if received != size_bytes {
        return Err(format!(
            "model download incomplete: got {received} of {} bytes",
            size_bytes
        ));
    }
    // Hash was computed while streaming; download_model
    // re-verifies from disk before renaming so a short write
    // cannot slip through.
    let _ = hasher.finalize_hex();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::speech_model;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("strandcut-ai-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn data_dir_per_os() {
        assert_eq!(
            user_data_dir_from("windows", Some(r"C:\Users\a\AppData\Roaming"), None, None),
            Some(PathBuf::from(r"C:\Users\a\AppData\Roaming").join("Strandcut"))
        );
        assert_eq!(
            user_data_dir_from("linux", None, Some("/xdg/data"), Some("/home/a")),
            Some(PathBuf::from("/xdg/data/strandcut"))
        );
        assert_eq!(
            user_data_dir_from("linux", None, None, Some("/home/a")),
            Some(PathBuf::from("/home/a/.local/share/strandcut"))
        );
        assert_eq!(user_data_dir_from("linux", None, None, None), None);
    }

    #[test]
    fn status_missing_ready_corrupt_and_delete() {
        let dir = temp_dir("status");
        let model = speech_model("tiny").unwrap();
        assert_eq!(model_status(&dir, model), ModelStatus::Missing);
        // Wrong size = corrupt, never Ready.
        std::fs::write(model_path(&dir, model), b"short").unwrap();
        assert_eq!(
            model_status(&dir, model),
            ModelStatus::Corrupt { actual_bytes: 5 }
        );
        // Exact size = Ready (hash verified at download time).
        let file = std::fs::File::create(model_path(&dir, model)).unwrap();
        file.set_len(model.size_bytes).unwrap();
        drop(file);
        assert_eq!(model_status(&dir, model), ModelStatus::Ready);
        delete_model(&dir, model).unwrap();
        assert_eq!(model_status(&dir, model), ModelStatus::Missing);
        // Deleting again is fine.
        delete_model(&dir, model).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_file_hashes_content() {
        let dir = temp_dir("verify");
        let path = dir.join("blob.bin");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            verify_model_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(verify_model_file(&dir.join("nope.bin")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn place_ready_file(dir: &Path, file: &crate::catalog::ModelFile) {
        let path = dir.join(file.file_name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let handle = std::fs::File::create(&path).unwrap();
        handle.set_len(file.size_bytes).unwrap();
    }

    #[test]
    fn ai_model_status_missing_corrupt_ready_and_delete() {
        use crate::catalog::ai_model;
        let dir = temp_dir("ai-status");
        let model = ai_model("kokoro-int8-multi-lang-v1_1").unwrap();
        assert_eq!(ai_model_status(&dir, model), ModelStatus::Missing);
        // Basename resolves into the model subdirectory.
        assert_eq!(
            ai_model_file_path(&dir, model, "model.int8.onnx"),
            dir.join("kokoro-int8-multi-lang-v1_1/model.int8.onnx")
        );
        // One wrong-size file = Corrupt, even with the rest
        // still missing.
        let sub = dir.join("kokoro-int8-multi-lang-v1_1");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("tokens.txt"), b"short").unwrap();
        assert_eq!(
            ai_model_status(&dir, model),
            ModelStatus::Corrupt { actual_bytes: 5 }
        );
        // All files exact size = Ready.
        for file in model.files {
            place_ready_file(&dir, file);
        }
        assert_eq!(ai_model_status(&dir, model), ModelStatus::Ready);
        delete_ai_model(&dir, model).unwrap();
        assert_eq!(ai_model_status(&dir, model), ModelStatus::Missing);
        assert!(!sub.exists(), "empty model subdir removed");
        delete_ai_model(&dir, model).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ai_download_skips_ready_files_and_cancel_keeps_them() {
        use crate::catalog::ai_model;
        let dir = temp_dir("ai-download");
        let model = ai_model("kokoro-int8-multi-lang-v1_1").unwrap();
        // Everything ready: download is a no-op that never
        // touches the network and reports full progress.
        for file in model.files {
            place_ready_file(&dir, file);
        }
        let cancel = AtomicBool::new(false);
        let mut last = None;
        download_ai_model(&dir, model, &cancel, |phase| last = Some(phase)).unwrap();
        assert_eq!(
            last,
            Some(DownloadPhase::Downloading {
                received: model.total_size(),
                total: model.total_size(),
            })
        );
        // Re-running stays a no-op. (The cancel-keeps-ready
        // path is covered hermetically against a local
        // server in download_ai_model_cancel_keeps_ready;
        // the catalog URLs here must never be fetched.)
        download_ai_model(&dir, model, &cancel, |_| {}).unwrap();
        assert_eq!(ai_model_status(&dir, model), ModelStatus::Ready);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_ai_model_cancel_keeps_ready() {
        let dir = temp_dir("download-ai-cancel");
        let payload_a = b"aaaa";
        let payload_b = vec![9u8; 4096];
        let base = serve_http(vec![(200, payload_b.clone())]);
        let files: &'static [crate::catalog::ModelFile] = Box::leak(Box::new([
            crate::catalog::ModelFile {
                file_name: "a.bin",
                url: leaked(format!("{base}/a.bin")),
                size_bytes: payload_a.len() as u64,
                sha256: leaked(crate::sha256::sha256_hex(payload_a)),
            },
            crate::catalog::ModelFile {
                file_name: "b.bin",
                url: leaked(format!("{base}/b.bin")),
                size_bytes: payload_b.len() as u64,
                sha256: leaked(crate::sha256::sha256_hex(&payload_b)),
            },
        ]));
        let model = AiModel {
            id: "local-ai-cancel",
            label: "Local AI",
            files,
        };
        std::fs::write(dir.join("a.bin"), payload_a).unwrap();
        let cancel = AtomicBool::new(true);
        let err = download_ai_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert_eq!(err, "model download cancelled");
        // Ready file kept, no partial, model still Missing.
        assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), payload_a);
        assert!(!dir.join("b.bin.part").exists());
        assert_eq!(ai_model_status(&dir, &model), ModelStatus::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn data_dir_and_models_dir_variants() {
        // macOS layout, empty values fall through.
        assert_eq!(
            user_data_dir_from("macos", None, None, Some("/Users/a")),
            Some(PathBuf::from(
                "/Users/a/Library/Application Support/Strandcut"
            ))
        );
        assert_eq!(user_data_dir_from("macos", None, None, Some("")), None);
        assert_eq!(
            user_data_dir_from("windows", Some(""), None, Some("/h")),
            None
        );
        assert_eq!(
            user_data_dir_from("linux", None, Some(""), Some("/home/a")),
            Some(PathBuf::from("/home/a/.local/share/strandcut"))
        );
        // Override wins; empty override ignored; models
        // subdir appended to the data dir.
        assert_eq!(
            models_dir_from(Some("/portable/models"), "linux", None, None, Some("/h")),
            Some(PathBuf::from("/portable/models"))
        );
        assert_eq!(
            models_dir_from(Some(""), "linux", None, Some("/xdg"), None),
            Some(PathBuf::from("/xdg/strandcut/models"))
        );
        assert_eq!(models_dir_from(None, "linux", None, None, None), None);
        assert_eq!(
            models_dir_from(None, "windows", Some(r"C:\Roaming"), None, None),
            Some(
                PathBuf::from(r"C:\Roaming")
                    .join("Strandcut")
                    .join("models")
            )
        );
    }

    #[test]
    fn delete_and_verify_error_paths() {
        let dir = temp_dir("delete-errors");
        let model = speech_model("tiny").unwrap();
        // A directory where the model file belongs cannot
        // be remove_file'd: reported, not swallowed.
        std::fs::create_dir_all(model_path(&dir, model)).unwrap();
        let err = delete_model(&dir, model).unwrap_err();
        assert!(err.contains("cannot delete"), "{err}");
        // Verify: empty file hashes to the empty digest;
        // a directory fails to read.
        let empty = dir.join("empty.bin");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            verify_model_file(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(verify_model_file(&dir).is_err());
        // Unknown file name resolves literally under dir;
        // full relative path resolves to itself.
        let ai = crate::catalog::ai_model("kokoro-int8-multi-lang-v1_1").unwrap();
        assert_eq!(
            ai_model_file_path(&dir, ai, "kokoro-int8-multi-lang-v1_1/tokens.txt"),
            dir.join("kokoro-int8-multi-lang-v1_1/tokens.txt")
        );
        assert_eq!(
            ai_model_file_path(&dir, ai, "mystery.bin"),
            dir.join("mystery.bin")
        );
        // delete_ai_model keeps a non-empty model subdir.
        let sub = dir.join("kokoro-int8-multi-lang-v1_1");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("user-note.txt"), b"keep me").unwrap();
        delete_ai_model(&dir, ai).unwrap();
        assert!(sub.join("user-note.txt").exists());
        // .part naming next to the target.
        assert_eq!(
            part_path_for(Path::new("/m/sub/model.onnx")),
            PathBuf::from("/m/sub/model.onnx.part")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One-shot local HTTP server: answers `responses`
    /// (status line, body) to sequential requests on
    /// 127.0.0.1. Returns the base URL. No external
    /// network is ever touched.
    fn serve_http(responses: Vec<(u16, Vec<u8>)>) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => request.push(byte[0]),
                    }
                }
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    fn leaked(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    /// Speech model pinned to `payload` served from `base`.
    fn local_speech_model(base: &str, payload: &[u8]) -> SpeechModel {
        SpeechModel {
            id: "local-test",
            label: "Local",
            file_name: "local-model.bin",
            url: leaked(format!("{base}/local-model.bin")),
            size_bytes: payload.len() as u64,
            sha256: leaked(crate::sha256::sha256_hex(payload)),
            params: "0",
        }
    }

    #[test]
    fn download_success_via_local_http() {
        let dir = temp_dir("download-ok");
        let payload = b"fake model weights, definitely not real";
        let base = serve_http(vec![(200, payload.to_vec())]);
        let model = local_speech_model(&base, payload);
        let cancel = AtomicBool::new(false);
        let mut phases = Vec::new();
        let target = download_model(&dir, &model, &cancel, |phase| phases.push(phase)).unwrap();
        assert_eq!(target, model_path(&dir, &model));
        assert_eq!(std::fs::read(&target).unwrap(), payload);
        assert_eq!(model_status(&dir, &model), ModelStatus::Ready);
        assert!(!part_path(&dir, &model).exists());
        assert_eq!(phases.last(), Some(&DownloadPhase::Verifying));
        assert!(phases.iter().any(|phase| matches!(
            phase,
            DownloadPhase::Downloading { received, total }
                if *received == payload.len() as u64 && *total == payload.len() as u64
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_failure_modes_clean_up() {
        let dir = temp_dir("download-fail");
        let cancel = AtomicBool::new(false);
        let payload = b"0123456789";

        // Hash mismatch: right size, wrong pinned digest.
        let base = serve_http(vec![(200, payload.to_vec())]);
        let mut model = local_speech_model(&base, payload);
        model.sha256 = "0000000000000000000000000000000000000000000000000000000000000000";
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("SHA-256 verification"), "{err}");
        assert!(!part_path(&dir, &model).exists());
        assert_eq!(model_status(&dir, &model), ModelStatus::Missing);

        // Oversize body aborts against the catalog size.
        let base = serve_http(vec![(200, payload.to_vec())]);
        let mut model = local_speech_model(&base, payload);
        model.size_bytes = 4;
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("more than the catalog size"), "{err}");
        assert!(!part_path(&dir, &model).exists());

        // Short body: incomplete download.
        let base = serve_http(vec![(200, payload[..4].to_vec())]);
        let model = local_speech_model(&base, payload);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(
            err.contains("incomplete") || err.contains("interrupted"),
            "{err}"
        );
        assert!(!part_path(&dir, &model).exists());
        assert_eq!(model_status(&dir, &model), ModelStatus::Missing);

        // HTTP error status.
        let base = serve_http(vec![(404, b"nope".to_vec())]);
        let model = local_speech_model(&base, payload);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("model download failed"), "{err}");
        assert!(!part_path(&dir, &model).exists());

        // Connection refused (bound-then-dropped port).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let model = local_speech_model(&format!("http://{addr}"), payload);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("model download failed"), "{err}");

        // Models dir path is a file: create_dir_all fails.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let err = download_model(&blocker, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot create models dir"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_ai_model_local_mixed_ready_and_fetched() {
        let dir = temp_dir("download-ai");
        let payload_a = b"aaaa";
        let payload_b = b"bbbbbb";
        // Only the second file is fetched; the first is
        // already ready and skipped (one HTTP request).
        let base = serve_http(vec![(200, payload_b.to_vec())]);
        let files: &'static [crate::catalog::ModelFile] = Box::leak(Box::new([
            crate::catalog::ModelFile {
                file_name: "sub/a.bin",
                url: leaked(format!("{base}/a.bin")),
                size_bytes: payload_a.len() as u64,
                sha256: leaked(crate::sha256::sha256_hex(payload_a)),
            },
            crate::catalog::ModelFile {
                file_name: "sub/b.bin",
                url: leaked(format!("{base}/b.bin")),
                size_bytes: payload_b.len() as u64,
                sha256: leaked(crate::sha256::sha256_hex(payload_b)),
            },
        ]));
        let model = AiModel {
            id: "local-ai",
            label: "Local AI",
            files,
        };
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.bin"), payload_a).unwrap();
        let cancel = AtomicBool::new(false);
        let mut phases = Vec::new();
        download_ai_model(&dir, &model, &cancel, |phase| phases.push(phase)).unwrap();
        assert_eq!(ai_model_status(&dir, &model), ModelStatus::Ready);
        assert_eq!(std::fs::read(dir.join("sub/b.bin")).unwrap(), payload_b);
        // Progress spans the whole model (10 bytes total).
        assert!(phases.contains(&DownloadPhase::Downloading {
            received: 4,
            total: 10,
        }));
        assert!(phases.contains(&DownloadPhase::Downloading {
            received: 10,
            total: 10,
        }));
        assert_eq!(
            phases
                .iter()
                .filter(|phase| **phase == DownloadPhase::Verifying)
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_download_leaves_no_partial() {
        // Preset cancel against a local server: the
        // download aborts at the first read check and
        // cleans up, never touching the real network.
        let dir = temp_dir("cancel");
        let payload = vec![7u8; 4096];
        let base = serve_http(vec![(200, payload.clone())]);
        let model = local_speech_model(&base, &payload);
        let cancel = AtomicBool::new(true);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert_eq!(err, "model download cancelled");
        assert!(!part_path(&dir, &model).exists());
        assert_eq!(model_status(&dir, &model), ModelStatus::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn models_dir_wrapper_and_more_download_errors() {
        // Real env wrapper: consistent when determinable.
        if let Some(dir) = models_dir() {
            assert!(!dir.as_os_str().is_empty());
        }
        let dir = temp_dir("download-errors2");
        let cancel = AtomicBool::new(false);
        let payload = b"0123456789";

        // Rename into place fails when the target is a
        // directory: error, partial cleaned.
        let base = serve_http(vec![(200, payload.to_vec())]);
        let model = local_speech_model(&base, payload);
        std::fs::create_dir_all(model_path(&dir, &model)).unwrap();
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot move model into place"), "{err}");
        assert!(!part_path(&dir, &model).exists());
        std::fs::remove_dir_all(model_path(&dir, &model)).unwrap();

        // .part path blocked by a directory: create fails.
        let base = serve_http(vec![(200, payload.to_vec())]);
        let model = local_speech_model(&base, payload);
        std::fs::create_dir_all(part_path(&dir, &model)).unwrap();
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot create"), "{err}");
        std::fs::remove_dir_all(part_path(&dir, &model)).unwrap();

        // Multi-file: models dir is a file; subdir parent
        // is a file; delete of a directory-shaped file.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let files: &'static [crate::catalog::ModelFile] =
            Box::leak(Box::new([crate::catalog::ModelFile {
                file_name: "sub/a.bin",
                url: "http://127.0.0.1:1/a.bin",
                size_bytes: 4,
                sha256: "",
            }]));
        let ai = AiModel {
            id: "local-err",
            label: "Local",
            files,
        };
        let err = download_ai_model(&blocker, &ai, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot create models dir"), "{err}");
        std::fs::write(dir.join("sub"), b"file not dir").unwrap();
        let err = download_ai_model(&dir, &ai, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot create models dir"), "{err}");
        std::fs::remove_file(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join("sub/a.bin")).unwrap();
        let err = delete_ai_model(&dir, &ai).unwrap_err();
        assert!(err.contains("cannot delete"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn download_write_failure_dev_full() {
        // .part symlinked to /dev/full: every write fails
        // with ENOSPC, surfacing as an explicit error and
        // leaving no target file.
        let dir = temp_dir("download-dev-full");
        let payload = vec![3u8; 8192];
        let base = serve_http(vec![(200, payload.clone())]);
        let model = local_speech_model(&base, &payload);
        std::os::unix::fs::symlink("/dev/full", part_path(&dir, &model)).unwrap();
        let cancel = AtomicBool::new(false);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot write"), "{err}");
        assert_eq!(model_status(&dir, &model), ModelStatus::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod coverage2_tests {
    use super::*;
    use crate::catalog::ModelFile;

    #[test]
    fn delete_ai_model_top_level_files_keep_models_dir() {
        use crate::test_support::temp_dir;
        // Files directly in the models dir (no model
        // subdirectory): deletion removes file + .part and
        // must not try to remove the models dir itself.
        static FILES: &[ModelFile] = &[ModelFile {
            file_name: "flat.bin",
            url: "http://127.0.0.1/flat.bin",
            size_bytes: 3,
            sha256: "00",
        }];
        let model = AiModel {
            id: "flat",
            label: "Flat",
            files: FILES,
        };
        let dir = temp_dir("delete-flat");
        std::fs::write(dir.join("flat.bin"), b"abc").unwrap();
        std::fs::write(dir.join("flat.bin.part"), b"ab").unwrap();
        delete_ai_model(&dir, &model).unwrap();
        assert!(dir.is_dir(), "models dir itself survives");
        assert!(!dir.join("flat.bin").exists());
        assert!(!dir.join("flat.bin.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Serve one raw HTTP response (exact bytes) on
    /// 127.0.0.1 and return its URL. Local only.
    fn serve_raw(response: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => request.push(byte[0]),
                    }
                }
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/m.bin")
    }

    fn local_model(url: String, size_bytes: u64, sha256: String) -> SpeechModel {
        SpeechModel {
            id: "local",
            label: "Local",
            file_name: "m.bin",
            url: Box::leak(url.into_boxed_str()),
            size_bytes,
            sha256: Box::leak(sha256.into_boxed_str()),
            params: "0",
        }
    }

    #[test]
    fn download_interrupted_mid_body_cleans_part() {
        use crate::test_support::temp_dir;
        let dir = temp_dir("download-interrupted");
        // Chunked body whose second chunk header is garbage:
        // the stream read fails mid-download, which must
        // surface as an interruption and delete the .part.
        let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\nZZZ\r\nworld\r\n0\r\n\r\n".to_vec();
        let model = local_model(serve_raw(response), 10, "00".repeat(32));
        let cancel = AtomicBool::new(false);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(
            err.contains("interrupted") || err.contains("incomplete"),
            "{err}"
        );
        assert!(!dir.join("m.bin.part").exists());
        assert_eq!(model_status(&dir, &model), ModelStatus::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_rename_onto_directory_errors_and_cleans_part() {
        use crate::test_support::temp_dir;
        let dir = temp_dir("download-rename-dir");
        // Correct payload + hash, but the target path is an
        // existing directory: the atomic rename into place
        // fails explicitly and the .part is removed.
        let payload = b"0123456789";
        let digest_file = dir.join("digest.bin");
        std::fs::write(&digest_file, payload).unwrap();
        let sha256 = verify_model_file(&digest_file).unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        )
        .into_bytes()
        .into_iter()
        .chain(payload.iter().copied())
        .collect();
        let model = local_model(serve_raw(response), payload.len() as u64, sha256);
        std::fs::create_dir_all(dir.join("m.bin")).unwrap();
        let cancel = AtomicBool::new(false);
        let err = download_model(&dir, &model, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("cannot move model into place"), "{err}");
        assert!(!dir.join("m.bin.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
