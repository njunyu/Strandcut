//! External engine discovery for the sherpa-onnx based
//! pipelines (TTS, denoise) and the ONNX Runtime shared
//! library the in-process MODNet matting loads through
//! `ort`'s load-dynamic mode.
//!
//! Same rules as whisper-cli (see captions.rs): engines are
//! never bundled in the repository, run as subprocesses so
//! native crashes cannot take the editor down, and a
//! missing engine is an explicit error with placement
//! instructions — never a silent fallback.
//!
//! Discovery order:
//! - sherpa binaries: `STRANDCUT_SHERPA_DIR` directory,
//!   then beside the current executable (the Windows bundle
//!   layout), then `PATH`.
//! - ONNX Runtime library: `STRANDCUT_ONNXRUNTIME` file,
//!   then beside the current executable, then relative to
//!   `STRANDCUT_SHERPA_DIR` (`lib/` inside it and `../lib`
//!   for the official sherpa-onnx archive layout, where
//!   binaries live in `bin/` and libraries in `lib/`), then
//!   relative to a discovered sherpa binary the same way.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

pub const SHERPA_MISSING: &str = "sherpa-onnx engine not found: place the sherpa-onnx \
    binaries (sherpa-onnx-offline-tts, sherpa-onnx-offline-denoiser) beside the Strandcut \
    executable, put them on PATH, or set STRANDCUT_SHERPA_DIR to the directory containing \
    them (keep the archive's lib/ folder next to bin/ so libonnxruntime is found)";

pub const ONNXRUNTIME_MISSING: &str = "ONNX Runtime library (>= 1.17) not found: place \
    libonnxruntime.so / onnxruntime.dll / libonnxruntime.dylib beside the Strandcut \
    executable, set STRANDCUT_ONNXRUNTIME to the library file, or set \
    STRANDCUT_SHERPA_DIR to a sherpa-onnx install whose lib/ contains it";

