//! Strandcut desktop GUI shell (Slint), P0 first cut.
//!
//! The window (ui/app.slint) is a view; all state and edit logic live
//! in `strandcut_app::session::Session` over the core command layer.
//! Preview: default build extracts frames via the transitional
//! ffmpeg-subprocess path in `strandcut_app::preview` (10fps
//! quantized, cached, debounced, no audio). With feature `libav`,
//! preview frames decode in-process and playback runs through
//! `strandcut_app::player` (decoded frames + cpal audio output,
//! audio-master clock) on a dedicated decode thread with a
//! bounded frame queue. High-resolution sources get background
//! proxies (`strandcut_media::proxy`); preview/playback decode
//! the proxy when ready, export always uses originals.
//!
//! Timeline interaction: horizontal scroll (scrollbar, Shift+wheel
//! / trackpad, follow-playhead during playback), drag clips to
//! move (incl. cross-track) or trim by their edges, with snapping
//! to playhead/clip edges/0 (Alt disables). Constraint math lives
//! in `strandcut_app::drag` (pure, unit-tested); a drag previews
//! without touching the model and commits on pointer-up as one
//! core command (one undo step); Esc cancels.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]
// GUI binary: no console window on Windows release builds
// (logs go to the diag log file; the CLI keeps its console).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::cell::RefCell;

use std::path::{Path, PathBuf};

use std::rc::Rc;

use std::sync::atomic::{AtomicBool, Ordering};

use std::sync::Arc;

use std::time::{Duration, Instant};

use slint::{CloseRequestResponse, ModelRc, Timer, TimerMode, VecModel};

#[cfg(feature = "libav")]
use strandcut_app::decode_thread::{DecodeEvent, DecodeThread};

use strandcut_app::drag::{self, GrabZone, ToolMode};

use strandcut_app::effect_browser::{category_from_index, filter_effects};

use strandcut_app::frame_queue::{MonitorFrameRequests, MonitorKind};

use strandcut_app::geometry;

use strandcut_app::i18n::{self, Key, Lang, LangPref};

use strandcut_app::layout::{LayoutState, WORKSPACE_COMMANDS};

use strandcut_app::playback::Shuttle;

#[cfg(feature = "libav")]
use strandcut_app::player::Player;

use strandcut_app::preview::{FrameCache, FrameKey, ScrubDebouncer};

use strandcut_app::recent::{self, RecentEntry};

use strandcut_app::scopes_worker::ScopesWorker;

use strandcut_app::session::{
    db_to_gain, display_track_order, ensure_project_extension, export_project_mp4_progress,
    gain_to_db, Session,
};

use strandcut_app::timeline_media::{
    plan_clip_media, wave_band, wave_bar_geometry, JobId, MediaRef, TimelineMediaEvent,
    TimelineMediaManager,
};

use strandcut_core::registry::{
    bindable_commands, command as registry_command, CommandContext, Keymap, Shortcut, UiLang,
};

use strandcut_core::{
    cubic_bezier_ease, effect_defs, parse_subtitles, serialize_subtitles, ClipId, ClipKind, ClipP1,
    Easing, EffectCategory, EffectKind, KeyframeProperty, Marker, MarkerId, MediaKind, SubtitleCue,
    SubtitleFormat, TextAlign, TextStyle, TitleAnchor, TransitionKind, BEZIER_DEFAULT_HANDLES,
};

use strandcut_media::decode::RgbaFrame;

use strandcut_media::peaks::{PeakData, PEAK_BUCKET_SECS, PEAK_MEMORY_CACHE_BYTES};

use strandcut_media::proxy::{ProxyManager, ProxyState, SourceFingerprint};

use strandcut_media::scheduler::{ByteLruCache, Priority};

use strandcut_media::thumbs::{ThumbKey, ThumbSource, COVER_WIDTH_PX, THUMB_MEMORY_CACHE_BYTES};

/// Title color presets offered in the editor row (index = ComboBox).
const TITLE_COLORS: [&str; 5] = ["#FFFFFF", "#FFCC00", "#000000", "#FF4444", "#33CCFF"];

/// Marker color palette (index = marker panel ComboBox;
/// labels are the bilingual color names).
const MARKER_COLORS: [&str; 6] = [
    "#FFCC00", "#FF4444", "#33CCFF", "#7AC74F", "#B388FF", "#FFFFFF",
];

slint::include_modules!();

