//! Split from main.rs (engineering batch A): refresh_view domain.
use super::*;

/// Rebuild clip/track/tick models and labels from the session.
/// Clips outside the visible window are culled (not sent to the
/// view); a clip being dragged renders at its preview placement.
pub(crate) fn refresh(window: &MainWindow, st: &mut AppState) {
    // Home page: the editor tree does not exist; refreshing
    // means rebuilding the recent-project cards. This also
    // keeps refresh's cancel_except from cancelling queued
    // cover extractions.
    if st.page == 0 {
        refresh_home(window, st, false);
        return;
    }
    if st.page == 2 {
        // Settings page: its properties are bound directly;
        // editor models re-push on return (enter_editor).
        return;
    }
    clamp_scroll(st);
    let offset = st.scroll_offset_secs;
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    let visible_end = offset + viewport;
    let drag_preview = match &st.pointer {
        PointerMode::Clip(drag) if drag.active => Some(drag.clone()),
        _ => None,
    };
    // Proxy badges per media item (computed before borrowing
    // the session for the clip loop).
    let proxy_badges: std::collections::HashMap<strandcut_core::MediaId, &'static str> = st
        .session
        .media_items()
        .into_iter()
        .filter_map(|(media_id, path, _, _)| {
            st.proxies
                .status_for(&path)
                .and_then(|state| state.badge())
                .map(|badge| (media_id, badge))
        })
        .collect();
    // Media refs + proxy readiness for thumbnail/waveform
    // planning (owned, so the clip loop can borrow freely).
    let library: std::collections::HashMap<strandcut_core::MediaId, _> = st
        .session
        .library_items()
        .into_iter()
        .map(|item| (item.media_id, item))
        .collect();
    let mut media_refs: std::collections::HashMap<strandcut_core::MediaId, MediaRef> =
        std::collections::HashMap::new();
    let mut proxy_ready: std::collections::HashMap<strandcut_core::MediaId, bool> =
        std::collections::HashMap::new();
    let mut effective_paths: std::collections::HashMap<strandcut_core::MediaId, PathBuf> =
        std::collections::HashMap::new();
    for (media_id, path, _, _) in st.session.media_items() {
        if let Some(item) = library.get(&media_id) {
            media_refs.insert(
                media_id,
                MediaRef {
                    path: path.clone(),
                    kind: item.kind,
                    width: item.width,
                    height: item.height,
                    duration_secs: item.duration_secs,
                },
            );
        }
        proxy_ready.insert(
            media_id,
            matches!(st.proxies.status_for(&path), Some(ProxyState::Ready(_))),
        );
        effective_paths.insert(media_id, st.proxies.effective_path(&path));
    }
    let session = &st.session;
    // Owned clip renders; thumbnail/waveform planning runs as a
    // second pass that may mutate the media caches.
    struct ClipRender {
        clip: strandcut_core::Clip,
        x: f32,
        y: f32,
        width: f32,
        dragging: bool,
        selected: bool,
        proxy_badge: String,
        transition_width: f32,
    }
    let mut renders: Vec<ClipRender> = Vec::new();
    let mut clips = Vec::new();
    let mut markers = Vec::new();
    let mut tracks = Vec::new();
    let mut track_count = 0;
    if let Ok(timeline) = session.project().active_timeline() {
        track_count = timeline.tracks.len();
        // Display rows: media tracks on top, then titles /
        // subtitles / voiceover (model order unchanged).
        let order = strandcut_app::session::display_track_order(timeline);
        let row_of = |model_index: usize| order.iter().position(|&i| i == model_index).unwrap_or(0);
        for (row, &index) in order.iter().enumerate() {
            let track = &timeline.tracks[index];
            tracks.push(TrackView {
                label: i18n::track_display_name(st.lang, &track.name).into(),
                y: geometry::track_row_y(row),
                index: index as i32,
                visible: track.visible,
                muted: track.muted,
                locked: track.locked,
                sync_lock: track.sync_lock,
                is_target: session
                    .target_track_id(MediaKind::Video)
                    .map(|id| id == track.id)
                    .unwrap_or(false),
            });
            for clip in track.clips_sorted() {
                let override_placement = drag_preview.as_ref().and_then(|drag| {
                    drag.preview_overrides
                        .iter()
                        .find(|(id, _)| *id == clip.id)
                        .map(|(_, placement)| *placement)
                });
                let (start, duration, row, dragging) = match &drag_preview {
                    Some(drag) if drag.clip_id == clip.id => (
                        drag.preview.0,
                        drag.preview.1,
                        row_of(drag.preview_track_index),
                        true,
                    ),
                    _ => match override_placement {
                        Some(placement) => (placement.0, placement.1, row, true),
                        None => (clip.start_secs, clip.duration_secs, row, false),
                    },
                };
                // Cull clips fully outside the visible window.
                if start + duration < offset || start > visible_end {
                    continue;
                }
                let (x, y, width, _) =
                    geometry::clip_rect(start, duration, row, st.px_per_sec, offset);
                // Keyframe diamonds: union of fractions across
                // properties, at the clip's bottom edge.
                let mut fractions: Vec<f64> = Vec::new();
                for property in [
                    KeyframeProperty::Opacity,
                    KeyframeProperty::Scale,
                    KeyframeProperty::OffsetX,
                    KeyframeProperty::OffsetY,
                    KeyframeProperty::Volume,
                    KeyframeProperty::Speed,
                ] {
                    for keyframe in clip.p1.keyframes.track(property) {
                        if !fractions
                            .iter()
                            .any(|f| (f - keyframe.fraction).abs() < 1e-6)
                        {
                            fractions.push(keyframe.fraction);
                        }
                    }
                }
                for fraction in fractions {
                    let marker_time = start + fraction * duration;
                    if marker_time >= offset && marker_time <= visible_end {
                        let is_selected = st
                            .selected_keyframe
                            .map(|(cid, f)| cid == clip.id && (f - fraction).abs() <= 0.005)
                            .unwrap_or(false);
                        markers.push(MarkerView {
                            x: geometry::time_to_x(marker_time, st.px_per_sec, offset),
                            y: y + 30.0,
                            clip_id: clip.id as i32,
                            fraction: fraction as f32,
                            selected: is_selected,
                        });
                    }
                }
                // Drag-adjusted clip snapshot for strip/band
                // planning (ghost placement + preview trim).
                let mut render_clip = clip.clone();
                if dragging {
                    if let Some(drag) = &drag_preview {
                        let placement = if drag.clip_id == clip.id {
                            drag.preview
                        } else {
                            override_placement.unwrap_or(drag.preview)
                        };
                        render_clip.start_secs = placement.0;
                        render_clip.duration_secs = placement.1;
                        render_clip.source_in_secs = placement.2;
                    }
                }
                renders.push(ClipRender {
                    clip: render_clip,
                    x,
                    y,
                    width,
                    dragging,
                    selected: session.selected_clip == Some(clip.id),
                    proxy_badge: i18n::proxy_badge(
                        st.lang,
                        clip.media_id
                            .and_then(|id| proxy_badges.get(&id).copied())
                            .unwrap_or(""),
                    ),
                    transition_width: clip
                        .p1
                        .transition_in
                        .map(|t| t.duration_secs as f32 * st.px_per_sec)
                        .unwrap_or(0.0),
                });
            }
        }
    }
    // Thumbnail strip + waveform bands (study #1/#2): plan per
    // visible clip, request missing background work, render
    // placeholders for pending slots (identical geometry, no
    // flicker), and cancel queued work that left the screen.
    let mut thumbs: Vec<ThumbView> = Vec::new();
    let mut waves: Vec<WaveView> = Vec::new();
    let mut visible_jobs: std::collections::HashSet<JobId> = std::collections::HashSet::new();
    for render in &renders {
        let clip = &render.clip;
        let media = clip.media_id.and_then(|id| media_refs.get(&id));
        let ready = clip
            .media_id
            .and_then(|id| proxy_ready.get(&id).copied())
            .unwrap_or(false);
        let plan = plan_clip_media(clip, media, ready, offset, visible_end, st.px_per_sec, 64);
        let opacity = if render.dragging { 0.75 } else { 1.0 };
        // --- waveform band ---
        let mut has_waveform = false;
        if plan.wants_peaks {
            if let (Some(media), Some(media_id)) = (media, clip.media_id) {
                if let Some(fingerprint) =
                    fingerprint_cached(&mut st.fingerprint_cache, &media.path)
                {
                    visible_jobs.insert(JobId::Peaks(fingerprint));
                    if !st.peaks_failed.contains(&fingerprint) {
                        has_waveform = true;
                        let data = st.peaks_cache.get(&fingerprint).cloned();
                        let columns = match &data {
                            Some(data) => data.columns_for_clip(
                                clip,
                                offset,
                                visible_end,
                                st.px_per_sec,
                                3.0,
                                1024,
                            ),
                            None => {
                                // Placeholder centre line while the
                                // scan runs; request it (deduplicated
                                // by the worker).
                                let est = media
                                    .duration_secs
                                    .map(|d| (d / PEAK_BUCKET_SECS) as u64 * 8)
                                    .unwrap_or(2 * 1024 * 1024);
                                st.timeline_media.request_peaks(
                                    media_id,
                                    fingerprint,
                                    media.path.clone(),
                                    est,
                                );
                                PeakData {
                                    bucket_secs: PEAK_BUCKET_SECS,
                                    peaks: Vec::new(),
                                }
                                .columns_for_clip(
                                    clip,
                                    offset,
                                    visible_end,
                                    st.px_per_sec,
                                    3.0,
                                    1024,
                                )
                            }
                        };
                        let (band_offset, band_height) = wave_band(clip.kind);
                        for column in columns {
                            if waves.len() >= 4096 {
                                break;
                            }
                            let (top, height) =
                                wave_bar_geometry(column.min, column.max, band_height);
                            waves.push(WaveView {
                                x: geometry::time_to_x(
                                    column.timeline_start_secs,
                                    st.px_per_sec,
                                    offset,
                                ),
                                y: render.y + band_offset + top,
                                width: (((column.timeline_end_secs - column.timeline_start_secs)
                                    as f32)
                                    * st.px_per_sec
                                    - 1.0)
                                    .max(1.0),
                                height,
                                opacity,
                            });
                        }
                    }
                }
            }
        }
        // --- thumbnail strip ---
        if !plan.slots.is_empty() {
            if let (Some(media), Some(media_id)) = (media, clip.media_id) {
                // >FHD: thumbnails only from the proxy; while it
                // is not ready the slots stay placeholders and no
                // background decode of the original is queued.
                let extract_path = match plan.thumb_source {
                    ThumbSource::Proxy => effective_paths
                        .get(&media_id)
                        .cloned()
                        .unwrap_or_else(|| media.path.clone()),
                    ThumbSource::Original => media.path.clone(),
                    ThumbSource::WaitForProxy => media.path.clone(),
                };
                let fingerprint = if plan.thumb_source == ThumbSource::WaitForProxy {
                    None
                } else {
                    fingerprint_cached(&mut st.fingerprint_cache, &extract_path)
                };
                for slot in &plan.slots {
                    if thumbs.len() >= 512 {
                        break;
                    }
                    let slot_x =
                        geometry::time_to_x(slot.timeline_start_secs, st.px_per_sec, offset);
                    let slot_width = (((slot.timeline_end_secs - slot.timeline_start_secs) as f32)
                        * st.px_per_sec)
                        .max(2.0);
                    // Inset 1px so the clip border stays visible;
                    // never spill past the clip's right edge.
                    let x = (slot_x + 1.0).max(render.x + 1.0);
                    let width = (slot_width - 2.0)
                        .min(render.x + render.width - 1.0 - x)
                        .max(1.0);
                    let mut image: Option<slint::Image> = None;
                    if let Some(fingerprint) = fingerprint {
                        let key = ThumbKey::new(fingerprint, slot.source_time_secs);
                        visible_jobs.insert(JobId::Thumb(key));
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
                                    st.thumb_images.insert(
                                        key,
                                        loaded.clone(),
                                        key.est_decoded_bytes(),
                                    );
                                    image = Some(loaded);
                                }
                            }
                        }
                        if image.is_none() && !st.thumb_failed.contains(&key) {
                            st.timeline_media.request_thumb(key, extract_path.clone());
                        }
                    }
                    thumbs.push(ThumbView {
                        x,
                        y: render.y + 1.0,
                        width,
                        ready: image.is_some(),
                        image: image.unwrap_or_default(),
                        opacity,
                    });
                }
            }
        }
        clips.push(ClipView {
            id: i32::try_from(clip.id).unwrap_or(-1),
            x: render.x,
            y: render.y,
            width: render.width,
            label: clip.name.clone().into(),
            selected: render.selected,
            is_title: clip.kind == ClipKind::Text,
            is_subtitle: clip.kind == ClipKind::Subtitle,
            dragging: render.dragging,
            proxy_badge: render.proxy_badge.clone().into(),
            transition_width: render.transition_width,
            has_waveform,
            is_audio: clip.kind == ClipKind::Audio,
        });
    }
    // Drop queued/running background work for slots that left
    // the visible window (scroll/zoom/project switch).
    st.timeline_media.cancel_except(&visible_jobs);
    // Library pane rows (import order; click appends a clip).
    let assets: Vec<AssetView> = session
        .library_items()
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let detail = match (item.width, item.height, item.duration_secs) {
                (Some(w), Some(h), Some(d)) => {
                    format!("{w}×{h} · {}", geometry::format_clock(d))
                }
                (Some(w), Some(h), None) => format!("{w}×{h}"),
                (_, _, Some(d)) => geometry::format_clock(d),
                _ => String::new(),
            };
            AssetView {
                name: item.name.into(),
                detail: detail.into(),
                kind: match item.kind {
                    MediaKind::Video => 0,
                    MediaKind::Audio => 1,
                    MediaKind::Image => 2,
                },
                index: i32::try_from(index).unwrap_or(-1),
            }
        })
        .collect();
    // Audio category binds this filtered model (rows keep
    // their library index); the ListView cannot zero-height
    // hide non-audio rows (component plan batch 2).
    let audio_assets: Vec<AssetView> = assets.iter().filter(|a| a.kind == 1).cloned().collect();
    window.set_audio_assets(ModelRc::new(VecModel::from(audio_assets)));
    window.set_assets(ModelRc::new(VecModel::from(assets)));
    window.set_clips(ModelRc::new(VecModel::from(clips)));
    window.set_thumbs(ModelRc::new(VecModel::from(thumbs)));
    window.set_waves(ModelRc::new(VecModel::from(waves)));
    window.set_keyframe_markers(ModelRc::new(VecModel::from(markers)));
    window.set_tracks(ModelRc::new(VecModel::from(tracks)));
    let ticks: Vec<TickView> = geometry::ruler_ticks(st.px_per_sec, offset, viewport)
        .into_iter()
        .map(|(x, label)| TickView {
            x,
            label: label.into(),
        })
        .collect();
    window.set_ticks(ModelRc::new(VecModel::from(ticks)));
    // Sequence markers on the ruler + marker panel rows.
    let all_markers = st.session.markers();
    if let Some(selected) = st.selected_marker {
        if !all_markers.iter().any(|m| m.id == selected) {
            st.selected_marker = None;
        }
    }
    let seq_markers: Vec<SeqMarkerView> = all_markers
        .iter()
        .filter(|m| m.end_secs() >= offset && m.time_secs <= visible_end)
        .map(|m| SeqMarkerView {
            x: geometry::time_to_x(m.time_secs, st.px_per_sec, offset),
            width: (m.duration_secs as f32 * st.px_per_sec).max(0.0),
            label: m.name.clone().into(),
            color: parse_hex_color(&m.color),
            selected: st.selected_marker == Some(m.id),
        })
        .collect();
    window.set_seq_markers(ModelRc::new(VecModel::from(seq_markers)));
    // History rows only while the panel is open (the stack can
    // be long; rebuilding it every refresh would be waste).
    if window.get_history_panel_visible() {
        let history = st.session.history();
        let position = history.iter().filter(|e| e.applied).count();
        let mut rows: Vec<ListRowView> = Vec::with_capacity(history.len() + 1);
        rows.push(ListRowView {
            label: i18n::tr(st.lang, Key::HistoryInitial).into(),
            state: if position == 0 { 2 } else { 1 },
        });
        for (index, entry) in history.iter().enumerate() {
            rows.push(ListRowView {
                label: i18n::history_label(st.lang, entry.label, entry.command_count).into(),
                state: if index + 1 == position {
                    2
                } else if entry.applied {
                    1
                } else {
                    0
                },
            });
        }
        window.set_history_rows(ModelRc::new(VecModel::from(rows)));
    }
    // Scrollbar thumb + extra strip height when it is shown.
    let thumb = geometry::scrollbar_thumb(
        offset,
        session.duration_secs(),
        viewport,
        st.viewport_width_px,
    );
    match thumb {
        Some((thumb_x, thumb_width)) => {
            window.set_has_scrollbar(true);
            window.set_scrollbar_thumb_x(thumb_x);
            window.set_scrollbar_thumb_width(thumb_width);
        }
        None => window.set_has_scrollbar(false),
    }
    window.set_timeline_height(
        geometry::content_height_px(track_count) + if thumb.is_some() { 12.0 } else { 0.0 },
    );
    // Snap guide line while dragging.
    match drag_preview.as_ref().and_then(|d| d.snap_line_secs) {
        Some(line_secs) => {
            window.set_has_snap_line(true);
            window.set_snap_line_x(geometry::time_to_x(line_secs, st.px_per_sec, offset));
        }
        None => window.set_has_snap_line(false),
    }
    window.set_can_undo(session.can_undo());
    window.set_can_redo(session.can_redo());
    let (canvas_w, canvas_h, canvas_fps) = session.canvas();
    window.set_canvas_label(
        format!(
            "{canvas_w}×{canvas_h} @ {}fps",
            strandcut_app::settings::format_fps(canvas_fps)
        )
        .into(),
    );
    window.set_duration_label(geometry::format_clock(session.duration_secs()).into());
    // Brand + project name appear exactly once: here, in the
    // native window title. The in-app top bar and status bar
    // carry neither (top-bar fusion; the caption is tinted to
    // the window background on Windows).
    window.set_window_title(
        window_title(
            st.lang,
            session.project_path.as_deref(),
            &session.project().name,
            session.is_dirty(),
        )
        .into(),
    );
    refresh_command_tooltips(window, st);
    // Crash-recovery banner.
    push_recovery_banner(window, st);
    // Title/subtitle editor row follows the selection.
    match session.selected_clip() {
        Some((_, clip)) if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle => {
            let style = clip.title_style();
            window.set_title_editor_visible(true);
            window.set_title_editor_is_subtitle(clip.kind == ClipKind::Subtitle);
            if !window.get_title_editing() {
                window.set_title_text(clip.text.clone().unwrap_or_default().into());
            }
            window.set_title_font_size(style.font_size_px.round() as i32);
            window.set_title_color_index(
                TITLE_COLORS
                    .iter()
                    .position(|c| c.eq_ignore_ascii_case(&style.color))
                    .unwrap_or(0) as i32,
            );
            window.set_title_anchor_index(match style.anchor {
                TitleAnchor::Top => 0,
                TitleAnchor::Center => 1,
                TitleAnchor::Bottom => 2,
            });
            window.set_is_zh(st.lang == Lang::Zh);
            sync_title_color_pickers(window, &style);
            window.set_title_align_index(match style.align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            });
            window.set_title_outline_px(style.outline_px as f32);
            window.set_title_bg_color_index(if !style.box_background {
                0
            } else {
                match style.background_color.as_deref() {
                    Some("#FFFFFFB0") => 2,
                    Some("#FFCC00D0") => 3,
                    Some("#FF4444D0") => 4,
                    Some("#00D4FFD0") => 5,
                    _ => 1,
                }
            });
        }
        _ => {
            window.set_title_editor_visible(false);
            window.set_title_editor_is_subtitle(false);
        }
    }
    match session.selected_clip() {
        Some((_, clip)) => {
            window.set_opacity_visible(true);
            window.set_p1_visible(true);
            // Sliders show values evaluated at the playhead
            // (keyframed properties follow the curve).
            let evaluated = clip.evaluated_at(session.playhead_secs);
            window.set_opacity_value(evaluated.opacity as f32);
            window.set_scale_value(evaluated.scale as f32);
            window.set_offset_x_value(evaluated.offset_x as f32);
            window.set_offset_y_value(evaluated.offset_y as f32);
            window.set_volume_value(evaluated.volume as f32);
            // Constant-speed section: video/audio only (the
            // session rejects other kinds explicitly too).
            window.set_speed_visible(clip.kind == ClipKind::Video || clip.kind == ClipKind::Audio);
            window.set_speed_value(evaluated.speed as f32);
            match clip.p1.transition_in {
                Some(transition) => {
                    window.set_transition_index(match transition.kind {
                        TransitionKind::Crossfade => 1,
                        TransitionKind::DipToBlack => 2,
                    });
                    window.set_transition_duration(transition.duration_secs as f32);
                }
                None => window.set_transition_index(0),
            }
            window.set_effect_rows(ModelRc::new(VecModel::from(effect_chain_rows(
                st.lang, &clip,
            ))));
        }
        None => {
            window.set_opacity_visible(false);
            window.set_p1_visible(false);
            window.set_speed_visible(false);
            window.set_effect_rows(ModelRc::new(VecModel::from(Vec::<EffectRowView>::new())));
        }
    }
    let selected_label = match session.selected_clip() {
        Some((_, clip)) => i18n::trf(
            st.lang,
            Key::SelectedClip,
            &[
                &clip.name,
                &format!("{:.2}", clip.duration_secs),
                &format!("{:.2}", clip.start_secs),
            ],
        ),
        None => i18n::tr(st.lang, Key::NoClipSelected).to_string(),
    };
    window.set_selected_label(selected_label.into());
    refresh_effect_browser(window, st);
    refresh_color_pane(window, st);
    refresh_mixer(window, st);
    refresh_easing(window, st);
    refresh_source_monitor(window, st);
    refresh_playhead(window, st);
}