fn exe_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Locate a sherpa-onnx binary by base name (no extension),
/// e.g. `find_sherpa_binary("sherpa-onnx-offline-tts")`.
pub fn find_sherpa_binary(name: &str) -> Option<PathBuf> {
    let sherpa_dir = strandcut_core::diag::env_var_os("STRANDCUT_SHERPA_DIR").map(PathBuf::from);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    find_sherpa_binary_in(
        name,
        sherpa_dir.as_deref(),
        exe_dir.as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

/// Discovery core over injected locations (hermetic in
/// tests; the public wrapper feeds it the real env/exe).
pub(crate) fn find_sherpa_binary_in(
    name: &str,
    sherpa_dir: Option<&Path>,
    exe_dir: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let file_name = exe_file_name(name);
    if let Some(dir) = sherpa_dir {
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(dir) = exe_dir {
        let sibling = dir.join(&file_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(&file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Library file names tried in every candidate directory.
/// The Windows build ships `onnxruntime.dll` (no `lib`
/// prefix); Linux/macOS use the `lib` prefix.
const ONNXRUNTIME_NAMES: [&str; 4] = [
    "libonnxruntime.so",
    "onnxruntime.dll",
    "libonnxruntime.dylib",
    "libonnxruntime.dll",
];

fn onnxruntime_in(dir: &Path) -> Option<PathBuf> {
    ONNXRUNTIME_NAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Locate the ONNX Runtime shared library for `ort`
/// load-dynamic (MODNet matting). The sherpa-onnx archive
/// ships one in its `lib/`, so a sherpa install doubles as
/// the runtime source.
pub fn find_onnxruntime() -> Option<PathBuf> {
    let env_file = strandcut_core::diag::env_var_os("STRANDCUT_ONNXRUNTIME").map(PathBuf::from);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let sherpa_dir = strandcut_core::diag::env_var_os("STRANDCUT_SHERPA_DIR").map(PathBuf::from);
    let sherpa_binary = find_sherpa_binary("sherpa-onnx-offline-tts");
    find_onnxruntime_in(
        env_file.as_deref(),
        exe_dir.as_deref(),
        sherpa_dir.as_deref(),
        sherpa_binary.as_deref(),
    )
}

/// Discovery core over injected locations (hermetic in
/// tests; the public wrapper feeds it the real env/exe).
pub(crate) fn find_onnxruntime_in(
    env_file: Option<&Path>,
    exe_dir: Option<&Path>,
    sherpa_dir: Option<&Path>,
    sherpa_binary: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = env_file {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if let Some(dir) = exe_dir {
        if let Some(found) = onnxruntime_in(dir) {
            return Some(found);
        }
    }
    if let Some(dir) = sherpa_dir {
        // `lib/` inside the sherpa dir (binaries copied to
        // the root) and `../lib` (official archive layout:
        // STRANDCUT_SHERPA_DIR points at `bin/`).
        for candidate_dir in [dir.join("lib"), dir.join("../lib")] {
            if let Some(found) = onnxruntime_in(&candidate_dir) {
                return Some(found);
            }
        }
    }
    // A sherpa binary found on PATH / beside the exe still
    // implies its archive `lib/` may hold the runtime.
    if let Some(binary) = sherpa_binary {
        if let Some(dir) = binary.parent() {
            for candidate_dir in [dir.join("lib"), dir.join("../lib")] {
                if let Some(found) = onnxruntime_in(&candidate_dir) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Build a command for a sherpa binary with the library
/// search path pointed at the binary's own directory and
/// the archive-layout `../lib`, so a copied-out binary
/// still finds `libonnxruntime` even without rpath help
/// (Windows resolves DLLs beside the child executable
/// already; PATH is extended there for the same reason).
pub(crate) fn sherpa_command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    if let Some(dir) = binary.parent() {
        let lib_dirs = [dir.to_path_buf(), dir.join("../lib")];
        #[cfg(windows)]
        {
            let mut paths: Vec<PathBuf> = lib_dirs.to_vec();
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                command.env("PATH", joined);
            }
        }
        #[cfg(not(windows))]
        {
            let var = if cfg!(target_os = "macos") {
                "DYLD_LIBRARY_PATH"
            } else {
                "LD_LIBRARY_PATH"
            };
            let mut paths: Vec<PathBuf> = lib_dirs.to_vec();
            if let Some(existing) = std::env::var_os(var) {
                paths.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                command.env(var, joined);
            }
        }
    }
    command
}

/// Spawn, drain stdout+stderr line by line (progress +
/// error tail), honor cancel by killing the child. Shared
/// by the TTS/denoise subprocess pipelines; captions keep
/// their own stderr-only variant.
pub(crate) fn run_child_lines(
    mut command: Command,
    cancel: &AtomicBool,
    what: &str,
    on_line: &mut impl FnMut(&str),
) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child: Child = command
        .spawn()
        .map_err(|e| format!("cannot start {what}: {e}"))?;
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    let mut drains = Vec::new();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let sender = sender.clone();
        drains.push(std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if sender.send(line.trim_end().to_string()).is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    drop(sender);
    let mut tail: Vec<String> = Vec::new();
    let status = loop {
        while let Ok(line) = receiver.try_recv() {
            on_line(&line);
            tail.push(line);
            if tail.len() > 8 {
                tail.remove(0);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    for drain in drains {
                        let _ = drain.join();
                    }
                    return Err(format!("{what} cancelled"));
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => return Err(format!("{what} failed: {e}")),
        }
    };
    for drain in drains {
        let _ = drain.join();
    }
    while let Ok(line) = receiver.try_recv() {
        on_line(&line);
        tail.push(line);
    }
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed ({status}): {}", tail.join(" | ")))
    }
}

static ORT_INIT: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
    std::sync::OnceLock::new();

/// Initialize `ort`'s dynamic runtime once per process
/// (first library found wins; a failed initialization is
/// sticky and reported on every later load — restart
/// after fixing the library placement). A missing
/// library errors before touching the OnceLock, so
/// placing one later still works without a restart.
/// Shared by the MODNet matte and Real-ESRGAN upscale
/// pipelines. Takes the already-discovered library path
/// (see [`find_onnxruntime`]); `None` errors before
/// touching the OnceLock, so a later placement still
/// works.
pub(crate) fn ensure_onnxruntime_from(
    runtime: Option<PathBuf>,
) -> Result<ort::environment::Environment, String> {
    let runtime = runtime.ok_or_else(|| ONNXRUNTIME_MISSING.to_string())?;
    let init = ORT_INIT.get_or_init(|| {
        // ort panics (instead of returning Err) when the library
        // file exists but is not loadable; convert that into the
        // explicit error this function promises.
        let path = runtime.clone();
        // ort rc.15: init_from loads the dylib (minimum runtime
        // API 17, i.e. ONNX Runtime >= 1.17) and build() creates
        // the explicit Environment sessions are built from.
        let result = std::panic::catch_unwind(move || {
            ort::init_from(&path)
                .map_err(|e| e.to_string())
                .and_then(|builder| builder.build().map_err(|e| e.to_string()))
        });
        match result {
            Ok(Ok(env)) => Ok(env),
            Ok(Err(e)) => Err(format!(
                "cannot load ONNX Runtime from {}: {e}; fix the library \
                 placement and restart Strandcut",
                runtime.display()
            )),
            Err(_) => Err(format!(
                "cannot load ONNX Runtime from {}: library is not loadable; \
                 fix the library placement and restart Strandcut",
                runtime.display()
            )),
        }
    });
    init.clone()
}

/// Worker threads for engine subprocesses / ort sessions:
/// all cores up to 8, matching the captions pipeline.
pub(crate) fn engine_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_messages_explain_placement() {
        assert!(SHERPA_MISSING.contains("STRANDCUT_SHERPA_DIR"));
        assert!(SHERPA_MISSING.contains("sherpa-onnx-offline-tts"));
        assert!(ONNXRUNTIME_MISSING.contains("STRANDCUT_ONNXRUNTIME"));
        assert!(ONNXRUNTIME_MISSING.contains("libonnxruntime"));
    }

    #[test]
    fn exe_name_per_os() {
        let name = exe_file_name("sherpa-onnx-offline-tts");
        if cfg!(windows) {
            assert_eq!(name, "sherpa-onnx-offline-tts.exe");
        } else {
            assert_eq!(name, "sherpa-onnx-offline-tts");
        }
    }

    #[test]
    fn sherpa_discovery_order_env_then_exe_then_path() {
        use crate::test_support::temp_dir;
        let root = temp_dir("sherpa-discovery");
        let sherpa_dir = root.join("sherpa");
        let exe_dir = root.join("exe");
        let path_dir = root.join("pathbin");
        for dir in [&sherpa_dir, &exe_dir, &path_dir] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let file = exe_file_name("sherpa-onnx-offline-tts");
        let path_var = std::env::join_paths([&path_dir]).unwrap();
        let find = |sherpa: Option<&Path>, exe: Option<&Path>| {
            find_sherpa_binary_in(
                "sherpa-onnx-offline-tts",
                sherpa,
                exe,
                Some(path_var.as_os_str()),
            )
        };
        // Nothing anywhere: explicit None (callers turn it
        // into SHERPA_MISSING).
        assert_eq!(find(Some(&sherpa_dir), Some(&exe_dir)), None);
        // PATH only.
        std::fs::write(path_dir.join(&file), b"fake").unwrap();
        assert_eq!(
            find(Some(&sherpa_dir), Some(&exe_dir)),
            Some(path_dir.join(&file))
        );
        // Beside-exe beats PATH.
        std::fs::write(exe_dir.join(&file), b"fake").unwrap();
        assert_eq!(
            find(Some(&sherpa_dir), Some(&exe_dir)),
            Some(exe_dir.join(&file))
        );
        // STRANDCUT_SHERPA_DIR beats both; a directory with
        // the binary's name does not count as a file.
        std::fs::write(sherpa_dir.join(&file), b"fake").unwrap();
        assert_eq!(
            find(Some(&sherpa_dir), Some(&exe_dir)),
            Some(sherpa_dir.join(&file))
        );
        // Unset locations are skipped, not errors.
        assert_eq!(find(None, None), Some(path_dir.join(&file)));
        assert_eq!(
            find_sherpa_binary_in("sherpa-onnx-offline-tts", None, None, None),
            None
        );
        // A different binary name is not matched.
        assert_eq!(
            find_sherpa_binary_in(
                "sherpa-onnx-offline-denoiser",
                Some(&sherpa_dir),
                Some(&exe_dir),
                Some(path_var.as_os_str())
            ),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn onnxruntime_discovery_layouts() {
        use crate::test_support::temp_dir;
        let root = temp_dir("ort-discovery");
        // Nothing anywhere.
        assert_eq!(find_onnxruntime_in(None, None, None, None), None);
        // Env file wins, but only when it is a real file.
        let env_lib = root.join("custom-runtime.so");
        assert_eq!(find_onnxruntime_in(Some(&env_lib), None, None, None), None);
        std::fs::write(&env_lib, b"fake").unwrap();
        assert_eq!(
            find_onnxruntime_in(Some(&env_lib), None, None, None),
            Some(env_lib.clone())
        );
        // Beside-exe, name priority: .so before .dll.
        let exe_dir = root.join("exe");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::write(exe_dir.join("onnxruntime.dll"), b"fake").unwrap();
        assert_eq!(
            find_onnxruntime_in(None, Some(&exe_dir), None, None),
            Some(exe_dir.join("onnxruntime.dll"))
        );
        std::fs::write(exe_dir.join("libonnxruntime.so"), b"fake").unwrap();
        assert_eq!(
            find_onnxruntime_in(None, Some(&exe_dir), None, None),
            Some(exe_dir.join("libonnxruntime.so"))
        );
        // Sherpa dir with lib/ inside it.
        let sherpa = root.join("sherpa");
        std::fs::create_dir_all(sherpa.join("lib")).unwrap();
        std::fs::write(sherpa.join("lib/libonnxruntime.dylib"), b"fake").unwrap();
        assert_eq!(
            find_onnxruntime_in(None, None, Some(&sherpa), None),
            Some(sherpa.join("lib/libonnxruntime.dylib"))
        );
        // Official archive layout: sherpa dir is bin/, the
        // library is in ../lib.
        let archive = root.join("archive");
        std::fs::create_dir_all(archive.join("bin")).unwrap();
        std::fs::create_dir_all(archive.join("lib")).unwrap();
        std::fs::write(archive.join("lib/libonnxruntime.so"), b"fake").unwrap();
        assert_eq!(
            find_onnxruntime_in(None, None, Some(&archive.join("bin")), None),
            Some(archive.join("bin/../lib/libonnxruntime.so"))
        );
        // Discovered sherpa binary implies its ../lib.
        let binary = archive.join("bin/sherpa-onnx-offline-tts");
        std::fs::write(&binary, b"fake").unwrap();
        assert_eq!(
            find_onnxruntime_in(None, None, None, Some(&binary)),
            Some(archive.join("bin/../lib/libonnxruntime.so"))
        );
        // Binary without a parent dir / missing lib: None.
        assert_eq!(
            find_onnxruntime_in(None, None, None, Some(Path::new("lonely-binary"))),
            None
        );
        assert_eq!(onnxruntime_in(&root.join("nope")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_onnxruntime_missing_is_explicit() {
        let err = ensure_onnxruntime_from(None).unwrap_err();
        assert_eq!(err, ONNXRUNTIME_MISSING);
    }

    #[test]
    fn ensure_onnxruntime_garbage_library_errors_not_panics() {
        // ort panics on an unloadable library; we must surface an
        // explicit error instead. Note: this poisons ORT_INIT for
        // this test binary (sticky failure by design) — no other
        // unit test initializes the real runtime.
        let dir = std::env::temp_dir().join(format!("strandcut-ort-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let garbage = dir.join("libonnxruntime.so");
        std::fs::write(&garbage, b"not a shared library").unwrap();
        let err = ensure_onnxruntime_from(Some(garbage)).unwrap_err();
        assert!(err.contains("cannot load ONNX Runtime"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sherpa_command_points_library_path_at_binary() {
        let binary = Path::new("/opt/sherpa/bin/sherpa-onnx-offline-tts");
        let command = sherpa_command(binary);
        assert_eq!(command.get_program(), binary.as_os_str());
        let var = if cfg!(windows) {
            "PATH"
        } else if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let value = command
            .get_envs()
            .find(|(key, _)| *key == var)
            .and_then(|(_, value)| value)
            .expect("library path env set")
            .to_string_lossy()
            .into_owned();
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        assert_eq!(dirs[0], PathBuf::from("/opt/sherpa/bin"));
        assert_eq!(dirs[1], PathBuf::from("/opt/sherpa/bin/../lib"));
        // Bare name (empty parent): command still builds.
        let bare = sherpa_command(Path::new("sherpa-onnx-offline-tts"));
        assert_eq!(
            bare.get_program(),
            std::ffi::OsStr::new("sherpa-onnx-offline-tts")
        );
    }

    #[test]
    fn engine_threads_bounded() {
        let threads = engine_threads();
        assert!((1..=8).contains(&threads), "{threads}");
    }

    #[cfg(unix)]
    #[test]
    fn run_child_lines_success_failure_cancel_and_spawn() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-child");
        let cancel = AtomicBool::new(false);

        // Success: stdout+stderr lines both delivered.
        let ok = write_script(
            &dir,
            "ok.sh",
            "echo out-one\necho err-one >&2\necho out-two",
        );
        let mut lines = Vec::new();
        run_child_lines(Command::new(&ok), &cancel, "fake engine", &mut |line| {
            lines.push(line.to_string())
        })
        .unwrap();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines.contains(&"out-one".to_string()));
        assert!(lines.contains(&"err-one".to_string()));
        assert!(lines.contains(&"out-two".to_string()));

        // Failure: exit status + stderr tail in the error;
        // tail is capped at the last lines.
        let fail = write_script(
            &dir,
            "fail.sh",
            "i=1; while [ $i -le 12 ]; do echo line-$i >&2; i=$((i+1)); done; exit 3",
        );
        let err =
            run_child_lines(Command::new(&fail), &cancel, "fake engine", &mut |_| {}).unwrap_err();
        assert!(err.contains("fake engine failed"), "{err}");
        assert!(err.contains("line-12"), "{err}");

        // Cancel kills a long-running child promptly.
        let slow = write_script(&dir, "slow.sh", "echo started; exec sleep 30");
        let cancel = AtomicBool::new(true);
        let started = std::time::Instant::now();
        let err =
            run_child_lines(Command::new(&slow), &cancel, "fake engine", &mut |_| {}).unwrap_err();
        assert_eq!(err, "fake engine cancelled");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));

        // Missing binary: spawn error names the engine.
        let cancel = AtomicBool::new(false);
        let err = run_child_lines(
            Command::new(dir.join("no-such-engine")),
            &cancel,
            "fake engine",
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.contains("cannot start fake engine"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn public_discovery_wrappers_are_consistent() {
        // Real env/exe/PATH discovery: a hit must be a
        // real file; a miss is None (callers error).
        if let Some(binary) = find_sherpa_binary("sherpa-onnx-offline-tts") {
            assert!(binary.is_file(), "{binary:?}");
        }
        if let Some(runtime) = find_onnxruntime() {
            assert!(runtime.is_file(), "{runtime:?}");
        }
        assert_eq!(find_sherpa_binary("strandcut-no-such-engine-xyz"), None);
    }

    #[cfg(unix)]
    #[test]
    fn run_child_lines_slow_child_polls() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-child-slow");
        // Child that outlives several 30ms poll ticks,
        // then succeeds with output on both streams.
        let slow = write_script(&dir, "slow-ok.sh", "echo early; sleep 0.3; echo late >&2");
        let cancel = AtomicBool::new(false);
        let mut lines = Vec::new();
        run_child_lines(Command::new(&slow), &cancel, "fake engine", &mut |line| {
            lines.push(line.to_string())
        })
        .unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod coverage2_tests {
    use super::*;

    #[test]
    fn onnxruntime_discovery_root_binary_has_no_parent() {
        // A sherpa "binary" at the filesystem root has no
        // parent directory to search for lib/ in.
        assert_eq!(
            find_onnxruntime_in(None, None, None, Some(Path::new("/"))),
            None
        );
        assert_eq!(find_onnxruntime_in(None, None, None, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn sherpa_command_colon_in_dir_skips_library_path() {
        // join_paths rejects entries containing the ':'
        // separator; the command must still build, just
        // without the library-path override.
        let binary = Path::new("/tmp/a:b/sherpa-onnx-offline-tts");
        let command = sherpa_command(binary);
        assert_eq!(command.get_program(), binary.as_os_str());
        let var = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        assert!(
            command.get_envs().all(|(key, _)| key != var),
            "no {var} override when the dir contains ':'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sherpa_command_preserves_existing_library_path() {
        // An inherited library path is appended after the
        // binary's own dirs, not replaced.
        let var = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let saved = std::env::var_os(var);
        std::env::set_var(var, "/opt/extra-libs");
        let command = sherpa_command(Path::new("/opt/sherpa/bin/sherpa-onnx-offline-tts"));
        match saved {
            Some(value) => std::env::set_var(var, value),
            None => std::env::remove_var(var),
        }
        let value = command
            .get_envs()
            .find(|(key, _)| *key == var)
            .and_then(|(_, value)| value)
            .expect("library path env set")
            .to_string_lossy()
            .into_owned();
        let dirs: Vec<PathBuf> = std::env::split_paths(&value).collect();
        assert_eq!(dirs[0], PathBuf::from("/opt/sherpa/bin"));
        assert_eq!(dirs.last(), Some(&PathBuf::from("/opt/extra-libs")));
    }

    #[cfg(unix)]
    #[test]
    fn run_child_lines_delivers_every_line_of_a_chatty_child() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-child-chatty");
        // Far more lines than the pipe buffer holds: lines
        // still in flight when the child exits must be
        // delivered by the final drain, not dropped.
        let script = write_script(&dir, "chatty.sh", "seq 1 20000");
        let cancel = AtomicBool::new(false);
        for _ in 0..3 {
            let mut count = 0usize;
            let mut last = String::new();
            run_child_lines(Command::new(&script), &cancel, "fake engine", &mut |line| {
                count += 1;
                last = line.to_string();
            })
            .unwrap();
            assert_eq!(count, 20000);
            assert_eq!(last, "20000");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_child_lines_callback_panic_does_not_deadlock_drains() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("run-child-panic");
        let script = write_script(
            &dir,
            "panic.sh",
            "echo first; sleep 0.3; echo second; sleep 0.3; echo third",
        );
        let cancel = AtomicBool::new(false);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_child_lines(Command::new(&script), &cancel, "fake engine", &mut |_| {
                panic!("line sink exploded")
            })
        }));
        assert!(result.is_err(), "panic propagates to the caller");
        std::thread::sleep(std::time::Duration::from_millis(900));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
