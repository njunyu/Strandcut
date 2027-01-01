//! UI language: Simplified Chinese / English.
//!
//! Mechanism choice: a hand-maintained Rust string table
//! injected into the Slint window as `t-*` properties, instead
//! of Slint's `@tr` + gettext `.po` files. Reasons: most
//! user-visible text is dynamic status messages built in Rust
//! (file names, durations, percents), which the table formats
//! with `{0}`/`{1}` placeholders in one place; a missing
//! translation is a compile-time impossibility (every key has
//! both languages in one macro row, and a unit test checks
//! placeholder parity); and there is no extra build step
//! (msgfmt/.po compilation) to keep working on Windows.
//! Switching language re-pushes the `t-*` properties and
//! refreshes dynamic labels, so it takes effect immediately.
//!
//! Scope: all GUI chrome (toolbar, transport, title/keyframe/
//! transition/effect rows, canvas + export panels, recovery
//! banner, status messages, native dialog titles, close
//! prompt). Known error strings from session/core are mapped
//! in [`localize_error`]; anything unmapped (ffmpeg/libav/OS
//! error text, CLI output) stays in its original language —
//! never blank, never a raw key.

use std::path::{Path, PathBuf};

/// A resolved UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Zh,
}

/// The user's language preference (persisted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LangPref {
    /// Follow the system locale (zh* → Chinese, else English).
    #[default]
    System,
    En,
    Zh,
}

impl LangPref {
    pub fn as_str(&self) -> &'static str {
        match self {
            LangPref::System => "system",
            LangPref::En => "en",
            LangPref::Zh => "zh",
        }
    }

    pub fn parse(text: &str) -> Option<LangPref> {
        match text.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(LangPref::System),
            "en" | "english" => Some(LangPref::En),
            "zh" | "zh-cn" | "chinese" => Some(LangPref::Zh),
            _ => None,
        }
    }

    /// Combo-box index in the toolbar language picker.
    pub fn combo_index(&self) -> i32 {
        match self {
            LangPref::System => 0,
            LangPref::Zh => 1,
            LangPref::En => 2,
        }
    }

    pub fn from_combo_index(index: i32) -> LangPref {
        match index {
            1 => LangPref::Zh,
            2 => LangPref::En,
            _ => LangPref::System,
        }
    }

    pub fn resolve(&self) -> Lang {
        match self {
            LangPref::En => Lang::En,
            LangPref::Zh => Lang::Zh,
            LangPref::System => system_lang(),
        }
    }
}

/// Pure system-language decision from locale name candidates
/// (e.g. "zh_CN.UTF-8", "zh-Hans-CN", "en_US"): the first
/// candidate that names a language decides; zh* → Chinese,
/// anything else → English. Empty / "C" / "POSIX" candidates
/// carry no language and are skipped.
pub fn lang_from_locales<'a>(candidates: impl IntoIterator<Item = &'a str>) -> Lang {
    for candidate in candidates {
        let name = candidate.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("c") || name.eq_ignore_ascii_case("posix") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        return if lower.starts_with("zh") {
            Lang::Zh
        } else {
            Lang::En
        };
    }
    Lang::En
}

/// System locale names for this process, most specific first.
/// Unix: LC_ALL / LC_MESSAGES / LANG / LANGUAGE (colon list).
/// Windows: the user default locale name from Win32
/// `GetUserDefaultLocaleName` (e.g. "zh-CN") — the registry
/// regional setting; env vars are still honored first so
/// `LANG=zh_CN` works for testing on any platform.
pub fn system_locale_candidates() -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                candidates.push(value);
            }
        }
    }
    if let Ok(language) = std::env::var("LANGUAGE") {
        candidates.extend(
            language
                .split(':')
                .filter(|part| !part.trim().is_empty())
                .map(str::to_string),
        );
    }
    #[cfg(windows)]
    if let Some(name) = windows_user_locale_name() {
        candidates.push(name);
    }
    candidates
}

#[cfg(windows)]
fn windows_user_locale_name() -> Option<String> {
    // LOCALE_NAME_MAX_LENGTH is 85 UTF-16 code units.
    let mut buffer = [0u16; 85];
    // SAFETY: plain Win32 call writing into our stack buffer;
    // returns the length including the NUL, or 0 on failure.
    let len = unsafe {
        extern "system" {
            fn GetUserDefaultLocaleName(buffer: *mut u16, buffer_length: i32) -> i32;
        }
        GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32)
    };
    if len <= 1 {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..(len as usize - 1)]))
}

pub fn system_lang() -> Lang {
    let candidates = system_locale_candidates();
    lang_from_locales(candidates.iter().map(String::as_str))
}

/// Per-user config directory, from environment values passed
/// in (pure; [`user_config_dir`] feeds it real env). Windows:
/// `%APPDATA%\Strandcut`; macOS: `~/Library/Application
/// Support/Strandcut`; Linux: `$XDG_CONFIG_HOME/strandcut` or
/// `~/.config/strandcut`.
pub fn user_config_dir_from(
    os: &str,
    appdata: Option<&str>,
    xdg_config_home: Option<&str>,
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
            if let Some(xdg) = xdg_config_home.filter(|s| !s.is_empty()) {
                Some(PathBuf::from(xdg).join("strandcut"))
            } else {
                home.filter(|s| !s.is_empty())
                    .map(|home| PathBuf::from(home).join(".config/strandcut"))
            }
        }
    }
}

pub fn user_config_dir() -> Option<PathBuf> {
    user_config_dir_from(
        std::env::consts::OS,
        std::env::var("APPDATA").ok().as_deref(),
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("HOME")
            .ok()
            .or_else(|| std::env::var("USERPROFILE").ok())
            .as_deref(),
    )
    .map(strandcut_core::diag::prefer_existing_user_dir)
}

/// Preferences file inside the config dir (simple `key=value`
/// lines; currently only `language=`).
pub fn preferences_path() -> Option<PathBuf> {
    user_config_dir().map(|dir| dir.join("preferences.txt"))
}

/// Parse the language preference from preferences-file text.
/// Unknown/missing values fall back to `System`.
pub fn parse_language_preference(text: &str) -> LangPref {
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("language=") {
            if let Some(pref) = LangPref::parse(value) {
                return pref;
            }
        }
    }
    LangPref::System
}

pub fn load_language_preference_from(path: &Path) -> LangPref {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_language_preference(&text),
        Err(_) => LangPref::System,
    }
}

pub fn load_language_preference() -> LangPref {
    match preferences_path() {
        Some(path) => load_language_preference_from(&path),
        None => LangPref::System,
    }
}

/// Persist the preference, preserving other `key=value` lines
/// already in the file. Best-effort: failure is reported to
/// the caller for a status note, never blocks the switch.
pub fn save_language_preference_to(path: &Path, pref: LangPref) -> Result<(), String> {
    let mut lines: Vec<String> = std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter(|line| !line.trim_start().starts_with("language="))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    lines.push(format!("language={}", pref.as_str()));
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(path, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

/// App preferences beyond language, same `key=value` file.
/// Defaults match the pre-settings behaviour (snap on, proxies
/// on, click-selects-only, info logging, blue accent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPrefs {
    pub snap: bool,
    pub click_seek: bool,
    pub proxy: bool,
    /// 0 error, 1 warn, 2 info, 3 debug.
    pub log_level: i32,
    /// 0 blue, 1 green, 2 purple.
    pub accent: i32,
    /// Autosave quiet interval, seconds (crash journal).
    pub autosave_interval_secs: i32,
    /// Journal snapshots kept in the autosave ring.
    pub autosave_versions: i32,
    /// Last settings-page category (0..=8), remembered
    /// across restarts (settings plan batch 1 decision).
    pub settings_category: i32,
    /// Selected transcriber model id (`caption_model=` in
    /// preferences.txt, settings plan batch 2). Stored as
    /// the catalog id, not an index, so reordering tiers
    /// cannot silently change the user's pick; an unknown
    /// id falls back to the catalog default at resolve time
    /// (`settings::caption_model_index`), never here.
    pub caption_model: String,
    /// Automation MCP HTTP server intent (`mcp_enabled=`,
    /// settings plan batch 3). Default off; when on, the
    /// app listens on 127.0.0.1:`mcp_port` at startup. A
    /// failed bind keeps the intent on and surfaces the
    /// error — the switch is never silently flipped off.
    pub mcp_enabled: bool,
    /// Automation port (`mcp_port=`, default 7420, valid
    /// range 1024..=65535 enforced by
    /// `settings::parse_mcp_port`; out-of-range file values
    /// fall back to the default here).
    pub mcp_port: u16,
    /// Automation bearer token (`mcp_token=`), generated
    /// on first enable, stored in plaintext in
    /// preferences.txt (docs/privacy.md). Empty = not yet
    /// generated.
    pub mcp_token: String,
}

impl Default for AppPrefs {
    fn default() -> Self {
        AppPrefs {
            snap: true,
            click_seek: false,
            proxy: true,
            log_level: 2,
            accent: 0,
            autosave_interval_secs: 1,
            autosave_versions: 5,
            settings_category: 0,
            // Mirrors strandcut_ai::DEFAULT_MODEL_ID; i18n
            // stays catalog-free, resolution validates.
            caption_model: "base".to_string(),
            mcp_enabled: false,
            // Mirrors strandcut_mcp::http::DEFAULT_PORT;
            // i18n stays transport-free.
            mcp_port: 7420,
            mcp_token: String::new(),
        }
    }
}

pub fn parse_app_prefs(text: &str) -> AppPrefs {
    let mut prefs = AppPrefs::default();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match (key.trim(), value.trim()) {
            ("snap", v) => prefs.snap = v != "0",
            ("click_seek", v) => prefs.click_seek = v == "1",
            ("proxy", v) => prefs.proxy = v != "0",
            ("log_level", v) => {
                if let Ok(n) = v.parse::<i32>() {
                    prefs.log_level = n.clamp(0, 3);
                }
            }
            ("accent", v) => {
                if let Ok(n) = v.parse::<i32>() {
                    prefs.accent = n.clamp(0, 2);
                }
            }
            ("autosave_interval", v) => {
                if let Ok(n) = v.parse::<i32>() {
                    prefs.autosave_interval_secs = n.clamp(1, 3600);
                }
            }
            ("autosave_versions", v) => {
                if let Ok(n) = v.parse::<i32>() {
                    prefs.autosave_versions = n.clamp(1, 50);
                }
            }
            ("settings_category", v) => {
                if let Ok(n) = v.parse::<i32>() {
                    prefs.settings_category = n.clamp(0, 8);
                }
            }
            ("caption_model", v) if !v.is_empty() => {
                prefs.caption_model = v.to_string();
            }
            ("mcp_enabled", v) => prefs.mcp_enabled = v == "1",
            ("mcp_port", v) => {
                if let Ok(n) = v.parse::<u16>() {
                    if n >= 1024 {
                        prefs.mcp_port = n;
                    }
                }
            }
            ("mcp_token", v) => {
                prefs.mcp_token = v.to_string();
            }
            _ => {}
        }
    }
    prefs
}

