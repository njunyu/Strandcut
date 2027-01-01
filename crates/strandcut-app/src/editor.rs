//! Split from main.rs (engineering batch A): editor domain.
use super::*;

/// After any edit: refresh models and preview.
pub(crate) fn after_edit(window: &MainWindow, st: &mut AppState) {
    // Edits invalidate the player's segment snapshot: stop playback.
    stop_playback(window, st);
    refresh(window, st);
    update_preview(window, st);
}

/// ,/. nudge with status reporting.
pub(crate) fn nudge(window: &MainWindow, st: &mut AppState, frames: i32) {
    match st.session.nudge_selected(frames) {
        Ok(true) => {
            after_edit(window, st);
            set_status(
                window,
                i18n::trf(st.lang, Key::Nudged, &[&frames.to_string()]),
            );
        }
        Ok(false) => {}
        Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
    }
}

/// M key / tray / panel: add a point marker at the playhead
/// with a localized default name, select it for editing.
pub(crate) fn add_marker_at_playhead(window: &MainWindow, st: &mut AppState) {
    let name = i18n::trf(
        st.lang,
        Key::MarkerDefault,
        &[&(st.session.markers().len() + 1).to_string()],
    );
    match st
        .session
        .add_marker_at_playhead(name, MARKER_COLORS[0].to_string())
    {
        Ok(marker_id) => {
            st.selected_marker = Some(marker_id);
            let at = format!("{:.2}", st.session.playhead_secs);
            after_edit(window, st);
            set_status(window, i18n::trf(st.lang, Key::MarkerAdded, &[&at]));
        }
        Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
    }
}

/// Shift+M / Ctrl+Shift+M: jump to the next/previous marker.
pub(crate) fn jump_to_marker(window: &MainWindow, st: &mut AppState, next: bool) {
    let target = if next {
        st.session.next_marker_time()
    } else {
        st.session.prev_marker_time()
    };
    let Some(time) = target else {
        set_status(
            window,
            i18n::tr(
                st.lang,
                if next {
                    Key::MarkerNoNext
                } else {
                    Key::MarkerNoPrev
                },
            ),
        );
        return;
    };
    let marker = st
        .session
        .markers()
        .into_iter()
        .find(|m| (m.time_secs - time).abs() < 1e-9);
    if let Some(marker) = &marker {
        st.selected_marker = Some(marker.id);
    }
    jump_playhead(window, st, time);
    refresh(window, st);
    let name = marker.map(|m| m.name).unwrap_or_default();
    set_status(
        window,
        i18n::trf(st.lang, Key::MarkerJumped, &[&name, &format!("{time:.2}")]),
    );
}

/// System-browser opener command per OS (pure, unit-tested;
/// no extra dependency for three fixed URLs). Windows uses
/// rundll32 so no console window flashes from the GUI
/// subsystem binary.
pub(crate) fn open_url_command(url: &str, os: &str) -> (String, Vec<String>) {
    match os {
        "windows" => (
            "rundll32".to_string(),
            vec!["url.dll,FileProtocolHandler".to_string(), url.to_string()],
        ),
        "macos" => ("open".to_string(), vec![url.to_string()]),
        _ => ("xdg-open".to_string(), vec![url.to_string()]),
    }
}

pub(crate) fn open_url(url: &str) -> Result<(), String> {
    let (program, args) = open_url_command(url, std::env::consts::OS);
    std::process::Command::new(&program)
        .args(&args)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{program}: {e}"))
}

/// Commands allowed from the keyboard on the home page;
/// everything else is editor-only and must not fire against
/// the placeholder session (home plan §5.4).
pub(crate) fn home_command_allowed(id: &str) -> bool {
    matches!(id, "file.new" | "file.open" | "app.settings")
}

/// Commands allowed from the keyboard on the settings page:
/// only the settings toggle itself (Ctrl+, exits); editor
/// commands must not fire behind the page.
pub(crate) fn settings_command_allowed(id: &str) -> bool {
    id == "app.settings"
}

