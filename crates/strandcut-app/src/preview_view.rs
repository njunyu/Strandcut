//! Split from main.rs (engineering batch A): preview domain.
use super::*;

/// Show the preview frame at the playhead, honoring cache + debounce.
pub(crate) fn update_preview(window: &MainWindow, st: &mut AppState) {
    // The playhead frame is screen-priority work.
    st.timeline_media.gate().note_foreground(Priority::Screen);
    #[cfg(feature = "libav")]
    {
        // While playing, the player drives preview frames.
        if st.playing && st.player.is_some() {
            return;
        }
        update_preview_libav(window, st);
    }
    #[cfg(not(feature = "libav"))]
    update_preview_subprocess(window, st);
}

/// Push track-patch target labels and active tool index into the window.
/// (The standalone Source monitor pane was removed in single-monitor mode.)
pub(crate) fn refresh_source_monitor(window: &MainWindow, st: &AppState) {
    let session = &st.session;
    window.set_tool_index(st.tool.index());
    let video_target = i18n::track_display_name(st.lang, &session.target_track_name(true));
    let audio_target = i18n::track_display_name(st.lang, &session.target_track_name(false));
    window.set_video_target_label(i18n::trf(st.lang, Key::PatchVideo, &[&video_target]).into());
    window.set_audio_target_label(i18n::trf(st.lang, Key::PatchAudio, &[&audio_target]).into());
}

/// No-op in single-monitor mode (Source monitor UI was removed).
pub(crate) fn update_source_preview(_window: &MainWindow, _st: &mut AppState) {}

#[cfg(feature = "libav")]
pub(crate) fn poll_source_still_events(_window: &MainWindow, _st: &mut AppState) {}

#[cfg(not(feature = "libav"))]
pub(crate) fn update_preview_subprocess(window: &MainWindow, st: &mut AppState) {
    let Some(source) = st.session.preview_source_at(st.session.playhead_secs) else {
        st.shown_frame = None;
        st.pending_frames.clear();
        window.set_has_preview(false);
        window.set_preview_label(i18n::tr(st.lang, Key::NoClipAtPlayhead).into());
        return;
    };
    let key = FrameKey::new(source.media_id, source.source_time_secs);
    if st.shown_frame == Some(key) {
        return;
    }
    if let Some(path) = st.frame_cache.cached(key).map(|p| p.to_path_buf()) {
        show_frame(window, st, key, &path);
        return;
    }
    // Decode the proxy when ready, else the original.
    let effective = st.proxies.effective_path(&source.path);
    match st.debouncer.request(key, Instant::now()) {
        Some(key) => extract_and_show(window, st, key, &effective),
        None => st
            .pending_frames
            .push(MonitorKind::Program, (key, effective)),
    }
}

/// libav scrub preview: every visible track's clip at the
/// playhead decoded frame-exact on still workers (never blocks
/// the UI tick), composited bottom-to-top at preview-canvas
/// size. Debounced by the same ScrubDebouncer; decodes proxies
/// when ready, else originals. Titles stay on the Slint overlay.
#[cfg(feature = "libav")]
pub(crate) fn update_preview_libav(window: &MainWindow, st: &mut AppState) {
    let sources = st.session.preview_sources_at(st.session.playhead_secs);
    if sources.is_empty() {
        st.shown_libav_frame = None;
        st.still_pending = None;
        window.set_has_preview(false);
        window.set_preview_label(i18n::tr(st.lang, Key::NoClipAtPlayhead).into());
        return;
    }
    // Key covers playhead, layer set, opacities and canvas size
    // so opacity edits and canvas changes repaint.
    let (canvas_w, canvas_h, _) = st.session.canvas();
    let mut key: u64 = (st.session.playhead_secs * 1000.0) as u64 ^ 0x9e3779b97f4a7c15;
    key = key
        .wrapping_mul(1099511628211)
        .wrapping_add(canvas_w as u64)
        .wrapping_add((canvas_h as u64) << 32);
    for source in &sources {
        let evaluated = source.clip.evaluated_at(st.session.playhead_secs);
        key = key
            .wrapping_mul(1099511628211)
            .wrapping_add(source.clip_id)
            .wrapping_add((source.source_time_secs * 1000.0) as u64)
            .wrapping_add(evaluated.opacity.to_bits())
            .wrapping_add(evaluated.scale.to_bits())
            .wrapping_add(source.transition_weight.to_bits())
            .wrapping_add(source.clip.p1.effects.len() as u64);
        for effect in &source.clip.p1.effects {
            key = key
                .wrapping_mul(1099511628211)
                .wrapping_add(effect.value.to_bits())
                .wrapping_add(effect.enabled as u64);
            // Full parameter state: grade sliders, curve
            // points and LUT path all repaint the still.
            for param in effect.all_params() {
                key = key
                    .wrapping_mul(1099511628211)
                    .wrapping_add(param.to_bits());
            }
            if let Some(curve) = &effect.curve {
                for channel in 0..4 {
                    for (x, y) in curve.channel(channel) {
                        key = key
                            .wrapping_mul(1099511628211)
                            .wrapping_add(x.to_bits())
                            .wrapping_add(y.to_bits());
                    }
                }
            }
            if let Some(path) = &effect.lut_path {
                for byte in path.bytes() {
                    key = key.wrapping_mul(1099511628211).wrapping_add(byte as u64);
                }
            }
        }
    }
    if st.shown_libav_frame == Some(key) {
        return;
    }
    st.shown_libav_frame = Some(key);
    let frame_key = FrameKey::new(sources[0].media_id, sources[0].source_time_secs);
    let effective = st.proxies.effective_path(&sources[0].path);
    match st.debouncer.request(frame_key, Instant::now()) {
        Some(_) => request_stills_libav(st),
        None => st
            .pending_frames
            .push(MonitorKind::Program, (frame_key, effective)),
    }
}

