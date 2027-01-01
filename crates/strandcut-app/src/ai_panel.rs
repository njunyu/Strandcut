//! Split from main.rs (engineering batch A): ai_panel domain.
use super::*;

/// Engine-presence checks shared by the AI panels and the
/// settings model cards, so the two surfaces cannot drift:
/// whisper-cli for captions, sherpa-onnx binaries for
/// TTS/denoise, ONNX Runtime for matte/upscale.
pub(crate) fn caption_engine_missing() -> bool {
    strandcut_ai::find_whisper_cli().is_none()
}

pub(crate) fn ai_tool_engine_missing(tool: i32) -> bool {
    match tool {
        2 | 3 => strandcut_ai::find_onnxruntime().is_none(),
        1 => strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-denoiser").is_none(),
        5 => strandcut_ai::find_sherpa_binary(strandcut_ai::SEPARATION_BINARY).is_none(),
        _ => strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-tts").is_none(),
    }
}

/// Separation tier from the panel combo index.
pub(crate) fn separate_tier(window: &MainWindow) -> strandcut_ai::SeparationTier {
    if window.get_ai_separate_tier_index() == 1 {
        strandcut_ai::SeparationTier::Uvr
    } else {
        strandcut_ai::SeparationTier::Spleeter
    }
}

/// Refresh the auto-captions panel state line / start label
/// from the catalog + on-disk model status + engine presence.
pub(crate) fn refresh_ai_panel(window: &MainWindow, st: &AppState) {
    let index = window.get_ai_model_index().clamp(0, 3) as usize;
    let model = &strandcut_ai::SPEECH_MODELS[index];
    let status = strandcut_ai::models_dir()
        .map(|dir| strandcut_ai::model_status(&dir, model))
        .unwrap_or(strandcut_ai::ModelStatus::Missing);
    let ready = status == strandcut_ai::ModelStatus::Ready;
    window.set_ai_model_ready(ready);
    let mut state_text = match status {
        strandcut_ai::ModelStatus::Ready => {
            i18n::trf(st.lang, Key::AiModelReady, &[&model.size_label()])
        }
        strandcut_ai::ModelStatus::Missing => {
            i18n::trf(st.lang, Key::AiModelMissing, &[&model.size_label()])
        }
        strandcut_ai::ModelStatus::Corrupt { .. } => {
            i18n::tr(st.lang, Key::AiModelCorrupt).to_string()
        }
    };
    if caption_engine_missing() {
        state_text.push(' ');
        state_text.push_str(i18n::tr(st.lang, Key::AiEngineMissing));
    }
    window.set_ai_model_state(state_text.into());
    window.set_ai_start_label(
        i18n::tr(
            st.lang,
            if ready {
                Key::AiGenerate
            } else {
                Key::AiDownloadAndGenerate
            },
        )
        .into(),
    );
}

/// Poll the auto-captions worker (download/recognition run
/// off the UI thread; cues land as one undo step).
pub(crate) fn poll_ai(window: &MainWindow, st: &mut AppState) {
    let Some(receiver) = &st.ai_events else {
        return;
    };
    let mut done: Option<Result<Vec<SubtitleCue>, String>> = None;
    loop {
        match receiver.try_recv() {
            Ok(AiEvent::Progress(message)) => {
                window.set_ai_progress(message.clone().into());
                set_status(window, message);
            }
            Ok(AiEvent::Done(result)) => {
                done = Some(result);
                break;
            }
            Err(_) => break,
        }
    }
    let Some(result) = done else { return };
    st.ai_events = None;
    window.set_ai_busy(false);
    window.set_ai_progress("".into());
    match result {
        Ok(cues) => match st.session.import_subtitle_cues(&cues) {
            Ok((added, skipped)) => {
                after_edit(window, st);
                set_status(
                    window,
                    i18n::trf(
                        st.lang,
                        Key::AiDone,
                        &[&added.to_string(), &skipped.to_string()],
                    ),
                );
            }
            Err(message) => set_status(window, i18n::trf(st.lang, Key::AiFailed, &[&message])),
        },
        Err(message) => set_status(window, i18n::trf(st.lang, Key::AiFailed, &[&message])),
    }
    refresh_ai_panel(window, st);
}

/// Catalog model for an AI tool index (0 TTS, 1 denoise,
/// 2 matte, 3 upscale, 5 separate — tier-dependent).
/// Stabilize (4) needs no model — it runs FFmpeg's
/// vidstab filters.
pub(crate) fn ai_tool_model(
    window: &MainWindow,
    tool: i32,
) -> Option<&'static strandcut_ai::AiModel> {
    let id = match tool {
        0 => strandcut_ai::TTS_MODEL_ID,
        1 => strandcut_ai::DENOISE_MODEL_ID,
        2 => strandcut_ai::MATTE_MODEL_ID,
        3 => strandcut_ai::UPSCALE_MODEL_ID,
        5 => separate_tier(window).model_id(),
        _ => return None,
    };
    Some(strandcut_ai::ai_model(id).expect("catalog contains AI tool models"))
}