/// What the pointer is currently doing on the timeline.
#[derive(Debug, Clone)]
enum PointerMode {
    Idle,
    /// Dragging the playhead (ruler / empty area press).
    Scrub,
    /// Pressed on a clip; becomes a real drag past the threshold.
    Clip(Box<ClipDrag>),
    /// Dragging the scrollbar thumb; `grab_dx_px` is the pointer's
    /// offset from the thumb's left edge.
    Scrollbar {
        grab_dx_px: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Move,
    TrimLeft,
    TrimRight,
    Roll,
    Slip,
    Slide,
    RateStretch,
}

/// In-progress clip drag. The model is NOT mutated while dragging:
/// `preview` is rendered as a ghost and committed on pointer-up
/// as one core command; Esc/cancel drops it.
#[derive(Debug, Clone)]
struct ClipDrag {
    clip_id: ClipId,
    kind: DragKind,
    /// False until the pointer passes the drag threshold (a press
    /// below it is a click-select).
    active: bool,
    press_x_px: f32,
    press_y_px: f32,
    orig_track_index: usize,
    /// (start, duration, source_in) at press time.
    orig: drag::Placement,
    /// Pointer time minus clip start at press (move drags).
    grab_offset_secs: f64,
    /// Source-media duration limit for trims (None = title/image/subtitle).
    source_duration_secs: Option<f64>,
    /// Speed state at press time (speed-aware trim math).
    orig_p1: ClipP1,
    preview_track_index: usize,
    preview: drag::Placement,
    snap_line_secs: Option<f64>,
    /// Trim-tool delta: clamped (preview/commit) and raw
    /// (so a fully-clamped drag still surfaces the core
    /// error, e.g. roll with no adjacent clip).
    tool_delta_secs: f64,
    tool_raw_delta_secs: f64,
    /// Neighbour preview placements for roll/slide ghosts.
    preview_overrides: Vec<(ClipId, drag::Placement)>,
}

/// Settings > Version manual update-check state.
enum UpdateState {
    Idle,
    Checking,
    Done {
        tag: String,
        html_url: String,
        verdict: strandcut_app::settings::UpdateVerdict,
    },
    Failed(String),
}

struct AppState {
    session: Session,
    /// Top-level page: 0 = home (recent projects), 1 = editor.
    /// On the home page `session` is an empty placeholder
    /// (home plan §5.4): editor callbacks are unreachable
    /// there (UI tree absent + keyboard page gate), and the
    /// placeholder probes the untitled crash journal so the
    /// home page can offer recovery.
    page: i32,
    /// Page the settings page (page 2) returns to: 0 home
    /// or 1 editor, recorded on entry.
    settings_return_page: i32,
    /// Settings category 0..=8 (persisted preference).
    settings_category: i32,
    /// Selected transcriber tier index into SPEECH_MODELS
    /// (persisted as caption_model=<id>; settings batch 2).
    /// Single source for the settings RadioGroup and the
    /// auto-captions panel picker.
    caption_model_index: usize,
    /// Recent-project entries backing the home cards,
    /// reloaded from disk whenever the home page is entered.
    home_entries: Vec<RecentEntry>,
    /// UI language preference + resolved language (i18n.rs).
    lang_pref: LangPref,
    lang: Lang,
    px_per_sec: f32,
    /// Horizontal scroll: timeline seconds at the gutter edge.
    scroll_offset_secs: f64,
    /// Last known timeline viewport width (px), from the view.
    viewport_width_px: f32,
    /// Follow the playhead during playback (manual scroll during
    /// playback turns it off until the next Play press).
    follow_playhead: bool,
    /// Timeline drag snapping toggle (tray magnet button;
    /// Alt during a drag also disables snapping momentarily).
    snap_enabled: bool,
    /// Settings > General: clicking a clip also moves playhead.
    click_seek: bool,
    /// Settings > General: crash-journal autosave interval
    /// (seconds) + ring size; applied to every new session.
    autosave_interval_secs: i32,
    autosave_versions: i32,
    /// Settings > Models download worker events.
    model_events: Option<std::sync::mpsc::Receiver<ModelEvent>>,
    /// Settings > Automation (batch 3): persisted intent
    /// (`mcp_enabled=`), port (`mcp_port=`), bearer token
    /// (`mcp_token=`, empty until first enable), the live
    /// loopback server when running, and the last start
    /// failure (bind error etc.) shown verbatim in
    /// settings. Intent stays on after a failed start —
    /// never silently flipped off.
    mcp_enabled: bool,
    mcp_port: u16,
    mcp_token: String,
    mcp_server: Option<strandcut_mcp::http::HttpServer>,
    mcp_error: String,
    /// Settings > Version (batch 4): manual update-check
    /// worker + structured result (recomposed per language
    /// in refresh_update_ui) + real completion timestamp.
    /// Session-only; nothing is cached across restarts and
    /// every click re-queries GitHub.
    update_events: Option<std::sync::mpsc::Receiver<Result<strandcut_ai::LatestRelease, String>>>,
    update_state: UpdateState,
    update_last_checked_unix: Option<u64>,
    update_link_error: String,
    pointer: PointerMode,
    /// Subprocess preview cache (default build; unused with libav).
    #[cfg_attr(feature = "libav", allow(dead_code))]
    frame_cache: FrameCache,
    debouncer: ScrubDebouncer,
    /// Source-monitor scrub debouncer (separate slot from
    /// Program so the two monitors never block each other).
    source_debouncer: ScrubDebouncer,
    /// Debounced monitor frame requests waiting for their
    /// slot, drained Program (screen) before Source
    /// (prefetch) — frame scheduling priorities (#2/#8).
    pending_frames: MonitorFrameRequests<(FrameKey, PathBuf)>,
    /// Last source frame shown (avoid re-extracting).
    shown_source_frame: Option<FrameKey>,
    /// Active timeline tool (selection / trim group).
    tool: ToolMode,
    #[cfg_attr(feature = "libav", allow(dead_code))]
    shown_frame: Option<FrameKey>,
    playing: bool,
    /// J/K/L shuttle rate state (study #5). 1x forward runs
    /// through the player (audio); other rates extract frames.
    shuttle: Shuttle,
    /// Marker selected in the marker panel / by navigation.
    selected_marker: Option<MarkerId>,
    /// Selected keyframe diamond on the timeline track (pure UI state:
    /// clip id + normalized fraction). Unified delete removes all
    /// property keyframes at this point when set.
    selected_keyframe: Option<(strandcut_core::ClipId, f64)>,
    last_tick: Instant,
    /// libav playback engine, created on first play (feature libav).
    #[cfg(feature = "libav")]
    player: Option<Player>,
    /// Decode workers for multi-track scrub stills (feature
    /// libav): one per layer, seek decode off the UI thread;
    /// only the latest generation may paint, composited when
    /// every layer arrived.
    #[cfg(feature = "libav")]
    still_threads: Vec<DecodeThread>,
    #[cfg(feature = "libav")]
    still_generation: u64,
    #[cfg(feature = "libav")]
    still_pending: Option<StillPending>,
    #[cfg(feature = "libav")]
    shown_libav_frame: Option<u64>,
    /// Background proxy generation/cache (both builds: ffmpeg
    /// subprocess). Preview/playback resolve through it; export
    /// never does.
    proxies: ProxyManager,
    /// Background timeline thumbnails + waveform peaks
    /// (priority-scheduled; see timeline_media.rs).
    timeline_media: TimelineMediaManager,
    /// Decoded thumbnail images, byte-budgeted LRU. Keeping the
    /// Slint image handles here means refresh reuses them, so
    /// the strip never flickers as models are rebuilt.
    thumb_images: ByteLruCache<ThumbKey, slint::Image>,
    /// Extracted thumbnail files by key (disk-cache hits and
    /// worker results), loaded into `thumb_images` on refresh.
    thumb_paths: std::collections::HashMap<ThumbKey, PathBuf>,
    thumb_failed: std::collections::HashSet<ThumbKey>,
    /// Waveform peak data by source fingerprint, byte LRU.
    peaks_cache: ByteLruCache<SourceFingerprint, Arc<PeakData>>,
    peaks_failed: std::collections::HashSet<SourceFingerprint>,
    /// Fingerprint cache: path -> (len, mtime nanos, fingerprint).
    fingerprint_cache: std::collections::HashMap<PathBuf, (u64, u64, SourceFingerprint)>,
    /// Fingerprints already reported unavailable (status once).
    timeline_media_notified: std::collections::HashSet<SourceFingerprint>,
    /// Last proxy summary shown, for transition detection.
    proxy_summary: String,
    /// Shared with the export thread (hence Arc<AtomicBool>, not Rc).
    exporting: Arc<AtomicBool>,
    export_cancel: Arc<AtomicBool>,
    /// Local-AI auto-captions background job (download +
    /// recognition on a thread; events polled in tick).
    ai_cancel: Arc<AtomicBool>,
    ai_events: Option<std::sync::mpsc::Receiver<AiEvent>>,
    /// Local-AI tools (TTS/denoise/matte/upscale/stabilize/separate)
    /// background job; shares
    /// the cancel flag with auto-captions (one AI job at a time).
    ai_tool_events: Option<std::sync::mpsc::Receiver<AiToolEvent>>,
    /// Command-registry keymap (user shortcut overrides).
    keymap: Keymap,
    /// Workspace layout skeleton state (remembered widths /
    /// side-pane contents per workspace).
    layout: LayoutState,
    /// Shortcut-editor row currently capturing a key press.
    shortcut_capturing: Option<usize>,
    /// Decaying meter display levels (L, R) + signal flag.
    meter_levels: (f32, f32),
    meter_has_signal: bool,
    /// Effects-browser filter state (query + category chip).
    effect_query: String,
    effect_category: i32,
    /// Color-section expanded flags (basic/LUT/curves/
    /// wheels/HSL/vignette) + curve editor state.
    color_expanded: [bool; 6],
    curve_channel: usize,
    curve_selected_point: Option<usize>,
    /// Background scopes computation + last composited
    /// Program frame (libav still/playback) feeding it.
    scopes_worker: ScopesWorker,
    last_program_frame: Option<RgbaFrame>,
    /// Signature of the frame last sent to the scopes
    /// worker (avoid recomputing the same frame).
    scopes_frame_sig: u64,
    has_scopes: bool,
    /// Decaying per-track mixer strip levels by model
    /// track index.
    mixer_levels: std::collections::HashMap<usize, (f32, f32)>,
    /// Windows caption tint applied (top-bar fusion).
    caption_tinted: bool,
}

/// Events from the auto-captions worker thread.
enum AiEvent {
    Progress(String),
    Done(Result<Vec<SubtitleCue>, String>),
}

/// Result of an AI-tools worker: a generated file plus how it
/// lands on the timeline (applied on the UI thread as one
/// undo step).
enum AiToolOutcome {
    Voiceover {
        path: PathBuf,
        at_secs: f64,
        duration_secs: f64,
    },
    ReplaceSource {
        path: PathBuf,
        reset_source_in: bool,
        /// 1 denoise, 2 matte, 3 upscale, 4 stabilize
        /// (status message choice).
        tool: i32,
    },
    Separated {
        original_clip_id: ClipId,
        vocals: PathBuf,
        accompaniment: PathBuf,
        mute_original: bool,
    },
}

enum ModelEvent {
    /// Progress text + fraction 0..1 (negative =
    /// indeterminate, e.g. SHA-256 verification).
    Progress(String, f32),
    Done(Result<(), String>),
}

enum AiToolEvent {
    Progress(String),
    Done(Result<AiToolOutcome, String>),
}

type Shared = Rc<RefCell<AppState>>;

/// In-flight multi-track scrub still: layer sources in
/// bottom-to-top compositing order (clip snapshots carry P1
/// state for evaluation), frames arrived so far by clip id.
#[cfg(feature = "libav")]
struct StillPending {
    generation: u64,
    sources: Vec<strandcut_app::session::PreviewSource>,
    frames: std::collections::HashMap<ClipId, RgbaFrame>,
    remaining: usize,
    canvas: (u32, u32),
    /// Playhead time the still was requested for (keyframe
    /// evaluation instant).
    time_secs: f64,
}

fn autosave_config_of(st: &AppState) -> (u64, usize) {
    (
        st.autosave_interval_secs.max(1) as u64,
        st.autosave_versions.max(1) as usize,
    )
}

fn main() -> Result<(), slint::PlatformError> {
    // Local structured log + panic recording (docs/privacy.md:
    // on-device only, no telemetry, no media/project contents).
    strandcut_core::diag::install_panic_hook();
    strandcut_core::diag::log(
        strandcut_core::diag::LogLevel::Info,
        "app",
        &format!("strandcut-app {} starting", env!("CARGO_PKG_VERSION")),
    );
    let window = MainWindow::new()?;
    // Push the shared 32-color quick-pick swatch model and rainbow hue bar once.
    {
        let hue_bytes = strandcut_app::palette::build_hue_bar_pixels(128);
        window.set_palette_hue_image(rgba_image_from_pixels(128, 1, &hue_bytes));
        let is_zh_init = i18n::load_language_preference().resolve() == Lang::Zh;
        let swatches: Vec<SwatchView> = strandcut_app::palette::SWATCHES
            .iter()
            .map(|sw| {
                let (r, g, b, _) =
                    strandcut_app::palette::parse_hex_rgba(sw.hex).unwrap_or((255, 255, 255, 255));
                SwatchView {
                    hex: sw.hex.into(),
                    color: slint::Color::from_rgb_u8(r, g, b),
                    label: (if is_zh_init { sw.label_zh } else { sw.label_en }).into(),
                }
            })
            .collect();
        window.set_palette_swatches(ModelRc::new(VecModel::from(swatches)));
    }
    if let Ok(family) = std::env::var("STRANDCUT_FONT_FAMILY") {
        if !family.trim().is_empty() {
            window.set_font_family(family.into());
        }
    }
    // UI language: persisted preference, default follow system.
    let lang_pref = i18n::load_language_preference();
    let lang = lang_pref.resolve();
    let prefs = i18n::load_app_prefs();
    let prefs_text = i18n::load_preferences_text();
    let keymap = Keymap::from_pref_text(&prefs_text);
    let layout = LayoutState::from_pref_text(&prefs_text);
    strandcut_core::diag::set_min_log_level(match prefs.log_level {
        0 => strandcut_core::diag::LogLevel::Error,
        1 => strandcut_core::diag::LogLevel::Warn,
        3 => strandcut_core::diag::LogLevel::Debug,
        _ => strandcut_core::diag::LogLevel::Info,
    });
    // Startup page (home plan §5.1): no argv -> home page
    // with an empty placeholder session; argv[1] project
    // (Windows file association passes the double-clicked
    // .strandcut.json) -> straight into the editor; an argv
    // open failure lands on the home page with the error in
    // its status line instead of silently opening an empty
    // project (the old behaviour).
    let (mut initial_session, initial_page, startup_error) = match std::env::args().nth(1) {
        Some(path) => match Session::open(std::path::Path::new(&path)) {
            Ok(session) => (session, 1, None),
            Err(message) => (
                Session::new_project(i18n::tr(lang, Key::Untitled)),
                0,
                Some((path, message)),
            ),
        },
        None => (Session::new_project(i18n::tr(lang, Key::Untitled)), 0, None),
    };
    initial_session.set_autosave_config(
        prefs.autosave_interval_secs.max(1) as u64,
        prefs.autosave_versions.max(1) as usize,
    );
    // QA/screenshot hook (like STRANDCUT_FONT_FAMILY):
    // select the first clip so inspector/color panes render
    // their selected state in headless captures.
    if std::env::var_os("STRANDCUT_SELECT_FIRST_CLIP").is_some() {
        if let Ok(timeline) = initial_session.project().active_timeline() {
            initial_session.selected_clip = timeline
                .tracks
                .iter()
                .flat_map(|track| track.clips.iter())
                .next()
                .map(|clip| clip.id);
        }
    }
    let timeline_media = TimelineMediaManager::new();
    #[cfg_attr(not(feature = "libav"), allow(unused_variables))]
    let foreground_gate = timeline_media.gate();
    let state: Shared = Rc::new(RefCell::new(AppState {
        session: initial_session,
        page: initial_page,
        settings_return_page: initial_page,
        settings_category: prefs.settings_category,
        caption_model_index: strandcut_app::settings::caption_model_index(&prefs.caption_model),
        home_entries: load_home_entries(),
        lang_pref,
        lang,
        px_per_sec: geometry::DEFAULT_PX_PER_SEC,
        scroll_offset_secs: 0.0,
        viewport_width_px: 1280.0,
        follow_playhead: true,
        snap_enabled: prefs.snap,
        click_seek: prefs.click_seek,
        autosave_interval_secs: prefs.autosave_interval_secs,
        autosave_versions: prefs.autosave_versions,
        model_events: None,
        mcp_enabled: prefs.mcp_enabled,
        mcp_port: prefs.mcp_port,
        mcp_token: prefs.mcp_token.clone(),
        mcp_server: None,
        mcp_error: String::new(),
        update_events: None,
        update_state: UpdateState::Idle,
        update_last_checked_unix: None,
        update_link_error: String::new(),
        pointer: PointerMode::Idle,
        frame_cache: FrameCache::new().expect("preview cache dir"),
        debouncer: ScrubDebouncer::new(Duration::from_millis(80)),
        source_debouncer: ScrubDebouncer::new(Duration::from_millis(80)),
        pending_frames: MonitorFrameRequests::new(),
        shown_source_frame: None,
        tool: ToolMode::Selection,
        shown_frame: None,
        playing: false,
        shuttle: Shuttle::new(),
        selected_marker: None,
        selected_keyframe: None,
        last_tick: Instant::now(),
        #[cfg(feature = "libav")]
        player: None,
        #[cfg(feature = "libav")]
        still_threads: (0..strandcut_app::player::MAX_LANES)
            .map(|_| DecodeThread::spawn_with_gate(foreground_gate.clone()))
            .collect(),
        #[cfg(feature = "libav")]
        still_generation: 0,
        #[cfg(feature = "libav")]
        still_pending: None,
        #[cfg(feature = "libav")]
        shown_libav_frame: None,
        proxies: ProxyManager::new(),
        timeline_media,
        thumb_images: ByteLruCache::new(THUMB_MEMORY_CACHE_BYTES),
        thumb_paths: std::collections::HashMap::new(),
        thumb_failed: std::collections::HashSet::new(),
        peaks_cache: ByteLruCache::new(PEAK_MEMORY_CACHE_BYTES),
        peaks_failed: std::collections::HashSet::new(),
        fingerprint_cache: std::collections::HashMap::new(),
        timeline_media_notified: std::collections::HashSet::new(),
        proxy_summary: String::new(),
        exporting: Arc::new(AtomicBool::new(false)),
        export_cancel: Arc::new(AtomicBool::new(false)),
        ai_cancel: Arc::new(AtomicBool::new(false)),
        ai_events: None,
        ai_tool_events: None,
        keymap,
        layout,
        shortcut_capturing: None,
        meter_levels: (0.0, 0.0),
        meter_has_signal: false,
        effect_query: String::new(),
        effect_category: 0,
        color_expanded: [true, true, true, false, false, false],
        curve_channel: 0,
        curve_selected_point: None,
        scopes_worker: ScopesWorker::new(),
        last_program_frame: None,
        scopes_frame_sig: 0,
        has_scopes: false,
        mixer_levels: std::collections::HashMap::new(),
        caption_tinted: false,
    }));

    wire_callbacks(&window, &state);
    apply_language(&window, &state.borrow());
    {
        let mut st = state.borrow_mut();
        st.proxies.set_enabled(prefs.proxy);
        window.set_snap_enabled(prefs.snap);
        window.set_pref_click_seek(prefs.click_seek);
        window.set_pref_proxy(prefs.proxy);
        window.set_pref_log_level(prefs.log_level);
        window.set_pref_accent(prefs.accent);
        window.set_pref_autosave_interval(strandcut_app::settings::autosave_interval_index(
            prefs.autosave_interval_secs,
        ) as i32);
        window.set_pref_autosave_versions(strandcut_app::settings::autosave_versions_index(
            prefs.autosave_versions,
        ) as i32);
        window.set_version_label(env!("CARGO_PKG_VERSION").into());
        window.set_settings_category(prefs.settings_category);
        window.set_ai_model_index(st.caption_model_index as i32);
        apply_accent(&window, prefs.accent);
        apply_layout(&window, &st);
        refresh_shortcut_rows(&window, &st);
        refresh(&window, &mut st);
        // Automation server: persisted intent starts the
        // loopback listener at launch. A bind failure
        // keeps the intent on and is reported in settings
        // + the status line below, never silently off.
        window.set_mcp_port_text(st.mcp_port.to_string().into());
        if st.mcp_enabled {
            start_mcp(&window, &mut st);
        } else {
            refresh_mcp_ui(&window, &st);
        }
    }
    // Unsaved-changes prompt on window close (Save / Discard /
    // Cancel). Slint's close-requested can keep the window shown;
    // verified at compile level here, real interaction needs a
    // desktop session (Windows especially — untested there).
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.window().on_close_requested(move || {
            let Some(window) = weak.upgrade() else {
                return CloseRequestResponse::HideWindow;
            };
            let mut st = state.borrow_mut();
            if !st.session.is_dirty() {
                return CloseRequestResponse::HideWindow;
            }
            let choice = rfd::MessageDialog::new()
                .set_title(i18n::tr(st.lang, Key::UnsavedTitle))
                .set_description(i18n::tr(st.lang, Key::UnsavedDesc))
                .set_buttons(rfd::MessageButtons::YesNoCancel)
                .show();
            match choice {
                rfd::MessageDialogResult::Yes => {
                    save(&window, &mut st);
                    if st.session.is_dirty() {
                        // Save As was cancelled or failed: stay open.
                        CloseRequestResponse::KeepWindowShown
                    } else {
                        CloseRequestResponse::HideWindow
                    }
                }
                rfd::MessageDialogResult::No => CloseRequestResponse::HideWindow,
                _ => CloseRequestResponse::KeepWindowShown,
            }
        });
    }
    window.set_page(initial_page);
    if initial_page == 1 {
        // File-association open counts as an open for the
        // recent list, like Open / card clicks.
        record_recent_for_session(&mut state.borrow_mut());
        request_proxies(&mut state.borrow_mut());
        update_preview(&window, &mut state.borrow_mut());
    }
    refresh(&window, &mut state.borrow_mut());
    // QA/screenshot hook (like STRANDCUT_HOME_FIXTURE):
    // start on the settings page for visual regression.
    if std::env::var_os("STRANDCUT_OPEN_SETTINGS").is_some() {
        // Optional category for visual scenes (e.g. 3 =
        // transcriber cards); default keeps the persisted one.
        if let Some(category) = std::env::var("STRANDCUT_SETTINGS_CATEGORY")
            .ok()
            .and_then(|value| value.parse::<i32>().ok())
        {
            state.borrow_mut().settings_category = category.clamp(0, 8);
        }
        enter_settings(&window, &mut state.borrow_mut());
    }
    // QA/screenshot hook: open an AI tool panel by index
    // (5 = separation) for visual regression.
    if let Some(tool) = std::env::var("STRANDCUT_OPEN_AI_TOOL")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
    {
        window.invoke_open_ai_tool(tool.clamp(0, 5));
    }
    {
        let lang = state.borrow().lang;
        if let Some((path, message)) = &startup_error {
            window.set_home_status(
                i18n::trf(
                    lang,
                    Key::HomeOpenFailed,
                    &[path, &i18n::localize_error(lang, message)],
                )
                .into(),
            );
        } else if !state.borrow().mcp_error.is_empty() {
            // Automation bind failure at startup: say so in
            // the status bar too (settings shows it as well).
            let error = state.borrow().mcp_error.clone();
            set_status(&window, i18n::trf(lang, Key::SetMcpFailed, &[&error]));
        } else if state.borrow().session.pending_recovery().is_some() {
            set_status(&window, i18n::tr(lang, Key::RecoveryHint));
        } else if initial_page == 1 {
            set_status(&window, i18n::tr(lang, Key::Welcome));
        }
    }

