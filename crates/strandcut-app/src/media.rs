//! Split from main.rs (engineering batch A): media domain.
use super::*;

/// Ask the proxy manager for proxies for every high-resolution
/// media item (non-blocking; generation runs on its worker).
/// Called on import/open/recover and when proxies are toggled on.
pub(crate) fn request_proxies(st: &mut AppState) {
    for (_, path, width, height) in st.session.media_items() {
        if let (Some(width), Some(height)) = (width, height) {
            let (bitrate_bps, fps) = heavy_proxy_hints(&path);
            st.proxies
                .request_with_hints(&path, width, height, bitrate_bps, fps);
        }
    }
}

/// Probe bitrate (bps from file size / duration) and frame rate so
/// high-bitrate full-HD camera footage (e.g. 50 Mbps 1080p50 MOV)
/// gets a proxy too, not only >1920px sources.
fn heavy_proxy_hints(path: &Path) -> (Option<u64>, Option<f64>) {
    let Ok(info) = strandcut_media::probe_file(path) else {
        return (None, None);
    };
    let duration = info.duration_secs.filter(|d| *d > 0.0);
    let bitrate_bps = duration.and_then(|duration| {
        std::fs::metadata(path)
            .ok()
            .map(|meta| ((meta.len() as f64 * 8.0) / duration) as u64)
    });
    (bitrate_bps, info.fps)
}

/// One-line proxy summary; also the transition-detection key.
pub(crate) fn proxy_summary(st: &AppState) -> String {
    if !st.proxies.is_enabled() {
        return "proxies off".to_string();
    }
    let (mut generating, mut ready, mut failed) = (0, 0, 0);
    for (_, state) in st.proxies.states_snapshot() {
        match state {
            ProxyState::Generating => generating += 1,
            ProxyState::Ready(_) => ready += 1,
            ProxyState::Failed(_) => failed += 1,
            ProxyState::NotNeeded | ProxyState::Disabled => {}
        }
    }
    format!("generating={generating} ready={ready} failed={failed}")
}

/// On proxy transitions: refresh clip badges, tell the user, and
/// if a proxy just became ready, re-decode the preview still
/// from it (seamless switch; playback picks proxies up on the
/// next Play press, export always uses originals).
pub(crate) fn poll_proxies(window: &MainWindow, st: &mut AppState) {
    let summary = proxy_summary(st);
    if summary == st.proxy_summary {
        return;
    }
    let had_generating =
        st.proxy_summary.contains("generating=") && !st.proxy_summary.contains("generating=0");
    st.proxy_summary = summary.clone();
    window.set_proxy_label(
        i18n::tr(
            st.lang,
            if st.proxies.is_enabled() {
                Key::ProxyOn
            } else {
                Key::ProxyOff
            },
        )
        .into(),
    );
    refresh(window, st);
    if had_generating && summary.contains("generating=0") {
        if summary.contains("failed=0") {
            set_status(window, i18n::tr(st.lang, Key::ProxiesReady));
        } else {
            set_status(window, i18n::tr(st.lang, Key::ProxiesSomeFailed));
        }
        if !st.playing {
            st.shown_frame = None;
            st.frame_cache.clear();
            #[cfg(feature = "libav")]
            {
                st.shown_libav_frame = None;
            }
            update_preview(window, st);
        }
    }
}

