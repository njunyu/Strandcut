#!/usr/bin/env bash
# Build the Linux release tarball (see docs/packaging-linux.md).
#
# Layout (AppDir-compatible so an AppImage can reuse it later):
#   strandcut-<version>-linux-x86_64/
#     bin/strandcut, bin/strandcut-app   launcher wrappers
#     libexec/                           real binaries + AI engines
#     lib/                               bundled libav* closure + ONNX Runtime
#     share/{applications,icons,mime}/   desktop integration
#     LICENSE NOTICE README.md CHANGELOG.md
#
# The release build enables the `libav` feature (true preview,
# multi-track compositing/mixing, frame-by-frame export). The
# default subprocess build remains the documented fallback for
# source builds; it is not what ships in this tarball.
#
# Environment:
#   STRANDCUT_SKIP_BUILD=1     reuse target/release binaries
#   STRANDCUT_WHISPER_CLI_SRC  path to a whisper-cli binary to bundle
#   STRANDCUT_SHERPA_SRC       sherpa-onnx archive root (bin/ + lib/)
# Missing engines only warn: the app reports them explicitly at
# runtime and never silently degrades. AI model weights are never
# bundled (user-confirmed download, see docs/ai.md).
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."
root="$PWD"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
name="strandcut-${version}-linux-x86_64"
dist="$root/dist"
stage="$dist/$name"
rm -rf "$stage"
mkdir -p "$stage/bin" "$stage/libexec" "$stage/lib" \
  "$stage/share/applications" "$stage/share/mime/packages"

if [ "${STRANDCUT_SKIP_BUILD:-0}" != "1" ]; then
  cargo build --release -p strandcut-app -p strandcut-cli --features libav
fi
cp target/release/strandcut target/release/strandcut-app "$stage/libexec/"

# --- bundled shared libraries -------------------------------------------
# Full ldd closure of both binaries minus the desktop base system,
# which every target machine must provide (documented in
# docs/packaging-linux.md): glibc core, libstdc++, X11/xcb,
# fontconfig/freetype, ALSA. Everything else (libav* and its codec
# closure) ships in lib/ so the exact FFmpeg 6.1 ABI we linked
# against is what runs.
exclude_re='^(libc|libm|libgcc_s|libstdc\+\+|ld-linux|libresolv|libdl|libpthread|librt|libutil|libX11|libXext|libXfixes|libXrender|libXau|libXdmcp|libxcb|libfontconfig|libfreetype|libasound|libexpat)\.so'
ldd "$stage/libexec/strandcut" "$stage/libexec/strandcut-app" \
  | grep -oE '/[^ ]+\.so[^ ]*' | sort -u \
  | while read -r lib; do
      base="$(basename "$lib")"
      if [[ "$base" =~ $exclude_re ]]; then
        echo "system: $base"
      else
        cp -L "$lib" "$stage/lib/$base"
      fi
    done
echo "bundled libs: $(ls "$stage/lib" | wc -l)"

# --- AI engines (optional, warned when absent) ---------------------------
if [ -n "${STRANDCUT_WHISPER_CLI_SRC:-}" ] && [ -f "$STRANDCUT_WHISPER_CLI_SRC" ]; then
  cp "$STRANDCUT_WHISPER_CLI_SRC" "$stage/libexec/whisper-cli"
  chmod +x "$stage/libexec/whisper-cli"
else
  echo "WARNING: whisper-cli not bundled (set STRANDCUT_WHISPER_CLI_SRC)" >&2
fi
if [ -n "${STRANDCUT_SHERPA_SRC:-}" ] && [ -d "$STRANDCUT_SHERPA_SRC/bin" ]; then
  cp "$STRANDCUT_SHERPA_SRC/bin/sherpa-onnx-offline-tts" \
     "$STRANDCUT_SHERPA_SRC/bin/sherpa-onnx-offline-denoiser" \
     "$STRANDCUT_SHERPA_SRC/bin/sherpa-onnx-offline-source-separation" \
     "$stage/libexec/"
  cp "$STRANDCUT_SHERPA_SRC/lib/libonnxruntime.so" "$stage/lib/"
else
  echo "WARNING: sherpa-onnx/ONNX Runtime not bundled (set STRANDCUT_SHERPA_SRC)" >&2
fi

# --- launchers ------------------------------------------------------------
for prog in strandcut strandcut-app; do
  cat > "$stage/bin/$prog" <<EOF
#!/bin/sh
# Strandcut launcher: bundled libraries live in ../lib, real
# binaries (and AI engines, discovered beside the executable)
# in ../libexec.
here="\$(CDPATH= cd -- "\$(dirname -- "\$0")/.." && pwd)"
LD_LIBRARY_PATH="\$here/lib\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"
export LD_LIBRARY_PATH
exec "\$here/libexec/$prog" "\$@"
EOF
  chmod +x "$stage/bin/$prog"
done

# --- desktop integration + docs ------------------------------------------
cp packaging/linux/strandcut.desktop "$stage/share/applications/"
cp packaging/linux/strandcut-mime.xml "$stage/share/mime/packages/"
for size in 48 64 128 256; do
  dir="$stage/share/icons/hicolor/${size}x${size}/apps"
  mkdir -p "$dir"
  cp "packaging/linux/icons/strandcut-${size}.png" "$dir/strandcut.png"
done
mkdir -p "$stage/share/icons/hicolor/scalable/apps"
cp packaging/linux/icons/strandcut.svg \
  "$stage/share/icons/hicolor/scalable/apps/strandcut.svg"
cp LICENSE NOTICE README.md CHANGELOG.md "$stage/"
# Third-party license texts for bundled engines, when provided.
[ -n "${STRANDCUT_WHISPER_LICENSE:-}" ] && \
  cp "$STRANDCUT_WHISPER_LICENSE" "$stage/LICENSE-whisper.cpp" || true

# --- tarball + checksums + SBOM -------------------------------------------
mkdir -p "$dist"
tar -czf "$dist/$name.tar.gz" -C "$dist" "$name"
"$root/scripts/sbom.sh" "$dist/strandcut-${version}-sbom.cdx.json" 2>/dev/null \
  || echo "WARNING: SBOM generation failed" >&2
(cd "$dist" && sha256sum "$name.tar.gz" strandcut-"${version}"-sbom.cdx.json \
  > "strandcut-${version}-SHA256SUMS.txt" 2>/dev/null || \
  sha256sum "$name.tar.gz" > "strandcut-${version}-SHA256SUMS.txt")

echo "package: $dist/$name.tar.gz ($(du -h "$dist/$name.tar.gz" | cut -f1))"
echo "staged:  $stage ($(du -sh "$stage" | cut -f1))"