    // Playback clock + debounced preview extraction, 20 ticks/sec.
    let timer = Timer::default();
    {
        let weak = window.as_weak();
        let state = state.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            let Some(window) = weak.upgrade() else { return };
            tick(&window, &state);
        });
    }

    let result = window.run();
    // Stop listening before exit (fast: listener close +
    // connection cut). The worker thread is left to the
    // process exit rather than joined here, so a tool
    // draining its cancellation cannot hang shutdown.
    if let Some(mut server) = state.borrow_mut().mcp_server.take() {
        server.shutdown_listener();
    }
    // Clean exit (saved, discarded, or recovery offer left
    // undecided): clear or pend the crash journal and remove
    // the session lock, so the next start only offers recovery
    // after a real crash. See autosave.rs.
    state.borrow_mut().session.shutdown_clean();
    result
}

/// Unique generated-file path inside `dir` (never overwrites).
fn generated_file(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut path = dir.join(format!("{stem}-{stamp}.{ext}"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem}-{stamp}-{n}.{ext}"));
        n += 1;
    }
    path
}

/// Run one ffmpeg command to completion (worker thread helper).
fn run_ffmpeg(args: &[std::ffi::OsString], cancel: &AtomicBool) -> Result<(), String> {
    let mut child = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut err);
                }
                let tail: String = err
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                return Err(format!("ffmpeg failed: {}", tail.trim()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("ffmpeg wait failed: {e}")),
        }
    }
}

