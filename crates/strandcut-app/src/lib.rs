//! Strandcut GUI shell logic (Slint window lives in `main.rs` +
//! `ui/app.slint`).
//!
//! Everything testable without a display is here: timeline geometry,
//! preview-frame extraction/caching, and the session that wires GUI
//! actions to the core command layer. The binary is a thin view.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

pub mod autosave;
pub mod drag;
pub mod effect_browser;
pub mod frame_queue;
pub mod geometry;
pub mod i18n;
pub mod layout;
pub mod palette;
pub mod playback;
pub mod preview;
pub mod recent;
pub mod scopes_worker;
pub mod session;
pub mod settings;
pub mod timeline_media;

/// Decode worker thread owning the libav decoder (bounded frame/
/// audio channels, generation-guarded seeks).
#[cfg(feature = "libav")]
pub mod decode_thread;

/// Linked-libav playback engine (real preview frames + audio out).
/// Only built with the `libav` feature; the default build previews
/// via ffmpeg subprocess extraction and has no audio.
#[cfg(feature = "libav")]
pub mod player;

/// Off-thread preview compositing for the libav player.
#[cfg(feature = "libav")]
pub mod composite_worker;
