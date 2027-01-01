//! Split from main.rs (engineering batch A): settings_ui domain.
use super::*;

/// Bilingual card description key per global model index
/// (0..3 whisper tiers, 4 Kokoro, 5 denoise, 6 matte,
/// 7 upscale, 8 Spleeter, 9 UVR). Wording rules live
/// with the i18n table.
pub(crate) fn model_description_key(global_index: usize) -> Key {
    match global_index {
        0 => Key::SetModelDescTiny,
        1 => Key::SetModelDescBase,
        2 => Key::SetModelDescSmall,
        3 => Key::SetModelDescLarge,
        4 => Key::SetModelDescKokoro,
        5 => Key::SetModelDescDenoise,
        6 => Key::SetModelDescMatte,
        8 => Key::SetModelDescSpleeter,
        9 => Key::SetModelDescUvr,
        _ => Key::SetModelDescUpscale,
    }
}

/// Engine-missing note for a settings model category
/// (3 transcriber / 4 voice / 5 enhance), empty when the
/// category's engines are present. Same presence checks
/// as the AI panels (caption_engine_missing /
/// ai_tool_engine_missing).
pub(crate) fn model_engine_note(lang: Lang, category: i32) -> String {
    let mut lines: Vec<&str> = Vec::new();
    match category {
        3 => {
            if caption_engine_missing() {
                lines.push(i18n::tr(lang, Key::SetEngineWhisperMissing));
            }
        }
        4 => {
            if ai_tool_engine_missing(0) {
                lines.push(i18n::tr(lang, Key::SetEngineSherpaMissing));
            }
        }
        5 => {
            if ai_tool_engine_missing(1) || ai_tool_engine_missing(5) {
                lines.push(i18n::tr(lang, Key::SetEngineSherpaMissing));
            }
            if ai_tool_engine_missing(2) {
                lines.push(i18n::tr(lang, Key::SetEngineOrtMissing));
            }
        }
        _ => {}
    }
    lines.join("\n")
}

