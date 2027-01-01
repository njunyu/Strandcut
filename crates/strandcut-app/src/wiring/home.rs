//! Callback wiring: home domain.
use super::*;

/// Wire the home callbacks.
pub(crate) fn wire_home(window: &MainWindow, state: &Shared) {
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
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_language(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.lang_pref = LangPref::from_combo_index(index);
            st.lang = st.lang_pref.resolve();
            // Persist best-effort; a failed write does not
            // block the immediate switch.
            let save_error = i18n::save_language_preference(st.lang_pref).err();
            apply_language(&window, &st);
            refresh(&window, &mut st);
            if st.page == 1 {
                update_preview(&window, &mut st);
            }
            if window.get_export_panel_visible() {
                populate_export_panel(&window, &st);
            }
            let name = match st.lang_pref {
                LangPref::System => i18n::tr(st.lang, Key::LangSystem),
                LangPref::Zh => "中文",
                LangPref::En => "English",
            };
            match save_error {
                Some(error) => {
                    set_status(&window, i18n::trf(st.lang, Key::AutosaveFailed, &[&error]))
                }
                None => set_status(&window, i18n::trf(st.lang, Key::LanguageSet, &[name])),
            }
        });
    }

    on!(on_new_project, |window: &MainWindow, st: &mut AppState| {
        if confirm_discard_dirty(window, st) {
            new_project(window, st);
        }
    });

    on!(on_open_project, |window: &MainWindow, st: &mut AppState| {
        let picked = rfd::FileDialog::new()
            .set_title(i18n::tr(st.lang, Key::DialogOpenProject))
            .add_filter(i18n::tr(st.lang, Key::FilterProject), &["json"])
            .pick_file();
        if let Some(path) = picked {
            if !confirm_discard_dirty(window, st) {
                return;
            }
            if let Err(message) = open_path(window, st, &path) {
                let text = i18n::trf(
                    st.lang,
                    Key::HomeOpenFailed,
                    &[
                        &path.display().to_string(),
                        &i18n::localize_error(st.lang, &message),
                    ],
                );
                if st.page == 0 {
                    window.set_home_status(text.into());
                } else {
                    set_status(window, text);
                }
            }
        }
    });

    on!(on_go_home, |window: &MainWindow, st: &mut AppState| {
        go_home(window, st);
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_home_link(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            let Some(url) = HOME_LINKS.get(index.max(0) as usize) else {
                return;
            };
            if let Err(message) = open_url(url) {
                window.set_home_status(i18n::trf(st.lang, Key::HomeLinkFailed, &[&message]).into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_card(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(entry) = st.home_entries.get(index.max(0) as usize).cloned() else {
                return;
            };
            if !confirm_discard_dirty(&window, &mut st) {
                return;
            }
            let path = PathBuf::from(&entry.path);
            if let Err(message) = open_path(&window, &mut st, &path) {
                // Missing/corrupt file: stay on home, say why;
                // the card's remove button is the way out (the
                // entry is never auto-deleted).
                window.set_home_status(
                    i18n::trf(
                        st.lang,
                        Key::HomeOpenFailed,
                        &[&entry.path, &i18n::localize_error(st.lang, &message)],
                    )
                    .into(),
                );
                refresh_home(&window, &mut st, false);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_remove_card(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(entry) = st.home_entries.get(index.max(0) as usize).cloned() else {
                return;
            };
            // Fixture mode (STRANDCUT_HOME_FIXTURE) never
            // writes the real recent list; the card just
            // re-renders from the fixture on refresh.
            if home_fixture_path().is_none() {
                if let Some(recent_path) = recent::recent_projects_path() {
                    match recent::remove_recent_at(&recent_path, &entry.path, cfg!(windows)) {
                        Ok(_) => window.set_home_status("".into()),
                        Err(message) => window.set_home_status(message.into()),
                    }
                }
            }
            refresh_home(&window, &mut st, true);
        });
    }

    on!(
        on_clear_proxies,
        |window: &MainWindow, st: &mut AppState| {
            let freed = st.proxies.clear_cache();
            st.proxy_summary = String::new();
            st.shown_frame = None;
            st.frame_cache.clear();
            #[cfg(feature = "libav")]
            {
                st.shown_libav_frame = None;
            }
            refresh(window, st);
            refresh_proxy_cache_label(window, st);
            set_status(
                window,
                i18n::trf(
                    st.lang,
                    Key::ProxyCacheCleared,
                    &[&format!("{:.1}", freed as f64 / 1_000_000.0)],
                ),
            );
        }
    );

    on!(
        on_recover_autosave,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.accept_recovery() {
                Ok(()) => {
                    st.shown_frame = None;
                    reset_view(st);
                    request_proxies(st);
                    // From the home banner this also switches
                    // to the editor page.
                    enter_editor(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Recovered));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(
        on_dismiss_recovery,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.dismiss_recovery() {
                Ok(()) => {
                    refresh(window, st);
                    set_status(window, i18n::tr(st.lang, Key::RecoveryDismissed));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
}
