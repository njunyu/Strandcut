// Temporary CI diagnostic: on Windows, probe the toolchain that
// ffmpeg-sys bindgen depends on and surface the result as a
// compile_error so it appears in the job annotations (build-script
// warnings do not). Removed once the intermittent windows libav
// clippy failure is root-caused.
use std::fmt::Write as _;
use std::path::Path;

fn run(cmd: &str, args: &[&str]) -> String {
    match std::process::Command::new(cmd).args(args).output() {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            format!("exit={:?} {}", out.status.code(), text.trim())
        }
        Err(e) => format!("spawn error: {e}"),
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let diag_path = Path::new(&out_dir).join("ci_diag.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        std::fs::write(&diag_path, "").unwrap();
        return;
    }
    let mut msg = String::new();
    for var in [
        "LIBCLANG_PATH",
        "LLVM_CONFIG_PATH",
        "FFMPEG_DIR",
        "INCLUDE",
        "VCINSTALLDIR",
        "VisualStudioVersion",
        "WindowsSdkDir",
    ] {
        let _ = writeln!(msg, "{var}={:?}", std::env::var(var).ok());
    }
    for path in [
        "C:\\Program Files\\LLVM\\bin\\libclang.dll",
        "C:\\Program Files\\Microsoft Visual Studio\\18\\Enterprise\\VC\\Tools\\Llvm\\x64\\bin\\libclang.dll",
        "C:\\Program Files\\Microsoft Visual Studio\\2022\\Enterprise\\VC\\Tools\\Llvm\\x64\\bin\\libclang.dll",
    ] {
        let _ = writeln!(msg, "exists {path} = {}", Path::new(path).exists());
    }
    let _ = writeln!(msg, "clang: {}", run("clang", &["--version"]));
    let _ = writeln!(msg, "where clang: {}", run("where", &["clang"]));
    if let Ok(ffmpeg) = std::env::var("FFMPEG_DIR") {
        let header = format!("{ffmpeg}\\include\\libavcodec\\avcodec.h");
        let _ = writeln!(msg, "header exists = {}", Path::new(&header).exists());
        let include = format!("-I{ffmpeg}\\include");
        let probe = run("clang", &["-fsyntax-only", "-x", "c", &include, &header]);
        let _ = writeln!(msg, "clang parse avcodec.h: {probe}");
    }
    let escaped = msg
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " | ");
    std::fs::write(
        &diag_path,
        format!("compile_error!(\"CI_DIAG {escaped}\");\n"),
    )
    .unwrap();
}