/// Settings model cards (batch 2): all 10 catalog models
/// grouped transcriber/voice/enhance, state from the
/// catalog status checks (size-pinned), transcriber
/// selection from caption_model, footer installed/disk
/// summary, per-category engine note, enhance vidstab
/// footnote with real availability.
pub(crate) fn refresh_model_cards(window: &MainWindow, st: &AppState) {
    use strandcut_app::settings as model_settings;
    let dir = strandcut_ai::models_dir();
    let mut categories: [Vec<ModelCardView>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut summary_input: Vec<(bool, u64)> = Vec::new();
    let state_of = |status: strandcut_ai::ModelStatus| match status {
        strandcut_ai::ModelStatus::Ready => 1,
        strandcut_ai::ModelStatus::Corrupt { .. } => 2,
        strandcut_ai::ModelStatus::Missing => 0,
    };
    for (index, model) in strandcut_ai::SPEECH_MODELS.iter().enumerate() {
        let status = dir
            .as_ref()
            .map(|d| strandcut_ai::model_status(d, model))
            .unwrap_or(strandcut_ai::ModelStatus::Missing);
        summary_input.push((status == strandcut_ai::ModelStatus::Ready, model.size_bytes));
        let category =
            model_settings::model_card_category(index).expect("speech models are in the catalog");
        categories[category].push(ModelCardView {
            index: index as i32,
            name: format!("Whisper {} ({})", model.label, model.params).into(),
            description: i18n::tr(st.lang, model_description_key(index)).into(),
            size_label: model.size_label().into(),
            state: state_of(status),
            selected: index == st.caption_model_index,
            speed_tier: model_settings::model_speed_tier(index),
        });
    }
    for (offset, model) in strandcut_ai::AI_MODELS.iter().enumerate() {
        let index = strandcut_ai::SPEECH_MODELS.len() + offset;
        let status = dir
            .as_ref()
            .map(|d| strandcut_ai::ai_model_status(d, model))
            .unwrap_or(strandcut_ai::ModelStatus::Missing);
        summary_input.push((
            status == strandcut_ai::ModelStatus::Ready,
            model.total_size(),
        ));
        let category =
            model_settings::model_card_category(index).expect("AI models are in the catalog");
        categories[category].push(ModelCardView {
            index: index as i32,
            name: model.label.into(),
            description: i18n::tr(st.lang, model_description_key(index)).into(),
            size_label: model.size_label().into(),
            state: state_of(status),
            selected: false,
            speed_tier: model_settings::model_speed_tier(index),
        });
    }
    let [transcriber, voice, enhance] = categories;
    window.set_transcriber_cards(ModelRc::new(VecModel::from(transcriber)));
    window.set_voice_cards(ModelRc::new(VecModel::from(voice)));
    window.set_enhance_cards(ModelRc::new(VecModel::from(enhance)));
    let (installed, disk_bytes) = model_settings::installed_model_summary(&summary_input);
    window.set_model_summary(
        i18n::trf(
            st.lang,
            Key::SetModelSummary,
            &[
                &installed.to_string(),
                &model_settings::format_model_disk(disk_bytes),
            ],
        )
        .into(),
    );
    window.set_model_engine_note(model_engine_note(st.lang, st.settings_category).into());
    let vidstab = i18n::tr(
        st.lang,
        if strandcut_ai::vidstab_available() {
            Key::AiVidstabReady
        } else {
            Key::AiVidstabMissing
        },
    );
    window.set_model_vidstab_note(i18n::trf(st.lang, Key::SetVidstabNote, &[vidstab]).into());
}

/// Settings > Automation (batch 3): push the real server
/// state to the page — intent switch, status line
/// (running at endpoint / stopped / verbatim failure),
/// live connection count, endpoint, token. The port text
/// field is deliberately not touched here (the user may
/// be typing); it is reset on page entry and after apply.
pub(crate) fn refresh_mcp_ui(window: &MainWindow, st: &AppState) {
    window.set_mcp_enabled(st.mcp_enabled);
    let endpoint = strandcut_app::settings::mcp_endpoint(st.mcp_port);
    window.set_mcp_endpoint(endpoint.clone().into());
    window.set_mcp_token(st.mcp_token.clone().into());
    let connected = st
        .mcp_server
        .as_ref()
        .map(|server| server.connection_count())
        .unwrap_or(0);
    window.set_mcp_connected(connected as i32);
    window.set_t_set_mcp_connected(
        i18n::trf(st.lang, Key::SetMcpConnected, &[&connected.to_string()]).into(),
    );
    if st.mcp_server.is_some() {
        window.set_mcp_status(i18n::trf(st.lang, Key::SetMcpRunning, &[&endpoint]).into());
        window.set_mcp_status_error(false);
    } else if !st.mcp_error.is_empty() {
        window.set_mcp_status(i18n::trf(st.lang, Key::SetMcpFailed, &[&st.mcp_error]).into());
        window.set_mcp_status_error(true);
    } else {
        window.set_mcp_status(i18n::tr(st.lang, Key::SetMcpStopped).into());
        window.set_mcp_status_error(false);
    }
}

/// Settings > Version (batch 4): push the manual
/// update-check state — status line composed from the
/// structured result in the current language, failure
/// verbatim, download-page button only for a genuinely
/// newer release, real last-checked timestamp.
pub(crate) fn refresh_update_ui(window: &MainWindow, st: &AppState) {
    use strandcut_app::settings::UpdateVerdict;
    let current = env!("CARGO_PKG_VERSION");
    let (status, error, available) = match &st.update_state {
        UpdateState::Idle => (
            i18n::tr(st.lang, Key::SetUpdateIdle).to_string(),
            false,
            false,
        ),
        UpdateState::Checking => (
            i18n::tr(st.lang, Key::SetCheckingUpdates).to_string(),
            false,
            false,
        ),
        UpdateState::Done { tag, verdict, .. } => match verdict {
            UpdateVerdict::Available => (
                i18n::trf(st.lang, Key::SetUpdateAvailable, &[tag, current]),
                false,
                true,
            ),
            UpdateVerdict::UpToDate => (
                i18n::trf(st.lang, Key::SetUpdateUpToDate, &[tag]),
                false,
                false,
            ),
            UpdateVerdict::CurrentNewer => (
                i18n::trf(st.lang, Key::SetUpdateCurrentNewer, &[current, tag]),
                false,
                false,
            ),
            UpdateVerdict::Unrecognized => (
                i18n::trf(st.lang, Key::SetUpdateUnrecognized, &[tag]),
                true,
                false,
            ),
        },
        UpdateState::Failed(message) => (
            i18n::trf(st.lang, Key::SetUpdateFailed, &[message]),
            true,
            false,
        ),
    };
    let (status, error) = if st.update_link_error.is_empty() {
        (status, error)
    } else {
        (
            format!(
                "{status} {}",
                i18n::trf(st.lang, Key::HomeLinkFailed, &[&st.update_link_error])
            ),
            true,
        )
    };
    window.set_update_checking(matches!(st.update_state, UpdateState::Checking));
    window.set_update_status(status.into());
    window.set_update_status_error(error);
    window.set_update_available(available);
    window.set_update_last_checked(
        st.update_last_checked_unix
            .map(|unix| {
                i18n::trf(
                    st.lang,
                    Key::SetUpdateLastChecked,
                    &[&strandcut_app::settings::format_unix_utc(unix)],
                )
            })
            .unwrap_or_default()
            .into(),
    );
}

/// Poll the manual update-check worker (one GitHub
/// releases/latest query per click, 10s timeout in
/// strandcut-ai::net). Completion stamps the real
/// last-checked time; failures keep their reason.
pub(crate) fn poll_update_check(window: &MainWindow, st: &mut AppState) {
    let Some(receiver) = &st.update_events else {
        return;
    };
    let Ok(result) = receiver.try_recv() else {
        return;
    };
    st.update_events = None;
    st.update_last_checked_unix = Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    st.update_state = match result {
        Ok(release) => UpdateState::Done {
            verdict: strandcut_app::settings::update_verdict(
                env!("CARGO_PKG_VERSION"),
                &release.tag,
            ),
            tag: release.tag,
            html_url: release.html_url,
        },
        Err(message) => UpdateState::Failed(message),
    };
    refresh_update_ui(window, st);
}

/// FFmpeg version token probed once per process (same
/// caching precedent as vidstab_available: fixing PATH
/// or installing ffmpeg needs a restart, which the
/// About page states). `None` = engine not found or
/// unrecognized output.
pub(crate) fn ffmpeg_version() -> Option<String> {
    static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            let output = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
                .arg("-version")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            strandcut_app::settings::parse_ffmpeg_version(text.lines().next()?)
        })
        .clone()
}

