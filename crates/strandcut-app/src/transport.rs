//! Split from main.rs (engineering batch A): transport domain.
use super::*;

/// libav player tick when a player exists; false in the
/// default build / before first play.
pub(crate) fn player_tick(window: &MainWindow, st: &mut AppState, now: Instant) -> bool {
    #[cfg(feature = "libav")]
    {
        if st.playing && st.player.is_some() {
            tick_player(window, st, now);
            return true;
        }
    }
    #[cfg(not(feature = "libav"))]
    {
        let _ = (window, st, now);
    }
    false
}

/// Meter display: real mixed-bus peaks from the libav
/// player while playing, decaying between blocks; no data
/// (default build, paused, no device) decays to "No signal".
pub(crate) fn update_meters(window: &MainWindow, st: &mut AppState) {
    #[cfg(feature = "libav")]
    let fresh = if st.playing {
        st.player.as_ref().and_then(|player| player.levels())
    } else {
        None
    };
    #[cfg(not(feature = "libav"))]
    let fresh: Option<(f32, f32)> = None;
    match fresh {
        Some((left, right)) => {
            st.meter_levels = (
                left.max(st.meter_levels.0 * 0.7),
                right.max(st.meter_levels.1 * 0.7),
            );
            st.meter_has_signal = true;
        }
        None => {
            st.meter_levels = (st.meter_levels.0 * 0.7, st.meter_levels.1 * 0.7);
            if st.meter_levels.0 < 0.001 && st.meter_levels.1 < 0.001 {
                st.meter_levels = (0.0, 0.0);
                st.meter_has_signal = false;
            }
        }
    }
    window.set_meter_left(st.meter_levels.0);
    window.set_meter_right(st.meter_levels.1);
    window.set_meter_has_signal(st.meter_has_signal);
    // Mixer strip levels: per-track contribution peaks from
    // the player, decaying like the bus meters.
    #[cfg(feature = "libav")]
    let track_fresh: std::collections::HashMap<usize, (f32, f32)> = if st.playing {
        st.player
            .as_ref()
            .map(|player| player.track_levels().clone())
            .unwrap_or_default()
    } else {
        std::collections::HashMap::new()
    };
    #[cfg(not(feature = "libav"))]
    let track_fresh: std::collections::HashMap<usize, (f32, f32)> =
        std::collections::HashMap::new();
    for (index, levels) in st.mixer_levels.iter_mut() {
        let fresh = track_fresh.get(index).copied().unwrap_or((0.0, 0.0));
        levels.0 = fresh.0.max(levels.0 * 0.7);
        levels.1 = fresh.1.max(levels.1 * 0.7);
    }
    for (index, fresh) in track_fresh {
        let entry = st.mixer_levels.entry(index).or_insert((0.0, 0.0));
        entry.0 = fresh.0.max(entry.0 * 0.7);
        entry.1 = fresh.1.max(entry.1 * 0.7);
    }
    st.mixer_levels
        .retain(|_, levels| levels.0 > 0.001 || levels.1 > 0.001);
    if st.layout.current == strandcut_app::layout::WS_AUDIO {
        refresh_mixer(window, st);
    }
    // Loudness readouts (BS.1770 simplified): real bus
    // measurement while playing with a device; "—" plus
    // the no-signal note otherwise, never invented numbers.
    #[cfg(feature = "libav")]
    let readings = st.player.as_ref().and_then(|player| player.loudness());
    #[cfg(not(feature = "libav"))]
    let readings: Option<strandcut_media::loudness::LoudnessReadings> = None;
    let fmt_lufs = |value: Option<f64>| match value {
        Some(value) => format!("{value:.1} LUFS"),
        None => "—".to_string(),
    };
    match readings {
        Some(readings) => {
            window.set_loudness_momentary(fmt_lufs(readings.momentary_lufs).into());
            window.set_loudness_integrated(fmt_lufs(readings.integrated_lufs).into());
            window.set_loudness_true_peak(
                match readings.true_peak_dbtp {
                    Some(value) => format!("{value:.1} dBTP"),
                    None => "—".to_string(),
                }
                .into(),
            );
            window.set_t_loudness_note(i18n::tr(st.lang, Key::LoudnessNote).into());
        }
        None => {
            window.set_loudness_momentary("—".into());
            window.set_loudness_integrated("—".into());
            window.set_loudness_true_peak("—".into());
            window.set_t_loudness_note(i18n::tr(st.lang, Key::LoudnessNoSignal).into());
        }
    }
}

