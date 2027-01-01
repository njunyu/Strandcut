//! Callback wiring: file domain.
use super::*;

/// Wire the file callbacks.
pub(crate) fn wire_file(window: &MainWindow, state: &Shared) {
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
    on!(on_save_project, |window: &MainWindow, st: &mut AppState| {
        save(window, st);
    });

    on!(on_import_media, |window: &MainWindow, st: &mut AppState| {
        let all_exts = strandcut_media::formats::all_media_extensions();
        let (lbl_all, lbl_vid, lbl_aud, lbl_img, lbl_any) = if st.lang == Lang::Zh {
            (
                "所有支持媒体",
                "视频文件",
                "音频文件",
                "图片文件",
                "所有文件",
            )
        } else {
            (
                "All supported media",
                "Video files",
                "Audio files",
                "Image files",
                "All files",
            )
        };
        let picked = rfd::FileDialog::new()
            .set_title(i18n::tr(st.lang, Key::DialogImport))
            .add_filter(lbl_all, &all_exts)
            .add_filter(lbl_vid, strandcut_media::formats::VIDEO_EXTENSIONS)
            .add_filter(lbl_aud, strandcut_media::formats::AUDIO_EXTENSIONS)
            .add_filter(lbl_img, strandcut_media::formats::IMAGE_EXTENSIONS)
            .add_filter(lbl_any, &["*"])
            .pick_files();
        if let Some(paths) = picked {
            let mut last_error = None;
            let mut imported = 0;
            for path in &paths {
                match st.session.import_media(path) {
                    Ok(_) => imported += 1,
                    Err(message) => last_error = Some(message),
                }
            }
            request_proxies(st);
            // Load the last imported item into the Source
            // monitor so it can be marked/inserted right away.
            if imported > 0 {
                if let Some(media_id) = st
                    .session
                    .selected_clip()
                    .and_then(|(_, clip)| clip.media_id)
                {
                    let _ = st.session.select_source_media(media_id);
                    st.shown_source_frame = None;
                }
            }
            after_edit(window, st);
            update_source_preview(window, st);
            match last_error {
                Some(message) => set_status(window, i18n::localize_error(st.lang, &message)),
                None => set_status(
                    window,
                    i18n::trf(st.lang, Key::Imported, &[&imported.to_string()]),
                ),
            }
        }
    });

    {
        // Library pane: click an asset to load it into the
        // Click adds the media item straight to the timeline (auto-matching
        // canvas dimensions on the first visual clip).
        let weak = window.as_weak();
        let state_add = state.clone();
        let state_rm = state.clone();
        window.on_add_media_clip(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state_add.borrow_mut();
            let Some(item) = st
                .session
                .library_items()
                .get(index.max(0) as usize)
                .cloned()
            else {
                return;
            };
            match st.session.append_media_clip(item.media_id) {
                Ok(_) => {
                    after_edit(&window, &mut st);
                    set_status(&window, &item.name);
                }
                Err(message) => {
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
        let weak = window.as_weak();
        window.on_remove_media_asset(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state_rm.borrow_mut();
            let Some(item) = st
                .session
                .library_items()
                .get(index.max(0) as usize)
                .cloned()
            else {
                return;
            };
            match st.session.remove_media_asset(item.media_id) {
                Ok(()) => {
                    refresh(&window, &mut st);
                    set_status(&window, "");
                }
                Err(message) => {
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_export_mp4(move || {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow_mut();

            if st.exporting.load(Ordering::SeqCst) {
                set_status(&window, i18n::tr(st.lang, Key::ExportRunning));
                return;
            }
            let container = st.session.export_preferences().container;
            let ext = container.extension();
            let default_name = format!("export.{ext}");
            let filter_label = container.label();
            let picked = rfd::FileDialog::new()
                .set_title(i18n::tr(st.lang, Key::DialogExport))
                .add_filter(filter_label, &[ext])
                .set_file_name(&default_name)
                .save_file();
            let Some(path) = picked else { return };
            let output = strandcut_app::session::ensure_extension_for_container(&path, container);
            let project = st.session.project_clone();
            let media_base = st.session.media_base();
            let timeline_id = match st.session.timeline_id() {
                Ok(id) => id,
                Err(message) => {
                    set_status(&window, i18n::localize_error(st.lang, &message));
                    return;
                }
            };
            st.exporting.store(true, Ordering::SeqCst);
            st.export_cancel.store(false, Ordering::SeqCst);
            window.set_exporting(true);
            window.set_export_panel_visible(false);
            set_status(
                &window,
                i18n::trf(
                    st.lang,
                    Key::ExportingFile,
                    &[&output.display().to_string()],
                ),
            );
            // Export on a background thread. The libav exporter
            // reports progress % (status bar) and honors the
            // Cancel export button (partial file removed); the
            // default-build subprocess exporter is indeterminate.
            let weak = window.as_weak();
            let exporting = st.exporting.clone();
            let cancel = st.export_cancel.clone();
            let lang = st.lang;
            std::thread::spawn(move || {
                let progress_weak = weak.clone();
                let output_label = output.display().to_string();
                let mut last_pct = -1i32;
                let result = export_project_mp4_progress(
                    &project,
                    timeline_id,
                    &media_base,
                    &output,
                    &mut |fraction| {
                        let pct = (fraction * 100.0) as i32;
                        if pct != last_pct {
                            last_pct = pct;
                            let weak = progress_weak.clone();
                            let label = output_label.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(window) = weak.upgrade() {
                                    set_status(
                                        &window,
                                        i18n::trf(
                                            lang,
                                            Key::ExportingProgress,
                                            &[&label, &pct.to_string()],
                                        ),
                                    );
                                }
                            });
                        }
                    },
                    &cancel,
                );
                let message = match &result {
                    Ok(()) => i18n::trf(lang, Key::Exported, &[&output.display().to_string()]),
                    Err(message) => i18n::localize_error(lang, message),
                };
                exporting.store(false, Ordering::SeqCst);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        window.set_exporting(false);
                        set_status(&window, message);
                    }
                });
            });
        });
    }

    on!(
        on_cancel_export,
        |window: &MainWindow, st: &mut AppState| {
            st.export_cancel.store(true, Ordering::SeqCst);
            set_status(window, i18n::tr(st.lang, Key::CancellingExport));
        }
    );

    on!(
        on_open_canvas_settings,
        |window: &MainWindow, st: &mut AppState| {
            populate_canvas_panel(window, st);
            window.set_canvas_panel_visible(true);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_canvas_settings(move |width, height, fps| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match strandcut_app::settings::parse_canvas_input(&width, &height, &fps) {
                Ok((width, height, fps)) => match st.session.set_canvas(width, height, fps) {
                    Ok(_) => {
                        window.set_canvas_panel_visible(false);
                        after_edit(&window, &mut st);
                        set_status(
                            &window,
                            i18n::trf(
                                st.lang,
                                Key::CanvasApplied,
                                &[
                                    &width.to_string(),
                                    &height.to_string(),
                                    &strandcut_app::settings::format_fps(fps),
                                ],
                            ),
                        );
                    }
                    Err(message) => {
                        window.set_canvas_error(i18n::localize_error(st.lang, &message).into())
                    }
                },
                // Panel stays open with the error; nothing applied.
                Err(message) => {
                    window.set_canvas_error(i18n::localize_error(st.lang, &message).into())
                }
            }
        });
    }

    on!(
        on_match_canvas_media,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.match_canvas_to_first_media() {
                Ok((width, height, fps)) => {
                    // Applied immediately (one undo step); panel
                    // stays open showing the matched values.
                    populate_canvas_panel(window, st);
                    after_edit(window, st);
                    set_status(
                        window,
                        i18n::trf(
                            st.lang,
                            Key::CanvasMatched,
                            &[
                                &width.to_string(),
                                &height.to_string(),
                                &strandcut_app::settings::format_fps(fps),
                            ],
                        ),
                    );
                }
                Err(message) => {
                    window.set_canvas_error(i18n::localize_error(st.lang, &message).into())
                }
            }
        }
    );

    on!(
        on_open_export_settings,
        |window: &MainWindow, st: &mut AppState| {
            if st.exporting.load(Ordering::SeqCst) {
                set_status(window, i18n::tr(st.lang, Key::ExportRunning));
                return;
            }
            populate_export_panel(window, st);
            window.set_export_panel_visible(true);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_export_settings_changed(
            move |resolution, fps, crf, encoder, audio, codec, subtitles| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let mut prefs = strandcut_app::settings::export_preferences_from_panel(
                    resolution.max(0) as usize,
                    fps.max(0) as usize,
                    crf.round().clamp(12.0, 32.0) as u8,
                    encoder.max(0) as usize,
                    audio.max(0) as usize,
                    codec.max(0) as usize,
                    subtitles.max(0) as usize,
                );
                let existing = st.session.export_preferences();
                prefs.container = existing.container;
                prefs.pixel_format = existing.pixel_format;
                if !prefs.container.is_audio_only() && !prefs.container.supports_codec(prefs.codec)
                {
                    set_status(
                        &window,
                        if st.lang == Lang::Zh {
                            format!(
                                "{} 容器不支持 {} 编码，请切换封装格式或编码",
                                prefs.container.label(),
                                prefs.codec.label()
                            )
                        } else {
                            format!(
                                "{} container does not support {} codec",
                                prefs.container.label(),
                                prefs.codec.label()
                            )
                        },
                    );
                }
                match st.session.set_export_preferences(prefs) {
                    Ok(_) => {
                        // Dirty marker + estimate follow the panel.
                        refresh(&window, &mut st);
                        refresh_export_estimate(&window, &st);
                    }
                    Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_export_format_changed(move |container_idx, pix_fmt_idx| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let mut prefs = st.session.export_preferences();
            let containers = strandcut_app::settings::EXPORT_CONTAINERS;
            let pix_fmts = strandcut_app::settings::EXPORT_PIXEL_FORMATS;
            prefs.container = containers
                .get(container_idx.max(0) as usize)
                .copied()
                .unwrap_or_default();
            prefs.pixel_format = pix_fmts
                .get(pix_fmt_idx.max(0) as usize)
                .copied()
                .unwrap_or_default();
            if !prefs.container.is_audio_only() && !prefs.container.supports_codec(prefs.codec) {
                if let Some(first_ok) = strandcut_app::settings::EXPORT_CODECS
                    .iter()
                    .copied()
                    .find(|c| prefs.container.supports_codec(*c))
                {
                    prefs.codec = first_ok;
                }
            }
            if st.session.set_export_preferences(prefs).is_ok() {
                populate_export_panel(&window, &st);
                refresh(&window, &mut st);
            }
        });
    }

    on!(
        on_import_subtitles,
        |window: &MainWindow, st: &mut AppState| {
            let picked = rfd::FileDialog::new()
                .set_title(i18n::tr(st.lang, Key::DialogImportSubtitles))
                .add_filter(i18n::tr(st.lang, Key::FilterSubtitles), &["srt", "vtt"])
                .pick_file();
            if let Some(path) = picked {
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        // Tolerant decode: real-world SRT files are
                        // often not UTF-8; lossy keeps timing/text
                        // structure instead of failing the import.
                        let text = String::from_utf8_lossy(&bytes);
                        let parsed = parse_subtitles(&text);
                        match st.session.import_subtitle_cues(&parsed.cues) {
                            Ok((added, skipped)) => {
                                after_edit(window, st);
                                set_status(
                                    window,
                                    i18n::trf(
                                        st.lang,
                                        Key::SubtitlesImported,
                                        &[
                                            &added.to_string(),
                                            &(skipped + parsed.skipped).to_string(),
                                        ],
                                    ),
                                );
                            }
                            Err(message) => {
                                set_status(window, i18n::localize_error(st.lang, &message))
                            }
                        }
                    }
                    Err(error) => set_status(window, error.to_string()),
                }
            }
        }
    );

    on!(
        on_export_subtitles,
        |window: &MainWindow, st: &mut AppState| {
            let cues = st.session.subtitle_cues();
            if cues.is_empty() {
                set_status(window, i18n::tr(st.lang, Key::NoSubtitles));
                return;
            }
            let picked = rfd::FileDialog::new()
                .set_title(i18n::tr(st.lang, Key::DialogExportSubtitles))
                .add_filter(i18n::tr(st.lang, Key::FilterSubtitles), &["srt", "vtt"])
                .set_file_name("subtitles.srt")
                .save_file();
            if let Some(path) = picked {
                let format = SubtitleFormat::from_path(&path).unwrap_or(SubtitleFormat::Srt);
                let path = path.with_extension(format.extension());
                match std::fs::write(&path, serialize_subtitles(&cues, format)) {
                    Ok(()) => set_status(
                        window,
                        i18n::trf(
                            st.lang,
                            Key::SubtitlesExported,
                            &[&cues.len().to_string(), &path.display().to_string()],
                        ),
                    ),
                    Err(error) => set_status(window, error.to_string()),
                }
            }
        }
    );
}