fn os(s: &str) -> std::ffi::OsString {
    std::ffi::OsString::from(s)
}

fn osp(p: &Path) -> std::ffi::OsString {
    p.as_os_str().to_os_string()
}

fn set_status(window: &MainWindow, message: impl Into<String>) {
    window.set_status(message.into().into());
}

/// Push every `t-*` UI string for the current language and
/// refresh dynamic labels. Language switching is immediate:
/// no restart, model/project state untouched.
/// Settings > Appearance accent: brand blue / green / purple.
/// Only Theme.primary changes (selected tools/clips/tabs).
fn apply_accent(window: &MainWindow, accent: i32) {
    let ((r, g, b), on_primary) = match accent {
        1 => ((0x2e, 0x8b, 0x57), (0xff, 0xff, 0xff)),
        2 => ((0x7a, 0x4a, 0x9e), (0xff, 0xff, 0xff)),
        _ => ((0x2c, 0x2c, 0x2c), (0xf4, 0xf4, 0xf5)),
    };
    let theme = window.global::<Theme>();
    theme.set_primary(slint::Color::from_rgb_u8(r, g, b));
    theme.set_on_primary(slint::Color::from_rgb_u8(
        on_primary.0,
        on_primary.1,
        on_primary.2,
    ));
    // Selected model-card wash follows the accent.
    theme.set_primary_wash(slint::Color::from_argb_u8(0x26, r, g, b));
}