pub(crate) fn tick(window: &MainWindow, state: &Shared) {
    let mut st = state.borrow_mut();
    // A manual update check keeps polling whichever page
    // is showing, so leaving Settings mid-check cannot
    // strand the result.
    poll_update_check(window, &mut st);
    // Win32's modal move/size loop owns the GUI thread during a
    // native window drag: skip the 50ms playback/refresh load so
    // dragging stays responsive and clicks are not queued behind it.
    if crate::ui_window::native_move_active() {
        return;
    }
    if st.page == 0 {
        // Home page: cover extractions stream in; no
        // playback/preview/autosave against the placeholder.
        // A model download started in settings keeps polling
        // so its busy state cannot stick.
        poll_timeline_media(window, &mut st);
        poll_model_download(window, &mut st);
        if !st.caption_tinted {
            st.caption_tinted = tint_window_caption(window);
        }
        return;
    }
    if st.page == 2 {
        // Settings page: playback is paused; background work
        // (model download, AI jobs, crash-journal autosave)
        // keeps polling so nothing sticks behind the page.
        // Automation connection count is live.
        if st.settings_category == 6 {
            refresh_mcp_ui(window, &st);
        }
        poll_model_download(window, &mut st);
        poll_ai(window, &mut st);
        poll_ai_tool(window, &mut st);
        let now = Instant::now();
        if let Err(message) = st.session.autosave_if_due(now) {
            set_status(
                window,
                i18n::trf(
                    st.lang,
                    Key::AutosaveFailed,
                    &[&i18n::localize_error(st.lang, &message)],
                ),
            );
        }
        match st.session.poll_autosave_result() {
            Some(Ok(_)) => set_status(window, i18n::tr(st.lang, Key::Autosaved)),
            Some(Err(message)) => set_status(
                window,
                i18n::trf(
                    st.lang,
                    Key::AutosaveFailed,
                    &[&i18n::localize_error(st.lang, &message)],
                ),
            ),
            None => {}
        }
        if !st.caption_tinted {
            st.caption_tinted = tint_window_caption(window);
        }
        return;
    }
    let now = Instant::now();
    let elapsed = now.duration_since(st.last_tick).as_secs_f64();
    st.last_tick = now;

    // Shuttle extraction rates (study #5): the playhead moves
    // at the shuttle rate and the preview follows by frame
    // extraction (libav still workers / ffmpeg subprocess),
    // reverse included. Audio is muted at these rates — the
    // status line says so when the rate is set. 1x forward
    // never takes this branch; it runs through the player.
    if st.playing && st.shuttle.is_extraction_rate() {
        let duration = st.session.duration_secs();
        let playhead = st.session.playhead_secs;
        let (position, hit_boundary) = st.shuttle.advance(playhead, elapsed, duration);
        st.session.playhead_secs = position;
        if hit_boundary {
            st.playing = false;
            window.set_playing(false);
        }
        follow_playhead(window, &mut st);
        update_preview(window, &mut st);
    } else if player_tick(window, &mut st, now) {
        // Player drove this tick.
    } else if st.playing {
        let duration = st.session.duration_secs();
        st.session.playhead_secs += elapsed;
        if st.session.playhead_secs >= duration {
            st.session.playhead_secs = duration;
            st.playing = false;
            window.set_playing(false);
        }
        follow_playhead(window, &mut st);
        update_preview(window, &mut st);
    } else {
        // Debounced monitor frames: Program (screen priority)
        // drains before Source (prefetch) when both slots
        // open in the same tick.
        let program_ready = st.debouncer.poll(now);
        let source_ready = st.source_debouncer.poll(now);
        if program_ready.is_some() || source_ready.is_some() {
            let mut deferred = Vec::new();
            while let Some((monitor, (key, path))) = st.pending_frames.pop() {
                let ready = match monitor {
                    MonitorKind::Program => program_ready == Some(key),
                    MonitorKind::Source => source_ready == Some(key),
                };
                if !ready {
                    deferred.push((monitor, (key, path)));
                    continue;
                }
                match monitor {
                    MonitorKind::Program => {
                        #[cfg(feature = "libav")]
                        {
                            let _ = &path;
                            request_stills_libav(&mut st);
                        }
                        #[cfg(not(feature = "libav"))]
                        extract_and_show(window, &mut st, key, &path);
                    }
                    MonitorKind::Source => {
                        let _ = (key, &path);
                    }
                }
            }
            for (monitor, request) in deferred {
                st.pending_frames.push(monitor, request);
            }
        }
    }

    // Source-monitor silent playback (#2): position advances
    // on the tick, frames follow through the same debounced
    // prefetch-priority path as source scrubbing.
    if st.session.source.playing {
        let _still_playing = st.session.advance_source_playback(elapsed);
        refresh_source_monitor(window, &st);
        update_source_preview(window, &mut st);
    }

    // Scrub-still results from the decode thread (libav).
    #[cfg(feature = "libav")]
    {
        poll_still_events(window, &mut st);
        poll_source_still_events(window, &mut st);
    }
    if st.playing {
        // Playback prefetch is foreground work: background
        // thumbnail/waveform jobs yield while it runs.
        st.timeline_media.gate().note_foreground(Priority::Prefetch);
    }
    // Proxy state transitions: badges + seamless preview switch.
    poll_proxies(window, &mut st);
    // Thumbnail/waveform arrivals: refresh the strip/bands.
    poll_timeline_media(window, &mut st);
    poll_ai(window, &mut st);
    poll_model_download(window, &mut st);
    poll_ai_tool(window, &mut st);
    update_meters(window, &mut st);
    poll_scopes(window, &mut st);
    if !st.caption_tinted {
        st.caption_tinted = tint_window_caption(window);
    }

    // Crash-journal autosave: queue after the quiet interval
    // (default ~1s, Settings), report worker completion.
    if let Err(message) = st.session.autosave_if_due(now) {
        set_status(
            window,
            i18n::trf(
                st.lang,
                Key::AutosaveFailed,
                &[&i18n::localize_error(st.lang, &message)],
            ),
        );
    }
    match st.session.poll_autosave_result() {
        Some(Ok(_)) => set_status(window, i18n::tr(st.lang, Key::Autosaved)),
        Some(Err(message)) => set_status(
            window,
            i18n::trf(
                st.lang,
                Key::AutosaveFailed,
                &[&i18n::localize_error(st.lang, &message)],
            ),
        ),
        None => {}
    }
}
