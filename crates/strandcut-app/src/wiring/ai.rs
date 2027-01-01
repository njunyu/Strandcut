//! Callback wiring: ai domain.
use super::*;

/// Wire the ai callbacks.
pub(crate) fn wire_ai(window: &MainWindow, state: &Shared) {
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
    on!(
        on_open_ai_captions,
        |window: &MainWindow, st: &mut AppState| {
            // Preselect clip scope when a media clip is selected.
            let scope = match st.session.selected_clip() {
                Some((_, clip)) if clip.kind == ClipKind::Video || clip.kind == ClipKind::Audio => {
                    1
                }
                _ => 0,
            };
            window.set_ai_scope_index(scope);
            window.set_ai_model_index(st.caption_model_index as i32);
            window.set_ai_progress("".into());
            refresh_ai_panel(window, st);
            window.set_ai_panel_visible(true);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_ai_settings_changed(move |model, language, scope| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let model = model.clamp(0, 3);
            if model as usize != st.caption_model_index {
                st.caption_model_index = model as usize;
                let _ = i18n::save_pref(
                    "caption_model",
                    strandcut_app::settings::caption_model_id(st.caption_model_index),
                );
                refresh_model_cards(&window, &st);
            }
            window.set_ai_model_index(model);
            window.set_ai_language_index(language.clamp(0, 2));
            window.set_ai_scope_index(scope.clamp(0, 1));
            refresh_ai_panel(&window, &st);
        });
    }

    on!(on_ai_cancel, |window: &MainWindow, st: &mut AppState| {
        st.ai_cancel.store(true, Ordering::SeqCst);
        let _ = window;
    });

    on!(
        on_ai_open_model_settings,
        |window: &MainWindow, st: &mut AppState| {
            let category = strandcut_app::settings::model_settings_category(
                strandcut_app::settings::MODEL_CATEGORY_TRANSCRIBER,
            );
            open_model_settings(window, st, category);
        }
    );

    on!(on_ai_start, |window: &MainWindow, st: &mut AppState| {
        if st.ai_events.is_some() {
            return;
        }
        let model_index = window.get_ai_model_index().clamp(0, 3) as usize;
        let model = strandcut_ai::SPEECH_MODELS[model_index];
        let language = match window.get_ai_language_index() {
            1 => strandcut_ai::CaptionLanguage::Zh,
            2 => strandcut_ai::CaptionLanguage::En,
            _ => strandcut_ai::CaptionLanguage::Auto,
        };
        let scope = if window.get_ai_scope_index() == 1 {
            match st.session.selected_clip() {
                Some((_, clip)) if clip.kind == ClipKind::Video || clip.kind == ClipKind::Audio => {
                    strandcut_ai::CaptionScope::Clip(clip.id)
                }
                _ => {
                    set_status(window, i18n::tr(st.lang, Key::AiNoClipSelected));
                    return;
                }
            }
        } else {
            strandcut_ai::CaptionScope::Timeline
        };
        let Some(models_dir) = strandcut_ai::models_dir() else {
            set_status(window, i18n::tr(st.lang, Key::AiEngineMissing));
            return;
        };
        let project = st.session.project_clone();
        let timeline = match project.active_timeline() {
            Ok(timeline) => timeline.clone(),
            Err(message) => {
                set_status(window, message.to_string());
                return;
            }
        };
        let media_base = st.session.media_base();
        let lang = st.lang;
        st.ai_cancel.store(false, Ordering::SeqCst);
        let cancel = st.ai_cancel.clone();
        let (sender, receiver) = std::sync::mpsc::channel::<AiEvent>();
        st.ai_events = Some(receiver);
        window.set_ai_busy(true);
        // Download (after the panel's explicit confirmation
        // click) + recognition on a worker thread; progress
        // and the final cues come back through the channel.
        std::thread::spawn(move || {
            let send_progress = |message: String| {
                let _ = sender.send(AiEvent::Progress(message));
            };
            let result = (|| -> Result<Vec<SubtitleCue>, String> {
                let model_path = match strandcut_ai::model_status(&models_dir, &model) {
                    strandcut_ai::ModelStatus::Ready => {
                        strandcut_ai::model_path(&models_dir, &model)
                    }
                    _ => strandcut_ai::download_model(&models_dir, &model, &cancel, |phase| {
                        match phase {
                            strandcut_ai::DownloadPhase::Downloading { received, total } => {
                                let pct = (received * 100).checked_div(total).unwrap_or(0);
                                send_progress(i18n::trf(
                                    lang,
                                    Key::AiDownloading,
                                    &[&pct.to_string()],
                                ));
                            }
                            strandcut_ai::DownloadPhase::Verifying => {
                                send_progress(i18n::tr(lang, Key::AiVerifying).to_string());
                            }
                        }
                    })?,
                };
                strandcut_ai::generate_captions(
                    &strandcut_ai::CaptionRequest {
                        project: &project,
                        timeline: &timeline,
                        scope,
                        media_base: &media_base,
                        model_path: &model_path,
                        language,
                    },
                    &cancel,
                    &mut |phase, pct| {
                        let message = match phase {
                            "extract" => i18n::tr(lang, Key::AiExtracting).to_string(),
                            _ => i18n::trf(lang, Key::AiRecognizing, &[&pct.to_string()]),
                        };
                        send_progress(message);
                    },
                )
            })();
            let _ = sender.send(AiEvent::Done(result));
        });
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_ai_tool(move |tool| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            window.set_ai_tool_index(tool.clamp(0, 5));
            window.set_ai_tool_progress("".into());
            if tool == 0 {
                // Prefill from the selected subtitle/title; place
                // at its start, else at the playhead.
                if let Some(text) = st.session.selected_clip_text() {
                    window.set_ai_tool_text(text.into());
                }
            }
            refresh_ai_tool_panel(&window, &st);
            window.set_ai_tool_panel_visible(true);
            let _ = &mut st;
        });
    }

    on!(
        on_ai_tool_cancel,
        |window: &MainWindow, st: &mut AppState| {
            st.ai_cancel.store(true, Ordering::SeqCst);
            let _ = window;
        }
    );

    on!(
        on_ai_tool_open_model_settings,
        |window: &MainWindow, st: &mut AppState| {
            // Stabilize has no model and shows no jump;
            // guard anyway so a stale click cannot land
            // on an unrelated category.
            if let Some(category) =
                strandcut_app::settings::ai_tool_settings_category(window.get_ai_tool_index())
            {
                open_model_settings(window, st, category);
            }
        }
    );

    on!(
        on_ai_separate_tier_changed,
        |window: &MainWindow, st: &mut AppState| {
            refresh_ai_tool_panel(window, st);
        }
    );

    on!(
        on_ai_tool_start,
        |window: &MainWindow, st: &mut AppState| {
            if st.ai_tool_events.is_some() || st.ai_events.is_some() {
                return;
            }
            let tool = window.get_ai_tool_index().clamp(0, 5);
            let model = ai_tool_model(window, tool);
            let separate_tier = separate_tier(window);
            let separate_mute = window.get_ai_separate_mute();
            let Some(models_dir) = strandcut_ai::models_dir() else {
                set_status(window, i18n::tr(st.lang, Key::AiSherpaMissing));
                return;
            };
            // Capture everything the worker needs up front.
            let text = window.get_ai_tool_text().to_string();
            let voice = strandcut_ai::TTS_VOICES[window.get_ai_voice_index().clamp(0, 4) as usize];
            let speed = f64::from(window.get_ai_speed());
            let strength = f64::from(window.get_ai_strength());
            let quality = match window.get_ai_quality_index() {
                0 => strandcut_ai::MatteQuality::Fast,
                2 => strandcut_ai::MatteQuality::Quality,
                _ => strandcut_ai::MatteQuality::Balanced,
            };
            let upscale_scale = if window.get_ai_upscale_index() == 1 {
                strandcut_ai::UpscaleScale::X4
            } else {
                strandcut_ai::UpscaleScale::X2
            };
            let stabilize_params = strandcut_ai::StabilizeParams {
                strength: f64::from(window.get_ai_stabilize_strength()),
                mode: if window.get_ai_stabilize_mode_index() == 1 {
                    strandcut_ai::StabilizeMode::BlackBorder
                } else {
                    strandcut_ai::StabilizeMode::Crop
                },
            };
            let generated_dir = st.session.generated_media_dir();
            let playhead = st.session.playhead_secs;
            let fps = st.session.fps();
            let selected = st.session.selected_media_info();
            let selected_start = st.session.selected_clip().map(|(_, clip)| clip.start_secs);
            if tool == 0 && text.trim().is_empty() {
                set_status(window, i18n::tr(st.lang, Key::AiTtsEmptyText));
                return;
            }
            if tool != 0 && selected.is_none() {
                set_status(window, i18n::tr(st.lang, Key::AiSelectMediaClip));
                return;
            }
            let lang = st.lang;
            st.ai_cancel.store(false, Ordering::SeqCst);
            let cancel = st.ai_cancel.clone();
            let (sender, receiver) = std::sync::mpsc::channel::<AiToolEvent>();
            st.ai_tool_events = Some(receiver);
            window.set_ai_tool_busy(true);
            std::thread::spawn(move || {
                let send_progress = |message: String| {
                    let _ = sender.send(AiToolEvent::Progress(message));
                };
                let result = (|| -> Result<AiToolOutcome, String> {
                    // Download after the panel's explicit confirm
                    // click; already-ready files are skipped.
                    if let Some(model) = model.filter(|model| {
                        strandcut_ai::ai_model_status(&models_dir, model)
                            != strandcut_ai::ModelStatus::Ready
                    }) {
                        strandcut_ai::download_ai_model(&models_dir, model, &cancel, |phase| {
                            match phase {
                                strandcut_ai::DownloadPhase::Downloading { received, total } => {
                                    let pct = (received * 100).checked_div(total).unwrap_or(0);
                                    send_progress(i18n::trf(
                                        lang,
                                        Key::AiDownloading,
                                        &[&pct.to_string()],
                                    ));
                                }
                                strandcut_ai::DownloadPhase::Verifying => {
                                    send_progress(i18n::tr(lang, Key::AiVerifying).to_string());
                                }
                            }
                        })?;
                    }
                    std::fs::create_dir_all(&generated_dir)
                        .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
                    match tool {
                        0 => {
                            let out = generated_file(&generated_dir, "voiceover", "wav");
                            let duration = strandcut_ai::synthesize_tts(
                                &models_dir,
                                text.trim(),
                                voice.sid,
                                speed,
                                &out,
                                &cancel,
                                |message| {
                                    send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                },
                            )?;
                            Ok(AiToolOutcome::Voiceover {
                                path: out,
                                at_secs: selected_start.unwrap_or(playhead),
                                duration_secs: duration,
                            })
                        }
                        1 => {
                            let (clip, source) = selected.expect("checked above");
                            let stem = source
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "clip".to_string());
                            let raw = generated_file(&generated_dir, "denoise-in", "wav");
                            let clean = generated_file(&generated_dir, "denoise-out", "wav");
                            // Full-source audio at the model's 48 kHz;
                            // placement/speed stay valid after replace.
                            run_ffmpeg(
                                &[
                                    os("-v"),
                                    os("error"),
                                    os("-y"),
                                    os("-i"),
                                    osp(&source),
                                    os("-vn"),
                                    os("-ac"),
                                    os("1"),
                                    os("-ar"),
                                    os("48000"),
                                    osp(&raw),
                                ],
                                &cancel,
                            )
                            .map_err(|e| format!("no usable audio in {}: {e}", source.display()))?;
                            strandcut_ai::denoise_wav(
                                &models_dir,
                                &raw,
                                &clean,
                                strength,
                                &cancel,
                                |message| {
                                    send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                },
                            )?;
                            let _ = std::fs::remove_file(&raw);
                            if clip.kind == ClipKind::Video {
                                // Mux denoised audio back, video stream
                                // copied untouched.
                                let out = generated_file(
                                    &generated_dir,
                                    &format!("{stem}-denoised"),
                                    "mp4",
                                );
                                run_ffmpeg(
                                    &[
                                        os("-v"),
                                        os("error"),
                                        os("-y"),
                                        os("-i"),
                                        osp(&source),
                                        os("-i"),
                                        osp(&clean),
                                        os("-map"),
                                        os("0:v:0"),
                                        os("-map"),
                                        os("1:a:0"),
                                        os("-c:v"),
                                        os("copy"),
                                        os("-c:a"),
                                        os("aac"),
                                        os("-shortest"),
                                        osp(&out),
                                    ],
                                    &cancel,
                                )?;
                                let _ = std::fs::remove_file(&clean);
                                Ok(AiToolOutcome::ReplaceSource {
                                    path: out,
                                    reset_source_in: false,
                                    tool,
                                })
                            } else {
                                let out = generated_file(
                                    &generated_dir,
                                    &format!("{stem}-denoised"),
                                    "wav",
                                );
                                std::fs::rename(&clean, &out)
                                    .map_err(|e| format!("cannot move denoised audio: {e}"))?;
                                Ok(AiToolOutcome::ReplaceSource {
                                    path: out,
                                    reset_source_in: false,
                                    tool,
                                })
                            }
                        }
                        2 => {
                            let (clip, source) = selected.expect("checked above");
                            let stem = source
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "clip".to_string());
                            if clip.kind == ClipKind::Image {
                                let out =
                                    generated_file(&generated_dir, &format!("{stem}-matte"), "png");
                                strandcut_ai::matte_image_file(
                                    &models_dir,
                                    &source,
                                    &out,
                                    quality,
                                    &cancel,
                                    |message| {
                                        send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                    },
                                )?;
                                Ok(AiToolOutcome::ReplaceSource {
                                    path: out,
                                    reset_source_in: true,
                                    tool,
                                })
                            } else if clip.kind == ClipKind::Video {
                                let out = generated_file(
                                    &generated_dir,
                                    &format!("{stem}-matte"),
                                    "webm",
                                );
                                // Segment only (source span); speed/P1
                                // mapping is preserved by construction.
                                strandcut_ai::matte_video_segment(
                                    &models_dir,
                                    &source,
                                    &out,
                                    clip.source_in_secs,
                                    clip.source_span_secs(),
                                    fps,
                                    quality,
                                    &cancel,
                                    |message| {
                                        send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                    },
                                )?;
                                Ok(AiToolOutcome::ReplaceSource {
                                    path: out,
                                    reset_source_in: true,
                                    tool,
                                })
                            } else {
                                Err("background removal needs a video or image clip".to_string())
                            }
                        }
                        3 => {
                            let (clip, source) = selected.expect("checked above");
                            let stem = source
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "clip".to_string());
                            if clip.kind == ClipKind::Image {
                                let out = generated_file(
                                    &generated_dir,
                                    &format!("{stem}-upscale{}x", upscale_scale.factor()),
                                    "png",
                                );
                                strandcut_ai::upscale_image_file(
                                    &models_dir,
                                    &source,
                                    &out,
                                    upscale_scale,
                                    &cancel,
                                    |message| {
                                        send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                    },
                                )?;
                                Ok(AiToolOutcome::ReplaceSource {
                                    path: out,
                                    reset_source_in: true,
                                    tool,
                                })
                            } else if clip.kind == ClipKind::Video {
                                let out = generated_file(
                                    &generated_dir,
                                    &format!("{stem}-upscale{}x", upscale_scale.factor()),
                                    "mp4",
                                );
                                // Segment only (source span), like
                                // matte: speed/P1 mapping preserved.
                                strandcut_ai::upscale_video_segment(
                                    &models_dir,
                                    &source,
                                    &out,
                                    clip.source_in_secs,
                                    clip.source_span_secs(),
                                    fps,
                                    upscale_scale,
                                    &cancel,
                                    |message| {
                                        send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                    },
                                )?;
                                Ok(AiToolOutcome::ReplaceSource {
                                    path: out,
                                    reset_source_in: true,
                                    tool,
                                })
                            } else {
                                Err("upscale needs a video or image clip".to_string())
                            }
                        }
                        5 => {
                            let (clip, source) = selected.expect("checked above");
                            if clip.kind == ClipKind::Image {
                                return Err("separation needs a video or audio clip".to_string());
                            }
                            let stem = source
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "clip".to_string());
                            let raw = generated_file(&generated_dir, "separate-in", "wav");
                            let vocals =
                                generated_file(&generated_dir, &format!("{stem}-vocals"), "wav");
                            let accompaniment = generated_file(
                                &generated_dir,
                                &format!("{stem}-accompaniment"),
                                "wav",
                            );
                            // Clip source span at the models'
                            // 44.1 kHz stereo; stems inherit
                            // speed/volume at landing.
                            run_ffmpeg(
                                &[
                                    os("-v"),
                                    os("error"),
                                    os("-y"),
                                    os("-ss"),
                                    os(&format!("{:.6}", clip.source_in_secs)),
                                    os("-i"),
                                    osp(&source),
                                    os("-t"),
                                    os(&format!("{:.6}", clip.source_span_secs())),
                                    os("-vn"),
                                    os("-ac"),
                                    os("2"),
                                    os("-ar"),
                                    os("44100"),
                                    osp(&raw),
                                ],
                                &cancel,
                            )
                            .map_err(|e| format!("no usable audio in {}: {e}", source.display()))?;
                            let separated = strandcut_ai::separate_wav(
                                &models_dir,
                                separate_tier,
                                &raw,
                                &vocals,
                                &accompaniment,
                                &cancel,
                                |message| {
                                    send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                },
                            );
                            let _ = std::fs::remove_file(&raw);
                            separated?;
                            Ok(AiToolOutcome::Separated {
                                original_clip_id: clip.id,
                                vocals,
                                accompaniment,
                                mute_original: separate_mute,
                            })
                        }
                        _ => {
                            let (clip, source) = selected.expect("checked above");
                            if clip.kind != ClipKind::Video {
                                return Err("stabilization needs a video clip".to_string());
                            }
                            let stem = source
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "clip".to_string());
                            let out = generated_file(
                                &generated_dir,
                                &format!("{stem}-stabilized"),
                                "mp4",
                            );
                            strandcut_ai::stabilize_video_segment(
                                &source,
                                &out,
                                clip.source_in_secs,
                                clip.source_span_secs(),
                                fps,
                                stabilize_params,
                                &cancel,
                                |message| {
                                    send_progress(i18n::trf(lang, Key::AiWorking, &[&message]));
                                },
                            )?;
                            Ok(AiToolOutcome::ReplaceSource {
                                path: out,
                                reset_source_in: true,
                                tool,
                            })
                        }
                    }
                })();
                let _ = sender.send(AiToolEvent::Done(result));
            });
        }
    );

    on!(
        on_cancel_model_download,
        |_window: &MainWindow, st: &mut AppState| {
            st.ai_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    );
}