pub fn load_app_prefs() -> AppPrefs {
    match preferences_path().and_then(|path| std::fs::read_to_string(path).ok()) {
        Some(text) => parse_app_prefs(&text),
        None => AppPrefs::default(),
    }
}

/// Persist one preference key, preserving other lines.
pub fn save_pref(key: &str, value: &str) -> Result<(), String> {
    let path = preferences_path().ok_or_else(|| "no config directory".to_string())?;
    let prefix = format!("{key}=");
    let mut lines: Vec<String> = std::fs::read_to_string(&path)
        .map(|text| {
            text.lines()
                .filter(|line| !line.trim_start().starts_with(&prefix))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    lines.push(format!("{key}={value}"));
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

/// Whole preferences-file text (empty when absent), for
/// parsers that own a key family (keymap, layout).
pub fn load_preferences_text() -> String {
    preferences_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
}

/// Replace every line starting with any of `prefixes` with
/// `lines`, preserving unrelated preferences. Used for the
/// `shortcut.` keymap block and the `workspace=`/`layout.`
/// layout block.
pub fn save_pref_block(prefixes: &[&str], lines: &[String]) -> Result<(), String> {
    let path = preferences_path().ok_or_else(|| "no config directory".to_string())?;
    let mut kept: Vec<String> = std::fs::read_to_string(&path)
        .map(|text| {
            text.lines()
                .filter(|line| {
                    let line = line.trim_start();
                    !prefixes.iter().any(|prefix| line.starts_with(prefix))
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    kept.extend(lines.iter().cloned());
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(&path, kept.join("\n") + "\n").map_err(|e| e.to_string())
}

pub fn save_language_preference(pref: LangPref) -> Result<(), String> {
    let path = preferences_path().ok_or_else(|| "no config directory".to_string())?;
    save_language_preference_to(&path, pref)
}

macro_rules! string_table {
    ($( $key:ident => $en:expr, $zh:expr );* $(;)?) => {
        /// Every user-visible GUI string, keyed. One macro row
        /// carries both languages, so a key cannot exist in
        /// only one language.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Key {
            $( $key ),*
        }

        impl Key {
            pub const ALL: &'static [Key] = &[ $( Key::$key ),* ];

            fn pair(&self) -> (&'static str, &'static str) {
                match self {
                    $( Key::$key => ($en, $zh) ),*
                }
            }
        }
    };
}

string_table! {
    // Toolbar / transport
    New => "New", "新建";
    Open => "Open…", "打开…";
    // Home page (recent projects)
    HomeWelcome => "Welcome back", "欢迎回来";
    HomeNewProject => "New project", "新建项目";
    HomeOpenProject => "Open project…", "打开项目…";
    HomeDocs => "Documentation", "文档";
    HomeGitHub => "GitHub", "GitHub 仓库";
    HomeReportIssue => "Report an issue", "报告问题";
    HomeEmpty => "No recent projects yet. Create a new project or open an existing one to get started.",
        "暂无最近项目，新建或打开一个项目开始剪辑。";
    HomeMissing => "File missing", "文件不存在";
    HomeRemove => "Remove from list", "从列表移除";
    HomeOpenFailed => "Could not open {0}: {1}", "无法打开 {0}：{1}";
    HomeLinkFailed => "Could not open link: {0}", "无法打开链接：{0}";
    ImportMedia => "Import media…", "导入素材…";
    Save => "Save", "保存";
    AddTitle => "Add title", "添加标题";
    AddSubtitle => "Add subtitle", "添加字幕";
    ImportSubtitles => "Import subtitles…", "导入字幕…";
    ExportSubtitles => "Export subtitles…", "导出字幕…";
    // Local AI auto-captions panel
    AiCaptions => "Auto captions (AI)…", "自动字幕（AI）…";
    AiCaptionsTitle => "Auto captions — local AI", "自动字幕 — 本地 AI";
    AiModel => "Model", "模型";
    AiLanguage => "Speech language", "语音语言";
    AiLangAuto => "Auto-detect", "自动检测";
    AiLangZh => "Chinese", "中文";
    AiLangEn => "English", "英文";
    AiScope => "Scope", "范围";
    AiScopeTimeline => "Whole timeline (mixed audio)", "整条时间线（混音识别）";
    AiScopeClip => "Selected clip", "选中片段";
    AiModelReady => "Model downloaded ({0}). Recognition runs fully offline.", "模型已下载（{0}），识别完全离线运行。";
    AiModelMissing => "Model not downloaded yet: {0} from Hugging Face (official whisper.cpp host), verified by SHA-256, stored in your user data folder. Nothing is uploaded.", "模型尚未下载：将从 Hugging Face（whisper.cpp 官方托管）下载 {0}，SHA-256 校验后存入用户数据目录，不上传任何内容。";
    AiModelCorrupt => "Downloaded model is corrupt (wrong size) and will be re-downloaded.", "已下载模型损坏（大小不符），将重新下载。";
    AiEngineMissing => "whisper-cli engine not found beside the app or on PATH; auto captions unavailable.", "未找到 whisper-cli 引擎（应用旁或 PATH），自动字幕不可用。";
    AiDownloadAndGenerate => "Download & generate", "下载并生成";
    AiGenerate => "Generate captions", "生成字幕";
    AiGoSettingsDownload => "Download in Settings…", "去设置下载…";
    AiDownloading => "Downloading model… {0}%", "正在下载模型… {0}%";
    AiVerifying => "Verifying model SHA-256…", "正在校验模型 SHA-256…";
    AiExtracting => "Extracting audio…", "正在提取音频…";
    AiRecognizing => "Recognizing speech… {0}%", "正在识别语音… {0}%";
    AiDone => "Auto captions: added {0} subtitle cue(s), skipped {1} overlapping. One undo removes them.", "自动字幕：已添加 {0} 条字幕，跳过 {1} 条重叠。一次撤销可全部移除。";
    AiFailed => "Auto captions failed: {0}", "自动字幕失败：{0}";
    AiNoClipSelected => "Select a media clip first, or choose whole-timeline scope.", "请先选中一个媒体片段，或选择整条时间线范围。";
    // Local AI tools panel (TTS / denoise / background removal)
    AiTts => "Voiceover (AI)…", "AI 配音…";
    AiDenoise => "Denoise clip (AI)…", "AI 降噪…";
    AiMatte => "Remove background (AI)…", "AI 抠图…";
    AiUpscale => "Upscale clip (AI)…", "AI 超分…";
    AiStabilize => "Stabilize clip…", "视频稳定…";
    AiSeparate => "Separate vocals/accompaniment (AI)…", "人声/伴奏分离（AI）…";
    AiTtsTitle => "Voiceover — local AI (Kokoro)", "AI 配音 — 本地 AI（Kokoro）";
    AiDenoiseTitle => "Denoise — local AI (DPDFNet)", "AI 降噪 — 本地 AI（DPDFNet）";
    AiMatteTitle => "Remove background — local AI (MODNet)", "AI 抠图 — 本地 AI（MODNet）";
    AiUpscaleTitle => "Upscale — local AI (Real-ESRGAN)", "AI 超分 — 本地 AI（Real-ESRGAN）";
    AiStabilizeTitle => "Stabilize — FFmpeg vidstab", "视频稳定 — FFmpeg vidstab";
    AiSeparateTitle => "Separate vocals/accompaniment — local AI", "人声/伴奏分离 — 本地 AI";
    AiTtsText => "Text", "配音文本";
    AiTtsTextHint => "Text to speak (prefilled from the selected subtitle/title)", "要朗读的文本（已从选中字幕/标题预填）";
    AiVoice => "Voice", "音色";
    AiVoiceEn1 => "English female 1", "英文女声 1";
    AiVoiceEn2 => "English female 2", "英文女声 2";
    AiVoiceEn3 => "English female 3", "英文女声 3";
    AiVoiceZhF => "Chinese female", "中文女声";
    AiVoiceZhM => "Chinese male", "中文男声";
    AiSpeed => "Speed", "语速";
    AiStrength => "Strength", "降噪强度";
    AiQuality => "Quality", "抠图质量";
    AiQualityFast => "Fast (256px, ~0.2s/frame CPU)", "快速（256px，CPU 约 0.2 秒/帧）";
    AiQualityBalanced => "Balanced (384px)", "均衡（384px）";
    AiQualityBest => "Quality (512px, ~0.6s/frame CPU)", "高质量（512px，CPU 约 0.6 秒/帧）";
    AiUpscaleScale => "Scale", "放大倍数";
    AiScale2x => "2x (recommended)", "2 倍（推荐）";
    AiScale4x => "4x (slow on CPU)", "4 倍（CPU 很慢）";
    AiUpscaleHint => "CPU inference is slow: short clips only. Video output is capped at 3840px long side; alpha is flattened to black.", "CPU 推理慢，仅建议短片段。视频输出长边上限 3840px；透明通道会压成黑底。";
    AiSmoothStrength => "Smoothing", "平滑强度";
    AiStabilizeMode => "Edges", "边缘处理";
    AiModeCrop => "Crop / zoom in (no black borders)", "裁剪放大（无黑边）";
    AiModeBlack => "Keep frame (black borders)", "保留画幅（黑边）";
    AiSeparateTier => "Model tier", "模型档位";
    AiTierSpleeter => "Fast — Spleeter (39 MB, weaker separation)", "快速 — Spleeter（39 MB，分离较弱）";
    AiTierUvr => "High quality — UVR MDX-Net (67 MB, slow on CPU)", "高质量 — UVR MDX-Net（67 MB，CPU 慢）";
    AiSeparateMute => "Mute original clip after separation", "分离后静音原片段";
    AiSeparateHint => "Vocals and accompaniment land on new tracks aligned to the selected clip (speed/volume inherited); the original clip is kept. Long clips are separated in chunks.", "人声与伴奏落到新轨道并与选中片段对齐（继承变速/音量），原片段保留；长片段分块分离。";
    AiStabilizeHint => "Two-pass vidstab analysis of the selected clip; audio is kept. No model download needed.", "对选中片段做 vidstab 两遍分析，保留音频，无需下载模型。";
    AiVidstabReady => "vidstab filters available in ffmpeg. Runs fully offline.", "ffmpeg 已含 vidstab 滤镜，完全离线运行。";
    AiVidstabMissing => "ffmpeg has no vidstab filters (needs a GPL build with libvidstab, e.g. BtbN win64-gpl); stabilization is unavailable.", "ffmpeg 无 vidstab 滤镜（需带 libvidstab 的 GPL 构建，如 BtbN win64-gpl），视频稳定不可用。";
    AiToolModelMissing => "Model not downloaded yet: {0} from the official source, verified by SHA-256, stored in your user data folder. Nothing is uploaded.", "模型尚未下载：将从官方源下载 {0}，SHA-256 校验后存入用户数据目录，不上传任何内容。";
    AiToolModelReady => "Model downloaded ({0}). Runs fully offline.", "模型已下载（{0}），完全离线运行。";
    AiSherpaMissing => "sherpa-onnx engine not found beside the app or on PATH; this AI tool is unavailable.", "未找到 sherpa-onnx 引擎（应用旁或 PATH），此 AI 工具不可用。";
    AiOrtMissing => "ONNX Runtime library not found beside the app; background removal is unavailable.", "未找到 ONNX Runtime 库（应用旁），抠图不可用。";
    AiDownloadAndRun => "Download & run", "下载并运行";
    AiRun => "Run", "运行";
    AiWorking => "Working… {0}", "处理中… {0}";
    AiTtsDone => "Voiceover added at {0}s ({1}s). One undo removes it.", "配音已添加到 {0} 秒处（时长 {1} 秒），一次撤销可移除。";
    AiDenoiseDone => "Denoised clip source replaced (original file kept). One undo restores it.", "已替换为降噪后的素材（原文件保留），一次撤销可恢复。";
    AiMatteDone => "Background removed; alpha clip replaced the source (original kept). One undo restores it.", "抠图完成，带透明通道的片段已替换原素材（原文件保留），一次撤销可恢复。";
    AiUpscaleDone => "Upscaled clip source replaced (original file kept). One undo restores it.", "已替换为超分后的素材（原文件保留），一次撤销可恢复。";
    AiSeparateDone => "Separated into vocals + accompaniment tracks (original kept). One undo removes both stems.", "已分离为人声与伴奏两轨（原片段保留），一次撤销可全部移除。";
    AiStabilizeDone => "Stabilized clip source replaced (original file kept). One undo restores it.", "已替换为稳定后的素材（原文件保留），一次撤销可恢复。";
    AiToolFailed => "AI tool failed: {0}", "AI 工具失败：{0}";
    AiSelectMediaClip => "Select a video, audio or image clip first.", "请先选中一个视频、音频或图片片段。";
    AiTtsEmptyText => "Enter the text to speak first.", "请先输入要朗读的文本。";
    Canvas => "Canvas", "画布";
    ExportMp4 => "Export MP4…", "导出 MP4…";
    CancelExport => "Cancel export", "取消导出";
    Undo => "Undo", "撤销";
    Redo => "Redo", "重做";
    Language => "Language", "语言";
    LangSystem => "System", "跟随系统";
    RecoverAutosave => "Recover autosave", "恢复自动保存";
    Dismiss => "Dismiss", "忽略";
    Play => "Play program", "节目播放";
    Pause => "Pause program", "节目暂停";
    SourcePlay => "Play source", "源播放";
    SourcePause => "Pause source", "源暂停";
    Split => "Split (S)", "分割 (S)";
    Delete => "Delete", "删除";
    RippleDelete => "Ripple delete", "波纹删除";
    ProxyOn => "Proxy: On", "代理：开";
    ProxyOff => "Proxy: Off", "代理：关";
    ClearProxies => "Clear proxies", "清理代理";
    ProxyCacheUsage => "Proxy cache: {0} MB", "代理缓存占用：{0} MB";
    Opacity => "Opacity", "不透明度";
    Fit => "Fit", "适应";
    Snap => "Snapping", "吸附";
    ZoomIn => "Zoom in", "放大";
    ZoomOut => "Zoom out", "缩小";
    // Layout panes (library / preview / inspector / timeline)
    MediaLibrary => "Media library", "素材库";
    ResizeLibraryPane => "Resize library pane", "调整素材库面板宽度";
    ResizeInspectorPane => "Resize inspector pane", "调整属性面板宽度";
    ResizeTimeline => "Resize timeline", "调整时间轴高度";
    AddTrack => "Add track", "添加轨道";
    MixTab => "Mix", "调音";
    Inspector => "Inspector", "属性";
    LibraryEmpty => "No media yet. Import a file to start.", "暂无素材，导入文件开始剪辑。";
    LibraryHint => "Click an item to add it to the timeline.", "点击素材添加到时间轴。";
    InspectorEmpty => "Select a clip to edit its properties.", "选中片段后在此编辑属性。";
    JumpStart => "Go to start", "跳到开头";
    CatMedia => "Media", "媒体";
    CatAudio => "Audio", "音频";
    CatText => "Text", "文本";
    CatSubtitles => "Subtitles", "字幕";
    CatEffects => "Effects", "效果";
    BasicProps => "Basic", "基本";
    TrackVisible => "Track visible", "轨道可见";
    TrackMuted => "Track muted", "轨道静音";
    AudioEmpty => "No audio yet. Import an audio file.", "暂无音频，导入音频文件。";
    TextHint => "Add a title at the playhead; edit it in the inspector.", "在播放头添加标题，在属性栏编辑。";
    EffectsHint => "Select a clip, then add an effect. Values live in the inspector.", "选中片段后添加效果，参数在属性栏调整。";
    Settings => "Settings", "设置";
    SetGeneral => "General", "通用";
    SetAppearance => "Appearance", "外观";
    SetShortcuts => "Shortcuts", "快捷键";
    SetTranscriber => "Transcriber", "转录器";
    SetVoice => "Voice", "语音";
    SetEnhance => "Enhance", "增强";
    SetAutomation => "Automation", "自动化";
    SetAutomationNote => "External tools (MCP clients) can drive Strandcut through this local server. It works on its own project session and never touches the project open on screen. The stdio form also remains available: `strandcut mcp [project]`.", "外部工具（MCP 客户端）可通过此本地服务器驱动 Strandcut。它使用独立的项目会话，不会动屏幕上打开的项目。stdio 形式同样可用：`strandcut mcp [project]`。";
    SetMcpEnable => "Enable automation server (MCP over HTTP)", "启用自动化服务器（MCP HTTP）";
    SetMcpRunning => "Running at {0}", "运行中：{0}";
    SetMcpStopped => "Stopped. Nothing is listening.", "已停止，未监听任何端口。";
    SetMcpFailed => "Failed to start: {0}", "启动失败：{0}";
    SetMcpConnected => "{0} connected", "已连接 {0} 个";
    SetMcpAddress => "Address (this computer only)", "地址（仅本机）";
    SetMcpPort => "Port", "端口";
    SetMcpApplyPort => "Apply port", "应用端口";
    SetMcpPortInvalid => "Port must be a whole number from 1024 to 65535; nothing was changed.", "端口须为 1024–65535 的整数；未做任何更改。";
    SetMcpToken => "Access token", "访问令牌";
    SetMcpTokenNone => "Not generated yet — turn the server on", "尚未生成——开启服务器后生成";
    SetMcpShowToken => "Show token", "显示令牌";
    SetMcpHideToken => "Hide token", "隐藏令牌";
    SetMcpCopyToken => "Copy token", "复制令牌";
    SetMcpTokenCopied => "Automation token copied.", "自动化令牌已复制。";
    SetMcpRegenerate => "Generate new token", "生成新令牌";
    SetMcpSecurityNote => "Requests must send this token as `Authorization: Bearer <token>`. The token is stored in plaintext in preferences.txt in your config folder; anyone who can read it and reach this computer's loopback interface can drive the automation session with your file permissions — there is no sandbox. Generating a new token invalidates the old one immediately. Browser requests (Origin header) and non-loopback Host headers are rejected. Long tools return only their final response over HTTP (no progress stream); disconnecting cancels them.", "请求必须以 `Authorization: Bearer <令牌>` 携带此令牌。令牌以明文存放在配置目录的 preferences.txt 中；任何能读到它并能访问本机回环接口的人，都能以你的文件权限驱动自动化会话——没有沙箱。生成新令牌后旧令牌立即失效。浏览器请求（带 Origin 头）与非本机 Host 头会被拒绝。长任务在 HTTP 下只返回最终响应（无进度流）；断开连接即取消。";
    SetVersionNote => "Update checks run only when you click the button: Strandcut queries GitHub for the latest release tag. Nothing is checked automatically, no project or media data is sent, and updates are never downloaded or installed by the app — the download page opens in your browser.", "检查更新仅在点击按钮时运行：Strandcut 向 GitHub 查询最新发布标签。不会自动检查、不发送项目或素材数据，应用也不会自行下载或安装更新——下载页在浏览器中打开。";
    SetCheckUpdates => "Check for updates", "检查更新";
    SetCheckingUpdates => "Checking…", "正在检查…";
    SetUpdateIdle => "Not checked yet in this session.", "本次运行尚未检查。";
    SetUpdateAvailable => "A new version is available: {0} (you have {1}).", "有新版本：{0}（当前版本 {1}）。";
    SetUpdateUpToDate => "You are up to date ({0} is the latest release).", "已是最新版本（最新发布为 {0}）。";
    SetUpdateCurrentNewer => "Your version {0} is newer than the latest published release ({1}).", "当前版本 {0} 比最新发布 {1} 还新。";
    SetUpdateFailed => "Update check failed: {0}", "检查更新失败：{0}";
    SetUpdateUnrecognized => "The latest release tag {0} is not a recognized version number.", "最新发布标签 {0} 不是可识别的版本号。";
    SetUpdateLastChecked => "Last checked: {0}", "上次检查：{0}";
    SetOpenDownloadPage => "Open download page", "打开下载页";
    SetAbout => "About", "关于";
    SetClickSeek => "Clicking a clip moves the playhead", "点击片段移动播放头";
    SetProxy => "Preview proxies for large media", "大素材预览代理";
    SetLogLevel => "Log level", "日志级别";
    SetAutosaveInterval => "Autosave interval (after edits pause)", "自动保存间隔（编辑停顿后）";
    SetAutosaveVersions => "Autosave versions kept", "保留的自动保存版本数";
    SetAutosaveNote => "Snapshots go to the crash journal in your user data folder; if the app dies, the newest is offered for recovery on next start.", "快照写入用户数据目录的崩溃 journal；应用异常退出后，下次启动会提示恢复最新一份。";
    SetAccent => "Accent color", "强调色";
    SetAccentBlue => "Monochrome", "极简白";
    SetAccentGreen => "Green", "绿";
    SetAccentPurple => "Purple", "紫";
    SetThemeNote => "Theme: dark (the only theme for now). Accent applies to selected tools and clips.", "主题：深色（目前唯一主题）。强调色作用于选中工具与片段。";
    SetModelsNote => "Models download only when you click Download; size and SHA-256 are verified against the catalog. Nothing is bundled or auto-downloaded.", "模型仅在点击下载时获取，按目录校验大小与 SHA-256。不随包分发、不自动下载。";
    SetDownload => "Download", "下载";
    SetDownloading => "Downloading…", "下载中…";
    SetDeleteModel => "Delete", "删除";
    SetModelReady => "Downloaded", "已下载";
    SetModelMissing => "Not downloaded", "未下载";
    SetModelCorrupt => "Corrupt — re-download", "已损坏，需重新下载";
    // Model cards (settings plan batch 2). Descriptions are
    // truthful per docs/ai.md: all four whisper tiers are
    // multilingual q5 (no English-only variant), tiny/base
    // speeds are the local measurements, small/large only
    // claim relative tiers, small is the Chinese starting
    // recommendation, Kokoro ships 103 voices of which the
    // picker names 5.
    SetModelDescTiny => "Fastest multilingual tier (q5); ~6x realtime measured locally. Weakest Chinese.", "多语言最快档（q5 量化）；本机实测约 6 倍实时，中文较弱。";
    SetModelDescBase => "Default balance of speed and accuracy (q5); ~1.9x realtime measured locally.", "默认档，速度与准确度均衡（q5 量化）；本机实测约 1.9 倍实时。";
    SetModelDescSmall => "Recommended starting tier for Chinese (q5); slower than Base, more accurate.", "中文推荐起步档（q5 量化）；比 Base 慢、更准。";
    SetModelDescLarge => "Best accuracy (q5); slowest on CPU.", "准确度最佳（q5 量化）；CPU 上最慢。";
    SetModelDescKokoro => "Chinese/English voiceover; 103 voices in the model, 5 named voices in the picker.", "中英文配音；模型含 103 个音色，面板提供 5 个常用音色。";
    SetModelDescDenoise => "Speech denoise for voice tracks (48 kHz).", "人声降噪（48 kHz），用于语音轨道。";
    SetModelDescMatte => "Portrait background removal with alpha output.", "人像抠图，输出带透明通道。";
    SetModelDescSpleeter => "Fast vocal/accompaniment separation (Spleeter 2stems).", "快速人声/伴奏分离（Spleeter 2stems）。";
    SetModelDescUvr => "High-quality vocal/accompaniment separation (UVR MDX-Net); slow on CPU.", "高质量人声/伴奏分离（UVR MDX-Net）；CPU 推理慢。";
    SetModelDescUpscale => "4x image/video upscaling; slow on CPU, short clips only.", "图像/视频 4 倍超分；CPU 推理慢，仅建议短片段。";
    SetModelInUse => "In use", "使用中";
    SetModelSpeed => "Speed", "速度";
    SetModelSummary => "{0} installed · {1} on disk", "已安装 {0} 个 · 占用磁盘 {1}";
    SetModelLocal => "Runs locally", "在本地运行";
    SetEngineWhisperMissing => "whisper-cli engine not found beside the app or on PATH; auto captions are unavailable until it is installed. Models can still be downloaded.", "未找到 whisper-cli 引擎（应用旁或 PATH），安装前自动字幕不可用；模型仍可下载。";
    SetEngineSherpaMissing => "sherpa-onnx engine not found beside the app or on PATH; voiceover and denoise are unavailable until it is installed. Models can still be downloaded.", "未找到 sherpa-onnx 引擎（应用旁或 PATH），安装前配音与降噪不可用；模型仍可下载。";
    SetEngineOrtMissing => "ONNX Runtime library not found beside the app; background removal and upscaling are unavailable until it is installed. Models can still be downloaded.", "未找到 ONNX Runtime 库（应用旁），安装前抠图与超分不可用；模型仍可下载。";
    SetVidstabNote => "Stabilization uses FFmpeg's built-in vidstab; no model download needed. {0}", "稳定化使用 FFmpeg 内置 vidstab，无需下载模型。{0}";
    SetVersion => "Version", "版本";
    SetLicense => "License: AGPL-3.0-or-later. Third-party notices in the bundled NOTICE file.", "许可证：AGPL-3.0-or-later。第三方声明见随包 NOTICE 文件。";
    SetSystemInfo => "System information", "系统信息";
    SetCopySystemInfo => "Copy system information", "复制系统信息";
    SetSystemInfoCopied => "System information copied.", "系统信息已复制。";
    SetSysApplication => "Application", "应用程序";
    SetSysBuild => "Build", "构建";
    SetSysRenderer => "Renderer", "渲染器";
    SetSysLibav => "Linked libav", "链接 libav";
    SetSysOs => "Operating system", "操作系统";
    SetSysProcessor => "Processor", "处理器";
    SetSysProjectFormat => "Project format version", "项目格式版本";
    SetSysToolchain => "Toolchain", "工具链";
    SetSysNotFound => "not found", "未找到";
    SetSysOn => "on", "开";
    SetSysOff => "off", "关";
    SetSysThreads => "threads", "线程";
    SetSysUnknown => "unknown", "未知";
    SetOpenLogFolder => "Open log folder", "打开日志目录";
    SetOpenConfigFolder => "Open config folder", "打开配置目录";
    SetOpenFolderFailed => "Could not open folder: {0}", "无法打开目录：{0}";
    SetSysProbeNote => "FFmpeg presence is probed once per session; restart Strandcut after installing it.", "FFmpeg 是否存在每会话只探一次；安装后请重启 Strandcut。";
    ScAltSnap => "Disable snapping while dragging", "拖拽时临时关闭吸附";
    JumpEnd => "Go to end", "跳到结尾";
    // Title editor row
    TitleLabel => "Title:", "标题：";
    SubtitleLabel => "Subtitle:", "字幕：";
    SubtitlePlaceholder => "Subtitle text", "字幕文字";
    SubtitleDefault => "Subtitle", "字幕";
    ApplySubtitle => "Apply subtitle", "应用字幕";
    TitlePlaceholder => "Title text", "标题文字";
    TitleDefault => "Title", "标题";
    Size => "Size", "字号";
    ColorWhite => "White", "白色";
    ColorYellow => "Yellow", "黄色";
    ColorBlack => "Black", "黑色";
    ColorRed => "Red", "红色";
    ColorCyan => "Cyan", "青色";
    AnchorTop => "Top", "顶部";
    AnchorCenter => "Center", "居中";
    AnchorBottom => "Bottom", "底部";
    ApplyTitle => "Apply title", "应用标题";
    // P1 keyframe / transition / effect rows
    Keyframes => "Keyframes", "关键帧";
    PropOpacity => "Opacity", "不透明度";
    PropScale => "Scale", "缩放";
    PropOffsetX => "Offset X", "X 偏移";
    PropOffsetY => "Offset Y", "Y 偏移";
    PropVolume => "Volume", "音量";
    PropSpeed => "Speed", "速度";
    Speed => "Speed", "变速";
    SpeedNote => "Constant speed keeps the source span (2x = half duration) and clears the speed curve; audio pitch is preserved.", "恒定变速保持源素材跨度（2x = 时长减半）并清除速度曲线；音频保调。";
    AddKeyframe => "◆ Add at playhead", "◆ 在播放头添加";
    DeleteKeyframe => "Delete ◆", "删除 ◆";
    Scale => "Scale", "缩放";
    Volume => "Clip volume", "片段音量";
    Transition => "Transition", "转场";
    TransitionNone => "None", "无";
    TransitionCrossfade => "Crossfade", "交叉淡化";
    TransitionDip => "Dip to black", "淡入淡出";
    Effects => "Effects", "特效";
    AddBrightness => "+ Brightness", "+ 亮度";
    AddContrast => "+ Contrast", "+ 对比度";
    AddSaturation => "+ Saturation", "+ 饱和度";
    AddBlur => "+ Blur", "+ 模糊";
    EffectBrightness => "brightness", "亮度";
    EffectContrast => "contrast", "对比度";
    EffectSaturation => "saturation", "饱和度";
    EffectBlur => "blur", "模糊";
    // Track headers / badges (display mapping of stored names)
    TrackTitles => "Titles", "标题轨";
    TrackSubtitles => "Subtitles", "字幕轨";
    TrackNumbered => "Track {0}", "轨道 {0}";
    ProxyBadgeGenerating => "proxy…", "代理生成中…";
    ProxyBadgeReady => "proxy", "代理";
    ProxyBadgeFailed => "proxy failed", "代理失败";
    TimelineMediaUnavailable => "Timeline thumbnail/waveform unavailable: {0}",
        "时间线缩略图/波形不可用：{0}";
    // Canvas panel
    CanvasSettings => "Canvas settings", "画布设置";
    Preset => "Preset", "预设";
    Custom => "Custom", "自定义";
    PresetVertical => "vertical", "竖屏";
    PresetSquare => "square", "方形";
    Width => "Width", "宽度";
    Height => "Height", "高度";
    FrameRate => "Frame rate", "帧率";
    FpsCustomPlaceholder => "fps (custom allowed)", "帧率（可自定义）";
    CanvasNote => "Width/height must be even (H.264 yuv420p), 16–7680. Titles keep canvas-relative position and font size.",
        "宽高必须为偶数（H.264 yuv420p），范围 16–7680。标题保持相对画布的位置与字号。";
    MatchFirstMedia => "Match first media", "匹配首个素材";
    // Export panel
    ExportSettings => "Export settings", "导出设置";
    Resolution => "Resolution", "分辨率";
    FollowCanvas => "Follow canvas", "跟随画布";
    Res720 => "720p (short side 720)", "720p（短边 720）";
    Res1080 => "1080p (short side 1080)", "1080p（短边 1080）";
    Res4k => "4K (short side 2160)", "4K（短边 2160）";
    QualityCrf => "Quality CRF", "质量 CRF";
    CrfNote => "Lower CRF = higher quality, larger file. The slider is in H.264 scale; AV1 maps it +12.",
        "CRF 越低画质越高、文件越大。滑杆为 H.264 尺度；AV1 自动映射 +12。";
    Codec => "Codec", "编码格式";
    Subtitles => "Subtitles", "字幕";
    SubtitleBurn => "Burn into video", "烧录到画面";
    SubtitleEmbed => "Embed subtitle stream (mov_text)", "内嵌字幕流 (mov_text)";
    SubtitleBoth => "Burn + embed", "烧录 + 内嵌";
    SubtitleNone => "Do not include", "不包含字幕";
    Encoder => "Encoder", "编码器";
    SoftwareEncoder => "Software (libx264)", "软件编码 (libx264)";
    SoftwareEncoderHevc => "Software (libx265)", "软件编码 (libx265)";
    SoftwareEncoderAv1 => "Software (libsvtav1)", "软件编码 (libsvtav1)";
    AudioBitrate => "Audio bitrate", "音频码率";
    Close => "Close", "关闭";
    Export => "Export", "导出";
    Exporting => "Exporting…", "导出中…";
    ExportEstimate => "Output {0}×{1} @ {2}fps · rough size estimate ≈ {3} (CRF is a quality target; actual size depends on content)",
        "输出 {0}×{1} @ {2}fps · 文件大小粗估 ≈ {3}（CRF 是质量目标，实际大小取决于内容）";
    ExportNoteLibav => "Hardware encoders (NVENC/QuickSync/AMF) are probed at export; if unavailable the export fails with a fallback hint instead of silently switching.",
        "硬件编码器（NVENC/QuickSync/AMF）导出时探测；不可用时导出会报错并提示回退，不会静默切换。";
    ExportNoteDefault => "Default build (ffmpeg subprocess): codec, subtitles, constant speed, resolution, frame rate, CRF and audio bitrate apply; hardware encoders and speed curves need the libav build.",
        "默认构建（ffmpeg 子进程）：编码格式、字幕、恒定变速、分辨率、帧率、CRF、音频码率生效；硬件编码与速度曲线需 libav 构建。";
    // Labels / status messages
    Ready => "Ready", "就绪";
    Untitled => "Untitled", "未命名";
    NoClipSelected => "No clip selected", "未选中片段";
    NoClipAtPlayhead => "No clip at playhead", "播放头处无片段";
    SelectedClip => "Selected: {0} ({1}s at {2}s)", "已选中：{0}（{1} 秒，位于 {2} 秒）";
    RecoveryFound => "Newer autosave found: {0}", "发现较新的自动保存：{0}";
    Welcome => "Import media to begin. Space = play/pause, S = split, drag clips to move/trim (Alt = no snap), Shift+wheel = scroll.",
        "导入素材开始剪辑。空格 = 播放/暂停，S = 分割，拖动片段移动/裁剪（Alt = 关闭吸附），Shift+滚轮 = 横向滚动。";
    RecoveryHint => "A newer autosave was found — recover it from the banner above.",
        "发现较新的自动保存——可用上方横幅恢复。";
    Autosaved => "Autosaved recovery file.", "已自动保存恢复文件。";
    AutosaveFailed => "Autosave failed: {0}", "自动保存失败：{0}";
    ProxiesReady => "Proxies ready — preview now uses proxy media.",
        "代理已就绪——预览改用代理素材。";
    ProxiesSomeFailed => "Some proxies failed to generate — preview uses original media for those.",
        "部分代理生成失败——这些素材预览使用原文件。";
    NewProject => "New project.", "已新建项目。";
    OpenedRecovery => "Opened project — a newer autosave is available above.",
        "项目已打开——上方有较新的自动保存可恢复。";
    Opened => "Opened {0}", "已打开 {0}";
    Imported => "Imported {0} file(s).", "已导入 {0} 个文件。";
    ExportRunning => "Export already running…", "导出已在进行…";
    ExportingFile => "Exporting {0} …", "正在导出 {0} …";
    ExportingProgress => "Exporting {0} … {1}%", "正在导出 {0} … {1}%";
    Exported => "Exported {0}", "已导出 {0}";
    CancellingExport => "Cancelling export…", "正在取消导出…";
    CanvasApplied => "Canvas {0}×{1} @ {2}fps (undoable).",
        "画布已设为 {0}×{1} @ {2}fps（可撤销）。";
    CanvasMatched => "Canvas matched to first media: {0}×{1} @ {2}fps.",
        "画布已匹配首个素材：{0}×{1} @ {2}fps。";
    NothingToChange => "Nothing to change.", "没有可更改的内容。";
    Undone => "Undo.", "已撤销。";
    NothingUndo => "Nothing to undo.", "没有可撤销的操作。";
    Redone => "Redo.", "已重做。";
    NothingRedo => "Nothing to redo.", "没有可重做的操作。";
    NothingToPlay => "Nothing to play yet — import media first.",
        "暂无可播放内容——请先导入素材。";
    NothingPlayable => "Nothing playable on visible tracks.",
        "可见轨道上没有可播放的片段。";
    PlayingNoAudio => "Playing without audio ({0}).", "无音频播放（{0}）。";
    SplitDone => "Split at playhead.", "已在播放头处分割。";
    Deleted => "Deleted selected clip.", "已删除选中片段。";
    RippleDeleted => "Ripple-deleted selected clip (later clips shifted).",
        "已波纹删除选中片段（后续片段已前移）。";
    TitleAdded => "Title added at playhead — edit it in the inspector.",
        "已在播放头处添加标题——在属性栏编辑。";
    SubtitleAdded => "Subtitle added at playhead — edit it in the inspector.",
        "已在播放头处添加字幕——在属性栏编辑。";
    SubtitlesImported => "Imported {0} subtitle cue(s), skipped {1} (overlap or unparsable).",
        "已导入 {0} 条字幕，跳过 {1} 条（重叠或无法解析）。";
    SubtitlesExported => "Exported {0} subtitle cue(s) to {1}",
        "已导出 {0} 条字幕到 {1}";
    NoSubtitles => "No subtitles to export yet.", "暂无字幕可导出。";
    SpeedSet => "Speed {0}x (duration {1}s).", "速度 {0}x（时长 {1} 秒）。";
    ProxiesOnMsg => "Proxies on — high-resolution media will generate proxies in the background.",
        "代理已开启——高分辨率素材将在后台生成代理。";
    ProxiesOffMsg => "Proxies off — preview uses original media.",
        "代理已关闭——预览使用原素材。";
    ProxyCacheCleared => "Proxy cache cleared ({0} MB freed). Toggle Proxy off/on to regenerate.",
        "代理缓存已清理（释放 {0} MB）。关闭再开启代理可重新生成。";
    Recovered => "Recovered autosave. Save to keep it.", "已恢复自动保存，保存后保留。";
    RecoveryDismissed => "Autosave recovery dismissed.", "已忽略自动保存恢复。";
    TitleUpdated => "Title updated.", "标题已更新。";
    SubtitleUpdated => "Subtitle updated.", "字幕已更新。";
    MoveStatus => "Move: starts {0}s, duration {1}s{2}", "移动：起始 {0} 秒，时长 {1} 秒{2}";
    OtherTrack => " (other track)", "（其他轨道）";
    TrimStatus => "Trim: {0}s .. {1}s (duration {2}s)", "裁剪：{0} 秒 .. {1} 秒（时长 {2} 秒）";
    ClipMoved => "Clip moved.", "片段已移动。";
    ClipTrimmed => "Clip trimmed.", "片段已裁剪。";
    DragCancelled => "Drag cancelled.", "拖动已取消。";
    Saved => "Saved {0}", "已保存 {0}";
    PreviewLoadFailed => "could not load preview frame: {0}", "无法加载预览帧：{0}";
    DefaultBuildNoAudio => "Default build: playback has no audio. Audio needs the libav build (--features libav).", "默认构建：播放无音频；音频需 libav 构建（--features libav）。";
    LanguageSet => "Language: {0}", "语言：{0}";
    // Native dialogs
    UnsavedTitle => "Unsaved changes", "未保存的更改";
    UnsavedDesc => "Save changes before closing?", "关闭前保存更改吗？";
    UnsavedDescContinue => "Save changes before continuing?", "继续前保存更改吗？";
    DialogOpenProject => "Open Strandcut project", "打开 Strandcut 项目";
    DialogImport => "Import media", "导入素材";
    DialogExport => "Export MP4", "导出 MP4";
    DialogSave => "Save Strandcut project", "保存 Strandcut 项目";
    DialogImportSubtitles => "Import subtitles (SRT / WebVTT)", "导入字幕（SRT / WebVTT）";
    DialogExportSubtitles => "Export subtitles", "导出字幕";
    FilterProject => "Strandcut project", "Strandcut 项目";
    FilterMedia => "Media", "媒体文件";
    FilterMp4 => "MP4 video", "MP4 视频";
    FilterSubtitles => "Subtitles (SRT / WebVTT)", "字幕文件 (SRT / WebVTT)";
    // Mapped error messages (session/core/settings)
    ErrNoClipSelected => "no clip selected", "未选中片段";
    ErrNoRecovery => "no recovery pending", "没有待恢复的自动保存";
    ErrJournalLocked => "another Strandcut session is using this project's autosave journal", "另一个 Strandcut 会话正在使用该项目的自动保存 journal";
    ErrNoVideoMatch => "no video in the media library to match", "素材库中没有可匹配的视频";
    ErrNoVideoSize => "{0} has no video size", "{0} 没有视频尺寸";
    ErrNoTimeline => "project has no active timeline", "项目没有活动时间线";
    ErrNoPathSaveAs => "project has no path yet; use Save As", "项目尚未保存，请使用另存为";
    ErrNoTracks => "timeline has no tracks", "时间线没有轨道";
    ErrNoDuration => "could not determine duration of {0}", "无法确定 {0} 的时长";
    ErrTransitionTooLong => "transition {0}s is longer than the previous clip ({1}s)",
        "转场 {0} 秒长于前一片段（{1} 秒）";
    ErrTransitionNeedsPrev => "transition needs a previous clip ending exactly at this clip's start",
        "转场需要前一片段恰好在本片段起始处结束";
    ErrNoClipSplit => "no clip under the playhead to split", "播放头下没有可分割的片段";
    ErrNotTitle => "selected clip is not a title", "选中片段不是标题";
    ErrSpeedKind => "speed applies to video/audio clips", "变速仅适用于视频/音频片段";
    ErrSpeedOverlap => "slower speed would overlap the next clip", "变慢后会与下一片段重叠，请先留出空间";
    ErrSubtitleOnMediaTrack => "subtitle clips cannot go on the {0} track", "字幕片段不能放在{0}上";
    ErrTargetTrack => "target track does not exist", "目标轨道不存在";
    ErrTitleOnMediaTrack => "title clips cannot go on the {0} track", "标题片段不能放在{0}上";
    ErrMediaOnTitleTrack => "media clips cannot go on the {0} track", "媒体片段不能放在{0}上";
    ErrWidthWhole => "Width must be a whole number", "宽度必须是整数";
    ErrHeightWhole => "Height must be a whole number", "高度必须是整数";
    ErrFpsNumber => "Frame rate must be a number", "帧率必须是数字";
    ErrCanvasDimRange => "canvas {0} {1} out of range {2}..={3}", "画布{0} {1} 超出范围 {2}..={3}";
    ErrCanvasDimOdd => "canvas {0} {1} is odd; H.264 yuv420p needs even dimensions",
        "画布{0} {1} 为奇数；H.264 yuv420p 需要偶数尺寸";
    ErrCanvasFpsRange => "canvas fps {0} out of range {1}..={2}",
        "画布帧率 {0} 超出范围 {1}..={2}";
    DimWidth => "width", "宽度";
    DimHeight => "height", "高度";
    ErrInvalidEdit => "invalid edit: {0}", "无效编辑：{0}";
    ErrClipNotFound => "clip {0} not found", "找不到片段 {0}";
    ErrTrackNotFound => "track {0} not found", "找不到轨道 {0}";
    ErrTimelineNotFound => "timeline {0} not found", "找不到时间线 {0}";
    ErrMediaNotFound => "media item {0} not found", "找不到素材 {0}";
    ErrMarkerNotFound => "marker {0} not found", "找不到标记 {0}";
    ErrPlayheadOutsideClip => "playhead is not inside the selected clip", "播放头不在选中片段内";
    ErrNudgeBeforeZero => "nudge would move the clip before 0", "微调会把片段移到 0 之前";
    // Markers (study #3)
    Markers => "Markers", "标记";
    AddMarker => "Add marker at playhead", "在播放头添加标记";
    MarkerDefault => "Marker {0}", "标记 {0}";
    MarkerName => "Name", "名称";
    MarkerNamePlaceholder => "Marker name", "标记名称";
    MarkerTime => "Time (s)", "时间（秒）";
    MarkerDuration => "Duration (s, 0 = point)", "时长（秒，0 = 点标记）";
    MarkerColor => "Color", "颜色";
    ApplyMarker => "Apply marker", "应用标记";
    DeleteMarker => "Delete marker", "删除标记";
    PrevMarker => "Previous marker", "上一个标记";
    NextMarker => "Next marker", "下一个标记";
    MarkersEmpty => "No markers yet. Press M or use the tray button to add one at the playhead.", "暂无标记。按 M 或用工具栏按钮在播放头添加。";
    MarkerAdded => "Marker added at {0}s.", "已在 {0} 秒处添加标记。";
    MarkerUpdated => "Marker updated.", "标记已更新。";
    MarkerDeleted => "Marker deleted.", "标记已删除。";
    MarkerNoNext => "No next marker.", "没有下一个标记。";
    MarkerNoPrev => "No previous marker.", "没有上一个标记。";
    MarkerJumped => "Marker: {0} ({1}s)", "标记：{0}（{1} 秒）";
    MarkerBadNumber => "Marker time/duration must be numbers >= 0.", "标记时间/时长必须是 >= 0 的数字。";
    // Shuttle / ripple trim / nudge (study #5/#6)
    ShuttleRate => "Shuttle {0}x — audio muted, preview by frame extraction (reverse included). K stops.", "穿梭 {0}x——音频静音，预览靠抽帧（倒放亦然）。K 停止。";
    ShuttleStopped => "Shuttle stopped.", "穿梭已停止。";
    RippleTrimmedHead => "Ripple-trimmed head to playhead (later clips shifted).", "已波纹裁剪头部到播放头（后续片段已前移）。";
    RippleTrimmedTail => "Ripple-trimmed tail to playhead (later clips shifted).", "已波纹裁剪尾部到播放头（后续片段已前移）。";
    Nudged => "Nudged clip {0} frame(s).", "片段已微调 {0} 帧。";
    // History panel (study #7)
    History => "History", "历史记录";
    HistoryEmpty => "No edits yet.", "暂无编辑记录。";
    HistoryCurrent => "Current state", "当前状态";
    HistoryInitial => "Initial state", "初始状态";
    ColorGreen => "Green", "绿色";
    ColorPurple => "Purple", "紫色";
    HistoryJumped => "History: jumped {0} step(s).", "历史记录：已跳转 {0} 步。";
    HistAddClip => "Add clip", "添加片段";
    HistDeleteClip => "Delete clip", "删除片段";
    HistMoveClip => "Move clip", "移动片段";
    HistTrimClip => "Trim clip", "裁剪片段";
    HistSplitClip => "Split clip", "分割片段";
    HistRippleDelete => "Ripple delete", "波纹删除";
    HistUpdateTitle => "Edit title/subtitle", "编辑标题/字幕";
    HistSetOpacity => "Set opacity", "设置不透明度";
    HistSetCanvas => "Set canvas", "设置画布";
    HistUpdateProps => "Edit clip properties", "编辑片段属性";
    HistSetSpeed => "Set clip speed", "设置片段速度";
    HistSwapMedia => "Replace clip source", "替换片段素材";
    HistTrackFlags => "Track visible/muted", "轨道可见/静音";
    HistAddMarker => "Add marker", "添加标记";
    HistDeleteMarker => "Delete marker", "删除标记";
    HistUpdateMarker => "Edit marker", "编辑标记";
    HistRippleTrim => "Ripple trim", "波纹裁剪";
    HistBatch => "Batch edit ({0} commands)", "批量编辑（{0} 条命令）";
    // Shortcut editor (registry-driven, study #15)
    ScEditHint => "Click a key button, then press the new shortcut. Esc cancels. Changes apply immediately and are saved.", "点击按键按钮后按下新快捷键，Esc 取消。修改立即生效并保存。";
    ScUnbind => "Unbind", "解绑";
    ScUnbound => "Unbound", "未绑定";
    ScCapturing => "Press a key…", "请按键…";
    ScConflict => "{0} is already used by {1}; binding unchanged.", "{0} 已被 {1} 使用，绑定未更改。";
    ScBound => "{0} is now {1}.", "{0} 已改为 {1}。";
    ScResetDone => "Shortcuts restored to defaults.", "快捷键已恢复默认。";
    ScFixedNote => "Fixed: Alt while dragging disables snapping. Escape also closes panels.", "固定操作：拖拽时按 Alt 临时关闭吸附；Esc 也可关闭面板。";
    // Audio level meters (adaptation #14)
    MetersTitle => "Level", "电平";
    MetersNoSignal => "No signal", "无信号";
    WorkspaceSet => "Workspace: {0}", "工作区：{0}";
    // Dual monitors / three-point editing / trim tools
    // (adaptation #2/#3/#4/#5/#13)
    SourceMonitor => "Source", "源监视器";
    ProgramMonitor => "Program", "节目监视器";
    SourceEmpty => "Select a media item to preview it here.", "在素材库选中素材在此预览。";
    SourceAudioOnly => "Audio source (no picture)", "音频源（无画面）";
    SourceRange => "In {0}s · Out {1}s", "入点 {0} 秒 · 出点 {1} 秒";
    ProgramRange => "Program in {0}s · out {1}s", "节目入点 {0} 秒 · 出点 {1} 秒";
    SourceLoaded => "Source: {0} — I/O mark in/out, F9 insert, F10 overwrite.", "源素材：{0}——I/O 标记入/出点，F9 插入，F10 覆盖。";
    Inserted => "Inserted source range at the playhead.", "已将源范围插入播放头处。";
    Overwritten => "Overwrote the playhead range with the source range.", "已用源范围覆盖播放头范围。";
    Appended => "Appended source range to the target track.", "已将源范围追加到目标轨道。";
    Lifted => "Lifted range (gap left).", "已提升范围（留空）。";
    Extracted => "Extracted range (gap closed).", "已抽取范围（闭合）。";
    MarkedIn => "In point: {0}s", "入点：{0} 秒";
    MarkedOut => "Out point: {0}s", "出点：{0} 秒";
    MarksCleared => "In/out points cleared.", "入/出点已清除。";
    PatchVideo => "V target: {0}", "视频目标轨：{0}";
    PatchAudio => "A target: {0}", "音频目标轨：{0}";
    ToolSet => "Tool: {0}", "工具：{0}";
    Rolled => "Rolled edit point by {0}s.", "剪辑点已滚动 {0} 秒。";
    Slipped => "Slipped source window by {0}s.", "源窗口已滑移 {0} 秒。";
    Slid => "Slid clip by {0}s.", "片段已滑动 {0} 秒。";
    RateStretched => "Rate-stretched clip to {0}s.", "片段已速率伸缩至 {0} 秒。";
    TrackLockedOn => "Track locked — clip edits will be rejected.", "轨道已锁定——片段编辑将被拒绝。";
    TrackLockedOff => "Track unlocked.", "轨道已解锁。";
    TrackSyncOn => "Sync lock on — insert/extract will shift this track.", "同步锁定已开——插入/抽取将移动此轨道。";
    TrackSyncOff => "Sync lock off.", "同步锁定已关。";
    ErrNoSource => "No source media selected. Click a library item first.", "未选中源素材，请先点击素材库中的素材。";
    ErrTrackLocked => "Track is locked; unlock it to edit.", "轨道已锁定，解锁后才能编辑。";
    HistInsertClip => "Insert edit", "插入编辑";
    HistOverwriteClip => "Overwrite edit", "覆盖编辑";
    HistLiftRange => "Lift range", "提升范围";
    HistExtractRange => "Extract range", "抽取范围";
    HistRollEdit => "Rolling edit", "滚动编辑";
    HistSlipClip => "Slip clip", "滑移片段";
    HistSlideClip => "Slide clip", "滑动片段";
    HistRateStretch => "Rate stretch", "速率伸缩";
    HistTrackLock => "Track lock/sync-lock", "轨道锁定/同步锁定";
    HistTrackMix => "Track mixer", "轨道混音";
    // Color workspace / scopes / mixer / effects browser /
    // bezier keyframes (batch 6)
    ColorTitle => "Color", "调色";
    ColorNoClip => "Select a clip to grade it. Sections edit the first effect of each kind on the clip; the chain order lives in the Effects workspace.",
        "选中片段后在此调色。各段编辑片段上该类型的第一个效果；效果链顺序在效果工作区调整。";
    ColorNoteDefaultBuild => "Default build preview does not apply effects (subprocess single frame); grading applies in the libav preview and export. The subprocess exporter refuses projects with active effects.",
        "默认构建预览不应用效果（子进程单帧）；调色在 libav 预览与导出中生效。子进程导出会明确拒绝含生效效果的项目。";
    ColorAddSection => "Add", "添加";
    ColorRemoveSection => "Reset section", "重置本段";
    ColorSectionBasic => "Basic correction", "基础校正";
    ColorSectionCreative => "Creative (LUT)", "创意（LUT）";
    ColorSectionCurves => "RGB curves", "RGB 曲线";
    ColorSectionWheels => "Color wheels (lift/gamma/gain sliders)", "色轮（暗部/中间调/亮部滑杆）";
    ColorSectionHsl => "HSL secondary", "HSL 二级";
    ColorSectionVignette => "Vignette", "暗角";
    LutChoose => "Choose .cube LUT…", "选择 .cube LUT…";
    LutClear => "Clear LUT", "清除 LUT";
    LutNone => "No LUT chosen", "未选择 LUT";
    LutApplied => "LUT applied: {0}", "已应用 LUT：{0}";
    CurveMaster => "Master", "主曲线";
    CurveRed => "R", "R";
    CurveGreen => "G", "G";
    CurveBlue => "B", "B";
    CurveHint => "Click to add a point, drag to move, select + Delete point to remove.",
        "点击添加控制点，拖动移动，选中后点「删除点」移除。";
    CurveDeletePoint => "Delete point", "删除点";
    CurveEndpointKeep => "Curve endpoints cannot be deleted; drag them or reset the channel.",
        "曲线端点不能删除；可拖动端点或重置通道。";
    CurveReset => "Reset channel", "重置通道";
    ScopesTitle => "Scopes", "示波器";
    ScopesHistogram => "Histogram (RGB + luma)", "直方图（RGB + 亮度）";
    ScopesWaveform => "Waveform (luma)", "波形（亮度）";
    ScopesNoFrame => "No Program frame yet. Scopes measure the composited frame at the playhead (libav build).",
        "尚无节目帧。示波器测量播放头处的合成帧（libav 构建）。";
    ScopesNoteDefaultBuild => "Scopes need the libav build's composited frame; the default build shows no scope data rather than fake data.",
        "示波器需要 libav 构建的合成帧；默认构建不显示示波数据，不造假。";
    ScopesSampled => "{0} px sampled from {1}×{2}", "采样 {0} 像素（源 {1}×{2}）";
    MixerTitle => "Audio track mixer", "音频轨道混音台";
    MixerNote => "Fader/pan/solo are real mix state: playback and libav export apply them; the subprocess exporter refuses mixer state explicitly.",
        "推子/pan/solo 是真实混音状态：播放与 libav 导出均生效；子进程导出会明确拒绝混音状态。";
    MixerMute => "M", "M";
    MixerSolo => "S", "S";
    MixerPan => "Pan", "声像";
    MixerGain => "Track gain", "轨道增益";
    LoudnessTitle => "Loudness (BS.1770, simplified)", "响度（BS.1770 简化版）";
    LoudnessMomentary => "Momentary", "瞬时";
    LoudnessIntegrated => "Integrated (this playback)", "综合（本次播放）";
    LoudnessTruePeak => "True peak", "真峰值";
    LoudnessNoSignal => "No audio bus yet — play with an audio device to measure.",
        "尚无音频总线——用带声卡的播放来测量。";
    LoudnessNote => "K-weighted gated measurement of the playback bus; true peak is a 4x cubic estimate, not a certified oversampling meter.",
        "播放总线的 K 加权门控测量；真峰值为 4 倍三次插值估计，非认证过采样表。";
    EffectSearchHint => "Search effects…", "搜索效果…";
    EffectCatAll => "All", "全部";
    EffectCatColor => "Color", "调色";
    EffectCatCreative => "Creative", "创意";
    EffectCatBlur => "Blur", "模糊";
    EffectBrowserEmpty => "No effects match.", "无匹配效果。";
    EffectApplied => "Effect added: {0}", "已添加效果：{0}";
    EffectChainHint => "Chain order is top-to-bottom. Add effects from the browser (left); color sections are edited in the Color workspace.",
        "效果链自上而下生效。从左侧浏览器添加效果；调色段在调色工作区编辑。";
    EasingLabel => "Easing (keyframe at playhead)", "缓动（播放头处关键帧）";
    EasingLinear => "Linear", "线性";
    EasingEaseIn => "Ease in", "缓入";
    EasingEaseOut => "Ease out", "缓出";
    EasingEaseInOut => "Ease in-out", "缓入缓出";
    EasingHold => "Hold", "保持";
    EasingBezier => "Bezier", "贝塞尔";
    EasingNoKeyframe => "No keyframe near the playhead for this property.",
        "该属性在播放头附近没有关键帧。";
    BezierHint => "Drag the two handles. Editor y is 0..1; stored overshoot handles are kept until dragged.",
        "拖动两个手柄。编辑器 y 范围 0..1；已存的过冲手柄在拖动前保持不变。";
    DialogLut => "Choose LUT (.cube)", "选择 LUT（.cube）";
    FilterCube => "Cube LUT", "Cube LUT 文件";

}

/// Look up a string. Missing translations cannot happen (see
/// module docs); English is the fallback by construction.
pub fn tr(lang: Lang, key: Key) -> &'static str {
    let (en, zh) = key.pair();
    match lang {
        Lang::En => en,
        Lang::Zh => {
            if zh.is_empty() {
                en
            } else {
                zh
            }
        }
    }
}

/// Look up and substitute `{0}`, `{1}`, … placeholders.
pub fn trf(lang: Lang, key: Key, args: &[&str]) -> String {
    let mut out = tr(lang, key).to_string();
    for (index, arg) in args.iter().enumerate() {
        out = out.replace(&format!("{{{index}}}"), arg);
    }
    out
}

/// Display name for a stored track name: the built-in defaults
/// localize, user-named tracks pass through untouched.
pub fn track_display_name(lang: Lang, stored: &str) -> String {
    if stored == "Titles" {
        return tr(lang, Key::TrackTitles).to_string();
    }
    if stored == "Subtitles" {
        return tr(lang, Key::TrackSubtitles).to_string();
    }
    if let Some(number) = stored.strip_prefix("Track ") {
        if number.chars().all(|c| c.is_ascii_digit()) && !number.is_empty() {
            return trf(lang, Key::TrackNumbered, &[number]);
        }
    }
    stored.to_string()
}

/// Proxy badge text for a media-layer badge token.
pub fn proxy_badge(lang: Lang, token: &str) -> String {
    match token {
        "proxy…" => tr(lang, Key::ProxyBadgeGenerating).to_string(),
        "proxy" => tr(lang, Key::ProxyBadgeReady).to_string(),
        "proxy failed" => tr(lang, Key::ProxyBadgeFailed).to_string(),
        other => other.to_string(),
    }
}

/// Effect row label for a core effect kind label token
/// (definition-table id; bilingual labels live in core).
pub fn effect_label(lang: Lang, token: &str) -> String {
    match strandcut_core::EffectKind::from_id(token) {
        Some(kind) => {
            let def = kind.def();
            match lang {
                Lang::En => def.label_en.to_string(),
                Lang::Zh => def.label_zh.to_string(),
            }
        }
        None => token.to_string(),
    }
}

/// History panel row label for a core command label key.
pub fn history_label(lang: Lang, label: &str, command_count: usize) -> String {
    let key = match label {
        "add_clip" => Key::HistAddClip,
        "delete_clip" => Key::HistDeleteClip,
        "move_clip" => Key::HistMoveClip,
        "trim_clip" => Key::HistTrimClip,
        "split_clip" => Key::HistSplitClip,
        "ripple_delete_clip" => Key::HistRippleDelete,
        "update_title" => Key::HistUpdateTitle,
        "set_opacity" => Key::HistSetOpacity,
        "set_canvas" => Key::HistSetCanvas,
        "update_clip_properties" => Key::HistUpdateProps,
        "set_clip_speed" => Key::HistSetSpeed,
        "swap_clip_media" => Key::HistSwapMedia,
        "set_track_flags" => Key::HistTrackFlags,
        "add_marker" => Key::HistAddMarker,
        "delete_marker" => Key::HistDeleteMarker,
        "update_marker" => Key::HistUpdateMarker,
        "ripple_trim_clip" => Key::HistRippleTrim,
        "insert_clip" => Key::HistInsertClip,
        "overwrite_clip" => Key::HistOverwriteClip,
        "lift_range" => Key::HistLiftRange,
        "extract_range" => Key::HistExtractRange,
        "roll_edit" => Key::HistRollEdit,
        "slip_clip" => Key::HistSlipClip,
        "slide_clip" => Key::HistSlideClip,
        "rate_stretch_clip" => Key::HistRateStretch,
        "set_track_lock" => Key::HistTrackLock,
        "set_track_mix" => Key::HistTrackMix,
        "batch" => return trf(lang, Key::HistBatch, &[&command_count.to_string()]),
        other => return other.to_string(),
    };
    tr(lang, key).to_string()
}

fn dim_name(lang: Lang, token: &str) -> &'static str {
    match token {
        "width" => tr(lang, Key::DimWidth),
        "height" => tr(lang, Key::DimHeight),
        _ => "",
    }
}

/// Map a known English error message (session/core/settings)
/// to the UI language. Unmapped messages — ffmpeg/libav/OS
/// error text with embedded paths and codes — pass through
/// unchanged rather than being mangled or hidden.
pub fn localize_error(lang: Lang, message: &str) -> String {
    if lang == Lang::En {
        return message.to_string();
    }
    let exact: &[(&str, Key)] = &[
        ("no clip selected", Key::ErrNoClipSelected),
        ("no source media selected", Key::ErrNoSource),
        ("no recovery pending", Key::ErrNoRecovery),
        (
            "another Strandcut session is using this project's autosave journal",
            Key::ErrJournalLocked,
        ),
        (
            "no video in the media library to match",
            Key::ErrNoVideoMatch,
        ),
        ("project has no active timeline", Key::ErrNoTimeline),
        ("project has no path yet; use Save As", Key::ErrNoPathSaveAs),
        ("timeline has no tracks", Key::ErrNoTracks),
        ("no clip under the playhead to split", Key::ErrNoClipSplit),
        ("selected clip is not a title", Key::ErrNotTitle),
        ("speed applies to video/audio clips", Key::ErrSpeedKind),
        (
            "slower speed would overlap the next clip",
            Key::ErrSpeedOverlap,
        ),
        ("target track does not exist", Key::ErrTargetTrack),
        (
            "playhead is not inside the selected clip",
            Key::ErrPlayheadOutsideClip,
        ),
        (
            "nudge would move the clip before 0",
            Key::ErrNudgeBeforeZero,
        ),
        ("Width must be a whole number", Key::ErrWidthWhole),
        ("Height must be a whole number", Key::ErrHeightWhole),
        ("Frame rate must be a number", Key::ErrFpsNumber),
    ];
    if message.contains("is locked; unlock it to edit") {
        return tr(lang, Key::ErrTrackLocked).to_string();
    }
    for (english, key) in exact {
        if message == *english {
            return tr(lang, *key).to_string();
        }
    }
    // Canvas panel errors append the bounds restatement; map
    // the core part and keep the suffix readable.
    if let Some(rest) = message.strip_prefix("canvas ") {
        if let Some(mapped) = localize_canvas_error(lang, rest) {
            return mapped;
        }
    }
    if let Some(rest) = message.strip_prefix("invalid edit: ") {
        let inner = localize_error(lang, rest);
        return trf(lang, Key::ErrInvalidEdit, &[&inner]);
    }
    for (prefix, key) in [
        ("clip ", Key::ErrClipNotFound),
        ("track ", Key::ErrTrackNotFound),
        ("timeline ", Key::ErrTimelineNotFound),
        ("media item ", Key::ErrMediaNotFound),
        ("marker ", Key::ErrMarkerNotFound),
    ] {
        if let Some(rest) = message.strip_prefix(prefix) {
            if let Some(id) = rest.strip_suffix(" not found") {
                return trf(lang, key, &[id]);
            }
        }
    }
    if let Some(path) = message.strip_suffix(" has no video size") {
        return trf(lang, Key::ErrNoVideoSize, &[path]);
    }
    if let Some(path) = message.strip_prefix("could not determine duration of ") {
        return trf(lang, Key::ErrNoDuration, &[path]);
    }
    if message == "transition needs a previous clip ending exactly at this clip's start" {
        return tr(lang, Key::ErrTransitionNeedsPrev).to_string();
    }
    if let Some(rest) = message.strip_prefix("transition ") {
        // "1.50s is longer than the previous clip (1.00s)"
        if let Some((duration, tail)) = rest.split_once("s is longer than the previous clip (") {
            if let Some(previous) = tail.strip_suffix("s)") {
                return trf(lang, Key::ErrTransitionTooLong, &[duration, previous]);
            }
        }
    }
    for (kind, key) in [
        ("title", Key::ErrTitleOnMediaTrack),
        ("subtitle", Key::ErrSubtitleOnMediaTrack),
        ("media", Key::ErrMediaOnTitleTrack),
    ] {
        if let Some(rest) = message.strip_prefix(&format!("{kind} clips cannot go on the ")) {
            if let Some(track) = rest.strip_suffix(" track") {
                let track = track_display_name(lang, track);
                return trf(lang, key, &[&track]);
            }
        }
    }
    message.to_string()
}

fn localize_canvas_error(lang: Lang, rest: &str) -> Option<String> {
    // rest: "width 1919 is odd; H.264 yuv420p needs even
    // dimensions (width/height even, 16..=7680; fps 1..=240)"
    // or "fps 0 out of range 1..=240 (...)" etc. The trailing
    // parenthetical restatement is dropped: the mapped message
    // already states the rule.
    let core = rest.split(" (width/height even").next().unwrap_or(rest);
    let mut parts = core.splitn(3, ' ');
    let subject = parts.next()?;
    let value = parts.next()?;
    let tail = parts.next()?;
    if subject == "fps" {
        let range = tail.strip_prefix("out of range ")?;
        let (lo, hi) = range.split_once("..=")?;
        return Some(trf(lang, Key::ErrCanvasFpsRange, &[value, lo, hi]));
    }
    let dim = dim_name(lang, subject);
    if dim.is_empty() {
        return None;
    }
    if tail.starts_with("is odd") {
        return Some(trf(lang, Key::ErrCanvasDimOdd, &[dim, value]));
    }
    if let Some(range) = tail.strip_prefix("out of range ") {
        let (lo, hi) = range.split_once("..=")?;
        return Some(trf(lang, Key::ErrCanvasDimRange, &[dim, value, lo, hi]));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let Some(end) = rest[start..].find('}') else {
                break;
            };
            found.push(rest[start..=start + end].to_string());
            rest = &rest[start + end + 1..];
        }
        found.sort();
        found
    }

    #[test]
    fn table_complete_and_placeholders_match() {
        assert!(Key::ALL.len() > 100);
        for key in Key::ALL {
            let (en, zh) = key.pair();
            assert!(!en.trim().is_empty(), "{key:?} missing English");
            assert!(!zh.trim().is_empty(), "{key:?} missing Chinese");
            assert_eq!(
                placeholders(en),
                placeholders(zh),
                "{key:?} placeholder mismatch: {en:?} vs {zh:?}"
            );
            // Chinese must actually be translated, not a copy
            // of the English (brand/format-only strings and
            // single-letter channel/mixer badges exempt: R/G/B
            // curve chips and M/S toggles are the same glyphs
            // in both languages).
            let badge = matches!(
                key,
                Key::CurveRed | Key::CurveGreen | Key::CurveBlue | Key::MixerMute | Key::MixerSolo
            );
            if !badge && en.chars().any(|c| c.is_ascii_alphabetic()) && !en.contains("Strandcut") {
                assert_ne!(en, zh, "{key:?} Chinese is untranslated");
            }
        }
    }

    #[test]
    fn format_substitutes_placeholders() {
        assert_eq!(trf(Lang::Zh, Key::Imported, &["3"]), "已导入 3 个文件。");
        assert_eq!(
            trf(Lang::En, Key::Saved, &["/tmp/a.json"]),
            "Saved /tmp/a.json"
        );
        assert_eq!(tr(Lang::Zh, Key::RippleDelete), "波纹删除");
        assert_eq!(tr(Lang::En, Key::RippleDelete), "Ripple delete");
    }

    #[test]
    fn system_language_decision() {
        assert_eq!(lang_from_locales(["zh_CN.UTF-8"]), Lang::Zh);
        assert_eq!(lang_from_locales(["zh-Hans-CN"]), Lang::Zh);
        assert_eq!(lang_from_locales(["ZH"]), Lang::Zh);
        assert_eq!(lang_from_locales(["en_US.UTF-8"]), Lang::En);
        assert_eq!(lang_from_locales(["ja_JP"]), Lang::En);
        assert_eq!(lang_from_locales(["", "C", "zh_TW"]), Lang::Zh);
        assert_eq!(lang_from_locales(["C.UTF-8"]), Lang::En);
        assert_eq!(lang_from_locales([] as [&str; 0]), Lang::En);
        // First real language wins (LC_ALL beats LANG).
        assert_eq!(lang_from_locales(["en_US", "zh_CN"]), Lang::En);
    }

    #[test]
    fn preference_parse_and_combo_round_trip() {
        for pref in [LangPref::System, LangPref::En, LangPref::Zh] {
            assert_eq!(LangPref::parse(pref.as_str()), Some(pref));
            assert_eq!(LangPref::from_combo_index(pref.combo_index()), pref);
        }
        assert_eq!(parse_language_preference("language=zh\n"), LangPref::Zh);
        assert_eq!(
            parse_language_preference("# comment\nother=1\nlanguage=en\n"),
            LangPref::En
        );
        assert_eq!(parse_language_preference(""), LangPref::System);
        assert_eq!(parse_language_preference("language=xx\n"), LangPref::System);
    }

    #[test]
    fn config_dir_per_platform() {
        assert_eq!(
            user_config_dir_from("windows", Some(r"C:\Users\u\AppData\Roaming"), None, None),
            Some(PathBuf::from(r"C:\Users\u\AppData\Roaming").join("Strandcut"))
        );
        assert_eq!(
            user_config_dir_from("macos", None, None, Some("/Users/u")),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/Strandcut"
            ))
        );
        assert_eq!(
            user_config_dir_from("linux", None, Some("/home/u/.config"), Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/strandcut"))
        );
        assert_eq!(
            user_config_dir_from("linux", None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/strandcut"))
        );
        assert_eq!(user_config_dir_from("windows", None, None, None), None);
    }

    #[test]
    fn preference_persistence_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-i18n-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("nested/preferences.txt");
        // Missing file → System.
        assert_eq!(load_language_preference_from(&path), LangPref::System);
        save_language_preference_to(&path, LangPref::Zh).unwrap();
        assert_eq!(load_language_preference_from(&path), LangPref::Zh);
        // Other keys survive a rewrite.
        std::fs::write(&path, "other=keep\nlanguage=zh\n").unwrap();
        save_language_preference_to(&path, LangPref::En).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("other=keep"), "{text}");
        assert_eq!(load_language_preference_from(&path), LangPref::En);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_mapping_covers_known_and_passes_unknown() {
        assert_eq!(localize_error(Lang::Zh, "no clip selected"), "未选中片段");
        assert_eq!(
            localize_error(Lang::Zh, "invalid edit: clip 7 not found"),
            "无效编辑：找不到片段 7"
        );
        assert_eq!(
            localize_error(
                Lang::Zh,
                "canvas width 1919 is odd; H.264 yuv420p needs even dimensions \
                 (width/height even, 16..=7680; fps 1..=240)"
            ),
            "画布宽度 1919 为奇数；H.264 yuv420p 需要偶数尺寸"
        );
        assert_eq!(
            localize_error(
                Lang::Zh,
                "transition 1.50s is longer than the previous clip (1.00s)"
            ),
            "转场 1.50 秒长于前一片段（1.00 秒）"
        );
        assert_eq!(
            localize_error(Lang::Zh, "media clips cannot go on the Titles track"),
            "媒体片段不能放在标题轨上"
        );
        // Unmapped (ffmpeg/OS text) passes through, never blank.
        let raw = "ffmpeg exited with code 1: Invalid argument";
        assert_eq!(localize_error(Lang::Zh, raw), raw);
        // English is identity.
        assert_eq!(
            localize_error(Lang::En, "no clip selected"),
            "no clip selected"
        );
    }

    #[test]
    fn track_and_badge_display_names() {
        assert_eq!(track_display_name(Lang::Zh, "Titles"), "标题轨");
        assert_eq!(track_display_name(Lang::Zh, "Subtitles"), "字幕轨");
        assert_eq!(
            localize_error(Lang::Zh, "subtitle clips cannot go on the Track 1 track"),
            "字幕片段不能放在轨道 1上"
        );
        assert_eq!(
            localize_error(Lang::Zh, "slower speed would overlap the next clip"),
            "变慢后会与下一片段重叠，请先留出空间"
        );
        assert_eq!(track_display_name(Lang::Zh, "Track 2"), "轨道 2");
        assert_eq!(track_display_name(Lang::Zh, "My B-roll"), "My B-roll");
        assert_eq!(track_display_name(Lang::En, "Track 2"), "Track 2");
        assert_eq!(proxy_badge(Lang::Zh, "proxy failed"), "代理失败");
        assert_eq!(effect_label(Lang::Zh, "saturation"), "饱和度");
    }
    #[test]
    fn app_prefs_parse_defaults_and_clamps() {
        assert_eq!(parse_app_prefs(""), AppPrefs::default());
        let prefs = parse_app_prefs(
            "language=zh\nsnap=0\nclick_seek=1\nproxy=0\nlog_level=3\naccent=2\nautosave_interval=10\nautosave_versions=3\nsettings_category=6\ncaption_model=small\nmcp_enabled=1\nmcp_port=8000\nmcp_token=abc123\n",
        );
        assert_eq!(
            prefs,
            AppPrefs {
                snap: false,
                click_seek: true,
                proxy: false,
                log_level: 3,
                accent: 2,
                autosave_interval_secs: 10,
                autosave_versions: 3,
                settings_category: 6,
                caption_model: "small".to_string(),
                mcp_enabled: true,
                mcp_port: 8000,
                mcp_token: "abc123".to_string(),
            }
        );
        // Automation defaults: off, port 7420, no token yet.
        // Out-of-range / unparseable ports keep the default;
        // mcp_enabled is strictly "1".
        let defaults = AppPrefs::default();
        assert!(!defaults.mcp_enabled);
        assert_eq!(defaults.mcp_port, 7420);
        assert_eq!(defaults.mcp_token, "");
        assert_eq!(parse_app_prefs("mcp_port=80\n").mcp_port, 7420);
        assert_eq!(parse_app_prefs("mcp_port=nope\n").mcp_port, 7420);
        assert_eq!(parse_app_prefs("mcp_port=65535\n").mcp_port, 65535);
        assert!(!parse_app_prefs("mcp_enabled=yes\n").mcp_enabled);
        assert_eq!(parse_app_prefs("mcp_token=\n").mcp_token, "");
        // caption_model: default base, empty value ignored,
        // unknown ids pass through (resolution falls back).
        assert_eq!(AppPrefs::default().caption_model, "base");
        assert_eq!(parse_app_prefs("caption_model=\n").caption_model, "base");
        assert_eq!(
            parse_app_prefs("caption_model = large-v3-turbo \n").caption_model,
            "large-v3-turbo"
        );
        assert_eq!(
            parse_app_prefs("caption_model=nope\n").caption_model,
            "nope"
        );
        let clamped = parse_app_prefs(
            "log_level=99\naccent=-1\nautosave_interval=0\nautosave_versions=999\nsettings_category=99\nunknown=x\n",
        );
        assert_eq!(clamped.log_level, 3);
        assert_eq!(clamped.accent, 0);
        assert_eq!(clamped.autosave_interval_secs, 1);
        assert_eq!(clamped.autosave_versions, 50);
        assert_eq!(clamped.settings_category, 8);
        assert_eq!(
            parse_app_prefs("settings_category=-3\n").settings_category,
            0
        );
    }
    #[test]
    fn history_labels_and_marker_errors_localize() {
        for label in [
            "add_clip",
            "delete_clip",
            "move_clip",
            "trim_clip",
            "split_clip",
            "ripple_delete_clip",
            "update_title",
            "set_opacity",
            "set_canvas",
            "update_clip_properties",
            "set_clip_speed",
            "swap_clip_media",
            "set_track_flags",
            "add_marker",
            "delete_marker",
            "update_marker",
            "insert_clip",
            "overwrite_clip",
            "lift_range",
            "extract_range",
            "roll_edit",
            "slip_clip",
            "slide_clip",
            "rate_stretch_clip",
            "set_track_lock",
            "ripple_trim_clip",
        ] {
            let en = history_label(Lang::En, label, 1);
            let zh = history_label(Lang::Zh, label, 1);
            assert!(!en.is_empty() && !zh.is_empty(), "{label}");
            assert_ne!(en, label, "{label} fell through unmapped");
        }
        assert_eq!(
            history_label(Lang::En, "batch", 3),
            "Batch edit (3 commands)"
        );
        assert_eq!(history_label(Lang::Zh, "batch", 3), "批量编辑（3 条命令）");
        assert_eq!(history_label(Lang::En, "unknown_key", 1), "unknown_key");
        assert_eq!(
            localize_error(Lang::Zh, "marker 7 not found"),
            "找不到标记 7"
        );
        assert_eq!(
            localize_error(Lang::Zh, "playhead is not inside the selected clip"),
            "播放头不在选中片段内"
        );
        assert_eq!(
            localize_error(Lang::Zh, "nudge would move the clip before 0"),
            "微调会把片段移到 0 之前"
        );
    }
}