/// Scrub-still results: only the latest requested generation
/// paints; older decodes finishing late are discarded.
#[cfg(feature = "libav")]
pub(crate) fn poll_still_events(window: &MainWindow, st: &mut AppState) {
    let mut events = Vec::new();
    for thread in &st.still_threads {
        while let Some(event) = thread.try_recv_event() {
            events.push(event);
        }
    }
    for event in events {
        match event {
            DecodeEvent::StillFrame {
                generation,
                clip_id,
                frame,
                ..
            } => {
                let Some(pending) = &mut st.still_pending else {
                    continue;
                };
                if pending.generation != generation
                    || !pending.sources.iter().any(|s| s.clip_id == clip_id)
                {
                    continue; // stale scrub position
                }
                if let Some(frame) = frame {
                    pending.frames.insert(clip_id, frame);
                }
                pending.remaining = pending.remaining.saturating_sub(1);
                if pending.remaining == 0 {
                    let pending = st.still_pending.take().unwrap();
                    // Sources are already bottom-to-top; apply
                    // effects + evaluated keyframe properties +
                    // transition weights, as in playback/export.
                    let mut owned: Vec<RgbaFrame> = Vec::new();
                    let mut specs: Vec<(strandcut_core::EvaluatedProps, f64)> = Vec::new();
                    for source in &pending.sources {
                        let Some(frame) = pending.frames.get(&source.clip_id) else {
                            continue;
                        };
                        // Effect errors (e.g. missing .cube
                        // LUT) surface in the status bar; the
                        // layer still shows un-effected rather
                        // than blanking or silently passing.
                        let effected = match strandcut_media::compose::apply_effects(
                            frame,
                            &source.clip.p1.effects,
                        ) {
                            Ok(effected) => effected.into_owned(),
                            Err(message) => {
                                set_status(window, i18n::localize_error(st.lang, &message));
                                frame.clone()
                            }
                        };
                        owned.push(effected);
                        specs.push((
                            source.clip.evaluated_at(pending.time_secs),
                            source.transition_weight,
                        ));
                    }
                    let layers: Vec<strandcut_media::compose::Layer<'_>> = owned
                        .iter()
                        .zip(&specs)
                        .map(
                            |(frame, (evaluated, weight))| strandcut_media::compose::Layer {
                                frame,
                                opacity: evaluated.opacity * weight,
                                scale: evaluated.scale,
                                offset_x: evaluated.offset_x,
                                offset_y: evaluated.offset_y,
                            },
                        )
                        .collect();
                    let canvas = strandcut_media::compose::composite(
                        pending.canvas.0,
                        pending.canvas.1,
                        &layers,
                    );
                    show_rgba_frame(window, &canvas);
                    note_program_frame(st, canvas);
                }
            }
            DecodeEvent::Error {
                generation,
                message,
            } => {
                if let Some(pending) = &mut st.still_pending {
                    if pending.generation == generation {
                        // One layer failed: composite the rest
                        // rather than blanking the preview.
                        pending.remaining = pending.remaining.saturating_sub(1);
                        set_status(window, i18n::localize_error(st.lang, &message));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Clamp the scroll offset to the content (see geometry).
pub(crate) fn clamp_scroll(st: &mut AppState) {
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    st.scroll_offset_secs =
        geometry::clamp_scroll_offset(st.scroll_offset_secs, st.session.duration_secs(), viewport);
}

/// During playback, page the viewport so the playhead stays
/// visible (follow mode). Full refresh only when the offset
/// actually changes; otherwise just the playhead moves.
pub(crate) fn follow_playhead(window: &MainWindow, st: &mut AppState) {
    if st.follow_playhead {
        let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
        let new_offset = geometry::follow_scroll_offset(
            st.scroll_offset_secs,
            st.session.playhead_secs,
            viewport,
        );
        if (new_offset - st.scroll_offset_secs).abs() > 1e-9 {
            st.scroll_offset_secs = new_offset;
            clamp_scroll(st);
            refresh(window, st);
            return;
        }
    }
    refresh_playhead(window, st);
}

pub(crate) fn stop_playback(window: &MainWindow, st: &mut AppState) {
    #[cfg(feature = "libav")]
    if st.playing {
        if let Some(player) = &mut st.player {
            player.pause(Instant::now());
        }
    }
    st.shuttle.set_rate(0.0);
    if st.playing {
        st.playing = false;
        window.set_playing(false);
    }
}

/// Start normal 1x forward playback from the playhead (Space
/// and L-from-stop share this): libav decodes through the
/// player with audio; the default build advances the playhead
/// with subprocess frame extraction and no audio. Returns
/// false (status already set) when nothing can play.
pub(crate) fn start_normal_playback(window: &MainWindow, st: &mut AppState) -> bool {
    if st.session.duration_secs() <= 0.0 {
        set_status(window, i18n::tr(st.lang, Key::NothingToPlay));
        return false;
    }
    if st.session.playhead_secs >= st.session.duration_secs() {
        st.session.playhead_secs = 0.0;
    }
    st.follow_playhead = true;
    #[cfg(feature = "libav")]
    {
        // Playback decodes proxies when ready (export always
        // uses originals).
        let segments: Vec<_> = st
            .session
            .playback_segments()
            .into_iter()
            .map(|mut segment| {
                segment.path = st.proxies.effective_path(&segment.path);
                segment
            })
            .collect();
        if segments.is_empty() {
            set_status(window, i18n::tr(st.lang, Key::NothingPlayable));
            return false;
        }
        let (canvas_w, canvas_h, _) = st.session.canvas();
        let mut player = Player::with_gate(
            segments,
            st.session.duration_secs(),
            canvas_w,
            canvas_h,
            st.timeline_media.gate(),
        );
        if let Some(error) = &player.audio_error {
            set_status(
                window,
                i18n::trf(
                    st.lang,
                    Key::PlayingNoAudio,
                    &[&i18n::localize_error(st.lang, error)],
                ),
            );
        }
        if let Err(message) = player.play_from(st.session.playhead_secs, Instant::now()) {
            set_status(window, i18n::localize_error(st.lang, &message));
            return false;
        }
        st.player = Some(player);
    }
    // Diagnosability (batch 1): the default build never has audio
    // (player module is libav-gated); say so at playback start
    // instead of failing silently.
    #[cfg(not(feature = "libav"))]
    set_status(window, i18n::tr(st.lang, Key::DefaultBuildNoAudio));
    st.playing = true;
    st.shuttle.set_rate(1.0);
    st.last_tick = Instant::now();
    window.set_playing(true);
    refresh_playhead(window, st);
    true
}

/// J/K/L press (study #5). L: 1x (player, audio) -> 2x -> 4x;
/// J: -1x -> -2x -> -4x; K: stop. Rates other than 1x run by
/// frame extraction with audio muted, stated in the status
/// line; the player is dropped so no stale audio plays.
pub(crate) fn shuttle_press(window: &MainWindow, st: &mut AppState, key: char) {
    let rate = match key {
        'j' => st.shuttle.press_j(),
        'l' => st.shuttle.press_l(),
        _ => st.shuttle.press_k(),
    };
    if rate == 0.0 {
        stop_playback(window, st);
        set_status(window, i18n::tr(st.lang, Key::ShuttleStopped));
        update_preview(window, st);
        return;
    }
    if st.session.duration_secs() <= 0.0 {
        st.shuttle.set_rate(0.0);
        set_status(window, i18n::tr(st.lang, Key::NothingToPlay));
        return;
    }
    if rate == 1.0 {
        if !start_normal_playback(window, st) {
            st.shuttle.set_rate(0.0);
        }
        return;
    }
    // Extraction rate: stop the player (audio muted by
    // construction) and let the tick drive the playhead.
    #[cfg(feature = "libav")]
    {
        st.player = None;
    }
    if rate > 0.0 && st.session.playhead_secs >= st.session.duration_secs() {
        st.session.playhead_secs = 0.0;
    }
    st.follow_playhead = true;
    st.playing = true;
    st.last_tick = Instant::now();
    window.set_playing(true);
    refresh_playhead(window, st);
    let label = if rate.fract() == 0.0 {
        format!("{rate:.0}")
    } else {
        format!("{rate}")
    };
    set_status(window, i18n::trf(st.lang, Key::ShuttleRate, &[&label]));
}

/// Source fingerprint with a (len, mtime) validated cache, so
/// refresh does not canonicalize/stat-hash every media file on
/// every frame. A replaced file changes len/mtime and
/// re-fingerprints (cache invalidation for thumbs/peaks).
pub(crate) fn fingerprint_cached(
    cache: &mut std::collections::HashMap<PathBuf, (u64, u64, SourceFingerprint)>,
    path: &Path,
) -> Option<SourceFingerprint> {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime_nanos = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    if let Some((len, mtime, fingerprint)) = cache.get(path) {
        if *len == metadata.len() && *mtime == mtime_nanos {
            return Some(*fingerprint);
        }
    }
    let fingerprint = SourceFingerprint::of_file(path).ok()?;
    cache.insert(
        path.to_path_buf(),
        (metadata.len(), mtime_nanos, fingerprint),
    );
    Some(fingerprint)
}

/// Thumbnail/waveform worker results: cache them and refresh
/// the strip/bands. Failures are explicit (status line, once
/// per source) and the slot/band stays placeholder/absent —
/// never a fake image or flat line presented as data.
pub(crate) fn poll_timeline_media(window: &MainWindow, st: &mut AppState) {
    let mut changed = false;
    while let Some(event) = st.timeline_media.poll_event() {
        changed = true;
        match event {
            TimelineMediaEvent::ThumbReady { key, path } => {
                st.thumb_failed.remove(&key);
                st.thumb_paths.insert(key, path);
            }
            TimelineMediaEvent::ThumbFailed { key, message } => {
                st.thumb_failed.insert(key);
                // Cover failures keep the placeholder card
                // without an error (missing media is expected
                // for stale entries); timeline thumbs report.
                if key.width_px != COVER_WIDTH_PX
                    && st.timeline_media_notified.insert(key.fingerprint)
                {
                    set_status(
                        window,
                        i18n::trf(
                            st.lang,
                            Key::TimelineMediaUnavailable,
                            &[&i18n::localize_error(st.lang, &message)],
                        ),
                    );
                }
            }
            TimelineMediaEvent::PeaksReady {
                fingerprint, data, ..
            } => {
                st.peaks_failed.remove(&fingerprint);
                let bytes = data.byte_len();
                st.peaks_cache.insert(fingerprint, data, bytes);
            }
            TimelineMediaEvent::PeaksFailed {
                fingerprint,
                message,
                ..
            } => {
                st.peaks_failed.insert(fingerprint);
                if st.timeline_media_notified.insert(fingerprint) {
                    set_status(
                        window,
                        i18n::trf(
                            st.lang,
                            Key::TimelineMediaUnavailable,
                            &[&i18n::localize_error(st.lang, &message)],
                        ),
                    );
                }
            }
        }
    }
    if changed {
        refresh(window, st);
    }
}