/// Whether About rows were pushed at least once
/// (language switches refresh them only then, so
/// startup never pays the FFmpeg subprocess probe;
/// entering Settings pushes them).
pub(crate) fn system_info_pushed() -> bool {
    SYSTEM_INFO_PUSHED.load(Ordering::SeqCst)
}

/// Gather the real system facts for Settings > About:
/// compile-time version/profile/target/rustc (build.rs),
/// OS/arch/threads, project format, libav flavour, and
/// the cached FFmpeg probe.
pub(crate) fn gather_system_info() -> strandcut_app::settings::SystemInfo {
    let target = env!("STRANDCUT_TARGET");
    let rustc = env!("STRANDCUT_RUSTC");
    strandcut_app::settings::SystemInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        build_profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
        .to_string(),
        target: if target.is_empty() {
            "unknown".to_string()
        } else {
            target.to_string()
        },
        ffmpeg_version: ffmpeg_version(),
        libav: cfg!(feature = "libav"),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        threads: std::thread::available_parallelism().ok().map(|n| n.get()),
        project_format_version: strandcut_core::PROJECT_FORMAT_VERSION,
        rustc: (!rustc.is_empty()).then(|| rustc.to_string()),
    }
}

/// Settings > About (batch 4): localized system-info
/// rows + English copyable text from one assembly, and
/// log/config folder buttons gated on the directories
/// really existing right now.
pub(crate) fn refresh_system_info(window: &MainWindow, st: &AppState) {
    use strandcut_app::settings::SystemInfoLabels;
    let info = gather_system_info();
    let labels = SystemInfoLabels {
        application: i18n::tr(st.lang, Key::SetSysApplication),
        build: i18n::tr(st.lang, Key::SetSysBuild),
        renderer: i18n::tr(st.lang, Key::SetSysRenderer),
        ffmpeg: "FFmpeg",
        libav: i18n::tr(st.lang, Key::SetSysLibav),
        operating_system: i18n::tr(st.lang, Key::SetSysOs),
        processor: i18n::tr(st.lang, Key::SetSysProcessor),
        project_format: i18n::tr(st.lang, Key::SetSysProjectFormat),
        toolchain: i18n::tr(st.lang, Key::SetSysToolchain),
        not_found: i18n::tr(st.lang, Key::SetSysNotFound),
        on: i18n::tr(st.lang, Key::SetSysOn),
        off: i18n::tr(st.lang, Key::SetSysOff),
        threads: i18n::tr(st.lang, Key::SetSysThreads),
        unknown: i18n::tr(st.lang, Key::SetSysUnknown),
    };
    let rows: Vec<SystemInfoRowView> = strandcut_app::settings::system_info_entries(&info, &labels)
        .into_iter()
        .map(|(label, value)| SystemInfoRowView {
            label: label.into(),
            value: value.into(),
        })
        .collect();
    window.set_system_info_rows(ModelRc::new(VecModel::from(rows)));
    window.set_system_info_text(strandcut_app::settings::system_info_text(&info).into());
    window.set_about_has_log_dir(strandcut_core::diag::log_dir().is_some_and(|dir| dir.is_dir()));
    window.set_about_has_config_dir(i18n::user_config_dir().is_some_and(|dir| dir.is_dir()));
    SYSTEM_INFO_PUSHED.store(true, Ordering::SeqCst);
}

/// Generate + persist the automation token on first use.
/// Failure (no OS random source, unwritable config) is
/// returned for verbatim display; the server never runs
/// with a weak or empty token.
pub(crate) fn ensure_mcp_token(st: &mut AppState) -> Result<(), String> {
    if !st.mcp_token.is_empty() {
        return Ok(());
    }
    let token = strandcut_mcp::http::generate_token()?;
    i18n::save_pref("mcp_token", &token)?;
    st.mcp_token = token;
    Ok(())
}

