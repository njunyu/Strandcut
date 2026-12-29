# Build the Windows x86_64 portable zip (see docs/packaging-windows.md).
#
# Layout (flat, everything beside the executables so Windows DLL
# search and the app's beside-exe engine discovery both work):
#   strandcut-<version>-windows-x86_64/
#     strandcut-app.exe  strandcut.exe        GUI + CLI/MCP (libav)
#     avcodec-62.dll avformat-62.dll ...      BtbN FFmpeg 8.1 DLLs
#     ffmpeg.exe ffprobe.exe                  BtbN (subprocess paths)
#     whisper-cli.exe whisper.dll ggml*.dll   whisper.cpp b5907
#     sherpa-onnx-offline-tts.exe
#     sherpa-onnx-offline-denoiser.exe
#     sherpa-onnx-offline-source-separation.exe
#     onnxruntime.dll (+ providers shared)    sherpa-onnx v2.0.4 MT
#     vcruntime140*.dll msvcp140.dll          VC++ runtime (app-local)
#     LICENSE NOTICE README.md CHANGELOG.md
#     LICENSE-ffmpeg.txt LICENSE-whisper.cpp
#
# The release build enables the `libav` feature (true preview,
# multi-track compositing/mixing, frame-by-frame export), fat LTO
# + strip from the workspace release profile — same profile as the
# Linux tarball. AI model weights are NEVER bundled (user-confirmed
# download with SHA-256, see docs/ai.md).
#
# Prerequisites: MSVC Rust, LLVM/libclang (bindgen), and
# FFMPEG_DIR pointing at an extracted BtbN win64-gpl-shared tree
# (include/ lib/ bin/). Engine archives are downloaded from the
# official GitHub releases and verified against pinned SHA-256;
# set STRANDCUT_ENGINE_CACHE to reuse a download directory.
param(
    [switch]$SkipBuild,
    [string]$FfmpegDir = $env:FFMPEG_DIR
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $FfmpegDir -or -not (Test-Path "$FfmpegDir\bin")) {
    throw "FFMPEG_DIR must point at an extracted BtbN win64-gpl-shared tree (with bin/)"
}

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$name = "strandcut-$version-windows-x86_64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null

# --- build ---------------------------------------------------------------
if (-not $SkipBuild) {
    $env:FFMPEG_DIR = $FfmpegDir
    cargo build --release -p strandcut-app -p strandcut-cli --features libav
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}
Copy-Item target\release\strandcut.exe, target\release\strandcut-app.exe $stage

# --- BtbN FFmpeg DLLs + ffmpeg/ffprobe -----------------------------------
# ffmpeg.exe/ffprobe.exe ship too: proxy generation, title/subtitle
# pre-render, stabilization and AI audio extraction call them as
# subprocesses. They are small (the code lives in the shared DLLs
# we already bundle for libav), and bundling avoids a PATH install
# requirement. GPL obligations: LICENSE-ffmpeg.txt + NOTICE.
Copy-Item "$FfmpegDir\bin\*.dll" $stage
Copy-Item "$FfmpegDir\bin\ffmpeg.exe", "$FfmpegDir\bin\ffprobe.exe" $stage
if (Test-Path "$FfmpegDir\LICENSE.txt") {
    Copy-Item "$FfmpegDir\LICENSE.txt" "$stage\LICENSE-ffmpeg.txt"
}

# --- AI engines (pinned official releases, SHA-256 verified) -------------
$cache = if ($env:STRANDCUT_ENGINE_CACHE) { $env:STRANDCUT_ENGINE_CACHE } else { Join-Path $dist 'engine-cache' }
New-Item -ItemType Directory -Force $cache | Out-Null

function Get-PinnedArchive($url, $file, $sha256) {
    $path = Join-Path $cache $file
    if (-not (Test-Path $path)) {
        Write-Host "downloading $url"
        Invoke-WebRequest $url -OutFile $path
    }
    $actual = (Get-FileHash $path -Algorithm SHA256).Hash.ToLower()
    if ($actual -ne $sha256) {
        throw "SHA-256 mismatch for $file : got $actual want $sha256"
    }
    return $path
}