/// Refresh the AI-tools panel title / model state / start label.
pub(crate) fn refresh_ai_tool_panel(window: &MainWindow, st: &AppState) {
    let tool = window.get_ai_tool_index().clamp(0, 5);
    let title_key = match tool {
        1 => Key::AiDenoiseTitle,
        2 => Key::AiMatteTitle,
        3 => Key::AiUpscaleTitle,
        4 => Key::AiStabilizeTitle,
        5 => Key::AiSeparateTitle,
        _ => Key::AiTtsTitle,
    };
    window.set_ai_tool_title(i18n::tr(st.lang, title_key).into());
    // Stabilize has no downloadable model: the state line
    // reports vidstab availability instead, and the
    // settings-download jump stays hidden (tool index 4).
    let Some(model) = ai_tool_model(window, tool) else {
        window.set_ai_tool_model_ready(false);
        let available = strandcut_ai::vidstab_available();
        window.set_ai_tool_model_state(
            i18n::tr(
                st.lang,
                if available {
                    Key::AiVidstabReady
                } else {
                    Key::AiVidstabMissing
                },
            )
            .into(),
        );
        window.set_ai_tool_start_label(i18n::tr(st.lang, Key::AiRun).into());
        return;
    };
    let status = strandcut_ai::models_dir()
        .map(|dir| strandcut_ai::ai_model_status(&dir, model))
        .unwrap_or(strandcut_ai::ModelStatus::Missing);
    let ready = status == strandcut_ai::ModelStatus::Ready;
    window.set_ai_tool_model_ready(ready);
    let mut state_text = match status {
        strandcut_ai::ModelStatus::Ready => {
            i18n::trf(st.lang, Key::AiToolModelReady, &[&model.size_label()])
        }
        strandcut_ai::ModelStatus::Missing => {
            i18n::trf(st.lang, Key::AiToolModelMissing, &[&model.size_label()])
        }
        strandcut_ai::ModelStatus::Corrupt { .. } => {
            i18n::tr(st.lang, Key::AiModelCorrupt).to_string()
        }
    };
    let engine_missing = ai_tool_engine_missing(tool);
    if engine_missing {
        state_text.push(' ');
        state_text.push_str(i18n::tr(
            st.lang,
            if tool == 2 || tool == 3 {
                Key::AiOrtMissing
            } else {
                Key::AiSherpaMissing
            },
        ));
    }
    window.set_ai_tool_model_state(state_text.into());
    window.set_ai_tool_start_label(
        i18n::tr(
            st.lang,
            if ready {
                Key::AiRun
            } else {
                Key::AiDownloadAndRun
            },
        )
        .into(),
    );
}

/// Poll the AI-tools worker; the generated file lands on the
/// timeline here (UI thread) as one undo step.
pub(crate) fn poll_ai_tool(window: &MainWindow, st: &mut AppState) {
    let Some(receiver) = &st.ai_tool_events else {
        return;
    };
    let mut done: Option<Result<AiToolOutcome, String>> = None;
    loop {
        match receiver.try_recv() {
            Ok(AiToolEvent::Progress(message)) => {
                window.set_ai_tool_progress(message.clone().into());
                set_status(window, message);
            }
            Ok(AiToolEvent::Done(result)) => {
                done = Some(result);
                break;
            }
            Err(_) => break,
        }
    }
    let Some(result) = done else { return };
    st.ai_tool_events = None;
    window.set_ai_tool_busy(false);
    window.set_ai_tool_progress("".into());
    match result {
        Ok(AiToolOutcome::Voiceover {
            path,
            at_secs,
            duration_secs,
        }) => match st.session.add_voiceover_clip(&path, at_secs, "") {
            Ok(_) => {
                window.set_ai_tool_panel_visible(false);
                after_edit(window, st);
                set_status(
                    window,
                    i18n::trf(
                        st.lang,
                        Key::AiTtsDone,
                        &[&format!("{at_secs:.1}"), &format!("{duration_secs:.1}")],
                    ),
                );
            }
            Err(message) => set_status(window, i18n::trf(st.lang, Key::AiToolFailed, &[&message])),
        },
        Ok(AiToolOutcome::ReplaceSource {
            path,
            reset_source_in,
            tool,
        }) => match st.session.replace_selected_media(&path, reset_source_in) {
            Ok(()) => {
                window.set_ai_tool_panel_visible(false);
                after_edit(window, st);
                set_status(
                    window,
                    i18n::tr(
                        st.lang,
                        match tool {
                            2 => Key::AiMatteDone,
                            3 => Key::AiUpscaleDone,
                            4 => Key::AiStabilizeDone,
                            _ => Key::AiDenoiseDone,
                        },
                    ),
                );
            }
            Err(message) => set_status(window, i18n::trf(st.lang, Key::AiToolFailed, &[&message])),
        },
        Ok(AiToolOutcome::Separated {
            original_clip_id,
            vocals,
            accompaniment,
            mute_original,
        }) => {
            let (vocals_suffix, acc_suffix) = match st.lang {
                i18n::Lang::Zh => ("人声", "伴奏"),
                _ => ("vocals", "accompaniment"),
            };
            match st.session.add_separated_clips(
                original_clip_id,
                &vocals,
                &accompaniment,
                mute_original,
                vocals_suffix,
                acc_suffix,
            ) {
                Ok(_) => {
                    window.set_ai_tool_panel_visible(false);
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::AiSeparateDone));
                }
                Err(message) => {
                    set_status(window, i18n::trf(st.lang, Key::AiToolFailed, &[&message]))
                }
            }
        }
        Err(message) => set_status(window, i18n::trf(st.lang, Key::AiToolFailed, &[&message])),
    }
    refresh_ai_tool_panel(window, st);
}
