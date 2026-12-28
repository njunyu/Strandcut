// Temporary CI diagnostic (removed after root-causing the intermittent
// windows libav clippy failure): probe the runner toolchain and surface
// it as compiler warnings, which GitHub turns into annotations.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    for var in ["LIBCLANG_PATH", "LLVM_CONFIG_PATH", "FFMPEG_DIR", "INCLUDE", "VCINSTALLDIR", "VisualStudioVersion"] {
        println!("cargo:warning=DIAG env {var}={:?}", std::env::var(var).ok());
    }
    for path in [
        "C:\\Program Files\\LLVM\\bin\\libclang.dll",
        "C:\\Program Files\\Microsoft Visual Studio\\18\\Enterprise\\VC\\Tools\\Llvm\\x64\\bin\\libclang.dll",
        "C:\\Program Files\\Microsoft Visual Studio\\2022\\Enterprise\\VC\\Tools\\Llvm\\x64\\bin\\libclang.dll",
    ] {
        println!("cargo:warning=DIAG exists {path} = {}", std::path::Path::new(path).exists());
    }
    if let Ok(out) = std::process::Command::new("clang").arg("--version").output() {
        println!("cargo:warning=DIAG clang --version: {}", String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or(""));
    }
}