# whisper.cpp b5907 CPU build (MIT). Only whisper-cli.exe and the
# DLLs it loads ship; the other 20+ example/test exes do not.
$whisperZip = Get-PinnedArchive `
    'https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip' `
    'whisper-bin-x64-b5907.zip' `
    'ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b'
$whisperDir = Join-Path $cache 'whisper-b5907'
if (Test-Path $whisperDir) { Remove-Item -Recurse -Force $whisperDir }
Expand-Archive $whisperZip -DestinationPath $whisperDir
Copy-Item "$whisperDir\Release\whisper-cli.exe" $stage
Copy-Item "$whisperDir\Release\whisper.dll" $stage
Copy-Item "$whisperDir\Release\ggml*.dll" $stage

# sherpa-onnx v2.0.4 win-x64 shared MT (Apache-2.0; MT = static CRT,
# no VC runtime dependency for these exes). onnxruntime.dll from the
# same archive doubles as the in-process MODNet/upscale runtime.
$sherpaTar = Get-PinnedArchive `
    'https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-win-x64-shared-MT-Release.tar.bz2' `
    'sherpa-onnx-v2.0.4-win-x64-shared-MT-Release.tar.bz2' `
    '111d4a471e049b65137bef589837f4fdcab4d4732cc4e4a7f2412f16063d41bc'
$sherpaDir = Join-Path $cache 'sherpa-v2.0.4'
if (Test-Path $sherpaDir) { Remove-Item -Recurse -Force $sherpaDir }
New-Item -ItemType Directory -Force $sherpaDir | Out-Null
tar -xjf $sherpaTar -C $sherpaDir
if ($LASTEXITCODE -ne 0) { throw "tar extract failed for sherpa-onnx archive" }
$sherpaBin = Get-ChildItem $sherpaDir -Directory | Select-Object -First 1 |
    ForEach-Object { Join-Path $_.FullName 'bin' }
Copy-Item "$sherpaBin\sherpa-onnx-offline-tts.exe" $stage
Copy-Item "$sherpaBin\sherpa-onnx-offline-denoiser.exe" $stage
Copy-Item "$sherpaBin\sherpa-onnx-offline-source-separation.exe" $stage
Copy-Item "$sherpaBin\onnxruntime.dll" $stage
Copy-Item "$sherpaBin\onnxruntime_providers_shared.dll" $stage

# --- VC++ runtime (app-local deployment) ---------------------------------
# strandcut*.exe (MSVC) and whisper-cli.exe need vcruntime140 /
# msvcp140. Copy from the local VS redist when present so the zip
# runs on machines without the VC++ redistributable installed.
$redist = Get-ChildItem "${env:ProgramFiles}\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT" -Directory -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if ($redist) {
    Copy-Item "$($redist.FullName)\vcruntime140.dll" $stage -ErrorAction SilentlyContinue
    Copy-Item "$($redist.FullName)\vcruntime140_1.dll" $stage -ErrorAction SilentlyContinue
    Copy-Item "$($redist.FullName)\msvcp140.dll" $stage -ErrorAction SilentlyContinue
} else {
    Write-Warning "VC++ redist not found; users may need the VC++ 2015-2022 x64 redistributable"
}

# --- docs + licenses -------------------------------------------------------
Copy-Item LICENSE, NOTICE, README.md, CHANGELOG.md $stage
# whisper.cpp MIT license text (from the pinned tag, not the zip,
# which does not carry it).
$whisperLicense = Join-Path $cache 'LICENSE-whisper.cpp'
if (-not (Test-Path $whisperLicense)) {
    Invoke-WebRequest 'https://raw.githubusercontent.com/ggml-org/whisper.cpp/b5907/LICENSE' -OutFile $whisperLicense
}
Copy-Item $whisperLicense "$stage\LICENSE-whisper.cpp"

# --- zip + checksums -------------------------------------------------------
$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $stage -DestinationPath $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
"$hash  $name.zip" | Set-Content (Join-Path $dist "strandcut-$version-SHA256SUMS-windows.txt") -Encoding ascii

$zipMb = [math]::Round((Get-Item $zip).Length / 1MB, 1)
$stageMb = [math]::Round((Get-ChildItem $stage -Recurse | Measure-Object Length -Sum).Sum / 1MB, 1)
Write-Host "package: $zip ($zipMb MB, staged $stageMb MB)"
Get-ChildItem $stage | Sort-Object Name | ForEach-Object { Write-Host "  $($_.Name)" }