/// Start the automation server on the configured port.
/// On failure the intent stays on and `mcp_error` carries
/// the reason (settings page + status bar show it).
pub(crate) fn start_mcp(window: &MainWindow, st: &mut AppState) {
    if st.mcp_server.is_some() {
        refresh_mcp_ui(window, st);
        return;
    }
    let result = ensure_mcp_token(st)
        .and_then(|()| strandcut_mcp::http::HttpServer::start(st.mcp_port, st.mcp_token.clone()));
    match result {
        Ok(server) => {
            st.mcp_server = Some(server);
            st.mcp_error.clear();
        }
        Err(message) => {
            st.mcp_error = message;
        }
    }
    refresh_mcp_ui(window, st);
}

/// Stop the automation server: the listener closes
/// synchronously (port free immediately, open connections
/// cut, in-flight tools cancelled); joining the worker
/// happens on a side thread so a tool draining its
/// cancellation never freezes the GUI.
pub(crate) fn stop_mcp(window: &MainWindow, st: &mut AppState) {
    if let Some(mut server) = st.mcp_server.take() {
        server.shutdown_listener();
        std::thread::spawn(move || server.stop());
    }
    st.mcp_error.clear();
    refresh_mcp_ui(window, st);
}

pub(crate) fn poll_model_download(window: &MainWindow, st: &mut AppState) {
    let Some(receiver) = &st.model_events else {
        return;
    };
    let mut done = None;
    loop {
        match receiver.try_recv() {
            Ok(ModelEvent::Progress(message, frac)) => {
                window.set_model_progress(message.into());
                window.set_model_progress_frac(frac);
            }
            Ok(ModelEvent::Done(result)) => {
                done = Some(result);
                break;
            }
            Err(_) => break,
        }
    }
    let Some(result) = done else { return };
    st.model_events = None;
    window.set_model_busy_index(-1);
    window.set_model_progress("".into());
    window.set_model_progress_frac(-1.0);
    refresh_model_cards(window, st);
    refresh_ai_panel(window, st);
    match result {
        Ok(()) => set_status(window, i18n::tr(st.lang, Key::SetModelReady)),
        Err(message) => set_status(window, &message),
    }
}

