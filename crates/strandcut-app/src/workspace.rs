//! Split from main.rs (engineering batch A): workspace domain.
use super::*;

/// Enablement snapshot for registry disabled reasons.
pub(crate) fn command_context(st: &AppState) -> CommandContext {
    CommandContext {
        can_undo: st.session.can_undo(),
        can_redo: st.session.can_redo(),
        has_selection: st.session.selected_clip().is_some(),
        has_markers: !st.session.markers().is_empty(),
        has_source: st.session.source.media_id.is_some(),
        exporting: st.exporting.load(Ordering::SeqCst),
    }
}

/// Title-bar / tray / transport tooltips from the command
/// registry: bilingual label + effective (rebindable)
/// shortcut + disabled reason. Single source with the
/// shortcut editor and MCP descriptions.
pub(crate) fn refresh_command_tooltips(window: &MainWindow, st: &AppState) {
    let lang = ui_lang(st.lang);
    let ctx = command_context(st);
    let tip = |id: &str| -> slint::SharedString {
        registry_command(id)
            .map(|meta| meta.tooltip(lang, &st.keymap, &ctx))
            .unwrap_or_default()
            .into()
    };
    window.set_t_new(tip("file.new"));
    window.set_t_open(tip("file.open"));
    window.set_t_save(tip("file.save"));
    window.set_t_home(tip("file.home"));
    window.set_t_import_media_tip(tip("file.import_media"));
    window.set_t_import_media(
        registry_command("file.import_media")
            .map(|meta| meta.label(lang))
            .unwrap_or_default()
            .into(),
    );
    window.set_t_export_mp4(tip("file.export_video"));
    window.set_t_settings(tip("app.settings"));
    window.set_t_undo(tip("edit.undo"));
    window.set_t_redo(tip("edit.redo"));
    window.set_t_split(tip("edit.split"));
    window.set_t_delete(tip("edit.delete"));
    window.set_t_add_title_tip(tip("edit.add_title"));
    window.set_t_add_subtitle_tip(tip("edit.add_subtitle"));
    window.set_t_add_title(
        registry_command("edit.add_title")
            .map(|meta| meta.label(lang))
            .unwrap_or_default()
            .into(),
    );
    window.set_t_add_subtitle(
        registry_command("edit.add_subtitle")
            .map(|meta| meta.label(lang))
            .unwrap_or_default()
            .into(),
    );
    window.set_t_import_subtitles(tip("edit.import_subtitles"));
    window.set_t_export_subtitles(tip("edit.export_subtitles"));
    window.set_t_markers(tip("marker.list"));
    window.set_t_history(tip("history.panel"));
    window.set_t_snap(tip("view.toggle_snap"));
    window.set_t_zoom_in(tip("view.zoom_in"));
    window.set_t_zoom_out(tip("view.zoom_out"));
    window.set_t_fit(tip("view.fit"));
    window.set_t_mark_in(tip("source.mark_in"));
    window.set_t_mark_out(tip("source.mark_out"));
    window.set_t_clear_marks(tip("source.clear_marks"));
    window.set_t_insert_edit(tip("edit.insert"));
    window.set_t_overwrite_edit(tip("edit.overwrite"));
    window.set_t_append_source(tip("source.append"));
    window.set_t_patch_video(tip("source.patch_video"));
    window.set_t_patch_audio(tip("source.patch_audio"));
    window.set_t_tool_selection(tip("tool.selection"));
    window.set_t_tool_roll(tip("tool.roll"));
    window.set_t_tool_slip(tip("tool.slip"));
    window.set_t_tool_slide(tip("tool.slide"));
    window.set_t_tool_rate_stretch(tip("tool.rate_stretch"));
    window.set_t_track_lock(tip("track.toggle_lock"));
    window.set_t_track_sync_lock(tip("track.toggle_sync_lock"));
    window.set_t_jump_start(tip("playback.jump_start"));
    window.set_t_jump_end(tip("playback.jump_end"));
    // Play/pause keep their state labels, with the registry
    // shortcut appended. Program and source are different
    // objects with different keys (Space vs Shift+Space), so
    // each monitor gets its own label + effective shortcut
    // (single-entry plan: not a duplicate, label the object).
    let play_keys = st
        .keymap
        .effective("playback.play_pause")
        .map(|shortcut| format!(" ({shortcut})"))
        .unwrap_or_default();
    window.set_t_play(format!("{}{play_keys}", i18n::tr(st.lang, Key::Play)).into());
    window.set_t_pause(format!("{}{play_keys}", i18n::tr(st.lang, Key::Pause)).into());
}