static SYSTEM_INFO_PUSHED: AtomicBool = AtomicBool::new(false);

/// Color workspace sections in pane order.
const COLOR_SECTIONS: [(EffectKind, Key); 6] = [
    (EffectKind::Grade, Key::ColorSectionBasic),
    (EffectKind::Lut, Key::ColorSectionCreative),
    (EffectKind::Curves, Key::ColorSectionCurves),
    (EffectKind::ColorWheels, Key::ColorSectionWheels),
    (EffectKind::HslSecondary, Key::ColorSectionHsl),
    (EffectKind::Vignette, Key::ColorSectionVignette),
];

/// Real external targets for the home left rail (home plan
/// §4): documentation (repo README), the GitHub repo, and
/// its issue tracker. No placeholder links.
const HOME_LINKS: [&str; 3] = [
    "https://github.com/njunyu/Strandcut#readme",
    "https://github.com/njunyu/Strandcut",
    "https://github.com/njunyu/Strandcut/issues",
];

fn wire_callbacks(window: &MainWindow, state: &Shared) {
    wiring::wire_all(window, state);
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn home_links_are_the_real_repo_targets() {
        assert_eq!(HOME_LINKS.len(), 3);
        for url in HOME_LINKS {
            assert!(
                url.starts_with("https://github.com/njunyu/Strandcut"),
                "{url}"
            );
        }
        assert!(HOME_LINKS[2].ends_with("/issues"));
    }

    #[test]
    fn open_url_command_per_os() {
        let (program, args) = open_url_command("https://example.com", "windows");
        assert_eq!(program, "rundll32");
        assert_eq!(args, ["url.dll,FileProtocolHandler", "https://example.com"]);
        assert_eq!(open_url_command("u", "macos").0, "open");
        assert_eq!(open_url_command("u", "linux").0, "xdg-open");
        assert_eq!(open_url_command("u", "freebsd").0, "xdg-open");
    }

    #[test]
    fn home_keyboard_gate_allows_only_new_open_and_settings() {
        assert!(home_command_allowed("file.new"));
        assert!(home_command_allowed("file.open"));
        assert!(home_command_allowed("app.settings"));
        for id in [
            "file.home",
            "file.save",
            "file.export_video",
            "edit.undo",
            "playback.play_pause",
        ] {
            assert!(!home_command_allowed(id), "{id}");
        }
        // Settings page: only the toggle itself (exit) fires.
        assert!(settings_command_allowed("app.settings"));
        for id in ["file.new", "edit.undo", "playback.play_pause"] {
            assert!(!settings_command_allowed(id), "{id}");
        }
    }
}