/// Definition-table label in the UI language.
pub(crate) fn def_label(lang: Lang, def: &strandcut_core::EffectDef) -> &'static str {
    match lang {
        Lang::En => def.label_en,
        Lang::Zh => def.label_zh,
    }
}

pub(crate) fn category_label(lang: Lang, category: EffectCategory) -> &'static str {
    i18n::tr(
        lang,
        match category {
            EffectCategory::Color => Key::EffectCatColor,
            EffectCategory::Creative => Key::EffectCatCreative,
            EffectCategory::Blur => Key::EffectCatBlur,
        },
    )
}

/// Parameter value text: 2 decimals, trimmed sign kept
/// (exposure EV / gains read naturally).
pub(crate) fn param_value_text(value: f64) -> String {
    format!("{value:.2}")
}

/// Inspector effect-chain rows generated from the definition
/// table: one header per effect, one slider per parameter.
pub(crate) fn effect_chain_rows(lang: Lang, clip: &strandcut_core::Clip) -> Vec<EffectRowView> {
    let mut rows = Vec::new();
    for (index, effect) in clip.p1.effects.iter().enumerate() {
        let def = effect.kind.def();
        rows.push(EffectRowView {
            effect_index: index as i32,
            param_index: -1,
            label: def_label(lang, def).into(),
            value: 0.0,
            minimum: 0.0,
            maximum: 1.0,
            value_text: "".into(),
            enabled: effect.enabled,
            is_header: true,
        });
        for (param_index, param) in def.params.iter().enumerate() {
            let value = effect.param(param_index);
            rows.push(EffectRowView {
                effect_index: index as i32,
                param_index: param_index as i32,
                label: match lang {
                    Lang::En => param.label_en,
                    Lang::Zh => param.label_zh,
                }
                .into(),
                value: value as f32,
                minimum: param.min as f32,
                maximum: param.max as f32,
                value_text: param_value_text(value).into(),
                enabled: effect.enabled,
                is_header: false,
            });
        }
    }
    rows
}

/// Effects-browser rows for the current query/category.
pub(crate) fn refresh_effect_browser(window: &MainWindow, st: &AppState) {
    let defs = effect_defs();
    let rows: Vec<BrowserRowView> =
        filter_effects(&st.effect_query, category_from_index(st.effect_category))
            .into_iter()
            .map(|def| BrowserRowView {
                def_index: defs.iter().position(|d| d.id == def.id).unwrap_or(0) as i32,
                label: def_label(st.lang, def).into(),
                category: category_label(st.lang, def.category).into(),
            })
            .collect();
    window.set_browser_rows(ModelRc::new(VecModel::from(rows)));
    window.set_effect_category_index(st.effect_category);
}