pub(crate) fn apply_language(window: &MainWindow, st: &AppState) {
    let lang = st.lang;
    // Std-widgets' own strings (StandardButton kinds) follow
    // the bundled zh translations; en is the source language.
    // Best-effort: a missing bundle leaves English labels,
    // never blocks the switch.
    let _ = slint::select_bundled_translation(match lang {
        Lang::Zh => "zh",
        Lang::En => "en",
    });
    let t = |key: Key| -> slint::SharedString { i18n::tr(lang, key).into() };
    window.set_language_index(st.lang_pref.combo_index());
    window.set_t_new(t(Key::New));
    window.set_t_open(t(Key::Open));
    window.set_t_home_welcome(t(Key::HomeWelcome));
    window.set_t_home_new_project(t(Key::HomeNewProject));
    window.set_t_home_open_project(t(Key::HomeOpenProject));
    window.set_t_home_docs(t(Key::HomeDocs));
    window.set_t_home_github(t(Key::HomeGitHub));
    window.set_t_home_report_issue(t(Key::HomeReportIssue));
    window.set_t_home_empty(t(Key::HomeEmpty));
    window.set_t_home_missing(t(Key::HomeMissing));
    window.set_t_home_remove(t(Key::HomeRemove));
    window.set_t_import_media(t(Key::ImportMedia));
    window.set_t_save(t(Key::Save));
    window.set_t_add_title(t(Key::AddTitle));
    window.set_t_add_subtitle(t(Key::AddSubtitle));
    window.set_t_import_subtitles(t(Key::ImportSubtitles));
    window.set_t_export_subtitles(t(Key::ExportSubtitles));
    window.set_t_ai_captions(t(Key::AiCaptions));
    window.set_t_ai_captions_title(t(Key::AiCaptionsTitle));
    window.set_t_ai_model(t(Key::AiModel));
    window.set_t_ai_language(t(Key::AiLanguage));
    window.set_t_ai_lang_auto(t(Key::AiLangAuto));
    window.set_t_ai_lang_zh(t(Key::AiLangZh));
    window.set_t_ai_lang_en(t(Key::AiLangEn));
    window.set_t_ai_scope(t(Key::AiScope));
    window.set_t_ai_scope_timeline(t(Key::AiScopeTimeline));
    window.set_t_ai_scope_clip(t(Key::AiScopeClip));
    window.set_t_ai_go_settings_download(t(Key::AiGoSettingsDownload));
    window.set_t_ai_tts(t(Key::AiTts));
    window.set_t_ai_denoise(t(Key::AiDenoise));
    window.set_t_ai_matte(t(Key::AiMatte));
    window.set_t_ai_upscale(t(Key::AiUpscale));
    window.set_t_ai_stabilize(t(Key::AiStabilize));
    window.set_t_ai_separate(t(Key::AiSeparate));
    window.set_t_ai_tts_text(t(Key::AiTtsText));
    window.set_t_ai_tts_hint(t(Key::AiTtsTextHint));
    window.set_t_ai_voice(t(Key::AiVoice));
    window.set_t_ai_voice_en1(t(Key::AiVoiceEn1));
    window.set_t_ai_voice_en2(t(Key::AiVoiceEn2));
    window.set_t_ai_voice_en3(t(Key::AiVoiceEn3));
    window.set_t_ai_voice_zhf(t(Key::AiVoiceZhF));
    window.set_t_ai_voice_zhm(t(Key::AiVoiceZhM));
    window.set_t_ai_speed(t(Key::AiSpeed));
    window.set_t_ai_strength(t(Key::AiStrength));
    window.set_t_ai_quality(t(Key::AiQuality));
    window.set_t_ai_quality_fast(t(Key::AiQualityFast));
    window.set_t_ai_quality_balanced(t(Key::AiQualityBalanced));
    window.set_t_ai_quality_best(t(Key::AiQualityBest));
    window.set_t_ai_upscale_scale(t(Key::AiUpscaleScale));
    window.set_t_ai_scale_2x(t(Key::AiScale2x));
    window.set_t_ai_scale_4x(t(Key::AiScale4x));
    window.set_t_ai_upscale_hint(t(Key::AiUpscaleHint));
    window.set_t_ai_smooth_strength(t(Key::AiSmoothStrength));
    window.set_t_ai_stabilize_mode(t(Key::AiStabilizeMode));
    window.set_t_ai_mode_crop(t(Key::AiModeCrop));
    window.set_t_ai_mode_black(t(Key::AiModeBlack));
    window.set_t_ai_stabilize_hint(t(Key::AiStabilizeHint));
    window.set_t_ai_separate_tier(t(Key::AiSeparateTier));
    window.set_t_ai_tier_spleeter(t(Key::AiTierSpleeter));
    window.set_t_ai_tier_uvr(t(Key::AiTierUvr));
    window.set_t_ai_separate_mute(t(Key::AiSeparateMute));
    window.set_t_ai_separate_hint(t(Key::AiSeparateHint));
    refresh_ai_tool_panel(window, st);
    window.set_t_canvas(t(Key::Canvas));
    window.set_t_export_mp4(t(Key::ExportMp4));
    window.set_t_cancel_export(t(Key::CancelExport));
    window.set_t_undo(t(Key::Undo));
    window.set_t_redo(t(Key::Redo));
    window.set_t_language(t(Key::Language));
    window.set_t_lang_system(t(Key::LangSystem));
    window.set_t_recover_autosave(t(Key::RecoverAutosave));
    window.set_t_dismiss(t(Key::Dismiss));
    window.set_t_play(t(Key::Play));
    window.set_t_pause(t(Key::Pause));
    window.set_t_split(t(Key::Split));
    window.set_t_delete(t(Key::Delete));
    window.set_t_clear_proxies(t(Key::ClearProxies));
    window.set_t_opacity(t(Key::Opacity));
    window.set_t_fit(t(Key::Fit));
    window.set_t_snap(t(Key::Snap));
    window.set_t_zoom_in(t(Key::ZoomIn));
    window.set_t_zoom_out(t(Key::ZoomOut));
    window.set_t_cat_media(t(Key::CatMedia));
    window.set_t_cat_audio(t(Key::CatAudio));
    window.set_t_cat_text(t(Key::CatText));
    window.set_t_cat_subtitles(t(Key::CatSubtitles));
    window.set_t_cat_effects(t(Key::CatEffects));
    window.set_t_basic(t(Key::BasicProps));
    window.set_t_track_visible(t(Key::TrackVisible));
    window.set_t_track_muted(t(Key::TrackMuted));
    window.set_t_audio_empty(t(Key::AudioEmpty));
    window.set_t_text_hint(t(Key::TextHint));
    window.set_t_effects_hint(t(Key::EffectsHint));
    window.set_t_settings_title(t(Key::Settings));
    window.set_t_set_general(t(Key::SetGeneral));
    window.set_t_set_appearance(t(Key::SetAppearance));
    window.set_t_set_shortcuts(t(Key::SetShortcuts));
    window.set_t_set_transcriber(t(Key::SetTranscriber));
    window.set_t_set_voice(t(Key::SetVoice));
    window.set_t_set_enhance(t(Key::SetEnhance));
    window.set_t_set_automation(t(Key::SetAutomation));
    window.set_t_set_automation_note(t(Key::SetAutomationNote));
    window.set_t_set_mcp_enable(t(Key::SetMcpEnable));
    window.set_t_set_mcp_address(t(Key::SetMcpAddress));
    window.set_t_set_mcp_port(t(Key::SetMcpPort));
    window.set_t_set_mcp_apply_port(t(Key::SetMcpApplyPort));
    window.set_t_set_mcp_token(t(Key::SetMcpToken));
    window.set_t_set_mcp_token_none(t(Key::SetMcpTokenNone));
    window.set_t_set_mcp_show_token(t(Key::SetMcpShowToken));
    window.set_t_set_mcp_hide_token(t(Key::SetMcpHideToken));
    window.set_t_set_mcp_copy_token(t(Key::SetMcpCopyToken));
    window.set_t_set_mcp_regenerate(t(Key::SetMcpRegenerate));
    window.set_t_set_mcp_security_note(t(Key::SetMcpSecurityNote));
    window.set_t_set_version_note(t(Key::SetVersionNote));
    window.set_t_set_check_updates(t(Key::SetCheckUpdates));
    window.set_t_set_checking_updates(t(Key::SetCheckingUpdates));
    window.set_t_set_open_download_page(t(Key::SetOpenDownloadPage));
    window.set_t_set_system_info(t(Key::SetSystemInfo));
    window.set_t_set_copy_system_info(t(Key::SetCopySystemInfo));
    window.set_t_set_open_log_folder(t(Key::SetOpenLogFolder));
    window.set_t_set_open_config_folder(t(Key::SetOpenConfigFolder));
    window.set_t_set_sys_probe_note(t(Key::SetSysProbeNote));
    window.set_t_set_about(t(Key::SetAbout));
    window.set_t_set_click_seek(t(Key::SetClickSeek));
    window.set_t_set_proxy(t(Key::SetProxy));
    window.set_t_set_log_level(t(Key::SetLogLevel));
    window.set_t_set_autosave_interval(t(Key::SetAutosaveInterval));
    window.set_t_set_autosave_versions(t(Key::SetAutosaveVersions));
    window.set_t_set_autosave_note(t(Key::SetAutosaveNote));
    window.set_t_set_accent(t(Key::SetAccent));
    window.set_t_set_accent_blue(t(Key::SetAccentBlue));
    window.set_t_set_accent_green(t(Key::SetAccentGreen));
    window.set_t_set_accent_purple(t(Key::SetAccentPurple));
    window.set_t_set_theme_note(t(Key::SetThemeNote));
    window.set_t_set_models_note(t(Key::SetModelsNote));
    window.set_t_set_download(t(Key::SetDownload));
    window.set_t_set_downloading(t(Key::SetDownloading));
    window.set_t_set_delete_model(t(Key::SetDeleteModel));
    window.set_t_set_model_ready(t(Key::SetModelReady));
    window.set_t_set_model_missing(t(Key::SetModelMissing));
    window.set_t_set_model_corrupt(t(Key::SetModelCorrupt));
    window.set_t_set_model_in_use(t(Key::SetModelInUse));
    window.set_t_set_model_speed(t(Key::SetModelSpeed));
    window.set_t_set_model_local(t(Key::SetModelLocal));
    window.set_t_set_version(t(Key::SetVersion));
    window.set_t_set_license(t(Key::SetLicense));
    window.set_t_title_label(t(Key::TitleLabel));
    window.set_t_subtitle_label(t(Key::SubtitleLabel));
    window.set_t_title_placeholder(t(Key::TitlePlaceholder));
    window.set_t_subtitle_placeholder(t(Key::SubtitlePlaceholder));
    window.set_t_size(t(Key::Size));
    window.set_t_color_white(t(Key::ColorWhite));
    window.set_t_color_yellow(t(Key::ColorYellow));
    window.set_t_color_black(t(Key::ColorBlack));
    window.set_t_color_red(t(Key::ColorRed));
    window.set_t_color_cyan(t(Key::ColorCyan));
    window.set_t_anchor_top(t(Key::AnchorTop));
    window.set_t_anchor_center(t(Key::AnchorCenter));
    window.set_t_anchor_bottom(t(Key::AnchorBottom));
    window.set_t_apply_title(t(Key::ApplyTitle));
    window.set_t_apply_subtitle(t(Key::ApplySubtitle));
    window.set_t_keyframes(t(Key::Keyframes));
    window.set_t_prop_opacity(t(Key::PropOpacity));
    window.set_t_prop_scale(t(Key::PropScale));
    window.set_t_prop_offset_x(t(Key::PropOffsetX));
    window.set_t_prop_offset_y(t(Key::PropOffsetY));
    window.set_t_prop_volume(t(Key::PropVolume));
    window.set_t_prop_speed(t(Key::PropSpeed));
    window.set_t_speed(t(Key::Speed));
    window.set_t_speed_note(t(Key::SpeedNote));
    window.set_t_add_keyframe(t(Key::AddKeyframe));
    window.set_t_delete_keyframe(t(Key::DeleteKeyframe));
    window.set_t_scale(t(Key::Scale));
    window.set_t_volume(t(Key::Volume));
    window.set_t_transition(t(Key::Transition));
    window.set_t_transition_none(t(Key::TransitionNone));
    window.set_t_transition_crossfade(t(Key::TransitionCrossfade));
    window.set_t_transition_dip(t(Key::TransitionDip));
    window.set_t_effects(t(Key::Effects));
    window.set_t_effect_chain_hint(t(Key::EffectChainHint));
    window.set_t_effect_search_hint(t(Key::EffectSearchHint));
    window.set_t_effect_cat_all(t(Key::EffectCatAll));
    window.set_t_effect_cat_creative(t(Key::EffectCatCreative));
    window.set_t_effect_cat_blur(t(Key::EffectCatBlur));
    window.set_t_effect_browser_empty(t(Key::EffectBrowserEmpty));
    window.set_t_color_title(t(Key::ColorTitle));
    // Honest build note: the default build preview does not
    // apply effects; libav preview/export do.
    window.set_t_color_note(if cfg!(feature = "libav") {
        "".into()
    } else {
        t(Key::ColorNoteDefaultBuild)
    });
    window.set_t_color_add(t(Key::ColorAddSection));
    window.set_t_color_remove(t(Key::ColorRemoveSection));
    window.set_t_lut_choose(t(Key::LutChoose));
    window.set_t_lut_clear(t(Key::LutClear));
    window.set_t_curve_master(t(Key::CurveMaster));
    window.set_t_curve_red(t(Key::CurveRed));
    window.set_t_curve_green(t(Key::CurveGreen));
    window.set_t_curve_blue(t(Key::CurveBlue));
    window.set_t_curve_hint(t(Key::CurveHint));
    window.set_t_curve_delete_point(t(Key::CurveDeletePoint));
    window.set_t_curve_reset(t(Key::CurveReset));
    window.set_t_scopes_title(t(Key::ScopesTitle));
    window.set_t_scopes_histogram(t(Key::ScopesHistogram));
    window.set_t_scopes_waveform(t(Key::ScopesWaveform));
    window.set_t_scopes_note(scopes_note(st).into());
    window.set_t_mixer_title(t(Key::MixerTitle));
    window.set_t_mixer_note(t(Key::MixerNote));
    window.set_t_mixer_mute(t(Key::MixerMute));
    window.set_t_mixer_solo(t(Key::MixerSolo));
    window.set_t_mixer_pan(t(Key::MixerPan));
    window.set_t_mixer_gain(t(Key::MixerGain));
    window.set_t_loudness_title(t(Key::LoudnessTitle));
    window.set_t_loudness_momentary(t(Key::LoudnessMomentary));
    window.set_t_loudness_integrated(t(Key::LoudnessIntegrated));
    window.set_t_loudness_true_peak(t(Key::LoudnessTruePeak));
    window.set_t_loudness_note(t(Key::LoudnessNote));
    window.set_t_easing_label(t(Key::EasingLabel));
    window.set_t_easing_linear(t(Key::EasingLinear));
    window.set_t_easing_ease_in(t(Key::EasingEaseIn));
    window.set_t_easing_ease_out(t(Key::EasingEaseOut));
    window.set_t_easing_ease_in_out(t(Key::EasingEaseInOut));
    window.set_t_easing_hold(t(Key::EasingHold));
    window.set_t_easing_bezier(t(Key::EasingBezier));
    window.set_t_easing_no_keyframe(t(Key::EasingNoKeyframe));
    window.set_t_bezier_hint(t(Key::BezierHint));
    window.set_t_canvas_settings(t(Key::CanvasSettings));
    window.set_t_preset(t(Key::Preset));
    window.set_t_custom(t(Key::Custom));
    window.set_t_preset_vertical(t(Key::PresetVertical));
    window.set_t_preset_square(t(Key::PresetSquare));
    window.set_t_width(t(Key::Width));
    window.set_t_height(t(Key::Height));
    window.set_t_frame_rate(t(Key::FrameRate));
    window.set_t_fps_placeholder(t(Key::FpsCustomPlaceholder));
    window.set_t_canvas_note(t(Key::CanvasNote));
    window.set_t_match_first_media(t(Key::MatchFirstMedia));
    window.set_t_export_settings(t(Key::ExportSettings));
    window.set_t_resolution(t(Key::Resolution));
    window.set_t_follow_canvas(t(Key::FollowCanvas));
    window.set_t_res_720(t(Key::Res720));
    window.set_t_res_1080(t(Key::Res1080));
    window.set_t_res_4k(t(Key::Res4k));
    window.set_t_quality_crf(t(Key::QualityCrf));
    window.set_t_crf_note(t(Key::CrfNote));
    window.set_t_codec(t(Key::Codec));
    window.set_t_subtitles(t(Key::Subtitles));
    window.set_t_subtitle_burn(t(Key::SubtitleBurn));
    window.set_t_subtitle_embed(t(Key::SubtitleEmbed));
    window.set_t_subtitle_both(t(Key::SubtitleBoth));
    window.set_t_subtitle_none(t(Key::SubtitleNone));
    window.set_t_encoder(t(Key::Encoder));
    window.set_t_software_encoder(t(Key::SoftwareEncoder));
    window.set_t_software_encoder_hevc(t(Key::SoftwareEncoderHevc));
    window.set_t_software_encoder_av1(t(Key::SoftwareEncoderAv1));
    window.set_t_audio_bitrate(t(Key::AudioBitrate));
    window.set_t_close(t(Key::Close));
    window.set_t_export(t(Key::Export));
    window.set_t_exporting(t(Key::Exporting));
    window.set_t_media_library(t(Key::MediaLibrary));
    window.set_t_resize_library(t(Key::ResizeLibraryPane));
    window.set_t_resize_inspector(t(Key::ResizeInspectorPane));
    window.set_t_resize_timeline(t(Key::ResizeTimeline));
    window.set_t_add_track(t(Key::AddTrack));
    window.set_t_mix_tab(t(Key::MixTab));
    window.set_t_inspector(t(Key::Inspector));
    window.set_t_library_empty(t(Key::LibraryEmpty));
    window.set_t_library_hint(t(Key::LibraryHint));
    window.set_t_inspector_empty(t(Key::InspectorEmpty));
    window.set_t_jump_start(t(Key::JumpStart));
    window.set_t_jump_end(t(Key::JumpEnd));
    window.set_t_markers(t(Key::Markers));
    window.set_t_add_marker(t(Key::AddMarker));
    window.set_t_apply_marker(t(Key::ApplyMarker));
    window.set_t_delete_marker(t(Key::DeleteMarker));
    window.set_t_prev_marker(t(Key::PrevMarker));
    window.set_t_next_marker(t(Key::NextMarker));
    window.set_t_markers_empty(t(Key::MarkersEmpty));
    window.set_t_color_green(t(Key::ColorGreen));
    window.set_t_color_purple(t(Key::ColorPurple));
    window.set_t_history(t(Key::History));
    window.set_t_history_empty(t(Key::HistoryEmpty));
    window.set_proxy_label(
        i18n::tr(
            lang,
            if st.proxies.is_enabled() {
                Key::ProxyOn
            } else {
                Key::ProxyOff
            },
        )
        .into(),
    );
    refresh_proxy_cache_label(window, st);
    window.set_t_sc_hint(t(Key::ScEditHint));
    window.set_t_sc_unbind(t(Key::ScUnbind));
    window.set_t_sc_capturing(t(Key::ScCapturing));
    window.set_t_sc_fixed_note(t(Key::ScFixedNote));
    window.set_t_meters_title(t(Key::MetersTitle));
    window.set_t_meters_no_signal(t(Key::MetersNoSignal));
    // Workspace tab labels derive from the registry command
    // labels (strip the " workspace" / "工作区" suffix).
    let ws_label = |index: usize| -> slint::SharedString {
        let meta = registry_command(WORKSPACE_COMMANDS[index]).expect("workspace command");
        meta.label(ui_lang(lang))
            .trim_end_matches(" workspace")
            .trim_end_matches("工作区")
            .to_string()
            .into()
    };
    window.set_t_ws_editing(ws_label(0));
    window.set_t_ws_assembly(ws_label(1));
    window.set_t_ws_color(ws_label(2));
    window.set_t_ws_effects(ws_label(3));
    window.set_t_ws_audio(ws_label(4));
    window.set_t_ws_subtitles(ws_label(5));
    window.set_t_program_title(i18n::tr(lang, Key::ProgramMonitor).into());
    refresh_command_tooltips(window, st);
    refresh_shortcut_rows(window, st);
    refresh_model_cards(window, st);
    refresh_mcp_ui(window, st);
    refresh_update_ui(window, st);
    if system_info_pushed() {
        refresh_system_info(window, st);
    }
    window.set_status(i18n::tr(lang, Key::Ready).into());
}

/// Map the app language onto the registry's.
pub(crate) fn ui_lang(lang: Lang) -> UiLang {
    match lang {
        Lang::En => UiLang::En,
        Lang::Zh => UiLang::Zh,
    }
}