/// Unsaved-changes gate shared by New / Open / card click /
/// Back-to-home (and the same Save/Discard/Cancel pattern as
/// window close): true when the caller may replace or leave
/// the session. Choosing Save runs the normal save flow
/// (Save-As dialog included); a cancelled/failed save keeps
/// the session and returns false.
pub(crate) fn confirm_discard_dirty(window: &MainWindow, st: &mut AppState) -> bool {
    if !st.session.is_dirty() {
        return true;
    }
    let choice = rfd::MessageDialog::new()
        .set_title(i18n::tr(st.lang, Key::UnsavedTitle))
        .set_description(i18n::tr(st.lang, Key::UnsavedDescContinue))
        .set_buttons(rfd::MessageButtons::YesNoCancel)
        .show();
    match choice {
        rfd::MessageDialogResult::Yes => {
            save(window, st);
            !st.session.is_dirty()
        }
        rfd::MessageDialogResult::No => true,
        _ => false,
    }
}

/// QA/screenshot hook (like STRANDCUT_SELECT_FIRST_CLIP):
/// STRANDCUT_HOME_FIXTURE=<path> loads the home cards from
/// that recent-projects.json instead of the user's config,
/// so visual regression renders a fixed card grid
/// (scripts/visual-regression.sh). While set, recording and
/// removing recent entries are disabled — a fixture run must
/// never touch the real list. Unset/empty = normal behaviour.
pub(crate) fn home_fixture_path() -> Option<PathBuf> {
    std::env::var_os("STRANDCUT_HOME_FIXTURE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Home card entries: the fixture file when the QA hook is
/// set, else the user's recent list.
pub(crate) fn load_home_entries() -> Vec<RecentEntry> {
    match home_fixture_path() {
        Some(path) => recent::load_recent_from(&path).entries().to_vec(),
        None => recent::load_recent().entries().to_vec(),
    }
}

/// Record the current session's project in the recent list
/// (open / save / save-as success). Best-effort: a failed
/// recent write is logged, never blocks editing or clobbers
/// the status line. Unsaved projects have no path and are
/// not recorded.
pub(crate) fn record_recent_for_session(st: &mut AppState) {
    if home_fixture_path().is_some() {
        return;
    }
    let Some(path) = st.session.project_path.clone() else {
        return;
    };
    let Some(recent_path) = recent::recent_projects_path() else {
        return;
    };
    let entry = recent::entry_from_project(&path, st.session.project(), recent::now_unix());
    match recent::record_recent_at(&recent_path, entry, cfg!(windows)) {
        Ok(list) => st.home_entries = list.entries().to_vec(),
        Err(message) => {
            strandcut_core::diag::log(strandcut_core::diag::LogLevel::Warn, "recent", &message)
        }
    }
}

/// Push the crash-recovery offer into the window (editor
/// banner and home banner share the properties).
pub(crate) fn push_recovery_banner(window: &MainWindow, st: &AppState) {
    match st.session.pending_recovery() {
        Some(path) => {
            window.set_has_recovery(true);
            window.set_recovery_label(
                i18n::trf(st.lang, Key::RecoveryFound, &[&path.display().to_string()]).into(),
            );
        }
        None => window.set_has_recovery(false),
    }
}

/// Rebuild the home cards from `st.home_entries` (reloading
/// them from disk first when `reload`), requesting cover
/// extractions for entries whose cover is not cached yet.
/// Covers ride the timeline-media queue as Thumb jobs with a
/// `ThumbKey::cover` (480px, cover- cache prefix; direct
/// one-frame extraction from the original even for >1080p
/// sources — the documented home-plan §3 exception, since
/// the home page has no proxy state). Missing media or a
/// failed extraction leaves the placeholder, never an error.
pub(crate) fn refresh_home(window: &MainWindow, st: &mut AppState, reload: bool) {
    if reload {
        st.home_entries = load_home_entries();
        // Retry covers that failed last time (e.g. ffmpeg was
        // briefly unavailable); within one home visit a failed
        // cover stays a placeholder instead of re-queueing on
        // every refresh.
        st.thumb_failed.retain(|key| key.width_px != COVER_WIDTH_PX);
    }
    let now = recent::now_unix();
    let entries = st.home_entries.clone();
    let mut cards = Vec::with_capacity(entries.len());
    for entry in &entries {
        let relative = recent::format_relative_time(now, entry.last_opened_unix, st.lang);
        let meta_label = if entry.canvas_width > 0 && entry.canvas_height > 0 {
            format!(
                "{relative} · {}×{}",
                entry.canvas_width, entry.canvas_height
            )
        } else {
            relative
        };
        let mut image: Option<slint::Image> = None;
        if let Some(cover) = &entry.cover {
            let media_path = PathBuf::from(&cover.media_path);
            if let Some(fingerprint) = fingerprint_cached(&mut st.fingerprint_cache, &media_path) {
                let key = ThumbKey::cover(fingerprint, cover.source_time_secs);
                image = st.thumb_images.get(&key).cloned();
                if image.is_none() {
                    let path = st.thumb_paths.get(&key).cloned().or_else(|| {
                        strandcut_media::thumbs::cached_thumbnail(
                            st.timeline_media.thumb_dir(),
                            key,
                        )
                    });
                    if let Some(path) = path {
                        if let Ok(loaded) = slint::Image::load_from_path(&path) {
                            st.thumb_paths.insert(key, path);
                            st.thumb_images
                                .insert(key, loaded.clone(), key.est_decoded_bytes());
                            image = Some(loaded);
                        }
                    }
                }
                if image.is_none() && !st.thumb_failed.contains(&key) {
                    st.timeline_media.request_thumb(key, media_path);
                }
            }
        }
        cards.push(ProjectCardView {
            name: project_display_name(st.lang, &entry.name).into(),
            path: entry.path.clone().into(),
            meta_label: meta_label.into(),
            duration_label: geometry::format_clock(entry.duration_secs).into(),
            has_image: image.is_some(),
            image: image.unwrap_or_default(),
            missing: recent::entry_file_missing(entry),
        });
    }
    window.set_project_cards(ModelRc::new(VecModel::from(cards)));
    push_recovery_banner(window, st);
    // Home title is just the brand (no project open).
    window.set_window_title("Strandcut".into());
}

/// Switch to the home page: editor overlays close, entries
/// reload, covers (re)request.
pub(crate) fn enter_home(window: &MainWindow, st: &mut AppState) {
    stop_playback(window, st);
    st.page = 0;
    window.set_page(0);
    window.set_canvas_panel_visible(false);
    window.set_export_panel_visible(false);
    window.set_ai_panel_visible(false);
    window.set_ai_tool_panel_visible(false);
    // Marker panel removed; ruler flags remain selectable directly.
    window.set_history_panel_visible(false);
    // The title LineEdit is destroyed with the editor tree;
    // its editing flag must not stay stuck and block keys.
    window.set_title_editing(false);
    refresh_home(window, st, true);
}

/// Switch to the editor page and re-push all models (the
/// editor UI tree is recreated by the page condition).
pub(crate) fn enter_editor(window: &MainWindow, st: &mut AppState) {
    st.page = 1;
    window.set_page(1);
    window.set_home_status("".into());
    after_edit(window, st);
}

/// Proxy cache usage line for Settings > General
/// (single-entry #8). Walks the cache dir, so callers are
/// entry points (settings entry, language switch, after a
/// clear), never the per-frame refresh.
pub(crate) fn refresh_proxy_cache_label(window: &MainWindow, st: &AppState) {
    let mb = st.proxies.cache_size_bytes() as f64 / 1_000_000.0;
    window.set_proxy_cache_label(
        i18n::trf(st.lang, Key::ProxyCacheUsage, &[&format!("{mb:.1}")]).into(),
    );
}

/// Jump from an AI panel to the settings category owning
/// its model (single-entry #9): navigation only, the
/// download/delete actions live on the model cards. The
/// panel closes; reopening it after the download refreshes
/// its status line from disk.
pub(crate) fn open_model_settings(window: &MainWindow, st: &mut AppState, category: i32) {
    window.set_ai_panel_visible(false);
    window.set_ai_tool_panel_visible(false);
    st.settings_category = category.clamp(0, 8);
    let _ = i18n::save_pref("settings_category", &st.settings_category.to_string());
    enter_settings(window, st);
}

/// Enter the settings full page (page 2) from home or the
/// editor, remembering where to return to. Playback pauses;
/// the editor session state lives in Rust and is untouched.
pub(crate) fn enter_settings(window: &MainWindow, st: &mut AppState) {
    if st.page == 2 {
        return;
    }
    stop_playback(window, st);
    st.settings_return_page = st.page;
    st.page = 2;
    window.set_page(2);
    // The title LineEdit is destroyed with the editor tree;
    // its editing flag must not stay stuck and block keys.
    window.set_title_editing(false);
    window.set_settings_category(st.settings_category);
    refresh_proxy_cache_label(window, st);
    refresh_model_cards(window, st);
    refresh_shortcut_rows(window, st);
    // Automation state + port field reset to the applied
    // port (discards any half-typed value from last time).
    window.set_mcp_port_text(st.mcp_port.to_string().into());
    refresh_mcp_ui(window, st);
    refresh_update_ui(window, st);
    window.set_about_status("".into());
    refresh_system_info(window, st);
}

/// Leave the settings page back to the page it was entered
/// from (home reloads its entries; the editor re-pushes its
/// models, as its UI tree is recreated).
pub(crate) fn exit_settings(window: &MainWindow, st: &mut AppState) {
    if st.page != 2 {
        return;
    }
    // A shortcut capture in flight dies with the page.
    if st.shortcut_capturing.take().is_some() {
        refresh_shortcut_rows(window, st);
    }
    if st.settings_return_page == 1 {
        enter_editor(window, st);
    } else {
        enter_home(window, st);
    }
}

/// Open `path` as the current session and enter the editor
/// (shared by Open dialog, home card click; argv startup
/// opens before the state exists). On failure the current
/// session and page are untouched and the error is returned
/// for the caller to surface (status bar / home status).
pub(crate) fn open_path(window: &MainWindow, st: &mut AppState, path: &Path) -> Result<(), String> {
    let mut session = Session::open(path)?;
    // Old session shuts down cleanly first; if it owned this
    // project's journal slot, the new session re-probes
    // after the release.
    st.session.shutdown_clean();
    session.refresh_recovery();
    let (interval, versions) = autosave_config_of(st);
    session.set_autosave_config(interval, versions);
    st.session = session;
    reset_view(st);
    st.playing = false;
    st.shown_frame = None;
    window.set_playing(false);
    let has_recovery = st.session.pending_recovery().is_some();
    record_recent_for_session(st);
    request_proxies(st);
    enter_editor(window, st);
    if has_recovery {
        set_status(window, i18n::tr(st.lang, Key::OpenedRecovery));
    } else {
        set_status(
            window,
            i18n::trf(st.lang, Key::Opened, &[&path.display().to_string()]),
        );
    }
    Ok(())
}

/// Create a fresh empty project and enter the editor
/// (caller runs the dirty confirmation first).
pub(crate) fn new_project(window: &MainWindow, st: &mut AppState) {
    // Replacing the session discards its unsaved work: clean
    // its journal slot first (an undecided recovery offer is
    // preserved as pending).
    st.session.shutdown_clean();
    st.session = Session::new_project(i18n::tr(st.lang, Key::Untitled));
    let (interval, versions) = autosave_config_of(st);
    st.session.set_autosave_config(interval, versions);
    reset_view(st);
    st.playing = false;
    st.shown_frame = None;
    window.set_playing(false);
    enter_editor(window, st);
    set_status(window, i18n::tr(st.lang, Key::NewProject));
}

/// Back to the home page (title-bar button / file.home):
/// dirty confirmation first, then the session is released
/// to the empty placeholder (which probes the untitled
/// journal, so a pending recovery offer surfaces on home).
pub(crate) fn go_home(window: &MainWindow, st: &mut AppState) {
    if st.page == 0 {
        return;
    }
    if !confirm_discard_dirty(window, st) {
        return;
    }
    st.session.shutdown_clean();
    st.session = Session::new_project(i18n::tr(st.lang, Key::Untitled));
    let (interval, versions) = autosave_config_of(st);
    st.session.set_autosave_config(interval, versions);
    reset_view(st);
    st.playing = false;
    st.shown_frame = None;
    window.set_playing(false);
    enter_home(window, st);
}
