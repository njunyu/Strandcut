//! Callback wiring: settings domain.
use super::*;

/// Wire the settings callbacks.
pub(crate) fn wire_settings(window: &MainWindow, state: &Shared) {
    macro_rules! on {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move || {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                #[allow(clippy::redundant_closure_call)]
                ($body)(&window, &mut st);
            });
        }};
    }
    on!(on_drag_window, |window: &MainWindow, _st: &mut AppState| {
        drag_window(window);
    });

    on!(
        on_minimize_window,
        |window: &MainWindow, _st: &mut AppState| {
            minimize_window(window);
        }
    );

    on!(
        on_toggle_maximize_window,
        |window: &MainWindow, _st: &mut AppState| {
            toggle_maximize_window(window);
        }
    );

    on!(
        on_close_window,
        |window: &MainWindow, _st: &mut AppState| {
            close_window(window);
        }
    );

    {
        let weak = window.as_weak();
        window.on_resize_window(move |edge| {
            if let Some(window) = weak.upgrade() {
                resize_window(&window, edge);
            }
        });
    }

    on!(
        on_toggle_settings,
        |window: &MainWindow, st: &mut AppState| {
            if st.page == 2 {
                exit_settings(window, st);
            } else {
                enter_settings(window, st);
            }
        }
    );

    on!(
        on_close_settings,
        |window: &MainWindow, st: &mut AppState| {
            exit_settings(window, st);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_settings_category(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.settings_category = index.clamp(0, 8);
            window.set_settings_category(st.settings_category);
            let _ = i18n::save_pref("settings_category", &st.settings_category.to_string());
            refresh_model_cards(&window, &st);
            refresh_mcp_ui(&window, &st);
            refresh_update_ui(&window, &st);
            if st.settings_category == 8 {
                // Folder existence is rechecked on entry
                // to About (directories may have appeared
                // since the page was opened).
                refresh_system_info(&window, &st);
            }
        });
    }

    // Settings > Automation (batch 3). The switch is the
    // persisted intent; starting can fail (port in use)
    // without flipping it back off — the failure text
    // shows in the page and the status bar.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_mcp_enabled(move |enabled| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if enabled == st.mcp_enabled {
                refresh_mcp_ui(&window, &st);
                return;
            }
            st.mcp_enabled = enabled;
            let _ = i18n::save_pref("mcp_enabled", if enabled { "1" } else { "0" });
            if enabled {
                start_mcp(&window, &mut st);
                if !st.mcp_error.is_empty() {
                    let error = st.mcp_error.clone();
                    set_status(&window, i18n::trf(st.lang, Key::SetMcpFailed, &[&error]));
                }
            } else {
                stop_mcp(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_mcp_port(move |text| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(port) = strandcut_app::settings::parse_mcp_port(&text) else {
                // Invalid input changes nothing; say so in
                // the status bar and reset the field to the
                // applied port (mcp_error is reserved for
                // start failures).
                set_status(&window, i18n::tr(st.lang, Key::SetMcpPortInvalid));
                window.set_mcp_port_text(st.mcp_port.to_string().into());
                refresh_mcp_ui(&window, &st);
                return;
            };
            if port == st.mcp_port && st.mcp_server.is_some() {
                window.set_mcp_port_text(port.to_string().into());
                refresh_mcp_ui(&window, &st);
                return;
            }
            st.mcp_port = port;
            let _ = i18n::save_pref("mcp_port", &port.to_string());
            window.set_mcp_port_text(port.to_string().into());
            if st.mcp_enabled {
                // Restart the listener on the new port; the
                // result (running / verbatim failure) shows
                // in the status line. A failed restart leaves
                // the server stopped with the intent on.
                stop_mcp(&window, &mut st);
                start_mcp(&window, &mut st);
                if !st.mcp_error.is_empty() {
                    let error = st.mcp_error.clone();
                    set_status(&window, i18n::trf(st.lang, Key::SetMcpFailed, &[&error]));
                }
            } else {
                st.mcp_error.clear();
                refresh_mcp_ui(&window, &st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_regenerate_mcp_token(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match strandcut_mcp::http::generate_token()
                .and_then(|token| i18n::save_pref("mcp_token", &token).map(|()| token))
            {
                Ok(token) => {
                    st.mcp_token = token;
                    // Old token dies immediately, even for
                    // connections not yet authenticated.
                    if let Some(server) = &st.mcp_server {
                        server.set_token(st.mcp_token.clone());
                    }
                    if st.mcp_server.is_some() {
                        st.mcp_error.clear();
                    }
                }
                Err(message) => {
                    st.mcp_error = message;
                }
            }
            refresh_mcp_ui(&window, &st);
        });
    }

    on!(
        on_mcp_token_copied,
        |window: &MainWindow, st: &mut AppState| {
            set_status(window, i18n::tr(st.lang, Key::SetMcpTokenCopied));
        }
    );

    // Settings > Version (batch 4): manual check only —
    // one GitHub releases/latest query per click on a
    // worker thread, single-flight, result polled in
    // tick. Nothing is downloaded or installed; a newer
    // release only offers its download page.
    on!(
        on_check_updates,
        |window: &MainWindow, st: &mut AppState| {
            if st.update_events.is_some() {
                return;
            }
            let (sender, receiver) = std::sync::mpsc::channel();
            st.update_events = Some(receiver);
            st.update_state = UpdateState::Checking;
            st.update_link_error.clear();
            refresh_update_ui(window, st);
            std::thread::spawn(move || {
                let _ = sender.send(strandcut_ai::fetch_latest_release());
            });
        }
    );

    on!(
        on_open_download_page,
        |window: &MainWindow, st: &mut AppState| {
            let UpdateState::Done { html_url, .. } = &st.update_state else {
                return;
            };
            let url = html_url.clone();
            match open_url(&url) {
                Ok(()) => st.update_link_error.clear(),
                Err(message) => st.update_link_error = message,
            }
            refresh_update_ui(window, st);
        }
    );

    // Settings > About (batch 4): copy confirmation,
    // real links (home-rail targets), log/config folders.
    on!(
        on_system_info_copied,
        |window: &MainWindow, st: &mut AppState| {
            let text = i18n::tr(st.lang, Key::SetSystemInfoCopied);
            window.set_about_status(text.into());
            set_status(window, text);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_about_link(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            let Some(url) = HOME_LINKS.get(index.max(0) as usize) else {
                return;
            };
            if let Err(message) = open_url(url) {
                window
                    .set_about_status(i18n::trf(st.lang, Key::HomeLinkFailed, &[&message]).into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_about_folder(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            let dir = if index == 0 {
                strandcut_core::diag::log_dir()
            } else {
                i18n::user_config_dir()
            };
            let result = dir
                .filter(|dir| dir.is_dir())
                .ok_or_else(|| "folder no longer exists".to_string())
                .and_then(|dir| open_url(&dir.to_string_lossy()));
            if let Err(message) = result {
                window.set_about_status(
                    i18n::trf(st.lang, Key::SetOpenFolderFailed, &[&message]).into(),
                );
            }
            // Re-gate the buttons on current existence.
            refresh_system_info(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_pref_bool(move |key, value| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            // Keys: 0 click-seek, 1 proxy (snapping is
            // toggled only from the editing tray).
            let name = match key {
                0 => {
                    st.click_seek = value;
                    "click_seek"
                }
                _ => {
                    // The settings switch is the only proxy
                    // toggle (single-entry #8); it carries
                    // the full side effects the old library
                    // button had: re-request on enable,
                    // drop cached preview frames so the
                    // editor re-decodes from the right
                    // source on return.
                    st.proxies.set_enabled(value);
                    if value {
                        request_proxies(&mut st);
                    }
                    st.proxy_summary = String::new();
                    st.shown_frame = None;
                    st.frame_cache.clear();
                    #[cfg(feature = "libav")]
                    {
                        st.shown_libav_frame = None;
                    }
                    "proxy"
                }
            };
            let _ = i18n::save_pref(name, if value { "1" } else { "0" });
            refresh(&window, &mut st);
            if key != 0 {
                set_status(
                    &window,
                    i18n::tr(
                        st.lang,
                        if value {
                            Key::ProxiesOnMsg
                        } else {
                            Key::ProxiesOffMsg
                        },
                    ),
                );
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_log_level(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let _st = state.borrow_mut();
            strandcut_core::diag::set_min_log_level(match index {
                0 => strandcut_core::diag::LogLevel::Error,
                1 => strandcut_core::diag::LogLevel::Warn,
                3 => strandcut_core::diag::LogLevel::Debug,
                _ => strandcut_core::diag::LogLevel::Info,
            });
            let _ = i18n::save_pref("log_level", &index.to_string());
            window.set_pref_log_level(index);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_accent(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let _st = state.borrow_mut();
            apply_accent(&window, index);
            let _ = i18n::save_pref("accent", &index.to_string());
            window.set_pref_accent(index);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_autosave_pref(move |key, index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            // key 0 = interval choice, 1 = versions choice;
            // persisted values are seconds / count.
            if key == 0 {
                let choices = strandcut_app::settings::AUTOSAVE_INTERVAL_CHOICES;
                st.autosave_interval_secs = choices[(index.max(0) as usize).min(choices.len() - 1)];
                let _ =
                    i18n::save_pref("autosave_interval", &st.autosave_interval_secs.to_string());
                window.set_pref_autosave_interval(index);
            } else {
                let choices = strandcut_app::settings::AUTOSAVE_VERSION_CHOICES;
                st.autosave_versions = choices[(index.max(0) as usize).min(choices.len() - 1)];
                let _ = i18n::save_pref("autosave_versions", &st.autosave_versions.to_string());
                window.set_pref_autosave_versions(index);
            }
            let (interval, versions) = autosave_config_of(&st);
            st.session.set_autosave_config(interval, versions);
        });
    }

    // Settings > Models: explicit download only (click =
    // confirmation, size shown in the row), catalog-verified
    // by strandcut-ai; delete removes files + partials.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_download_model(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.model_events.is_some() {
                return;
            }
            let Some(dir) = strandcut_ai::models_dir() else {
                set_status(&window, i18n::tr(st.lang, Key::AiModelCorrupt));
                return;
            };
            st.ai_cancel
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let cancel = st.ai_cancel.clone();
            let (sender, receiver) = std::sync::mpsc::channel();
            st.model_events = Some(receiver);
            window.set_model_busy_index(index);
            window.set_model_progress_frac(-1.0);
            let idx = index.max(0) as usize;
            std::thread::spawn(move || {
                let progress_sender = sender.clone();
                let mut progress = move |phase: strandcut_ai::DownloadPhase| {
                    let (message, frac) = match phase {
                        strandcut_ai::DownloadPhase::Downloading { received, total } => (
                            format!(
                                "{:.0} / {:.0} MB",
                                received as f64 / 1_000_000.0,
                                total as f64 / 1_000_000.0
                            ),
                            if total > 0 {
                                (received as f64 / total as f64) as f32
                            } else {
                                -1.0
                            },
                        ),
                        strandcut_ai::DownloadPhase::Verifying => ("SHA-256…".to_string(), -1.0),
                    };
                    let _ = progress_sender.send(ModelEvent::Progress(message, frac));
                };
                let result = if idx < strandcut_ai::SPEECH_MODELS.len() {
                    strandcut_ai::download_model(
                        &dir,
                        &strandcut_ai::SPEECH_MODELS[idx],
                        &cancel,
                        &mut progress,
                    )
                    .map(|_| ())
                } else if let Some(model) =
                    strandcut_ai::AI_MODELS.get(idx - strandcut_ai::SPEECH_MODELS.len())
                {
                    strandcut_ai::download_ai_model(&dir, model, &cancel, &mut progress)
                } else {
                    Err(format!("no model at index {idx}"))
                };
                let _ = sender.send(ModelEvent::Done(result));
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_delete_model(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow_mut();
            if st.model_events.is_some() {
                return;
            }
            let idx = index.max(0) as usize;
            let result = strandcut_ai::models_dir()
                .ok_or_else(|| "no models directory".to_string())
                .and_then(|dir| {
                    if idx < strandcut_ai::SPEECH_MODELS.len() {
                        strandcut_ai::delete_model(&dir, &strandcut_ai::SPEECH_MODELS[idx])
                    } else if let Some(model) =
                        strandcut_ai::AI_MODELS.get(idx - strandcut_ai::SPEECH_MODELS.len())
                    {
                        strandcut_ai::delete_ai_model(&dir, model)
                    } else {
                        Err(format!("no model at index {idx}"))
                    }
                });
            match result {
                Ok(()) => {
                    refresh_model_cards(&window, &st);
                    refresh_ai_panel(&window, &st);
                    refresh_ai_tool_panel(&window, &st);
                }
                Err(message) => set_status(&window, &message),
            }
        });
    }

    // Transcriber single-select (settings batch 2): persist
    // caption_model=<id> and mirror into the captions
    // panel picker. Selecting an undownloaded tier only
    // preselects it; generation still goes through the
    // panel's explicit download-and-generate confirmation.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_caption_model(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.caption_model_index = index.clamp(0, 3) as usize;
            let _ = i18n::save_pref(
                "caption_model",
                strandcut_app::settings::caption_model_id(st.caption_model_index),
            );
            window.set_ai_model_index(st.caption_model_index as i32);
            refresh_model_cards(&window, &st);
            refresh_ai_panel(&window, &st);
        });
    }

    // ---- Workspace layout skeleton ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_workspace(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            switch_workspace(&window, &mut st, index.max(0) as usize);
            refresh(&window, &mut st);
            update_preview(&window, &mut st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_layout_resized(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            sync_layout_from_window(&window, &mut st);
            persist_layout(&st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_library_category_changed(move |category| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.layout.active_mut().library_category = category.clamp(0, 4);
            persist_layout(&st);
            let _ = &window;
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_section(move |section| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            window.set_inspector_section(section.clamp(-1, 5));
            st.layout.active_mut().inspector_section = section.clamp(-1, 5);
            persist_layout(&st);
            refresh(&window, &mut st);
        });
    }

    // ---- Shortcut editor ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_begin_capture(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.shortcut_capturing = Some(index.max(0) as usize);
            refresh_shortcut_rows(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_unbind_shortcut(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(meta) = bindable_commands().nth(index.max(0) as usize) else {
                return;
            };
            let _ = st.keymap.rebind(meta.id, None);
            st.shortcut_capturing = None;
            persist_keymap(&window, &st);
            window.set_shortcut_status(
                i18n::trf(
                    st.lang,
                    Key::ScBound,
                    &[
                        meta.label(ui_lang(st.lang)),
                        i18n::tr(st.lang, Key::ScUnbound),
                    ],
                )
                .into(),
            );
            refresh_shortcut_rows(&window, &st);
            refresh_command_tooltips(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_reset_shortcuts(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.keymap.reset();
            st.shortcut_capturing = None;
            persist_keymap(&window, &st);
            window.set_shortcut_status(i18n::tr(st.lang, Key::ScResetDone).into());
            refresh_shortcut_rows(&window, &st);
            refresh_command_tooltips(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_capture_shortcut(move |key, ctrl, shift, alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(index) = st.shortcut_capturing else {
                return;
            };
            // Plain Escape cancels the capture.
            if key.as_str() == "Escape" && !ctrl && !shift && !alt {
                st.shortcut_capturing = None;
                window.set_shortcut_status("".into());
                refresh_shortcut_rows(&window, &st);
                return;
            }
            let Some(shortcut) = Shortcut::new(ctrl, shift, alt, key.as_str()) else {
                return; // modifier alone: keep waiting
            };
            let Some(meta) = bindable_commands().nth(index) else {
                st.shortcut_capturing = None;
                refresh_shortcut_rows(&window, &st);
                return;
            };
            match st.keymap.rebind(meta.id, Some(shortcut.clone())) {
                Ok(()) => {
                    st.shortcut_capturing = None;
                    persist_keymap(&window, &st);
                    window.set_shortcut_status(
                        i18n::trf(
                            st.lang,
                            Key::ScBound,
                            &[meta.label(ui_lang(st.lang)), &shortcut.to_string()],
                        )
                        .into(),
                    );
                    refresh_shortcut_rows(&window, &st);
                    refresh_command_tooltips(&window, &st);
                }
                Err(conflict) => {
                    let other = registry_command(conflict.other_id)
                        .map(|other| other.label(ui_lang(st.lang)))
                        .unwrap_or(conflict.other_id);
                    window.set_shortcut_status(
                        i18n::trf(st.lang, Key::ScConflict, &[&shortcut.to_string(), other]).into(),
                    );
                    // Stay in capture mode so another key can
                    // be tried immediately.
                    refresh_shortcut_rows(&window, &st);
                }
            }
        });
    }

    // ---- Keyboard dispatch through the registry keymap ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_handle_key(move |key, ctrl, shift, alt| {
            let Some(window) = weak.upgrade() else {
                return false;
            };
            let Some(shortcut) = Shortcut::new(ctrl, shift, alt, key.as_str()) else {
                return false;
            };
            // Resolve under the borrow, execute after dropping
            // it (invoked callbacks borrow the state again).
            let command_id = {
                let mut st = state.borrow_mut();
                let Some(meta) = st.keymap.lookup(&shortcut) else {
                    return false;
                };
                // Home page: editor commands must not fire
                // against the placeholder session. Settings
                // page: only the toggle (exit) fires.
                if st.page == 0 && !home_command_allowed(meta.id) {
                    return false;
                }
                if st.page == 2 && !settings_command_allowed(meta.id) {
                    return false;
                }
                if let Some(reason) = meta.disabled_reason(&command_context(&st)) {
                    set_status(&window, reason.text(ui_lang(st.lang)));
                    return true;
                }
                if let Some(index) = WORKSPACE_COMMANDS.iter().position(|id| *id == meta.id) {
                    switch_workspace(&window, &mut st, index);
                    return true;
                }
                meta.id
            };
            dispatch_command(&window, command_id);
            true
        });
    }
}
