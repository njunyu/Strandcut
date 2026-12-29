fn main() {
    // System information for Settings > About (settings
    // plan batch 4): target triple + rustc version are
    // compile-time facts only a build script can capture.
    // A failed rustc probe emits an empty value and the
    // About page omits the toolchain row (never invented).
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=STRANDCUT_TARGET={target}");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let rustc_version = std::process::Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=STRANDCUT_RUSTC={rustc_version}");
    // Pin the widget style explicitly (component plan batch
    // 1): fluent-dark, so an upstream default change cannot
    // silently restyle every std widget; Palette.color-scheme
    // is also forced dark at runtime (app.slint init).
    // Bundled translations carry only the std-widgets' own
    // strings (StandardButton kinds) in zh; the app's UI
    // strings live in src/i18n.rs.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .with_bundled_translations("translations");
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI compilation failed");
    // Embed the app icon into the Windows exe (Explorer/taskbar).
    // The .ico is stored base64-encoded so the repo snapshot
    // tooling (text-only) can carry it; decode to OUT_DIR here.
    #[cfg(windows)]
    {
        let b64 = include_str!("../../packaging/windows/strandcut.ico.b64");
        let bytes = decode_base64(b64);
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("strandcut.ico");
        std::fs::write(&out, bytes).expect("write ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(out.to_str().unwrap());
        if let Err(e) = res.compile() {
            println!("cargo:warning=icon embed failed: {e}");
        }
    }
}

#[cfg(windows)]
fn decode_base64(input: &str) -> Vec<u8> {
    let mut table = [255u8; 256];
    for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[*c as usize] = i as u8;
    }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for &c in input.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        acc = (acc << 6) | table[c as usize] as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}