/// Settings > Shortcuts rows from the registry + keymap.
pub(crate) fn refresh_shortcut_rows(window: &MainWindow, st: &AppState) {
    let lang = ui_lang(st.lang);
    let rows: Vec<ShortcutRowView> = bindable_commands()
        .enumerate()
        .map(|(index, meta)| ShortcutRowView {
            label: meta.label(lang).into(),
            category: meta.category(lang).into(),
            keys: st
                .keymap
                .effective(meta.id)
                .map(|shortcut| shortcut.to_string())
                .unwrap_or_else(|| i18n::tr(st.lang, Key::ScUnbound).to_string())
                .into(),
            capturing: st.shortcut_capturing == Some(index),
            overridden: st.keymap.is_overridden(meta.id),
        })
        .collect();
    window.set_shortcut_rows(ModelRc::new(VecModel::from(rows)));
    window.set_shortcut_capturing(st.shortcut_capturing.map(|i| i as i32).unwrap_or(-1));
}

pub(crate) fn persist_keymap(window: &MainWindow, st: &AppState) {
    if let Err(message) = i18n::save_pref_block(&["shortcut."], &st.keymap.to_pref_lines()) {
        set_status(window, &message);
    }
}

pub(crate) fn persist_layout(st: &AppState) {
    let _ = i18n::save_pref_block(
        &["workspace=", "layout.", "timeline_height="],
        &st.layout.to_pref_lines(),
    );
}

/// Push the active workspace layout into the window.
pub(crate) fn apply_layout(window: &MainWindow, st: &AppState) {
    let layout = st.layout.active();
    window.set_workspace(st.layout.current as i32);
    window.set_left_pane_width(layout.left_width as f32);
    window.set_right_pane_width(layout.right_width as f32);
    window.set_timeline_pane_height(st.layout.timeline_height as f32);
    window.set_library_category(layout.library_category);
    window.set_inspector_section(layout.inspector_section);
}

/// Remember the window's current side-pane arrangement into
/// the active workspace (before switching / on resize).
pub(crate) fn sync_layout_from_window(window: &MainWindow, st: &mut AppState) {
    let layout = st.layout.active_mut();
    layout.left_width = window.get_left_pane_width() as i32;
    layout.right_width = window.get_right_pane_width() as i32;
    layout.library_category = window.get_library_category();
    layout.inspector_section = window.get_inspector_section();
    *layout = layout.clamped();
    st.layout.timeline_height = (window.get_timeline_pane_height() as i32).clamp(
        strandcut_app::layout::TIMELINE_HEIGHT_MIN,
        strandcut_app::layout::TIMELINE_HEIGHT_MAX,
    );
}

pub(crate) fn switch_workspace(window: &MainWindow, st: &mut AppState, index: usize) {
    sync_layout_from_window(window, st);
    st.layout.switch(index);
    apply_layout(window, st);
    persist_layout(st);
    let meta = registry_command(WORKSPACE_COMMANDS[st.layout.current]).expect("workspace");
    set_status(
        window,
        i18n::trf(st.lang, Key::WorkspaceSet, &[meta.label(ui_lang(st.lang))]),
    );
}

/// Localized display of a stored project name: the built-in
/// untitled names follow the UI language; user names pass
/// through.
pub(crate) fn project_display_name(lang: Lang, stored: &str) -> String {
    if is_untitled_name(stored) {
        i18n::tr(lang, Key::Untitled).to_string()
    } else {
        stored.to_string()
    }
}

pub(crate) fn is_untitled_name(stored: &str) -> bool {
    stored == "Untitled" || stored == "未命名"
}

/// Native window title. An untitled, never-saved project shows
/// just "Strandcut" (no "未命名 * —" redundancy, dirty or not);
/// a named project shows "name — Strandcut" and a saved project
/// its file name, each with the dirty `*` marker when dirty.
pub(crate) fn window_title(
    lang: Lang,
    project_path: Option<&Path>,
    project_name: &str,
    dirty: bool,
) -> String {
    let dirty_mark = if dirty { " *" } else { "" };
    match project_path {
        Some(path) => format!(
            "{}{dirty_mark} — Strandcut",
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        ),
        None if is_untitled_name(project_name) => "Strandcut".to_string(),
        None => format!(
            "{}{dirty_mark} — Strandcut",
            project_display_name(lang, project_name)
        ),
    }
}