/// Queue frame-exact stills for every layer at the playhead
/// (topmost MAX_LANES layers when more are active). Each request
/// bumps the generation; `poll_still_events` composites only
/// the latest generation once all layers arrived.
#[cfg(feature = "libav")]
pub(crate) fn request_stills_libav(st: &mut AppState) {
    let mut sources = st.session.preview_sources_at(st.session.playhead_secs);
    if sources.is_empty() {
        return;
    }
    // Bottom-to-top list; keep the topmost layers.
    let max = strandcut_app::player::MAX_LANES;
    if sources.len() > max {
        sources.drain(..sources.len() - max);
    }
    st.still_generation += 1;
    let generation = st.still_generation;
    let (canvas_w, canvas_h, _) = st.session.canvas();
    let canvas = strandcut_media::compose::preview_canvas_dimensions(canvas_w, canvas_h);
    for (i, source) in sources.iter().enumerate() {
        let effective = st.proxies.effective_path(&source.path);
        st.still_threads[i % st.still_threads.len()].request_still(
            generation,
            source.clip_id,
            source.media_id,
            effective,
            source.source_time_secs,
        );
    }
    st.still_pending = Some(StillPending {
        generation,
        remaining: sources.len(),
        sources,
        frames: std::collections::HashMap::new(),
        canvas,
        time_secs: st.session.playhead_secs,
    });
}

#[cfg(feature = "libav")]
pub(crate) fn show_rgba_frame(window: &MainWindow, frame: &RgbaFrame) {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &frame.data,
        frame.width,
        frame.height,
    );
    window.set_preview_image(slint::Image::from_rgba8(buffer));
    window.set_has_preview(true);
}

/// libav playback tick: player decodes frames/audio, audio clock
/// (or wall clock without a device) drives the playhead.
#[cfg(feature = "libav")]
pub(crate) fn tick_player(window: &MainWindow, st: &mut AppState, now: Instant) {
    let player = st.player.as_mut().unwrap();
    match player.tick(now) {
        Ok((position, frame, ended)) => {
            st.session.playhead_secs = position;
            if let Some(frame) = frame {
                show_rgba_frame(window, &frame);
                note_program_frame(st, frame);
            }
            if let Some(message) = st
                .player
                .as_mut()
                .and_then(|player| player.take_effect_error())
            {
                set_status(window, i18n::localize_error(st.lang, &message));
            }
            follow_playhead(window, st);
            if ended {
                st.playing = false;
                window.set_playing(false);
                update_preview_libav(window, st);
            }
        }
        Err(message) => {
            st.playing = false;
            window.set_playing(false);
            // Diagnosability (batch 1): a fatal decode error must be
            // visible ON the monitor, not only in the status line.
            let text = i18n::localize_error(st.lang, &message);
            window.set_has_preview(false);
            window.set_preview_label(text.clone().into());
            set_status(window, text);
        }
    }
}

#[cfg_attr(feature = "libav", allow(dead_code))]
pub(crate) fn extract_and_show(
    window: &MainWindow,
    st: &mut AppState,
    key: FrameKey,
    source: &Path,
) {
    match st.frame_cache.get_or_extract(key, source) {
        Ok(path) => show_frame(window, st, key, &path),
        Err(message) => {
            let message = i18n::localize_error(st.lang, &message);
            window.set_has_preview(false);
            window.set_preview_label(message.clone().into());
            set_status(window, i18n::localize_error(st.lang, &message));
        }
    }
}

#[cfg_attr(feature = "libav", allow(dead_code))]
pub(crate) fn show_frame(window: &MainWindow, st: &mut AppState, key: FrameKey, path: &Path) {
    match slint::Image::load_from_path(path) {
        Ok(image) => {
            window.set_preview_image(image);
            window.set_has_preview(true);
            st.shown_frame = Some(key);
        }
        Err(e) => {
            window.set_has_preview(false);
            window.set_preview_label(
                i18n::trf(st.lang, Key::PreviewLoadFailed, &[&e.to_string()]).into(),
            );
        }
    }
}