#[cfg(test)]
mod window_title_tests {
    use super::*;

    #[test]
    fn untitled_shows_only_brand() {
        // No "未命名 * —" redundancy, clean or dirty, either UI
        // language or stored untitled spelling.
        for lang in [Lang::Zh, Lang::En] {
            for name in ["未命名", "Untitled"] {
                for dirty in [false, true] {
                    assert_eq!(window_title(lang, None, name, dirty), "Strandcut");
                }
            }
        }
    }

    #[test]
    fn named_and_saved_keep_name_and_dirty_mark() {
        assert_eq!(
            window_title(Lang::Zh, None, "我的剪辑", false),
            "我的剪辑 — Strandcut"
        );
        assert_eq!(
            window_title(Lang::Zh, None, "我的剪辑", true),
            "我的剪辑 * — Strandcut"
        );
        let path = Path::new("/tmp/demo.strandcut.json");
        assert_eq!(
            window_title(Lang::En, Some(path), "Untitled", false),
            "demo.strandcut.json — Strandcut"
        );
        assert_eq!(
            window_title(Lang::En, Some(path), "Untitled", true),
            "demo.strandcut.json * — Strandcut"
        );
    }
}

// --- Split modules (engineering batch A) ---
mod ai_panel;
pub(crate) use ai_panel::*;
mod color_audio;
pub(crate) use color_audio::*;
mod commands;
pub(crate) use commands::*;
mod editor;
pub(crate) use editor::*;
mod media;
pub(crate) use media::*;
mod panels;
pub(crate) use panels::*;
mod pointer;
pub(crate) use pointer::*;
mod preview_view;
pub(crate) use preview_view::*;
mod refresh_view;
pub(crate) use refresh_view::*;
mod settings_ui;
pub(crate) use settings_ui::*;
mod transport;
pub(crate) use transport::*;
mod ui_window;
pub(crate) use ui_window::*;
mod workspace;
pub(crate) use workspace::*;
mod wiring;
