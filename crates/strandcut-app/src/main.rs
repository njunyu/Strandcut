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
    /// Dedicated decode worker for Source-monitor stills
    /// (libav): prefetch priority, never queues behind the
    /// Program still workers.
    #[cfg(feature = "libav")]
    source_thread: Option<DecodeThread>,
    #[cfg(feature = "libav")]
    source_generation: u64,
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
        #[cfg(feature = "libav")]
        source_thread: None,
        #[cfg(feature = "libav")]
        source_generation: 0,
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

/// libav player tick when a player exists; false in the
/// default build / before first play.
fn player_tick(window: &MainWindow, st: &mut AppState, now: Instant) -> bool {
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
fn update_meters(window: &MainWindow, st: &mut AppState) {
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

/// Tint the native window caption to the app window
/// background (#191919, Theme.bg-window) so the title bar
/// and the in-app top bar read as one surface (Windows 11
/// DWM caption/text/border colors + immersive dark mode for
/// Windows 10). Returns true once applied (or on platforms
/// without a tintable caption). UNVERIFIED on real Windows
/// hardware in this batch; failure leaves the native caption
/// untouched and retries next tick only until first success.
#[cfg(windows)]
fn tint_window_caption(window: &MainWindow) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let adapter = window.window().window_handle();
    let Ok(handle) = adapter.window_handle() else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return true;
    };
    let hwnd = win32.hwnd.get() as *mut std::ffi::c_void;
    // COLORREF is 0x00BBGGRR (obsidian #0a0a0a).
    let caption: u32 = 0x000A_0A0A;
    let text: u32 = 0x00CC_CCCC;
    let dark: i32 = 1;
    // SAFETY: plain DWM attribute writes on our own window.
    unsafe {
        extern "system" {
            fn DwmSetWindowAttribute(
                hwnd: *mut std::ffi::c_void,
                attribute: u32,
                value: *const std::ffi::c_void,
                size: u32,
            ) -> i32;
        }
        let set = |attribute: u32, value: *const std::ffi::c_void, size: u32| {
            DwmSetWindowAttribute(hwnd, attribute, value, size)
        };
        set(20, &dark as *const i32 as *const std::ffi::c_void, 4);
        let result = set(35, &caption as *const u32 as *const std::ffi::c_void, 4);
        set(36, &text as *const u32 as *const std::ffi::c_void, 4);
        set(34, &caption as *const u32 as *const std::ffi::c_void, 4);
        result == 0
    }
}

#[cfg(windows)]
fn window_hwnd(window: &MainWindow) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let adapter = window.window().window_handle();
    let handle = adapter.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(windows)]
fn drag_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn ReleaseCapture() -> i32;
                fn SendMessageW(
                    hwnd: *mut std::ffi::c_void,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                ) -> isize;
            }
            const WM_NCLBUTTONDOWN: u32 = 0x00A1;
            const HTCAPTION: usize = 2;
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
        }
    }
}

#[cfg(not(windows))]
fn drag_window(_window: &MainWindow) {}

#[cfg(windows)]
fn resize_window(window: &MainWindow, edge: i32) {
    // Win32 HT* hit-test codes for native frameless edge/corner resize.
    let ht = match edge {
        0 => 10usize, // HTLEFT
        1 => 11usize, // HTRIGHT
        2 => 12usize, // HTTOP
        3 => 13usize, // HTTOPLEFT
        4 => 14usize, // HTTOPRIGHT
        5 => 15usize, // HTBOTTOM
        6 => 16usize, // HTBOTTOMLEFT
        7 => 17usize, // HTBOTTOMRIGHT
        _ => return,
    };
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn ReleaseCapture() -> i32;
                fn SendMessageW(
                    hwnd: *mut std::ffi::c_void,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                ) -> isize;
            }
            const WM_NCLBUTTONDOWN: u32 = 0x00A1;
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, ht, 0);
        }
    }
}

#[cfg(not(windows))]
fn resize_window(_window: &MainWindow, _edge: i32) {}

#[cfg(windows)]
fn minimize_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd: i32) -> i32;
            }
            ShowWindow(hwnd, 6); // SW_MINIMIZE
        }
    }
}

#[cfg(not(windows))]
fn minimize_window(window: &MainWindow) {
    window.window().set_minimized(true);
}

#[cfg(windows)]
fn toggle_maximize_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn IsZoomed(hwnd: *mut std::ffi::c_void) -> i32;
                fn ShowWindow(hwnd: *mut std::ffi::c_void, cmd: i32) -> i32;
            }
            let cmd = if IsZoomed(hwnd) != 0 { 9 } else { 3 }; // SW_RESTORE / SW_MAXIMIZE
            ShowWindow(hwnd, cmd);
        }
    }
}

#[cfg(not(windows))]
fn toggle_maximize_window(window: &MainWindow) {
    let zoomed = window.window().is_maximized();
    window.window().set_maximized(!zoomed);
}

#[cfg(windows)]
fn close_window(window: &MainWindow) {
    if let Some(hwnd) = window_hwnd(window) {
        unsafe {
            extern "system" {
                fn PostMessageW(
                    hwnd: *mut std::ffi::c_void,
                    msg: u32,
                    wparam: usize,
                    lparam: isize,
                ) -> i32;
            }
            PostMessageW(hwnd, 0x0010, 0, 0); // WM_CLOSE
        }
    }
}

#[cfg(not(windows))]
fn close_window(window: &MainWindow) {
    let _ = window.hide();
}

#[cfg(not(windows))]
fn tint_window_caption(_window: &MainWindow) -> bool {
    true
}

fn tick(window: &MainWindow, state: &Shared) {
    let mut st = state.borrow_mut();
    // A manual update check keeps polling whichever page
    // is showing, so leaving Settings mid-check cannot
    // strand the result.
    poll_update_check(window, &mut st);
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

/// Engine-presence checks shared by the AI panels and the
/// settings model cards, so the two surfaces cannot drift:
/// whisper-cli for captions, sherpa-onnx binaries for
/// TTS/denoise, ONNX Runtime for matte/upscale.
fn caption_engine_missing() -> bool {
    strandcut_ai::find_whisper_cli().is_none()
}

fn ai_tool_engine_missing(tool: i32) -> bool {
    match tool {
        2 | 3 => strandcut_ai::find_onnxruntime().is_none(),
        1 => strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-denoiser").is_none(),
        5 => strandcut_ai::find_sherpa_binary(strandcut_ai::SEPARATION_BINARY).is_none(),
        _ => strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-tts").is_none(),
    }
}

/// Separation tier from the panel combo index.
fn separate_tier(window: &MainWindow) -> strandcut_ai::SeparationTier {
    if window.get_ai_separate_tier_index() == 1 {
        strandcut_ai::SeparationTier::Uvr
    } else {
        strandcut_ai::SeparationTier::Spleeter
    }
}

/// Refresh the auto-captions panel state line / start label
/// from the catalog + on-disk model status + engine presence.
fn refresh_ai_panel(window: &MainWindow, st: &AppState) {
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
fn poll_ai(window: &MainWindow, st: &mut AppState) {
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
fn ai_tool_model(window: &MainWindow, tool: i32) -> Option<&'static strandcut_ai::AiModel> {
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
fn refresh_ai_tool_panel(window: &MainWindow, st: &AppState) {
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
fn poll_ai_tool(window: &MainWindow, st: &mut AppState) {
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

/// Bilingual card description key per global model index
/// (0..3 whisper tiers, 4 Kokoro, 5 denoise, 6 matte,
/// 7 upscale, 8 Spleeter, 9 UVR). Wording rules live
/// with the i18n table.
fn model_description_key(global_index: usize) -> Key {
    match global_index {
        0 => Key::SetModelDescTiny,
        1 => Key::SetModelDescBase,
        2 => Key::SetModelDescSmall,
        3 => Key::SetModelDescLarge,
        4 => Key::SetModelDescKokoro,
        5 => Key::SetModelDescDenoise,
        6 => Key::SetModelDescMatte,
        8 => Key::SetModelDescSpleeter,
        9 => Key::SetModelDescUvr,
        _ => Key::SetModelDescUpscale,
    }
}

/// Engine-missing note for a settings model category
/// (3 transcriber / 4 voice / 5 enhance), empty when the
/// category's engines are present. Same presence checks
/// as the AI panels (caption_engine_missing /
/// ai_tool_engine_missing).
fn model_engine_note(lang: Lang, category: i32) -> String {
    let mut lines: Vec<&str> = Vec::new();
    match category {
        3 => {
            if caption_engine_missing() {
                lines.push(i18n::tr(lang, Key::SetEngineWhisperMissing));
            }
        }
        4 => {
            if ai_tool_engine_missing(0) {
                lines.push(i18n::tr(lang, Key::SetEngineSherpaMissing));
            }
        }
        5 => {
            if ai_tool_engine_missing(1) || ai_tool_engine_missing(5) {
                lines.push(i18n::tr(lang, Key::SetEngineSherpaMissing));
            }
            if ai_tool_engine_missing(2) {
                lines.push(i18n::tr(lang, Key::SetEngineOrtMissing));
            }
        }
        _ => {}
    }
    lines.join("\n")
}

/// Settings model cards (batch 2): all 10 catalog models
/// grouped transcriber/voice/enhance, state from the
/// catalog status checks (size-pinned), transcriber
/// selection from caption_model, footer installed/disk
/// summary, per-category engine note, enhance vidstab
/// footnote with real availability.
fn refresh_model_cards(window: &MainWindow, st: &AppState) {
    use strandcut_app::settings as model_settings;
    let dir = strandcut_ai::models_dir();
    let mut categories: [Vec<ModelCardView>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut summary_input: Vec<(bool, u64)> = Vec::new();
    let state_of = |status: strandcut_ai::ModelStatus| match status {
        strandcut_ai::ModelStatus::Ready => 1,
        strandcut_ai::ModelStatus::Corrupt { .. } => 2,
        strandcut_ai::ModelStatus::Missing => 0,
    };
    for (index, model) in strandcut_ai::SPEECH_MODELS.iter().enumerate() {
        let status = dir
            .as_ref()
            .map(|d| strandcut_ai::model_status(d, model))
            .unwrap_or(strandcut_ai::ModelStatus::Missing);
        summary_input.push((status == strandcut_ai::ModelStatus::Ready, model.size_bytes));
        let category =
            model_settings::model_card_category(index).expect("speech models are in the catalog");
        categories[category].push(ModelCardView {
            index: index as i32,
            name: format!("Whisper {} ({})", model.label, model.params).into(),
            description: i18n::tr(st.lang, model_description_key(index)).into(),
            size_label: model.size_label().into(),
            state: state_of(status),
            selected: index == st.caption_model_index,
            speed_tier: model_settings::model_speed_tier(index),
        });
    }
    for (offset, model) in strandcut_ai::AI_MODELS.iter().enumerate() {
        let index = strandcut_ai::SPEECH_MODELS.len() + offset;
        let status = dir
            .as_ref()
            .map(|d| strandcut_ai::ai_model_status(d, model))
            .unwrap_or(strandcut_ai::ModelStatus::Missing);
        summary_input.push((
            status == strandcut_ai::ModelStatus::Ready,
            model.total_size(),
        ));
        let category =
            model_settings::model_card_category(index).expect("AI models are in the catalog");
        categories[category].push(ModelCardView {
            index: index as i32,
            name: model.label.into(),
            description: i18n::tr(st.lang, model_description_key(index)).into(),
            size_label: model.size_label().into(),
            state: state_of(status),
            selected: false,
            speed_tier: model_settings::model_speed_tier(index),
        });
    }
    let [transcriber, voice, enhance] = categories;
    window.set_transcriber_cards(ModelRc::new(VecModel::from(transcriber)));
    window.set_voice_cards(ModelRc::new(VecModel::from(voice)));
    window.set_enhance_cards(ModelRc::new(VecModel::from(enhance)));
    let (installed, disk_bytes) = model_settings::installed_model_summary(&summary_input);
    window.set_model_summary(
        i18n::trf(
            st.lang,
            Key::SetModelSummary,
            &[
                &installed.to_string(),
                &model_settings::format_model_disk(disk_bytes),
            ],
        )
        .into(),
    );
    window.set_model_engine_note(model_engine_note(st.lang, st.settings_category).into());
    let vidstab = i18n::tr(
        st.lang,
        if strandcut_ai::vidstab_available() {
            Key::AiVidstabReady
        } else {
            Key::AiVidstabMissing
        },
    );
    window.set_model_vidstab_note(i18n::trf(st.lang, Key::SetVidstabNote, &[vidstab]).into());
}

/// Settings > Automation (batch 3): push the real server
/// state to the page — intent switch, status line
/// (running at endpoint / stopped / verbatim failure),
/// live connection count, endpoint, token. The port text
/// field is deliberately not touched here (the user may
/// be typing); it is reset on page entry and after apply.
fn refresh_mcp_ui(window: &MainWindow, st: &AppState) {
    window.set_mcp_enabled(st.mcp_enabled);
    let endpoint = strandcut_app::settings::mcp_endpoint(st.mcp_port);
    window.set_mcp_endpoint(endpoint.clone().into());
    window.set_mcp_token(st.mcp_token.clone().into());
    let connected = st
        .mcp_server
        .as_ref()
        .map(|server| server.connection_count())
        .unwrap_or(0);
    window.set_mcp_connected(connected as i32);
    window.set_t_set_mcp_connected(
        i18n::trf(st.lang, Key::SetMcpConnected, &[&connected.to_string()]).into(),
    );
    if st.mcp_server.is_some() {
        window.set_mcp_status(i18n::trf(st.lang, Key::SetMcpRunning, &[&endpoint]).into());
        window.set_mcp_status_error(false);
    } else if !st.mcp_error.is_empty() {
        window.set_mcp_status(i18n::trf(st.lang, Key::SetMcpFailed, &[&st.mcp_error]).into());
        window.set_mcp_status_error(true);
    } else {
        window.set_mcp_status(i18n::tr(st.lang, Key::SetMcpStopped).into());
        window.set_mcp_status_error(false);
    }
}

/// Settings > Version (batch 4): push the manual
/// update-check state — status line composed from the
/// structured result in the current language, failure
/// verbatim, download-page button only for a genuinely
/// newer release, real last-checked timestamp.
fn refresh_update_ui(window: &MainWindow, st: &AppState) {
    use strandcut_app::settings::UpdateVerdict;
    let current = env!("CARGO_PKG_VERSION");
    let (status, error, available) = match &st.update_state {
        UpdateState::Idle => (
            i18n::tr(st.lang, Key::SetUpdateIdle).to_string(),
            false,
            false,
        ),
        UpdateState::Checking => (
            i18n::tr(st.lang, Key::SetCheckingUpdates).to_string(),
            false,
            false,
        ),
        UpdateState::Done { tag, verdict, .. } => match verdict {
            UpdateVerdict::Available => (
                i18n::trf(st.lang, Key::SetUpdateAvailable, &[tag, current]),
                false,
                true,
            ),
            UpdateVerdict::UpToDate => (
                i18n::trf(st.lang, Key::SetUpdateUpToDate, &[tag]),
                false,
                false,
            ),
            UpdateVerdict::CurrentNewer => (
                i18n::trf(st.lang, Key::SetUpdateCurrentNewer, &[current, tag]),
                false,
                false,
            ),
            UpdateVerdict::Unrecognized => (
                i18n::trf(st.lang, Key::SetUpdateUnrecognized, &[tag]),
                true,
                false,
            ),
        },
        UpdateState::Failed(message) => (
            i18n::trf(st.lang, Key::SetUpdateFailed, &[message]),
            true,
            false,
        ),
    };
    let (status, error) = if st.update_link_error.is_empty() {
        (status, error)
    } else {
        (
            format!(
                "{status} {}",
                i18n::trf(st.lang, Key::HomeLinkFailed, &[&st.update_link_error])
            ),
            true,
        )
    };
    window.set_update_checking(matches!(st.update_state, UpdateState::Checking));
    window.set_update_status(status.into());
    window.set_update_status_error(error);
    window.set_update_available(available);
    window.set_update_last_checked(
        st.update_last_checked_unix
            .map(|unix| {
                i18n::trf(
                    st.lang,
                    Key::SetUpdateLastChecked,
                    &[&strandcut_app::settings::format_unix_utc(unix)],
                )
            })
            .unwrap_or_default()
            .into(),
    );
}

/// Poll the manual update-check worker (one GitHub
/// releases/latest query per click, 10s timeout in
/// strandcut-ai::net). Completion stamps the real
/// last-checked time; failures keep their reason.
fn poll_update_check(window: &MainWindow, st: &mut AppState) {
    let Some(receiver) = &st.update_events else {
        return;
    };
    let Ok(result) = receiver.try_recv() else {
        return;
    };
    st.update_events = None;
    st.update_last_checked_unix = Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    st.update_state = match result {
        Ok(release) => UpdateState::Done {
            verdict: strandcut_app::settings::update_verdict(
                env!("CARGO_PKG_VERSION"),
                &release.tag,
            ),
            tag: release.tag,
            html_url: release.html_url,
        },
        Err(message) => UpdateState::Failed(message),
    };
    refresh_update_ui(window, st);
}

/// FFmpeg version token probed once per process (same
/// caching precedent as vidstab_available: fixing PATH
/// or installing ffmpeg needs a restart, which the
/// About page states). `None` = engine not found or
/// unrecognized output.
fn ffmpeg_version() -> Option<String> {
    static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            let output = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
                .arg("-version")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            strandcut_app::settings::parse_ffmpeg_version(text.lines().next()?)
        })
        .clone()
}

/// Whether About rows were pushed at least once
/// (language switches refresh them only then, so
/// startup never pays the FFmpeg subprocess probe;
/// entering Settings pushes them).
fn system_info_pushed() -> bool {
    SYSTEM_INFO_PUSHED.load(Ordering::SeqCst)
}

static SYSTEM_INFO_PUSHED: AtomicBool = AtomicBool::new(false);

/// Gather the real system facts for Settings > About:
/// compile-time version/profile/target/rustc (build.rs),
/// OS/arch/threads, project format, libav flavour, and
/// the cached FFmpeg probe.
fn gather_system_info() -> strandcut_app::settings::SystemInfo {
    let target = env!("STRANDCUT_TARGET");
    let rustc = env!("STRANDCUT_RUSTC");
    strandcut_app::settings::SystemInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        build_profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
        .to_string(),
        target: if target.is_empty() {
            "unknown".to_string()
        } else {
            target.to_string()
        },
        ffmpeg_version: ffmpeg_version(),
        libav: cfg!(feature = "libav"),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        threads: std::thread::available_parallelism().ok().map(|n| n.get()),
        project_format_version: strandcut_core::PROJECT_FORMAT_VERSION,
        rustc: (!rustc.is_empty()).then(|| rustc.to_string()),
    }
}

/// Settings > About (batch 4): localized system-info
/// rows + English copyable text from one assembly, and
/// log/config folder buttons gated on the directories
/// really existing right now.
fn refresh_system_info(window: &MainWindow, st: &AppState) {
    use strandcut_app::settings::SystemInfoLabels;
    let info = gather_system_info();
    let labels = SystemInfoLabels {
        application: i18n::tr(st.lang, Key::SetSysApplication),
        build: i18n::tr(st.lang, Key::SetSysBuild),
        renderer: i18n::tr(st.lang, Key::SetSysRenderer),
        ffmpeg: "FFmpeg",
        libav: i18n::tr(st.lang, Key::SetSysLibav),
        operating_system: i18n::tr(st.lang, Key::SetSysOs),
        processor: i18n::tr(st.lang, Key::SetSysProcessor),
        project_format: i18n::tr(st.lang, Key::SetSysProjectFormat),
        toolchain: i18n::tr(st.lang, Key::SetSysToolchain),
        not_found: i18n::tr(st.lang, Key::SetSysNotFound),
        on: i18n::tr(st.lang, Key::SetSysOn),
        off: i18n::tr(st.lang, Key::SetSysOff),
        threads: i18n::tr(st.lang, Key::SetSysThreads),
        unknown: i18n::tr(st.lang, Key::SetSysUnknown),
    };
    let rows: Vec<SystemInfoRowView> = strandcut_app::settings::system_info_entries(&info, &labels)
        .into_iter()
        .map(|(label, value)| SystemInfoRowView {
            label: label.into(),
            value: value.into(),
        })
        .collect();
    window.set_system_info_rows(ModelRc::new(VecModel::from(rows)));
    window.set_system_info_text(strandcut_app::settings::system_info_text(&info).into());
    window.set_about_has_log_dir(strandcut_core::diag::log_dir().is_some_and(|dir| dir.is_dir()));
    window.set_about_has_config_dir(i18n::user_config_dir().is_some_and(|dir| dir.is_dir()));
    SYSTEM_INFO_PUSHED.store(true, Ordering::SeqCst);
}

/// Generate + persist the automation token on first use.
/// Failure (no OS random source, unwritable config) is
/// returned for verbatim display; the server never runs
/// with a weak or empty token.
fn ensure_mcp_token(st: &mut AppState) -> Result<(), String> {
    if !st.mcp_token.is_empty() {
        return Ok(());
    }
    let token = strandcut_mcp::http::generate_token()?;
    i18n::save_pref("mcp_token", &token)?;
    st.mcp_token = token;
    Ok(())
}

/// Start the automation server on the configured port.
/// On failure the intent stays on and `mcp_error` carries
/// the reason (settings page + status bar show it).
fn start_mcp(window: &MainWindow, st: &mut AppState) {
    if st.mcp_server.is_some() {
        refresh_mcp_ui(window, st);
        return;
    }
    let result = ensure_mcp_token(st)
        .and_then(|()| strandcut_mcp::http::HttpServer::start(st.mcp_port, st.mcp_token.clone()));
    match result {
        Ok(server) => {
            st.mcp_server = Some(server);
            st.mcp_error.clear();
        }
        Err(message) => {
            st.mcp_error = message;
        }
    }
    refresh_mcp_ui(window, st);
}

/// Stop the automation server: the listener closes
/// synchronously (port free immediately, open connections
/// cut, in-flight tools cancelled); joining the worker
/// happens on a side thread so a tool draining its
/// cancellation never freezes the GUI.
fn stop_mcp(window: &MainWindow, st: &mut AppState) {
    if let Some(mut server) = st.mcp_server.take() {
        server.shutdown_listener();
        std::thread::spawn(move || server.stop());
    }
    st.mcp_error.clear();
    refresh_mcp_ui(window, st);
}

fn poll_model_download(window: &MainWindow, st: &mut AppState) {
    let Some(receiver) = &st.model_events else {
        return;
    };
    let mut done = None;
    loop {
        match receiver.try_recv() {
            Ok(ModelEvent::Progress(message, frac)) => {
                window.set_model_progress(message.into());
                window.set_model_progress_frac(frac);
            }
            Ok(ModelEvent::Done(result)) => {
                done = Some(result);
                break;
            }
            Err(_) => break,
        }
    }
    let Some(result) = done else { return };
    st.model_events = None;
    window.set_model_busy_index(-1);
    window.set_model_progress("".into());
    window.set_model_progress_frac(-1.0);
    refresh_model_cards(window, st);
    refresh_ai_panel(window, st);
    match result {
        Ok(()) => set_status(window, i18n::tr(st.lang, Key::SetModelReady)),
        Err(message) => set_status(window, &message),
    }
}

fn apply_language(window: &MainWindow, st: &AppState) {
    let lang = st.lang;
    // Std-widgets' own strings (StandardButton kinds) follow
    // the bundled zh translations; en is the source language.
    // Best-effort: a missing bundle leaves English labels,
    // never blocks the switch.
    let _ = slint::select_bundled_translation(match lang {
        Lang::Zh => "zh",
        Lang::En => "en",
    });
    let t = |key: Key| -> slint::SharedString { i18n::tr(lang, key).into() };
    window.set_language_index(st.lang_pref.combo_index());
    window.set_t_new(t(Key::New));
    window.set_t_open(t(Key::Open));
    window.set_t_home_welcome(t(Key::HomeWelcome));
    window.set_t_home_new_project(t(Key::HomeNewProject));
    window.set_t_home_open_project(t(Key::HomeOpenProject));
    window.set_t_home_docs(t(Key::HomeDocs));
    window.set_t_home_github(t(Key::HomeGitHub));
    window.set_t_home_report_issue(t(Key::HomeReportIssue));
    window.set_t_home_empty(t(Key::HomeEmpty));
    window.set_t_home_missing(t(Key::HomeMissing));
    window.set_t_home_remove(t(Key::HomeRemove));
    window.set_t_import_media(t(Key::ImportMedia));
    window.set_t_save(t(Key::Save));
    window.set_t_add_title(t(Key::AddTitle));
    window.set_t_add_subtitle(t(Key::AddSubtitle));
    window.set_t_import_subtitles(t(Key::ImportSubtitles));
    window.set_t_export_subtitles(t(Key::ExportSubtitles));
    window.set_t_ai_captions(t(Key::AiCaptions));
    window.set_t_ai_captions_title(t(Key::AiCaptionsTitle));
    window.set_t_ai_model(t(Key::AiModel));
    window.set_t_ai_language(t(Key::AiLanguage));
    window.set_t_ai_lang_auto(t(Key::AiLangAuto));
    window.set_t_ai_lang_zh(t(Key::AiLangZh));
    window.set_t_ai_lang_en(t(Key::AiLangEn));
    window.set_t_ai_scope(t(Key::AiScope));
    window.set_t_ai_scope_timeline(t(Key::AiScopeTimeline));
    window.set_t_ai_scope_clip(t(Key::AiScopeClip));
    window.set_t_ai_go_settings_download(t(Key::AiGoSettingsDownload));
    window.set_t_ai_tts(t(Key::AiTts));
    window.set_t_ai_denoise(t(Key::AiDenoise));
    window.set_t_ai_matte(t(Key::AiMatte));
    window.set_t_ai_upscale(t(Key::AiUpscale));
    window.set_t_ai_stabilize(t(Key::AiStabilize));
    window.set_t_ai_separate(t(Key::AiSeparate));
    window.set_t_ai_tts_text(t(Key::AiTtsText));
    window.set_t_ai_tts_hint(t(Key::AiTtsTextHint));
    window.set_t_ai_voice(t(Key::AiVoice));
    window.set_t_ai_voice_en1(t(Key::AiVoiceEn1));
    window.set_t_ai_voice_en2(t(Key::AiVoiceEn2));
    window.set_t_ai_voice_en3(t(Key::AiVoiceEn3));
    window.set_t_ai_voice_zhf(t(Key::AiVoiceZhF));
    window.set_t_ai_voice_zhm(t(Key::AiVoiceZhM));
    window.set_t_ai_speed(t(Key::AiSpeed));
    window.set_t_ai_strength(t(Key::AiStrength));
    window.set_t_ai_quality(t(Key::AiQuality));
    window.set_t_ai_quality_fast(t(Key::AiQualityFast));
    window.set_t_ai_quality_balanced(t(Key::AiQualityBalanced));
    window.set_t_ai_quality_best(t(Key::AiQualityBest));
    window.set_t_ai_upscale_scale(t(Key::AiUpscaleScale));
    window.set_t_ai_scale_2x(t(Key::AiScale2x));
    window.set_t_ai_scale_4x(t(Key::AiScale4x));
    window.set_t_ai_upscale_hint(t(Key::AiUpscaleHint));
    window.set_t_ai_smooth_strength(t(Key::AiSmoothStrength));
    window.set_t_ai_stabilize_mode(t(Key::AiStabilizeMode));
    window.set_t_ai_mode_crop(t(Key::AiModeCrop));
    window.set_t_ai_mode_black(t(Key::AiModeBlack));
    window.set_t_ai_stabilize_hint(t(Key::AiStabilizeHint));
    window.set_t_ai_separate_tier(t(Key::AiSeparateTier));
    window.set_t_ai_tier_spleeter(t(Key::AiTierSpleeter));
    window.set_t_ai_tier_uvr(t(Key::AiTierUvr));
    window.set_t_ai_separate_mute(t(Key::AiSeparateMute));
    window.set_t_ai_separate_hint(t(Key::AiSeparateHint));
    refresh_ai_tool_panel(window, st);
    window.set_t_canvas(t(Key::Canvas));
    window.set_t_export_mp4(t(Key::ExportMp4));
    window.set_t_cancel_export(t(Key::CancelExport));
    window.set_t_undo(t(Key::Undo));
    window.set_t_redo(t(Key::Redo));
    window.set_t_language(t(Key::Language));
    window.set_t_lang_system(t(Key::LangSystem));
    window.set_t_recover_autosave(t(Key::RecoverAutosave));
    window.set_t_dismiss(t(Key::Dismiss));
    window.set_t_play(t(Key::Play));
    window.set_t_pause(t(Key::Pause));
    window.set_t_split(t(Key::Split));
    window.set_t_delete(t(Key::Delete));
    window.set_t_clear_proxies(t(Key::ClearProxies));
    window.set_t_opacity(t(Key::Opacity));
    window.set_t_fit(t(Key::Fit));
    window.set_t_snap(t(Key::Snap));
    window.set_t_zoom_in(t(Key::ZoomIn));
    window.set_t_zoom_out(t(Key::ZoomOut));
    window.set_t_cat_media(t(Key::CatMedia));
    window.set_t_cat_audio(t(Key::CatAudio));
    window.set_t_cat_text(t(Key::CatText));
    window.set_t_cat_subtitles(t(Key::CatSubtitles));
    window.set_t_cat_effects(t(Key::CatEffects));
    window.set_t_basic(t(Key::BasicProps));
    window.set_t_track_visible(t(Key::TrackVisible));
    window.set_t_track_muted(t(Key::TrackMuted));
    window.set_t_audio_empty(t(Key::AudioEmpty));
    window.set_t_text_hint(t(Key::TextHint));
    window.set_t_effects_hint(t(Key::EffectsHint));
    window.set_t_settings_title(t(Key::Settings));
    window.set_t_set_general(t(Key::SetGeneral));
    window.set_t_set_appearance(t(Key::SetAppearance));
    window.set_t_set_shortcuts(t(Key::SetShortcuts));
    window.set_t_set_transcriber(t(Key::SetTranscriber));
    window.set_t_set_voice(t(Key::SetVoice));
    window.set_t_set_enhance(t(Key::SetEnhance));
    window.set_t_set_automation(t(Key::SetAutomation));
    window.set_t_set_automation_note(t(Key::SetAutomationNote));
    window.set_t_set_mcp_enable(t(Key::SetMcpEnable));
    window.set_t_set_mcp_address(t(Key::SetMcpAddress));
    window.set_t_set_mcp_port(t(Key::SetMcpPort));
    window.set_t_set_mcp_apply_port(t(Key::SetMcpApplyPort));
    window.set_t_set_mcp_token(t(Key::SetMcpToken));
    window.set_t_set_mcp_token_none(t(Key::SetMcpTokenNone));
    window.set_t_set_mcp_show_token(t(Key::SetMcpShowToken));
    window.set_t_set_mcp_hide_token(t(Key::SetMcpHideToken));
    window.set_t_set_mcp_copy_token(t(Key::SetMcpCopyToken));
    window.set_t_set_mcp_regenerate(t(Key::SetMcpRegenerate));
    window.set_t_set_mcp_security_note(t(Key::SetMcpSecurityNote));
    window.set_t_set_version_note(t(Key::SetVersionNote));
    window.set_t_set_check_updates(t(Key::SetCheckUpdates));
    window.set_t_set_checking_updates(t(Key::SetCheckingUpdates));
    window.set_t_set_open_download_page(t(Key::SetOpenDownloadPage));
    window.set_t_set_system_info(t(Key::SetSystemInfo));
    window.set_t_set_copy_system_info(t(Key::SetCopySystemInfo));
    window.set_t_set_open_log_folder(t(Key::SetOpenLogFolder));
    window.set_t_set_open_config_folder(t(Key::SetOpenConfigFolder));
    window.set_t_set_sys_probe_note(t(Key::SetSysProbeNote));
    window.set_t_set_about(t(Key::SetAbout));
    window.set_t_set_click_seek(t(Key::SetClickSeek));
    window.set_t_set_proxy(t(Key::SetProxy));
    window.set_t_set_log_level(t(Key::SetLogLevel));
    window.set_t_set_autosave_interval(t(Key::SetAutosaveInterval));
    window.set_t_set_autosave_versions(t(Key::SetAutosaveVersions));
    window.set_t_set_autosave_note(t(Key::SetAutosaveNote));
    window.set_t_set_accent(t(Key::SetAccent));
    window.set_t_set_accent_blue(t(Key::SetAccentBlue));
    window.set_t_set_accent_green(t(Key::SetAccentGreen));
    window.set_t_set_accent_purple(t(Key::SetAccentPurple));
    window.set_t_set_theme_note(t(Key::SetThemeNote));
    window.set_t_set_models_note(t(Key::SetModelsNote));
    window.set_t_set_download(t(Key::SetDownload));
    window.set_t_set_downloading(t(Key::SetDownloading));
    window.set_t_set_delete_model(t(Key::SetDeleteModel));
    window.set_t_set_model_ready(t(Key::SetModelReady));
    window.set_t_set_model_missing(t(Key::SetModelMissing));
    window.set_t_set_model_corrupt(t(Key::SetModelCorrupt));
    window.set_t_set_model_in_use(t(Key::SetModelInUse));
    window.set_t_set_model_speed(t(Key::SetModelSpeed));
    window.set_t_set_model_local(t(Key::SetModelLocal));
    window.set_t_set_version(t(Key::SetVersion));
    window.set_t_set_license(t(Key::SetLicense));
    window.set_t_title_label(t(Key::TitleLabel));
    window.set_t_subtitle_label(t(Key::SubtitleLabel));
    window.set_t_title_placeholder(t(Key::TitlePlaceholder));
    window.set_t_subtitle_placeholder(t(Key::SubtitlePlaceholder));
    window.set_t_size(t(Key::Size));
    window.set_t_color_white(t(Key::ColorWhite));
    window.set_t_color_yellow(t(Key::ColorYellow));
    window.set_t_color_black(t(Key::ColorBlack));
    window.set_t_color_red(t(Key::ColorRed));
    window.set_t_color_cyan(t(Key::ColorCyan));
    window.set_t_anchor_top(t(Key::AnchorTop));
    window.set_t_anchor_center(t(Key::AnchorCenter));
    window.set_t_anchor_bottom(t(Key::AnchorBottom));
    window.set_t_apply_title(t(Key::ApplyTitle));
    window.set_t_apply_subtitle(t(Key::ApplySubtitle));
    window.set_t_keyframes(t(Key::Keyframes));
    window.set_t_prop_opacity(t(Key::PropOpacity));
    window.set_t_prop_scale(t(Key::PropScale));
    window.set_t_prop_offset_x(t(Key::PropOffsetX));
    window.set_t_prop_offset_y(t(Key::PropOffsetY));
    window.set_t_prop_volume(t(Key::PropVolume));
    window.set_t_prop_speed(t(Key::PropSpeed));
    window.set_t_speed(t(Key::Speed));
    window.set_t_speed_note(t(Key::SpeedNote));
    window.set_t_add_keyframe(t(Key::AddKeyframe));
    window.set_t_delete_keyframe(t(Key::DeleteKeyframe));
    window.set_t_scale(t(Key::Scale));
    window.set_t_volume(t(Key::Volume));
    window.set_t_transition(t(Key::Transition));
    window.set_t_transition_none(t(Key::TransitionNone));
    window.set_t_transition_crossfade(t(Key::TransitionCrossfade));
    window.set_t_transition_dip(t(Key::TransitionDip));
    window.set_t_effects(t(Key::Effects));
    window.set_t_effect_chain_hint(t(Key::EffectChainHint));
    window.set_t_effect_search_hint(t(Key::EffectSearchHint));
    window.set_t_effect_cat_all(t(Key::EffectCatAll));
    window.set_t_effect_cat_creative(t(Key::EffectCatCreative));
    window.set_t_effect_cat_blur(t(Key::EffectCatBlur));
    window.set_t_effect_browser_empty(t(Key::EffectBrowserEmpty));
    window.set_t_color_title(t(Key::ColorTitle));
    // Honest build note: the default build preview does not
    // apply effects; libav preview/export do.
    window.set_t_color_note(if cfg!(feature = "libav") {
        "".into()
    } else {
        t(Key::ColorNoteDefaultBuild)
    });
    window.set_t_color_add(t(Key::ColorAddSection));
    window.set_t_color_remove(t(Key::ColorRemoveSection));
    window.set_t_lut_choose(t(Key::LutChoose));
    window.set_t_lut_clear(t(Key::LutClear));
    window.set_t_curve_master(t(Key::CurveMaster));
    window.set_t_curve_red(t(Key::CurveRed));
    window.set_t_curve_green(t(Key::CurveGreen));
    window.set_t_curve_blue(t(Key::CurveBlue));
    window.set_t_curve_hint(t(Key::CurveHint));
    window.set_t_curve_delete_point(t(Key::CurveDeletePoint));
    window.set_t_curve_reset(t(Key::CurveReset));
    window.set_t_scopes_title(t(Key::ScopesTitle));
    window.set_t_scopes_histogram(t(Key::ScopesHistogram));
    window.set_t_scopes_waveform(t(Key::ScopesWaveform));
    window.set_t_scopes_note(scopes_note(st).into());
    window.set_t_mixer_title(t(Key::MixerTitle));
    window.set_t_mixer_note(t(Key::MixerNote));
    window.set_t_mixer_mute(t(Key::MixerMute));
    window.set_t_mixer_solo(t(Key::MixerSolo));
    window.set_t_mixer_pan(t(Key::MixerPan));
    window.set_t_mixer_gain(t(Key::MixerGain));
    window.set_t_loudness_title(t(Key::LoudnessTitle));
    window.set_t_loudness_momentary(t(Key::LoudnessMomentary));
    window.set_t_loudness_integrated(t(Key::LoudnessIntegrated));
    window.set_t_loudness_true_peak(t(Key::LoudnessTruePeak));
    window.set_t_loudness_note(t(Key::LoudnessNote));
    window.set_t_easing_label(t(Key::EasingLabel));
    window.set_t_easing_linear(t(Key::EasingLinear));
    window.set_t_easing_ease_in(t(Key::EasingEaseIn));
    window.set_t_easing_ease_out(t(Key::EasingEaseOut));
    window.set_t_easing_ease_in_out(t(Key::EasingEaseInOut));
    window.set_t_easing_hold(t(Key::EasingHold));
    window.set_t_easing_bezier(t(Key::EasingBezier));
    window.set_t_easing_no_keyframe(t(Key::EasingNoKeyframe));
    window.set_t_bezier_hint(t(Key::BezierHint));
    window.set_t_canvas_settings(t(Key::CanvasSettings));
    window.set_t_preset(t(Key::Preset));
    window.set_t_custom(t(Key::Custom));
    window.set_t_preset_vertical(t(Key::PresetVertical));
    window.set_t_preset_square(t(Key::PresetSquare));
    window.set_t_width(t(Key::Width));
    window.set_t_height(t(Key::Height));
    window.set_t_frame_rate(t(Key::FrameRate));
    window.set_t_fps_placeholder(t(Key::FpsCustomPlaceholder));
    window.set_t_canvas_note(t(Key::CanvasNote));
    window.set_t_match_first_media(t(Key::MatchFirstMedia));
    window.set_t_export_settings(t(Key::ExportSettings));
    window.set_t_resolution(t(Key::Resolution));
    window.set_t_follow_canvas(t(Key::FollowCanvas));
    window.set_t_res_720(t(Key::Res720));
    window.set_t_res_1080(t(Key::Res1080));
    window.set_t_res_4k(t(Key::Res4k));
    window.set_t_quality_crf(t(Key::QualityCrf));
    window.set_t_crf_note(t(Key::CrfNote));
    window.set_t_codec(t(Key::Codec));
    window.set_t_subtitles(t(Key::Subtitles));
    window.set_t_subtitle_burn(t(Key::SubtitleBurn));
    window.set_t_subtitle_embed(t(Key::SubtitleEmbed));
    window.set_t_subtitle_both(t(Key::SubtitleBoth));
    window.set_t_subtitle_none(t(Key::SubtitleNone));
    window.set_t_encoder(t(Key::Encoder));
    window.set_t_software_encoder(t(Key::SoftwareEncoder));
    window.set_t_software_encoder_hevc(t(Key::SoftwareEncoderHevc));
    window.set_t_software_encoder_av1(t(Key::SoftwareEncoderAv1));
    window.set_t_audio_bitrate(t(Key::AudioBitrate));
    window.set_t_close(t(Key::Close));
    window.set_t_export(t(Key::Export));
    window.set_t_exporting(t(Key::Exporting));
    window.set_t_media_library(t(Key::MediaLibrary));
    window.set_t_resize_library(t(Key::ResizeLibraryPane));
    window.set_t_resize_inspector(t(Key::ResizeInspectorPane));
    window.set_t_resize_timeline(t(Key::ResizeTimeline));
    window.set_t_add_track(t(Key::AddTrack));
    window.set_t_mix_tab(t(Key::MixTab));
    window.set_t_inspector(t(Key::Inspector));
    window.set_t_library_empty(t(Key::LibraryEmpty));
    window.set_t_library_hint(t(Key::LibraryHint));
    window.set_t_inspector_empty(t(Key::InspectorEmpty));
    window.set_t_jump_start(t(Key::JumpStart));
    window.set_t_jump_end(t(Key::JumpEnd));
    window.set_t_markers(t(Key::Markers));
    window.set_t_add_marker(t(Key::AddMarker));
    window.set_t_apply_marker(t(Key::ApplyMarker));
    window.set_t_delete_marker(t(Key::DeleteMarker));
    window.set_t_prev_marker(t(Key::PrevMarker));
    window.set_t_next_marker(t(Key::NextMarker));
    window.set_t_markers_empty(t(Key::MarkersEmpty));
    window.set_t_color_green(t(Key::ColorGreen));
    window.set_t_color_purple(t(Key::ColorPurple));
    window.set_t_history(t(Key::History));
    window.set_t_history_empty(t(Key::HistoryEmpty));
    window.set_proxy_label(
        i18n::tr(
            lang,
            if st.proxies.is_enabled() {
                Key::ProxyOn
            } else {
                Key::ProxyOff
            },
        )
        .into(),
    );
    refresh_proxy_cache_label(window, st);
    window.set_t_sc_hint(t(Key::ScEditHint));
    window.set_t_sc_unbind(t(Key::ScUnbind));
    window.set_t_sc_capturing(t(Key::ScCapturing));
    window.set_t_sc_fixed_note(t(Key::ScFixedNote));
    window.set_t_meters_title(t(Key::MetersTitle));
    window.set_t_meters_no_signal(t(Key::MetersNoSignal));
    // Workspace tab labels derive from the registry command
    // labels (strip the " workspace" / "工作区" suffix).
    let ws_label = |index: usize| -> slint::SharedString {
        let meta = registry_command(WORKSPACE_COMMANDS[index]).expect("workspace command");
        meta.label(ui_lang(lang))
            .trim_end_matches(" workspace")
            .trim_end_matches("工作区")
            .to_string()
            .into()
    };
    window.set_t_ws_editing(ws_label(0));
    window.set_t_ws_assembly(ws_label(1));
    window.set_t_ws_color(ws_label(2));
    window.set_t_ws_effects(ws_label(3));
    window.set_t_ws_audio(ws_label(4));
    window.set_t_ws_subtitles(ws_label(5));
    window.set_t_program_title(i18n::tr(lang, Key::ProgramMonitor).into());
    refresh_command_tooltips(window, st);
    refresh_shortcut_rows(window, st);
    refresh_model_cards(window, st);
    refresh_mcp_ui(window, st);
    refresh_update_ui(window, st);
    if system_info_pushed() {
        refresh_system_info(window, st);
    }
    window.set_status(i18n::tr(lang, Key::Ready).into());
}

/// Map the app language onto the registry's.
fn ui_lang(lang: Lang) -> UiLang {
    match lang {
        Lang::En => UiLang::En,
        Lang::Zh => UiLang::Zh,
    }
}

/// Enablement snapshot for registry disabled reasons.
fn command_context(st: &AppState) -> CommandContext {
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
fn refresh_command_tooltips(window: &MainWindow, st: &AppState) {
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
fn refresh_shortcut_rows(window: &MainWindow, st: &AppState) {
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

fn persist_keymap(window: &MainWindow, st: &AppState) {
    if let Err(message) = i18n::save_pref_block(&["shortcut."], &st.keymap.to_pref_lines()) {
        set_status(window, &message);
    }
}

fn persist_layout(st: &AppState) {
    let _ = i18n::save_pref_block(
        &["workspace=", "layout.", "timeline_height="],
        &st.layout.to_pref_lines(),
    );
}

/// Push the active workspace layout into the window.
fn apply_layout(window: &MainWindow, st: &AppState) {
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
fn sync_layout_from_window(window: &MainWindow, st: &mut AppState) {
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

fn switch_workspace(window: &MainWindow, st: &mut AppState, index: usize) {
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
fn project_display_name(lang: Lang, stored: &str) -> String {
    if is_untitled_name(stored) {
        i18n::tr(lang, Key::Untitled).to_string()
    } else {
        stored.to_string()
    }
}

fn is_untitled_name(stored: &str) -> bool {
    stored == "Untitled" || stored == "未命名"
}

/// Native window title. An untitled, never-saved project shows
/// just "Strandcut" (no "未命名 * —" redundancy, dirty or not);
/// a named project shows "name — Strandcut" and a saved project
/// its file name, each with the dirty `*` marker when dirty.
fn window_title(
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

/// Ask the proxy manager for proxies for every high-resolution
/// media item (non-blocking; generation runs on its worker).
/// Called on import/open/recover and when proxies are toggled on.
fn request_proxies(st: &mut AppState) {
    for (_, path, width, height) in st.session.media_items() {
        if let (Some(width), Some(height)) = (width, height) {
            st.proxies.request(&path, width, height);
        }
    }
}

/// One-line proxy summary; also the transition-detection key.
fn proxy_summary(st: &AppState) -> String {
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
fn poll_proxies(window: &MainWindow, st: &mut AppState) {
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
fn poll_still_events(window: &MainWindow, st: &mut AppState) {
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
fn clamp_scroll(st: &mut AppState) {
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    st.scroll_offset_secs =
        geometry::clamp_scroll_offset(st.scroll_offset_secs, st.session.duration_secs(), viewport);
}

/// During playback, page the viewport so the playhead stays
/// visible (follow mode). Full refresh only when the offset
/// actually changes; otherwise just the playhead moves.
fn follow_playhead(window: &MainWindow, st: &mut AppState) {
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

fn stop_playback(window: &MainWindow, st: &mut AppState) {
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
fn start_normal_playback(window: &MainWindow, st: &mut AppState) -> bool {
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
fn shuttle_press(window: &MainWindow, st: &mut AppState, key: char) {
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
fn fingerprint_cached(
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
fn poll_timeline_media(window: &MainWindow, st: &mut AppState) {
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

/// Rebuild clip/track/tick models and labels from the session.
/// Clips outside the visible window are culled (not sent to the
/// view); a clip being dragged renders at its preview placement.
fn refresh(window: &MainWindow, st: &mut AppState) {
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
fn def_label(lang: Lang, def: &strandcut_core::EffectDef) -> &'static str {
    match lang {
        Lang::En => def.label_en,
        Lang::Zh => def.label_zh,
    }
}

fn category_label(lang: Lang, category: EffectCategory) -> &'static str {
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
fn param_value_text(value: f64) -> String {
    format!("{value:.2}")
}

/// Inspector effect-chain rows generated from the definition
/// table: one header per effect, one slider per parameter.
fn effect_chain_rows(lang: Lang, clip: &strandcut_core::Clip) -> Vec<EffectRowView> {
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
fn refresh_effect_browser(window: &MainWindow, st: &AppState) {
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

/// Color workspace sections in pane order.
const COLOR_SECTIONS: [(EffectKind, Key); 6] = [
    (EffectKind::Grade, Key::ColorSectionBasic),
    (EffectKind::Lut, Key::ColorSectionCreative),
    (EffectKind::Curves, Key::ColorSectionCurves),
    (EffectKind::ColorWheels, Key::ColorSectionWheels),
    (EffectKind::HslSecondary, Key::ColorSectionHsl),
    (EffectKind::Vignette, Key::ColorSectionVignette),
];

fn color_section_kind(section: i32) -> Option<EffectKind> {
    COLOR_SECTIONS
        .get(section.max(0) as usize)
        .map(|(kind, _)| *kind)
}

/// Curve-editor points for the current channel (identity
/// channels show the two endpoints so dragging can start).
fn curve_editor_points(st: &AppState) -> Vec<(f64, f64)> {
    let curve = st.session.selected_curve();
    let points = curve.channel(st.curve_channel);
    if points.is_empty() {
        vec![(0.0, 0.0), (1.0, 1.0)]
    } else {
        points.clone()
    }
}

/// Sampled SVG path for the current curve channel
/// (0..100 viewbox, y flipped).
fn curve_path_commands(st: &AppState) -> String {
    let curve = st.session.selected_curve();
    let mut path = String::new();
    for i in 0..=64 {
        let x = i as f64 / 64.0;
        let y = curve.evaluate(st.curve_channel, x).clamp(0.0, 1.0);
        path.push_str(&format!(
            "{}{:.1} {:.1} ",
            if i == 0 { "M " } else { "L " },
            x * 100.0,
            (1.0 - y) * 100.0
        ));
    }
    path
}

/// Color pane rows: six section headers; expanded sections
/// add parameter sliders (LUT file row / curve editor
/// included). No selected clip = one honest note row.
fn refresh_color_pane(window: &MainWindow, st: &AppState) {
    window.set_curve_channel(st.curve_channel as i32);
    let mut rows: Vec<ColorRowView> = Vec::new();
    if st.session.selected_clip().is_none() {
        rows.push(ColorRowView {
            kind: 4,
            section: 0,
            param_index: -1,
            label: i18n::tr(st.lang, Key::ColorNoClip).into(),
            value: 0.0,
            minimum: 0.0,
            maximum: 1.0,
            value_text: "".into(),
            enabled: false,
            has_effect: false,
            expanded: false,
        });
        window.set_color_rows(ModelRc::new(VecModel::from(rows)));
        window.set_curve_points(ModelRc::new(VecModel::from(Vec::<CurvePointView>::new())));
        return;
    }
    for (section, (kind, title_key)) in COLOR_SECTIONS.iter().enumerate() {
        let effect = st.session.color_effect(*kind);
        let expanded = st.color_expanded[section];
        rows.push(ColorRowView {
            kind: 0,
            section: section as i32,
            param_index: -1,
            label: i18n::tr(st.lang, *title_key).into(),
            value: 0.0,
            minimum: 0.0,
            maximum: 1.0,
            value_text: "".into(),
            enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
            has_effect: effect.is_some(),
            expanded,
        });
        if !expanded {
            continue;
        }
        if *kind == EffectKind::Lut {
            let label = match effect.as_ref().and_then(|e| e.lut_path.clone()) {
                Some(path) => path,
                None => i18n::tr(st.lang, Key::LutNone).to_string(),
            };
            rows.push(ColorRowView {
                kind: 3,
                section: section as i32,
                param_index: -1,
                label: label.into(),
                value: 0.0,
                minimum: 0.0,
                maximum: 1.0,
                value_text: "".into(),
                enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
                has_effect: effect
                    .as_ref()
                    .map(|e| e.lut_path.is_some())
                    .unwrap_or(false),
                expanded: true,
            });
        }
        if *kind == EffectKind::Curves {
            rows.push(ColorRowView {
                kind: 2,
                section: section as i32,
                param_index: -1,
                label: "".into(),
                value: 0.0,
                minimum: 0.0,
                maximum: 1.0,
                value_text: "".into(),
                enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
                has_effect: effect.is_some(),
                expanded: true,
            });
        }
        for (param_index, param) in kind.def().params.iter().enumerate() {
            let value = effect
                .as_ref()
                .map(|e| e.param(param_index))
                .unwrap_or(param.neutral);
            rows.push(ColorRowView {
                kind: 1,
                section: section as i32,
                param_index: param_index as i32,
                label: match st.lang {
                    Lang::En => param.label_en,
                    Lang::Zh => param.label_zh,
                }
                .into(),
                value: value as f32,
                minimum: param.min as f32,
                maximum: param.max as f32,
                value_text: param_value_text(value).into(),
                enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
                has_effect: effect.is_some(),
                expanded: true,
            });
        }
    }
    window.set_color_rows(ModelRc::new(VecModel::from(rows)));
    let points: Vec<CurvePointView> = curve_editor_points(st)
        .into_iter()
        .enumerate()
        .map(|(index, (x, y))| CurvePointView {
            x: x as f32,
            y: y as f32,
            index: index as i32,
            selected: st.curve_selected_point == Some(index),
        })
        .collect();
    window.set_curve_points(ModelRc::new(VecModel::from(points)));
    window.set_curve_path(curve_path_commands(st).into());
}

/// Mixer strips in display-track order (model index kept
/// for callbacks), levels from the decaying display map.
fn refresh_mixer(window: &MainWindow, st: &AppState) {
    let mut strips = Vec::new();
    if let Ok(timeline) = st.session.project().active_timeline() {
        for &index in &display_track_order(timeline) {
            let track = &timeline.tracks[index];
            let (left, right) = st.mixer_levels.get(&index).copied().unwrap_or((0.0, 0.0));
            strips.push(MixerStripView {
                track_index: index as i32,
                label: i18n::track_display_name(st.lang, &track.name).into(),
                gain_db: gain_to_db(track.gain) as f32,
                pan: track.pan as f32,
                muted: track.muted,
                solo: track.solo,
                level_left: left,
                level_right: right,
                has_level: left > 0.001 || right > 0.001,
            });
        }
    }
    window.set_mixer_strips(ModelRc::new(VecModel::from(strips)));
}

/// (pan, solo) of a model track, for mixer callbacks that
/// change only the fader.
fn track_mix_of(st: &AppState, index: usize) -> Option<(f64, bool)> {
    let timeline = st.session.project().active_timeline().ok()?;
    let track = timeline.tracks.get(index)?;
    Some((track.pan, track.solo))
}

/// (gain, solo) of a model track (pan callback).
fn track_gain_solo_of(st: &AppState, index: usize) -> Option<(f64, bool)> {
    let timeline = st.session.project().active_timeline().ok()?;
    let track = timeline.tracks.get(index)?;
    Some((track.gain, track.solo))
}

/// (gain, pan, solo) of a model track (solo callback).
fn track_mix_full_of(st: &AppState, index: usize) -> Option<(f64, f64, bool)> {
    let timeline = st.session.project().active_timeline().ok()?;
    let track = timeline.tracks.get(index)?;
    Some((track.gain, track.pan, track.solo))
}

/// Easing selector state for the inspector's current
/// keyframe property.
fn refresh_easing(window: &MainWindow, st: &AppState) {
    let property = property_from_index(window.get_keyframe_property_index());
    match st.session.selected_keyframe_easing(property) {
        Some((_, easing, handles)) => {
            window.set_has_keyframe_easing(true);
            window.set_easing_index(
                Easing::ALL.iter().position(|e| *e == easing).unwrap_or(0) as i32,
            );
            let handles = handles.unwrap_or(BEZIER_DEFAULT_HANDLES);
            window.set_bezier_x1(handles[0] as f32);
            window.set_bezier_y1(handles[1] as f32);
            window.set_bezier_x2(handles[2] as f32);
            window.set_bezier_y2(handles[3] as f32);
            window.set_bezier_path(bezier_path_commands(handles).into());
        }
        None => {
            window.set_has_keyframe_easing(false);
            window.set_easing_index(0);
        }
    }
}

/// Sampled cubic-bezier easing path (0..100 viewbox).
fn bezier_path_commands(handles: [f64; 4]) -> String {
    let mut path = String::new();
    for i in 0..=48 {
        let x = i as f64 / 48.0;
        let y = cubic_bezier_ease(handles, x).clamp(0.0, 1.0);
        path.push_str(&format!(
            "{}{:.1} {:.1} ",
            if i == 0 { "M " } else { "L " },
            x * 100.0,
            (1.0 - y) * 100.0
        ));
    }
    path
}

/// Keyframe property by inspector picker index (shared by
/// callbacks and the easing refresh).
fn property_from_index(index: i32) -> KeyframeProperty {
    match index {
        1 => KeyframeProperty::Scale,
        2 => KeyframeProperty::OffsetX,
        3 => KeyframeProperty::OffsetY,
        4 => KeyframeProperty::Volume,
        5 => KeyframeProperty::Speed,
        _ => KeyframeProperty::Opacity,
    }
}

/// Scopes note for the current build/state (honest: the
/// default build has no composited frame to measure).
fn scopes_note(st: &AppState) -> &'static str {
    if st.has_scopes {
        ""
    } else if cfg!(feature = "libav") {
        i18n::tr(st.lang, Key::ScopesNoFrame)
    } else {
        i18n::tr(st.lang, Key::ScopesNoteDefaultBuild)
    }
}

/// Cheap frame signature for scopes de-duplication.
fn frame_signature(frame: &RgbaFrame) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let step = (frame.data.len() / 4096).max(1);
    for byte in frame.data.iter().step_by(step) {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^ ((frame.width as u64) << 32) ^ frame.height as u64
}

/// Record the latest composited Program frame; in the
/// Color workspace, queue it for scope computation
/// (background worker, latest-wins). Only the libav build
/// produces composited frames.
#[cfg_attr(not(feature = "libav"), allow(dead_code))]
fn note_program_frame(st: &mut AppState, frame: RgbaFrame) {
    let signature = frame_signature(&frame);
    if st.layout.current == strandcut_app::layout::WS_COLOR
        && signature != st.scopes_frame_sig
        && st.scopes_worker.request(frame.clone())
    {
        st.scopes_frame_sig = signature;
    }
    st.last_program_frame = Some(frame);
}

/// Poll the scopes worker; paint finished grids.
fn poll_scopes(window: &MainWindow, st: &mut AppState) {
    // Entering Color with a frame already on screen:
    // request scopes for it once.
    if st.layout.current == strandcut_app::layout::WS_COLOR && !st.has_scopes {
        if let Some(frame) = &st.last_program_frame {
            let signature = frame_signature(frame);
            if signature != st.scopes_frame_sig && st.scopes_worker.request(frame.clone()) {
                st.scopes_frame_sig = signature;
            }
        }
    }
    if let Some(result) = st.scopes_worker.poll() {
        let to_image = |frame: &RgbaFrame| {
            slint::Image::from_rgba8(
                slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    &frame.data,
                    frame.width,
                    frame.height,
                ),
            )
        };
        window.set_scopes_histogram_image(to_image(&result.histogram));
        window.set_scopes_waveform_image(to_image(&result.waveform));
        window.set_has_scopes(true);
        st.has_scopes = true;
        window.set_scopes_sampled_label(
            i18n::trf(
                st.lang,
                Key::ScopesSampled,
                &[
                    &result.data.sampled.to_string(),
                    &result.data.frame_width.to_string(),
                    &result.data.frame_height.to_string(),
                ],
            )
            .into(),
        );
        window.set_t_scopes_note("".into());
    }
}

fn refresh_playhead(window: &MainWindow, st: &AppState) {
    window.set_playhead_x(geometry::time_to_x(
        st.session.playhead_secs,
        st.px_per_sec,
        st.scroll_offset_secs,
    ));
    window
        .set_timecode(geometry::format_timecode(st.session.playhead_secs, st.session.fps()).into());
    refresh_overlay(window, st);
}

/// Title overlay for the playhead position. Font size is in
/// canvas pixels, scaled to the preview by canvas height
/// (approximation; export burns at full canvas resolution).
fn refresh_overlay(window: &MainWindow, st: &AppState) {
    let (canvas_w, canvas_h, _) = st.session.canvas();
    window.set_canvas_width(canvas_w.max(1) as f32);
    window.set_canvas_height(canvas_h.max(1) as f32);
    match st.session.title_at(st.session.playhead_secs) {
        Some(clip) => {
            let style = clip.title_style();
            let eval = clip.evaluated_at(st.session.playhead_secs);
            window.set_has_overlay(true);
            window.set_overlay_text(clip.text.clone().unwrap_or_default().into());
            window.set_overlay_font_size_px(style.font_size_px as f32);
            window.set_overlay_color(parse_hex_color(&style.color));
            window.set_overlay_opacity(eval.opacity as f32);
            window.set_overlay_offset_x(eval.offset_x as f32);
            window.set_overlay_offset_y(eval.offset_y as f32);
            window.set_overlay_anchor(match style.anchor {
                TitleAnchor::Top => 0,
                TitleAnchor::Center => 1,
                TitleAnchor::Bottom => 2,
            });
            window.set_overlay_align(match style.align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            });
            window.set_overlay_has_bg(style.box_background);
            window.set_overlay_bg_color(parse_hex_color_rgba(
                style.background_color.as_deref().unwrap_or("#00000080"),
            ));
        }
        None => window.set_has_overlay(false),
    }
    // Subtitle cue overlay: full style, keyframes, and optional custom background
    // matching the real video canvas rect 1:1 with export.
    match st.session.subtitle_at(st.session.playhead_secs) {
        Some(clip) => {
            let style = clip.title_style();
            let eval = clip.evaluated_at(st.session.playhead_secs);
            window.set_has_subtitle_overlay(true);
            window.set_subtitle_overlay_text(clip.text.clone().unwrap_or_default().into());
            window.set_subtitle_overlay_font_size_px(style.font_size_px as f32);
            window.set_subtitle_overlay_color(parse_hex_color(&style.color));
            window.set_subtitle_overlay_opacity(eval.opacity as f32);
            window.set_subtitle_overlay_offset_x(eval.offset_x as f32);
            window.set_subtitle_overlay_offset_y(eval.offset_y as f32);
            window.set_subtitle_overlay_anchor(match style.anchor {
                TitleAnchor::Top => 0,
                TitleAnchor::Center => 1,
                TitleAnchor::Bottom => 2,
            });
            window.set_subtitle_overlay_align(match style.align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            });
            window.set_subtitle_overlay_has_bg(style.box_background);
            window.set_subtitle_overlay_bg_color(parse_hex_color_rgba(
                style.background_color.as_deref().unwrap_or("#00000080"),
            ));
        }
        None => window.set_has_subtitle_overlay(false),
    }
}

fn rgba_image_from_pixels(width: u32, height: u32, bytes: &[u8]) -> slint::Image {
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
    buffer.make_mut_bytes().copy_from_slice(bytes);
    slint::Image::from_rgba8(buffer)
}

fn sync_title_color_pickers(window: &MainWindow, style: &TextStyle) {
    // Text color picker
    let (fr, fg, fb, _) =
        strandcut_app::palette::parse_hex_rgba(&style.color).unwrap_or((255, 255, 255, 255));
    let (fh, fs, fv) = strandcut_app::palette::rgb_to_hsv(fr, fg, fb);
    window.set_title_fg_color(slint::Color::from_rgb_u8(fr, fg, fb));
    window.set_title_fg_hex(strandcut_app::palette::format_hex_rgb(fr, fg, fb).into());
    window.set_title_fg_hue(fh);
    window.set_title_fg_sat(fs);
    window.set_title_fg_val(fv);
    let fg_sv = strandcut_app::palette::build_sv_square_pixels(fh, 48);
    window.set_title_fg_sv_image(rgba_image_from_pixels(48, 48, &fg_sv));

    // Background color picker
    window.set_title_bg_enabled(style.box_background);
    let bg_hex = style.background_color.as_deref().unwrap_or("#00000080");
    let (br, bg, bb, ba) = strandcut_app::palette::parse_hex_rgba(bg_hex).unwrap_or((0, 0, 0, 128));
    let (bh, bs, bv) = strandcut_app::palette::rgb_to_hsv(br, bg, bb);
    window.set_title_bg_color(slint::Color::from_argb_u8(ba, br, bg, bb));
    window.set_title_bg_hex(strandcut_app::palette::format_hex_rgba(br, bg, bb, ba).into());
    window.set_title_bg_hue(bh);
    window.set_title_bg_sat(bs);
    window.set_title_bg_val(bv);
    window.set_title_bg_alpha(f32::from(ba) / 255.0);
    let bg_sv = strandcut_app::palette::build_sv_square_pixels(bh, 48);
    window.set_title_bg_sv_image(rgba_image_from_pixels(48, 48, &bg_sv));
}

fn parse_hex_color_rgba(hex: &str) -> slint::Color {
    let hex = hex.trim_start_matches('#');
    if hex.len() == 8 {
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(0);
        let a = u8::from_str_radix(&hex[6..8], 16).unwrap_or(128);
        slint::Color::from_argb_u8(a, r, g, b)
    } else {
        let c = parse_hex_color(hex);
        slint::Color::from_argb_u8(165, c.red(), c.green(), c.blue())
    }
}

fn parse_hex_color(hex: &str) -> slint::Color {
    let hex = hex.trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).unwrap_or(0xFF_FFFF);
    slint::Color::from_rgb_u8(
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    )
}

/// Show the preview frame at the playhead, honoring cache + debounce.
fn update_preview(window: &MainWindow, st: &mut AppState) {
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
fn refresh_source_monitor(window: &MainWindow, st: &AppState) {
    let session = &st.session;
    window.set_tool_index(st.tool.index());
    let video_target = i18n::track_display_name(st.lang, &session.target_track_name(true));
    let audio_target = i18n::track_display_name(st.lang, &session.target_track_name(false));
    window.set_video_target_label(i18n::trf(st.lang, Key::PatchVideo, &[&video_target]).into());
    window.set_audio_target_label(i18n::trf(st.lang, Key::PatchAudio, &[&audio_target]).into());
}

/// No-op in single-monitor mode (Source monitor UI was removed).
fn update_source_preview(_window: &MainWindow, _st: &mut AppState) {}

#[cfg(feature = "libav")]
fn poll_source_still_events(_window: &MainWindow, _st: &mut AppState) {}

#[cfg(not(feature = "libav"))]
fn update_preview_subprocess(window: &MainWindow, st: &mut AppState) {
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
fn update_preview_libav(window: &MainWindow, st: &mut AppState) {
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
fn request_stills_libav(st: &mut AppState) {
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
fn show_rgba_frame(window: &MainWindow, frame: &RgbaFrame) {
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
fn tick_player(window: &MainWindow, st: &mut AppState, now: Instant) {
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
            set_status(window, i18n::localize_error(st.lang, &message));
        }
    }
}

#[cfg_attr(feature = "libav", allow(dead_code))]
fn extract_and_show(window: &MainWindow, st: &mut AppState, key: FrameKey, source: &Path) {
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
fn show_frame(window: &MainWindow, st: &mut AppState, key: FrameKey, path: &Path) {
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

/// Fill the canvas panel from the session's current canvas.
fn populate_canvas_panel(window: &MainWindow, st: &AppState) {
    let (width, height, fps) = st.session.canvas();
    window.set_canvas_preset_index(
        strandcut_app::settings::canvas_preset_index(width, height) as i32,
    );
    window.set_canvas_width_text(width.to_string().into());
    window.set_canvas_height_text(height.to_string().into());
    window.set_canvas_fps_text(strandcut_app::settings::format_fps(fps).into());
    window.set_canvas_fps_index(
        strandcut_app::settings::FPS_PRESETS
            .iter()
            .position(|&preset| (preset - fps).abs() < 1e-9)
            .unwrap_or(2) as i32,
    );
    window.set_canvas_error("".into());
}

/// Rough size estimate line for the export panel (labeled rough:
/// CRF is a quality target, not a bitrate).
fn refresh_export_estimate(window: &MainWindow, st: &AppState) {
    let prefs = st.session.export_preferences();
    let (canvas_w, canvas_h, canvas_fps) = st.session.canvas();
    let (width, height) = prefs.resolved_dimensions(canvas_w, canvas_h);
    let fps = prefs.resolved_fps(canvas_fps);
    let duration = st.session.duration_secs();
    let bytes = strandcut_app::settings::estimate_export_bytes(
        duration,
        width,
        height,
        fps,
        prefs.crf,
        prefs.audio_bitrate_kbps,
        prefs.codec,
    );
    window.set_export_estimate(
        i18n::trf(
            st.lang,
            Key::ExportEstimate,
            &[
                &width.to_string(),
                &height.to_string(),
                &strandcut_app::settings::format_fps(fps),
                &strandcut_app::settings::format_bytes(bytes),
            ],
        )
        .into(),
    );
}

/// Fill the export panel from the project's persisted preferences.
fn populate_export_panel(window: &MainWindow, st: &AppState) {
    let prefs = st.session.export_preferences();
    let (resolution, fps, encoder, audio, codec, subtitles) =
        strandcut_app::settings::export_combo_indices(&prefs);
    window.set_export_resolution_index(resolution as i32);
    window.set_export_fps_index(fps as i32);
    window.set_export_crf(prefs.crf as f32);
    window.set_export_encoder_index(encoder as i32);
    window.set_export_audio_index(audio as i32);
    window.set_export_codec_index(codec as i32);
    window
        .set_export_container_index(strandcut_app::settings::export_container_index(&prefs) as i32);
    window.set_export_pix_fmt_index(strandcut_app::settings::export_pixel_format_index(&prefs) as i32);
    window.set_is_zh(st.lang == Lang::Zh);
    window.set_export_subtitle_index(subtitles as i32);
    // Hardware encoders are a libav-build feature. In the
    // default build the choice is disabled and explained, never
    // silently ignored; a hardware encoder persisted by a libav
    // build makes the subprocess exporter fail explicitly.
    #[cfg(feature = "libav")]
    {
        window.set_export_encoder_enabled(true);
        window.set_export_note(i18n::tr(st.lang, Key::ExportNoteLibav).into());
    }
    #[cfg(not(feature = "libav"))]
    {
        window.set_export_encoder_enabled(false);
        window.set_export_note(i18n::tr(st.lang, Key::ExportNoteDefault).into());
    }
    refresh_export_estimate(window, st);
}

/// After any edit: refresh models and preview.
fn after_edit(window: &MainWindow, st: &mut AppState) {
    // Edits invalidate the player's segment snapshot: stop playback.
    stop_playback(window, st);
    refresh(window, st);
    update_preview(window, st);
}

/// ,/. nudge with status reporting.
fn nudge(window: &MainWindow, st: &mut AppState, frames: i32) {
    match st.session.nudge_selected(frames) {
        Ok(true) => {
            after_edit(window, st);
            set_status(
                window,
                i18n::trf(st.lang, Key::Nudged, &[&frames.to_string()]),
            );
        }
        Ok(false) => {}
        Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
    }
}

/// M key / tray / panel: add a point marker at the playhead
/// with a localized default name, select it for editing.
fn add_marker_at_playhead(window: &MainWindow, st: &mut AppState) {
    let name = i18n::trf(
        st.lang,
        Key::MarkerDefault,
        &[&(st.session.markers().len() + 1).to_string()],
    );
    match st
        .session
        .add_marker_at_playhead(name, MARKER_COLORS[0].to_string())
    {
        Ok(marker_id) => {
            st.selected_marker = Some(marker_id);
            let at = format!("{:.2}", st.session.playhead_secs);
            after_edit(window, st);
            set_status(window, i18n::trf(st.lang, Key::MarkerAdded, &[&at]));
        }
        Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
    }
}

/// Shift+M / Ctrl+Shift+M: jump to the next/previous marker.
fn jump_to_marker(window: &MainWindow, st: &mut AppState, next: bool) {
    let target = if next {
        st.session.next_marker_time()
    } else {
        st.session.prev_marker_time()
    };
    let Some(time) = target else {
        set_status(
            window,
            i18n::tr(
                st.lang,
                if next {
                    Key::MarkerNoNext
                } else {
                    Key::MarkerNoPrev
                },
            ),
        );
        return;
    };
    let marker = st
        .session
        .markers()
        .into_iter()
        .find(|m| (m.time_secs - time).abs() < 1e-9);
    if let Some(marker) = &marker {
        st.selected_marker = Some(marker.id);
    }
    jump_playhead(window, st, time);
    refresh(window, st);
    let name = marker.map(|m| m.name).unwrap_or_default();
    set_status(
        window,
        i18n::trf(st.lang, Key::MarkerJumped, &[&name, &format!("{time:.2}")]),
    );
}

/// Real external targets for the home left rail (home plan
/// §4): documentation (repo README), the GitHub repo, and
/// its issue tracker. No placeholder links.
const HOME_LINKS: [&str; 3] = [
    "https://github.com/njunyu/Strandcut#readme",
    "https://github.com/njunyu/Strandcut",
    "https://github.com/njunyu/Strandcut/issues",
];

/// System-browser opener command per OS (pure, unit-tested;
/// no extra dependency for three fixed URLs). Windows uses
/// rundll32 so no console window flashes from the GUI
/// subsystem binary.
fn open_url_command(url: &str, os: &str) -> (String, Vec<String>) {
    match os {
        "windows" => (
            "rundll32".to_string(),
            vec!["url.dll,FileProtocolHandler".to_string(), url.to_string()],
        ),
        "macos" => ("open".to_string(), vec![url.to_string()]),
        _ => ("xdg-open".to_string(), vec![url.to_string()]),
    }
}

fn open_url(url: &str) -> Result<(), String> {
    let (program, args) = open_url_command(url, std::env::consts::OS);
    std::process::Command::new(&program)
        .args(&args)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{program}: {e}"))
}

/// Commands allowed from the keyboard on the home page;
/// everything else is editor-only and must not fire against
/// the placeholder session (home plan §5.4).
fn home_command_allowed(id: &str) -> bool {
    matches!(id, "file.new" | "file.open" | "app.settings")
}

/// Commands allowed from the keyboard on the settings page:
/// only the settings toggle itself (Ctrl+, exits); editor
/// commands must not fire behind the page.
fn settings_command_allowed(id: &str) -> bool {
    id == "app.settings"
}

/// Unsaved-changes gate shared by New / Open / card click /
/// Back-to-home (and the same Save/Discard/Cancel pattern as
/// window close): true when the caller may replace or leave
/// the session. Choosing Save runs the normal save flow
/// (Save-As dialog included); a cancelled/failed save keeps
/// the session and returns false.
fn confirm_discard_dirty(window: &MainWindow, st: &mut AppState) -> bool {
    if !st.session.is_dirty() {
        return true;
    }
    let choice = rfd::MessageDialog::new()
        .set_title(i18n::tr(st.lang, Key::UnsavedTitle))
        .set_description(i18n::tr(st.lang, Key::UnsavedDescContinue))
        .set_buttons(rfd::MessageButtons::YesNoCancel)
        .show();
    match choice {
        rfd::MessageDialogResult::Yes => {
            save(window, st);
            !st.session.is_dirty()
        }
        rfd::MessageDialogResult::No => true,
        _ => false,
    }
}

/// QA/screenshot hook (like STRANDCUT_SELECT_FIRST_CLIP):
/// STRANDCUT_HOME_FIXTURE=<path> loads the home cards from
/// that recent-projects.json instead of the user's config,
/// so visual regression renders a fixed card grid
/// (scripts/visual-regression.sh). While set, recording and
/// removing recent entries are disabled — a fixture run must
/// never touch the real list. Unset/empty = normal behaviour.
fn home_fixture_path() -> Option<PathBuf> {
    std::env::var_os("STRANDCUT_HOME_FIXTURE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Home card entries: the fixture file when the QA hook is
/// set, else the user's recent list.
fn load_home_entries() -> Vec<RecentEntry> {
    match home_fixture_path() {
        Some(path) => recent::load_recent_from(&path).entries().to_vec(),
        None => recent::load_recent().entries().to_vec(),
    }
}

/// Record the current session's project in the recent list
/// (open / save / save-as success). Best-effort: a failed
/// recent write is logged, never blocks editing or clobbers
/// the status line. Unsaved projects have no path and are
/// not recorded.
fn record_recent_for_session(st: &mut AppState) {
    if home_fixture_path().is_some() {
        return;
    }
    let Some(path) = st.session.project_path.clone() else {
        return;
    };
    let Some(recent_path) = recent::recent_projects_path() else {
        return;
    };
    let entry = recent::entry_from_project(&path, st.session.project(), recent::now_unix());
    match recent::record_recent_at(&recent_path, entry, cfg!(windows)) {
        Ok(list) => st.home_entries = list.entries().to_vec(),
        Err(message) => {
            strandcut_core::diag::log(strandcut_core::diag::LogLevel::Warn, "recent", &message)
        }
    }
}

/// Push the crash-recovery offer into the window (editor
/// banner and home banner share the properties).
fn push_recovery_banner(window: &MainWindow, st: &AppState) {
    match st.session.pending_recovery() {
        Some(path) => {
            window.set_has_recovery(true);
            window.set_recovery_label(
                i18n::trf(st.lang, Key::RecoveryFound, &[&path.display().to_string()]).into(),
            );
        }
        None => window.set_has_recovery(false),
    }
}

/// Rebuild the home cards from `st.home_entries` (reloading
/// them from disk first when `reload`), requesting cover
/// extractions for entries whose cover is not cached yet.
/// Covers ride the timeline-media queue as Thumb jobs with a
/// `ThumbKey::cover` (480px, cover- cache prefix; direct
/// one-frame extraction from the original even for >1080p
/// sources — the documented home-plan §3 exception, since
/// the home page has no proxy state). Missing media or a
/// failed extraction leaves the placeholder, never an error.
fn refresh_home(window: &MainWindow, st: &mut AppState, reload: bool) {
    if reload {
        st.home_entries = load_home_entries();
        // Retry covers that failed last time (e.g. ffmpeg was
        // briefly unavailable); within one home visit a failed
        // cover stays a placeholder instead of re-queueing on
        // every refresh.
        st.thumb_failed.retain(|key| key.width_px != COVER_WIDTH_PX);
    }
    let now = recent::now_unix();
    let entries = st.home_entries.clone();
    let mut cards = Vec::with_capacity(entries.len());
    for entry in &entries {
        let relative = recent::format_relative_time(now, entry.last_opened_unix, st.lang);
        let meta_label = if entry.canvas_width > 0 && entry.canvas_height > 0 {
            format!(
                "{relative} · {}×{}",
                entry.canvas_width, entry.canvas_height
            )
        } else {
            relative
        };
        let mut image: Option<slint::Image> = None;
        if let Some(cover) = &entry.cover {
            let media_path = PathBuf::from(&cover.media_path);
            if let Some(fingerprint) = fingerprint_cached(&mut st.fingerprint_cache, &media_path) {
                let key = ThumbKey::cover(fingerprint, cover.source_time_secs);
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
                            st.thumb_images
                                .insert(key, loaded.clone(), key.est_decoded_bytes());
                            image = Some(loaded);
                        }
                    }
                }
                if image.is_none() && !st.thumb_failed.contains(&key) {
                    st.timeline_media.request_thumb(key, media_path);
                }
            }
        }
        cards.push(ProjectCardView {
            name: project_display_name(st.lang, &entry.name).into(),
            path: entry.path.clone().into(),
            meta_label: meta_label.into(),
            duration_label: geometry::format_clock(entry.duration_secs).into(),
            has_image: image.is_some(),
            image: image.unwrap_or_default(),
            missing: recent::entry_file_missing(entry),
        });
    }
    window.set_project_cards(ModelRc::new(VecModel::from(cards)));
    push_recovery_banner(window, st);
    // Home title is just the brand (no project open).
    window.set_window_title("Strandcut".into());
}

/// Switch to the home page: editor overlays close, entries
/// reload, covers (re)request.
fn enter_home(window: &MainWindow, st: &mut AppState) {
    stop_playback(window, st);
    st.page = 0;
    window.set_page(0);
    window.set_canvas_panel_visible(false);
    window.set_export_panel_visible(false);
    window.set_ai_panel_visible(false);
    window.set_ai_tool_panel_visible(false);
    // Marker panel removed; ruler flags remain selectable directly.
    window.set_history_panel_visible(false);
    // The title LineEdit is destroyed with the editor tree;
    // its editing flag must not stay stuck and block keys.
    window.set_title_editing(false);
    refresh_home(window, st, true);
}

/// Switch to the editor page and re-push all models (the
/// editor UI tree is recreated by the page condition).
fn enter_editor(window: &MainWindow, st: &mut AppState) {
    st.page = 1;
    window.set_page(1);
    window.set_home_status("".into());
    after_edit(window, st);
}

/// Proxy cache usage line for Settings > General
/// (single-entry #8). Walks the cache dir, so callers are
/// entry points (settings entry, language switch, after a
/// clear), never the per-frame refresh.
fn refresh_proxy_cache_label(window: &MainWindow, st: &AppState) {
    let mb = st.proxies.cache_size_bytes() as f64 / 1_000_000.0;
    window.set_proxy_cache_label(
        i18n::trf(st.lang, Key::ProxyCacheUsage, &[&format!("{mb:.1}")]).into(),
    );
}

/// Jump from an AI panel to the settings category owning
/// its model (single-entry #9): navigation only, the
/// download/delete actions live on the model cards. The
/// panel closes; reopening it after the download refreshes
/// its status line from disk.
fn open_model_settings(window: &MainWindow, st: &mut AppState, category: i32) {
    window.set_ai_panel_visible(false);
    window.set_ai_tool_panel_visible(false);
    st.settings_category = category.clamp(0, 8);
    let _ = i18n::save_pref("settings_category", &st.settings_category.to_string());
    enter_settings(window, st);
}

/// Enter the settings full page (page 2) from home or the
/// editor, remembering where to return to. Playback pauses;
/// the editor session state lives in Rust and is untouched.
fn enter_settings(window: &MainWindow, st: &mut AppState) {
    if st.page == 2 {
        return;
    }
    stop_playback(window, st);
    st.settings_return_page = st.page;
    st.page = 2;
    window.set_page(2);
    // The title LineEdit is destroyed with the editor tree;
    // its editing flag must not stay stuck and block keys.
    window.set_title_editing(false);
    window.set_settings_category(st.settings_category);
    refresh_proxy_cache_label(window, st);
    refresh_model_cards(window, st);
    refresh_shortcut_rows(window, st);
    // Automation state + port field reset to the applied
    // port (discards any half-typed value from last time).
    window.set_mcp_port_text(st.mcp_port.to_string().into());
    refresh_mcp_ui(window, st);
    refresh_update_ui(window, st);
    window.set_about_status("".into());
    refresh_system_info(window, st);
}

/// Leave the settings page back to the page it was entered
/// from (home reloads its entries; the editor re-pushes its
/// models, as its UI tree is recreated).
fn exit_settings(window: &MainWindow, st: &mut AppState) {
    if st.page != 2 {
        return;
    }
    // A shortcut capture in flight dies with the page.
    if st.shortcut_capturing.take().is_some() {
        refresh_shortcut_rows(window, st);
    }
    if st.settings_return_page == 1 {
        enter_editor(window, st);
    } else {
        enter_home(window, st);
    }
}

/// Open `path` as the current session and enter the editor
/// (shared by Open dialog, home card click; argv startup
/// opens before the state exists). On failure the current
/// session and page are untouched and the error is returned
/// for the caller to surface (status bar / home status).
fn open_path(window: &MainWindow, st: &mut AppState, path: &Path) -> Result<(), String> {
    let mut session = Session::open(path)?;
    // Old session shuts down cleanly first; if it owned this
    // project's journal slot, the new session re-probes
    // after the release.
    st.session.shutdown_clean();
    session.refresh_recovery();
    let (interval, versions) = autosave_config_of(st);
    session.set_autosave_config(interval, versions);
    st.session = session;
    reset_view(st);
    st.playing = false;
    st.shown_frame = None;
    window.set_playing(false);
    let has_recovery = st.session.pending_recovery().is_some();
    record_recent_for_session(st);
    request_proxies(st);
    enter_editor(window, st);
    if has_recovery {
        set_status(window, i18n::tr(st.lang, Key::OpenedRecovery));
    } else {
        set_status(
            window,
            i18n::trf(st.lang, Key::Opened, &[&path.display().to_string()]),
        );
    }
    Ok(())
}

/// Create a fresh empty project and enter the editor
/// (caller runs the dirty confirmation first).
fn new_project(window: &MainWindow, st: &mut AppState) {
    // Replacing the session discards its unsaved work: clean
    // its journal slot first (an undecided recovery offer is
    // preserved as pending).
    st.session.shutdown_clean();
    st.session = Session::new_project(i18n::tr(st.lang, Key::Untitled));
    let (interval, versions) = autosave_config_of(st);
    st.session.set_autosave_config(interval, versions);
    reset_view(st);
    st.playing = false;
    st.shown_frame = None;
    window.set_playing(false);
    enter_editor(window, st);
    set_status(window, i18n::tr(st.lang, Key::NewProject));
}

/// Back to the home page (title-bar button / file.home):
/// dirty confirmation first, then the session is released
/// to the empty placeholder (which probes the untitled
/// journal, so a pending recovery offer surfaces on home).
fn go_home(window: &MainWindow, st: &mut AppState) {
    if st.page == 0 {
        return;
    }
    if !confirm_discard_dirty(window, st) {
        return;
    }
    st.session.shutdown_clean();
    st.session = Session::new_project(i18n::tr(st.lang, Key::Untitled));
    let (interval, versions) = autosave_config_of(st);
    st.session.set_autosave_config(interval, versions);
    reset_view(st);
    st.playing = false;
    st.shown_frame = None;
    window.set_playing(false);
    enter_home(window, st);
}

fn wire_callbacks(window: &MainWindow, state: &Shared) {
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_language(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.lang_pref = LangPref::from_combo_index(index);
            st.lang = st.lang_pref.resolve();
            // Persist best-effort; a failed write does not
            // block the immediate switch.
            let save_error = i18n::save_language_preference(st.lang_pref).err();
            apply_language(&window, &st);
            refresh(&window, &mut st);
            if st.page == 1 {
                update_preview(&window, &mut st);
            }
            if window.get_export_panel_visible() {
                populate_export_panel(&window, &st);
            }
            let name = match st.lang_pref {
                LangPref::System => i18n::tr(st.lang, Key::LangSystem),
                LangPref::Zh => "中文",
                LangPref::En => "English",
            };
            match save_error {
                Some(error) => {
                    set_status(&window, i18n::trf(st.lang, Key::AutosaveFailed, &[&error]))
                }
                None => set_status(&window, i18n::trf(st.lang, Key::LanguageSet, &[name])),
            }
        });
    }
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

    on!(on_new_project, |window: &MainWindow, st: &mut AppState| {
        if confirm_discard_dirty(window, st) {
            new_project(window, st);
        }
    });

    on!(on_open_project, |window: &MainWindow, st: &mut AppState| {
        let picked = rfd::FileDialog::new()
            .set_title(i18n::tr(st.lang, Key::DialogOpenProject))
            .add_filter(i18n::tr(st.lang, Key::FilterProject), &["json"])
            .pick_file();
        if let Some(path) = picked {
            if !confirm_discard_dirty(window, st) {
                return;
            }
            if let Err(message) = open_path(window, st, &path) {
                let text = i18n::trf(
                    st.lang,
                    Key::HomeOpenFailed,
                    &[
                        &path.display().to_string(),
                        &i18n::localize_error(st.lang, &message),
                    ],
                );
                if st.page == 0 {
                    window.set_home_status(text.into());
                } else {
                    set_status(window, text);
                }
            }
        }
    });

    on!(on_go_home, |window: &MainWindow, st: &mut AppState| {
        go_home(window, st);
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_home_link(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            let Some(url) = HOME_LINKS.get(index.max(0) as usize) else {
                return;
            };
            if let Err(message) = open_url(url) {
                window.set_home_status(i18n::trf(st.lang, Key::HomeLinkFailed, &[&message]).into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_card(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(entry) = st.home_entries.get(index.max(0) as usize).cloned() else {
                return;
            };
            if !confirm_discard_dirty(&window, &mut st) {
                return;
            }
            let path = PathBuf::from(&entry.path);
            if let Err(message) = open_path(&window, &mut st, &path) {
                // Missing/corrupt file: stay on home, say why;
                // the card's remove button is the way out (the
                // entry is never auto-deleted).
                window.set_home_status(
                    i18n::trf(
                        st.lang,
                        Key::HomeOpenFailed,
                        &[&entry.path, &i18n::localize_error(st.lang, &message)],
                    )
                    .into(),
                );
                refresh_home(&window, &mut st, false);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_remove_card(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(entry) = st.home_entries.get(index.max(0) as usize).cloned() else {
                return;
            };
            // Fixture mode (STRANDCUT_HOME_FIXTURE) never
            // writes the real recent list; the card just
            // re-renders from the fixture on refresh.
            if home_fixture_path().is_none() {
                if let Some(recent_path) = recent::recent_projects_path() {
                    match recent::remove_recent_at(&recent_path, &entry.path, cfg!(windows)) {
                        Ok(_) => window.set_home_status("".into()),
                        Err(message) => window.set_home_status(message.into()),
                    }
                }
            }
            refresh_home(&window, &mut st, true);
        });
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

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_opacity(move |value| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st
                .session
                .set_selected_property(KeyframeProperty::Opacity, value as f64)
            {
                Ok(true) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                }
                Ok(false) => {}
                Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
            }
        });
    }

    {
        // Constant speed slider/presets: span-preserving,
        // coalesced in the session; overlap errors surface.
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_speed(move |value| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.set_selected_speed(value as f64) {
                Ok(true) => {
                    after_edit(&window, &mut st);
                    if let Some((_, clip)) = st.session.selected_clip() {
                        set_status(
                            &window,
                            i18n::trf(
                                st.lang,
                                Key::SpeedSet,
                                &[
                                    &format!("{:.2}", clip.p1.speed),
                                    &format!("{:.2}", clip.duration_secs),
                                ],
                            ),
                        );
                    }
                }
                Ok(false) => {}
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    // P1 property/keyframe/transition/effect callbacks. Index
    // mappings match app.slint comments.
    macro_rules! p1_callback {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move |a, b| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let result: Result<bool, String> = $body(&mut st, a, b);
                match result {
                    Ok(true) => {
                        refresh(&window, &mut st);
                        update_preview(&window, &mut st);
                    }
                    Ok(false) => {}
                    Err(message) => {
                        refresh(&window, &mut st);
                        set_status(&window, i18n::localize_error(st.lang, &message));
                    }
                }
            });
        }};
    }
    p1_callback!(
        on_set_property,
        |st: &mut AppState, index: i32, value: f32| {
            st.session
                .set_selected_property(property_from_index(index), value as f64)
        }
    );
    p1_callback!(
        on_set_transition,
        |st: &mut AppState, index: i32, duration: f32| {
            let kind = match index {
                1 => Some(TransitionKind::Crossfade),
                2 => Some(TransitionKind::DipToBlack),
                _ => None,
            };
            st.session
                .set_selected_transition_kind(kind, (duration as f64).clamp(0.05, 10.0))
        }
    );
    // Generated chain-row slider: (effect, param, value)
    // needs a 3-arg callback, wired explicitly below.
    p1_callback!(
        on_toggle_effect,
        |st: &mut AppState, index: i32, enabled: bool| {
            st.session
                .set_effect(index.max(0) as usize, None, Some(enabled))
        }
    );
    macro_rules! p1_callback1 {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move |a| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let result: Result<bool, String> = $body(&mut st, a);
                match result {
                    Ok(true) => {
                        refresh(&window, &mut st);
                        update_preview(&window, &mut st);
                    }
                    Ok(false) => set_status(&window, i18n::tr(st.lang, Key::NothingToChange)),
                    Err(message) => {
                        refresh(&window, &mut st);
                        set_status(&window, i18n::localize_error(st.lang, &message));
                    }
                }
            });
        }};
    }
    p1_callback1!(on_add_keyframe, |st: &mut AppState, index: i32| {
        st.session
            .add_keyframe_at_playhead(property_from_index(index))
    });
    p1_callback1!(on_delete_keyframe, |st: &mut AppState, index: i32| {
        st.session
            .delete_keyframe_near_playhead(property_from_index(index))
    });
    p1_callback1!(on_remove_effect, |st: &mut AppState, index: i32| {
        st.session.remove_effect(index.max(0) as usize)
    });

    // ---- Batch 6: effects browser / color / mixer / easing ----
    macro_rules! edit_callback {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move |a, b, c| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                #[allow(clippy::redundant_closure_call)]
                let result: Result<bool, String> = ($body)(&mut st, a, b, c);
                match result {
                    Ok(true) => {
                        refresh(&window, &mut st);
                        update_preview(&window, &mut st);
                    }
                    Ok(false) => {}
                    Err(message) => {
                        refresh(&window, &mut st);
                        set_status(&window, i18n::localize_error(st.lang, &message));
                    }
                }
            });
        }};
    }
    edit_callback!(
        on_set_effect_param,
        |st: &mut AppState, effect: i32, param: i32, value: f32| {
            st.session
                .set_effect_param(effect.max(0) as usize, param.max(0) as usize, value as f64)
        }
    );
    edit_callback!(
        on_color_set_param,
        |st: &mut AppState, section: i32, param: i32, value: f32| {
            match color_section_kind(section) {
                Some(kind) => st
                    .session
                    .set_color_param(kind, param.max(0) as usize, value as f64),
                None => Ok(false),
            }
        }
    );
    p1_callback!(
        on_color_set_enabled,
        |st: &mut AppState, section: i32, enabled: bool| {
            match color_section_kind(section) {
                Some(kind) => st.session.set_color_enabled(kind, enabled),
                None => Ok(false),
            }
        }
    );
    p1_callback1!(on_color_add, |st: &mut AppState, section: i32| {
        match color_section_kind(section) {
            Some(kind) => st.session.set_color_enabled(kind, true),
            None => Ok(false),
        }
    });
    p1_callback1!(on_color_remove, |st: &mut AppState, section: i32| {
        match color_section_kind(section) {
            Some(kind) => st.session.remove_color_effect(kind),
            None => Ok(false),
        }
    });
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_color_toggle_section(move |section| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if let Some(flag) = st.color_expanded.get_mut(section.max(0) as usize) {
                *flag = !*flag;
            }
            refresh_color_pane(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_curve_channel_changed(move |channel| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.curve_channel = (channel.max(0) as usize).min(3);
            st.curve_selected_point = None;
            refresh_color_pane(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_curve_select_point(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.curve_selected_point = Some(index.max(0) as usize);
            refresh_color_pane(&window, &st);
        });
    }
    p1_callback!(on_curve_add_point, |st: &mut AppState, x: f32, y: f32| {
        let mut points = curve_editor_points(st);
        points.push(((x as f64).clamp(0.0, 1.0), (y as f64).clamp(0.0, 1.0)));
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        st.curve_selected_point = points
            .iter()
            .position(|(px, _)| (*px - x as f64).abs() < 1e-9);
        let channel = st.curve_channel;
        st.session.set_curve_channel(channel, points)
    });
    edit_callback!(
        on_curve_move_point,
        |st: &mut AppState, index: i32, x: f32, y: f32| {
            let mut points = curve_editor_points(st);
            let index = index.max(0) as usize;
            if index >= points.len() {
                return Ok(false);
            }
            // Endpoints keep x = 0/1; interior points stay
            // between their neighbours (no reordering).
            let (min_x, max_x) = if index == 0 {
                (0.0, 0.0)
            } else if index + 1 == points.len() {
                (1.0, 1.0)
            } else {
                (points[index - 1].0 + 0.001, points[index + 1].0 - 0.001)
            };
            points[index] = ((x as f64).clamp(min_x, max_x), (y as f64).clamp(0.0, 1.0));
            st.curve_selected_point = Some(index);
            let channel = st.curve_channel;
            st.session.set_curve_channel(channel, points)
        }
    );
    on!(
        on_curve_delete_point,
        |window: &MainWindow, st: &mut AppState| {
            let points = curve_editor_points(st);
            match st.curve_selected_point {
                Some(index) if index > 0 && index + 1 < points.len() => {
                    let mut points = points;
                    points.remove(index);
                    st.curve_selected_point = None;
                    let channel = st.curve_channel;
                    match st.session.set_curve_channel(channel, points) {
                        Ok(true) => {
                            refresh(window, st);
                            update_preview(window, st);
                        }
                        Ok(false) => {}
                        Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
                    }
                }
                _ => set_status(window, i18n::tr(st.lang, Key::CurveEndpointKeep)),
            }
        }
    );
    on!(on_curve_reset, |window: &MainWindow, st: &mut AppState| {
        st.curve_selected_point = None;
        let channel = st.curve_channel;
        match st.session.set_curve_channel(channel, Vec::new()) {
            Ok(true) => {
                refresh(window, st);
                update_preview(window, st);
            }
            Ok(false) => {}
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });
    on!(on_lut_choose, |window: &MainWindow, st: &mut AppState| {
        let picked = rfd::FileDialog::new()
            .set_title(i18n::tr(st.lang, Key::DialogLut))
            .add_filter(i18n::tr(st.lang, Key::FilterCube), &["cube"])
            .pick_file();
        if let Some(path) = picked {
            match st.session.set_color_lut(&path) {
                Ok(_) => {
                    refresh(window, st);
                    update_preview(window, st);
                    set_status(
                        window,
                        i18n::trf(st.lang, Key::LutApplied, &[&path.display().to_string()]),
                    );
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    });
    on!(on_lut_clear, |window: &MainWindow, st: &mut AppState| {
        match st.session.clear_color_lut() {
            Ok(true) => {
                refresh(window, st);
                update_preview(window, st);
            }
            Ok(false) => set_status(window, i18n::tr(st.lang, Key::NothingToChange)),
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_effect_search(move |query| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.effect_query = query.to_string();
            refresh_effect_browser(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_effect_category(move |category| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.effect_category = category.clamp(0, 2);
            refresh_effect_browser(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_browser_apply(move |def_index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(def) = effect_defs().get(def_index.max(0) as usize) else {
                return;
            };
            // LUT needs a file first; cancelling adds nothing.
            let result = if def.kind == EffectKind::Lut {
                match rfd::FileDialog::new()
                    .set_title(i18n::tr(st.lang, Key::DialogLut))
                    .add_filter(i18n::tr(st.lang, Key::FilterCube), &["cube"])
                    .pick_file()
                {
                    Some(path) => st.session.add_lut_effect(&path),
                    None => return,
                }
            } else {
                st.session.add_effect(def.kind)
            };
            match result {
                Ok(_) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                    set_status(
                        &window,
                        i18n::trf(st.lang, Key::EffectApplied, &[def_label(st.lang, def)]),
                    );
                }
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }
    // Mixer strips: fader/pan drags coalesce in the session
    // (one undo step); mute reuses the track flag command.
    p1_callback!(
        on_mixer_set_gain_db,
        |st: &mut AppState, track: i32, db: f32| {
            let index = track.max(0) as usize;
            let Some((pan, solo)) = track_mix_of(st, index) else {
                return Ok(false);
            };
            st.session
                .set_track_mix(index, db_to_gain(db as f64), pan, solo)
        }
    );
    p1_callback!(
        on_mixer_set_pan,
        |st: &mut AppState, track: i32, pan: f32| {
            let index = track.max(0) as usize;
            let Some((gain, solo)) = track_gain_solo_of(st, index) else {
                return Ok(false);
            };
            st.session
                .set_track_mix(index, gain, (pan as f64).clamp(-1.0, 1.0), solo)
        }
    );
    p1_callback1!(on_mixer_toggle_mute, |st: &mut AppState, track: i32| {
        st.session
            .toggle_track_flag(track.max(0) as usize, false)
            .map(|_| true)
    });
    p1_callback1!(on_mixer_toggle_solo, |st: &mut AppState, track: i32| {
        let index = track.max(0) as usize;
        let Some((gain, pan, solo)) = track_mix_full_of(st, index) else {
            return Ok(false);
        };
        st.session.set_track_mix(index, gain, pan, !solo)
    });
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_keyframe_property_changed(move |_index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            refresh_easing(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_easing(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let property = property_from_index(window.get_keyframe_property_index());
            let easing = Easing::ALL
                .get(index.max(0) as usize)
                .copied()
                .unwrap_or(Easing::Linear);
            // Keep existing bezier handles when switching to
            // Bezier; seed defaults when there are none.
            let handles = st
                .session
                .selected_keyframe_easing(property)
                .and_then(|(_, _, handles)| handles);
            let result = st.session.set_keyframe_easing(
                property,
                easing,
                if easing == Easing::Bezier {
                    Some(handles.unwrap_or(BEZIER_DEFAULT_HANDLES))
                } else {
                    handles
                },
            );
            match result {
                Ok(true) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                }
                Ok(false) => refresh(&window, &mut st),
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_bezier_move(move |handle, x, y| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let property = property_from_index(window.get_keyframe_property_index());
            let mut handles = st
                .session
                .selected_keyframe_easing(property)
                .and_then(|(_, _, handles)| handles)
                .unwrap_or(BEZIER_DEFAULT_HANDLES);
            let slot = if handle == 0 { 0 } else { 2 };
            handles[slot] = (x as f64).clamp(0.0, 1.0);
            handles[slot + 1] = (y as f64).clamp(-1.0, 2.0);
            match st
                .session
                .set_keyframe_easing(property, Easing::Bezier, Some(handles))
            {
                Ok(true) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                }
                Ok(false) => {}
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    on!(on_undo, |window: &MainWindow, st: &mut AppState| {
        match st.session.undo() {
            Ok(true) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Undone));
            }
            Ok(false) => set_status(window, i18n::tr(st.lang, Key::NothingUndo)),
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_redo, |window: &MainWindow, st: &mut AppState| {
        match st.session.redo() {
            Ok(true) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Redone));
            }
            Ok(false) => set_status(window, i18n::tr(st.lang, Key::NothingRedo)),
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_play_pause, |window: &MainWindow, st: &mut AppState| {
        if st.playing {
            stop_playback(window, st);
            update_preview(window, st);
        } else {
            start_normal_playback(window, st);
        }
    });

    on!(on_shuttle_j, |window: &MainWindow, st: &mut AppState| {
        shuttle_press(window, st, 'j');
    });
    on!(on_shuttle_k, |window: &MainWindow, st: &mut AppState| {
        shuttle_press(window, st, 'k');
    });
    on!(on_shuttle_l, |window: &MainWindow, st: &mut AppState| {
        shuttle_press(window, st, 'l');
    });

    on!(
        on_ripple_trim_head,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.ripple_trim_selected_head() {
                Ok(()) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::RippleTrimmedHead));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    on!(
        on_ripple_trim_tail,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.ripple_trim_selected_tail() {
                Ok(()) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::RippleTrimmedTail));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    on!(on_nudge_left, |window: &MainWindow, st: &mut AppState| {
        nudge(window, st, -1);
    });
    on!(on_nudge_right, |window: &MainWindow, st: &mut AppState| {
        nudge(window, st, 1);
    });

    // ---- Three-point editing / trim tools ----
    on!(
        on_program_activate,
        |window: &MainWindow, st: &mut AppState| {
            st.session.source.source_active = false;
            refresh_source_monitor(window, st);
        }
    );
    on!(
        on_program_mark_in,
        |window: &MainWindow, st: &mut AppState| {
            st.session.mark_program_in();
            refresh_source_monitor(window, st);
            let at = format!("{:.2}", st.session.playhead_secs);
            set_status(window, i18n::trf(st.lang, Key::MarkedIn, &[&at]));
        }
    );
    on!(
        on_program_mark_out,
        |window: &MainWindow, st: &mut AppState| {
            st.session.mark_program_out();
            refresh_source_monitor(window, st);
            let at = format!("{:.2}", st.session.playhead_secs);
            set_status(window, i18n::trf(st.lang, Key::MarkedOut, &[&at]));
        }
    );
    on!(
        on_program_clear_marks,
        |window: &MainWindow, st: &mut AppState| {
            st.session.clear_program_marks();
            refresh_source_monitor(window, st);
            set_status(window, i18n::tr(st.lang, Key::MarksCleared));
        }
    );
    on!(on_insert_edit, |window: &MainWindow, st: &mut AppState| {
        st.session.source.playing = false;
        match st.session.insert_source_at_playhead() {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Inserted));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });
    on!(
        on_overwrite_edit,
        |window: &MainWindow, st: &mut AppState| {
            st.session.source.playing = false;
            match st.session.overwrite_source_at_playhead() {
                Ok(_) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Overwritten));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    on!(
        on_append_source,
        |window: &MainWindow, st: &mut AppState| {
            st.session.source.playing = false;
            match st.session.append_source() {
                Ok(_) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Appended));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    on!(on_lift_range, |window: &MainWindow, st: &mut AppState| {
        match st.session.lift_range() {
            Ok(()) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Lifted));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });
    on!(
        on_extract_range,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.extract_range() {
                Ok(()) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Extracted));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    on!(
        on_cycle_video_target,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.cycle_target_track(true) {
                Ok(name) => {
                    refresh(window, st);
                    let name = i18n::track_display_name(st.lang, &name);
                    set_status(window, i18n::trf(st.lang, Key::PatchVideo, &[&name]));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    on!(
        on_cycle_audio_target,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.cycle_target_track(false) {
                Ok(name) => {
                    refresh(window, st);
                    let name = i18n::track_display_name(st.lang, &name);
                    set_status(window, i18n::trf(st.lang, Key::PatchAudio, &[&name]));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_tool(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.tool = ToolMode::from_index(index);
            window.set_tool_index(st.tool.index());
            let label = registry_command(st.tool.registry_id())
                .map(|meta| meta.label(ui_lang(st.lang)))
                .unwrap_or_default();
            set_status(&window, i18n::trf(st.lang, Key::ToolSet, &[label]));
        });
    }
    // Track-header lock / sync-lock toggles (undoable).
    for sync in [false, true] {
        let weak = window.as_weak();
        let state = state.clone();
        let handler = move |index: i32| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.toggle_track_lock(index.max(0) as usize, sync) {
                Ok(on) => {
                    after_edit(&window, &mut st);
                    set_status(
                        &window,
                        i18n::tr(
                            st.lang,
                            match (sync, on) {
                                (false, true) => Key::TrackLockedOn,
                                (false, false) => Key::TrackLockedOff,
                                (true, true) => Key::TrackSyncOn,
                                (true, false) => Key::TrackSyncOff,
                            },
                        ),
                    );
                }
                Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
            }
        };
        if sync {
            window.on_toggle_track_sync_lock(handler);
        } else {
            window.on_toggle_track_lock(handler);
        }
    }

    on!(on_add_marker, |window: &MainWindow, st: &mut AppState| {
        add_marker_at_playhead(window, st);
    });
    on!(on_prev_marker, |window: &MainWindow, st: &mut AppState| {
        jump_to_marker(window, st, false);
    });
    on!(on_next_marker, |window: &MainWindow, st: &mut AppState| {
        jump_to_marker(window, st, true);
    });
    on!(
        on_open_markers,
        |_window: &MainWindow, _st: &mut AppState| {
            // Marker popup removed; keep callback as a no-op for keymap compatibility.
        }
    );
    on!(on_open_history, |window: &MainWindow, st: &mut AppState| {
        window.set_history_panel_visible(true);
        refresh(window, st);
    });
    on!(
        on_delete_marker,
        |window: &MainWindow, st: &mut AppState| {
            let Some(marker_id) = st.selected_marker else {
                return;
            };
            match st.session.delete_marker(marker_id) {
                Ok(()) => {
                    st.selected_marker = None;
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::MarkerDeleted));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(on_drag_window, |window: &MainWindow, _st: &mut AppState| {
        drag_window(window);
    });
    on!(
        on_minimize_window,
        |window: &MainWindow, _st: &mut AppState| {
            minimize_window(window);
        }
    );
    on!(
        on_toggle_maximize_window,
        |window: &MainWindow, _st: &mut AppState| {
            toggle_maximize_window(window);
        }
    );
    on!(
        on_close_window,
        |window: &MainWindow, _st: &mut AppState| {
            close_window(window);
        }
    );
    {
        let weak = window.as_weak();
        window.on_resize_window(move |edge| {
            if let Some(window) = weak.upgrade() {
                resize_window(&window, edge);
            }
        });
    }

    on!(on_add_track, |window: &MainWindow, st: &mut AppState| {
        match st.session.add_track() {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::AddTrack));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_split_clip, |window: &MainWindow, st: &mut AppState| {
        match st.session.split_at_playhead() {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::SplitDone));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_delete_clip, |window: &MainWindow, st: &mut AppState| {
        // Unified delete: if a timeline keyframe diamond is selected,
        // delete all property keyframes at that timestamp (Option A).
        if let Some((clip_id, fraction)) = st.selected_keyframe.take() {
            match st.session.delete_keyframes_at(clip_id, fraction) {
                Ok(true) => {
                    after_edit(window, st);
                    set_status(
                        window,
                        if st.lang == Lang::Zh {
                            "已删除关键帧"
                        } else {
                            "Keyframe deleted"
                        },
                    );
                    return;
                }
                Ok(false) => {
                    // Keyframe no longer present; fall through to clip delete.
                }
                Err(message) => {
                    set_status(window, i18n::localize_error(st.lang, &message));
                    return;
                }
            }
        }
        match st.session.delete_selected() {
            Ok(()) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Deleted));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_keyframe(move |clip_id, fraction| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let cid: strandcut_core::ClipId = clip_id as u64;
            let frac = (fraction as f64).clamp(0.0, 1.0);
            if let Some((start, duration)) = st.session.select_clip_by_id(cid) {
                st.selected_keyframe = Some((cid, frac));
                st.session.playhead_secs = start + frac * duration;
                window.set_inspector_section(2);
                st.layout.active_mut().inspector_section = 2;
                refresh(&window, &mut st);
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_move_keyframe(move |clip_id, old_frac, delta_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let cid: strandcut_core::ClipId = clip_id as u64;
            let old = (old_frac as f64).clamp(0.0, 1.0);
            if let Some((start, duration)) = st.session.select_clip_by_id(cid) {
                if duration > 1e-6 && st.px_per_sec > 0.0 {
                    let delta_secs = (delta_px as f64) / (st.px_per_sec as f64);
                    let mut new_frac = (old + delta_secs / duration).clamp(0.0, 1.0);
                    // Snap dragged keyframe to the playhead within 8px when snapping is on.
                    if st.snap_enabled {
                        let playhead_frac =
                            ((st.session.playhead_secs - start) / duration).clamp(0.0, 1.0);
                        let snap_tol = (8.0 / st.px_per_sec as f64) / duration;
                        if (new_frac - playhead_frac).abs() <= snap_tol {
                            new_frac = playhead_frac;
                        }
                    }
                    if let Ok(true) = st.session.move_keyframes_at(cid, old, new_frac) {
                        st.selected_keyframe = Some((cid, new_frac));
                        st.session.playhead_secs = start + new_frac * duration;
                        after_edit(&window, &mut st);
                    }
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_step_keyframe(move |dir| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((_, clip)) = st.session.selected_clip() else {
                return;
            };
            let current = st
                .selected_keyframe
                .filter(|(cid, _)| *cid == clip.id)
                .map(|(_, f)| f)
                .unwrap_or_else(|| {
                    if clip.duration_secs > 1e-6 {
                        ((st.session.playhead_secs - clip.start_secs) / clip.duration_secs)
                            .clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                });
            if let Some((start, duration, target)) = st.session.step_keyframe(clip.id, current, dir)
            {
                st.selected_keyframe = Some((clip.id, target));
                st.session.playhead_secs = start + target * duration;
                window.set_inspector_section(2);
                st.layout.active_mut().inspector_section = 2;
                refresh(&window, &mut st);
            }
        });
    }
    on!(
        on_clear_selection,
        |window: &MainWindow, st: &mut AppState| {
            if st.selected_keyframe.is_some() {
                st.selected_keyframe = None;
            } else {
                st.session.clear_selection();
            }
            refresh(window, st);
        }
    );
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_drag_overlay(move |dx_frac, dy_frac| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let (mut ox, mut oy) = if dx_frac == 0.0 && dy_frac == 0.0 {
                (0.0, 0.0)
            } else if let Some((_, clip)) = st.session.selected_clip() {
                let eval = clip.evaluated_at(st.session.playhead_secs);
                (
                    (eval.offset_x + dx_frac as f64).clamp(-0.5, 0.5),
                    (eval.offset_y + dy_frac as f64).clamp(-0.5, 0.5),
                )
            } else {
                return;
            };
            // Magnetic center-axis snap when dragging near the middle of the canvas.
            if ox.abs() < 0.025 {
                ox = 0.0;
            }
            if oy.abs() < 0.025 {
                oy = 0.0;
            }
            let _ = st
                .session
                .set_selected_property(KeyframeProperty::OffsetX, ox);
            let _ = st
                .session
                .set_selected_property(KeyframeProperty::OffsetY, oy);
            after_edit(&window, &mut st);
        });
    }

    on!(on_add_title, |window: &MainWindow, st: &mut AppState| {
        match st
            .session
            .add_title_at_playhead(i18n::tr(st.lang, Key::TitleDefault))
        {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::TitleAdded));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_add_subtitle, |window: &MainWindow, st: &mut AppState| {
        match st
            .session
            .add_subtitle_at_playhead(i18n::tr(st.lang, Key::SubtitleDefault))
        {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::SubtitleAdded));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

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
        on_clear_proxies,
        |window: &MainWindow, st: &mut AppState| {
            let freed = st.proxies.clear_cache();
            st.proxy_summary = String::new();
            st.shown_frame = None;
            st.frame_cache.clear();
            #[cfg(feature = "libav")]
            {
                st.shown_libav_frame = None;
            }
            refresh(window, st);
            refresh_proxy_cache_label(window, st);
            set_status(
                window,
                i18n::trf(
                    st.lang,
                    Key::ProxyCacheCleared,
                    &[&format!("{:.1}", freed as f64 / 1_000_000.0)],
                ),
            );
        }
    );

    on!(
        on_recover_autosave,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.accept_recovery() {
                Ok(()) => {
                    st.shown_frame = None;
                    reset_view(st);
                    request_proxies(st);
                    // From the home banner this also switches
                    // to the editor page.
                    enter_editor(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Recovered));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(
        on_dismiss_recovery,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.dismiss_recovery() {
                Ok(()) => {
                    refresh(window, st);
                    set_status(window, i18n::tr(st.lang, Key::RecoveryDismissed));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_title(
            move |text, font_size, _color_index, anchor_index, _bg_index| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let (existing_style, is_subtitle) = st
                    .session
                    .selected_clip()
                    .map(|(_, clip)| (clip.title_style(), clip.kind == ClipKind::Subtitle))
                    .unwrap_or_default();
                let style = TextStyle {
                    font_size_px: f64::from(font_size),
                    anchor: match anchor_index {
                        0 => TitleAnchor::Top,
                        1 => TitleAnchor::Center,
                        _ => TitleAnchor::Bottom,
                    },
                    ..existing_style
                };
                match st.session.update_selected_title(text.to_string(), style) {
                    Ok(()) => {
                        after_edit(&window, &mut st);
                        set_status(
                            &window,
                            i18n::tr(
                                st.lang,
                                if is_subtitle {
                                    Key::SubtitleUpdated
                                } else {
                                    Key::TitleUpdated
                                },
                            ),
                        );
                    }
                    Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_color_hsv(move |is_bg, h, s, v, a| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            let (r, g, b) = strandcut_app::palette::hsv_to_rgb(h, s, v);
            if is_bg {
                let alpha = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
                style.box_background = alpha > 0;
                style.background_color = if alpha > 0 {
                    Some(strandcut_app::palette::format_hex_rgba(r, g, b, alpha))
                } else {
                    None
                };
            } else {
                style.color = strandcut_app::palette::format_hex_rgb(r, g, b);
            }
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_color_hex(move |is_bg, hex| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            if is_bg {
                let current_alpha = style
                    .background_color
                    .as_deref()
                    .and_then(strandcut_app::palette::parse_hex_rgba)
                    .map(|(_, _, _, a)| a)
                    .unwrap_or(180);
                let parsed = strandcut_app::palette::parse_hex_rgba(hex.as_str());
                let Some((r, g, b, a)) = parsed else {
                    set_status(
                        &window,
                        if st.lang == Lang::Zh {
                            "无效颜色值（格式 #RRGGBB 或 #RRGGBBAA）"
                        } else {
                            "Invalid hex color (#RRGGBB or #RRGGBBAA)"
                        },
                    );
                    return;
                };
                let hex_str = hex.trim().trim_start_matches('#');
                let out_a = if hex_str.len() == 8 { a } else { current_alpha };
                style.box_background = out_a > 0;
                style.background_color = if out_a > 0 {
                    Some(strandcut_app::palette::format_hex_rgba(r, g, b, out_a))
                } else {
                    None
                };
            } else {
                let Some(norm) = strandcut_app::palette::normalize_hex(hex.as_str(), Some(255))
                else {
                    set_status(
                        &window,
                        if st.lang == Lang::Zh {
                            "无效颜色值（格式 #RRGGBB）"
                        } else {
                            "Invalid hex color (#RRGGBB)"
                        },
                    );
                    return;
                };
                style.color = norm;
            }
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_toggle_title_bg_none(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            style.box_background = false;
            style.background_color = None;
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_align(move |align_index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            style.align = match align_index {
                0 => TextAlign::Left,
                2 => TextAlign::Right,
                _ => TextAlign::Center,
            };
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_outline(move |outline_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            style.outline_px = f64::from(outline_px.clamp(0.0, 10.0));
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    on!(on_toggle_snap, |window: &MainWindow, st: &mut AppState| {
        st.snap_enabled = !st.snap_enabled;
        window.set_snap_enabled(st.snap_enabled);
        let _ = i18n::save_pref("snap", if st.snap_enabled { "1" } else { "0" });
    });

    // Track-header eye toggle (undoable command). Mute
    // toggling lives in the mixer only (single-entry #10);
    // the track header shows a read-only muted indicator.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_toggle_track_visible(move |index: i32| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.toggle_track_flag(index.max(0) as usize, true) {
                Ok(()) => after_edit(&window, &mut st),
                Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
            }
        });
    }

    on!(
        on_toggle_settings,
        |window: &MainWindow, st: &mut AppState| {
            if st.page == 2 {
                exit_settings(window, st);
            } else {
                enter_settings(window, st);
            }
        }
    );

    on!(
        on_close_settings,
        |window: &MainWindow, st: &mut AppState| {
            exit_settings(window, st);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_settings_category(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.settings_category = index.clamp(0, 8);
            window.set_settings_category(st.settings_category);
            let _ = i18n::save_pref("settings_category", &st.settings_category.to_string());
            refresh_model_cards(&window, &st);
            refresh_mcp_ui(&window, &st);
            refresh_update_ui(&window, &st);
            if st.settings_category == 8 {
                // Folder existence is rechecked on entry
                // to About (directories may have appeared
                // since the page was opened).
                refresh_system_info(&window, &st);
            }
        });
    }

    // Settings > Automation (batch 3). The switch is the
    // persisted intent; starting can fail (port in use)
    // without flipping it back off — the failure text
    // shows in the page and the status bar.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_mcp_enabled(move |enabled| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if enabled == st.mcp_enabled {
                refresh_mcp_ui(&window, &st);
                return;
            }
            st.mcp_enabled = enabled;
            let _ = i18n::save_pref("mcp_enabled", if enabled { "1" } else { "0" });
            if enabled {
                start_mcp(&window, &mut st);
                if !st.mcp_error.is_empty() {
                    let error = st.mcp_error.clone();
                    set_status(&window, i18n::trf(st.lang, Key::SetMcpFailed, &[&error]));
                }
            } else {
                stop_mcp(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_mcp_port(move |text| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(port) = strandcut_app::settings::parse_mcp_port(&text) else {
                // Invalid input changes nothing; say so in
                // the status bar and reset the field to the
                // applied port (mcp_error is reserved for
                // start failures).
                set_status(&window, i18n::tr(st.lang, Key::SetMcpPortInvalid));
                window.set_mcp_port_text(st.mcp_port.to_string().into());
                refresh_mcp_ui(&window, &st);
                return;
            };
            if port == st.mcp_port && st.mcp_server.is_some() {
                window.set_mcp_port_text(port.to_string().into());
                refresh_mcp_ui(&window, &st);
                return;
            }
            st.mcp_port = port;
            let _ = i18n::save_pref("mcp_port", &port.to_string());
            window.set_mcp_port_text(port.to_string().into());
            if st.mcp_enabled {
                // Restart the listener on the new port; the
                // result (running / verbatim failure) shows
                // in the status line. A failed restart leaves
                // the server stopped with the intent on.
                stop_mcp(&window, &mut st);
                start_mcp(&window, &mut st);
                if !st.mcp_error.is_empty() {
                    let error = st.mcp_error.clone();
                    set_status(&window, i18n::trf(st.lang, Key::SetMcpFailed, &[&error]));
                }
            } else {
                st.mcp_error.clear();
                refresh_mcp_ui(&window, &st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_regenerate_mcp_token(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match strandcut_mcp::http::generate_token()
                .and_then(|token| i18n::save_pref("mcp_token", &token).map(|()| token))
            {
                Ok(token) => {
                    st.mcp_token = token;
                    // Old token dies immediately, even for
                    // connections not yet authenticated.
                    if let Some(server) = &st.mcp_server {
                        server.set_token(st.mcp_token.clone());
                    }
                    if st.mcp_server.is_some() {
                        st.mcp_error.clear();
                    }
                }
                Err(message) => {
                    st.mcp_error = message;
                }
            }
            refresh_mcp_ui(&window, &st);
        });
    }

    on!(
        on_mcp_token_copied,
        |window: &MainWindow, st: &mut AppState| {
            set_status(window, i18n::tr(st.lang, Key::SetMcpTokenCopied));
        }
    );

    // Settings > Version (batch 4): manual check only —
    // one GitHub releases/latest query per click on a
    // worker thread, single-flight, result polled in
    // tick. Nothing is downloaded or installed; a newer
    // release only offers its download page.
    on!(
        on_check_updates,
        |window: &MainWindow, st: &mut AppState| {
            if st.update_events.is_some() {
                return;
            }
            let (sender, receiver) = std::sync::mpsc::channel();
            st.update_events = Some(receiver);
            st.update_state = UpdateState::Checking;
            st.update_link_error.clear();
            refresh_update_ui(window, st);
            std::thread::spawn(move || {
                let _ = sender.send(strandcut_ai::fetch_latest_release());
            });
        }
    );

    on!(
        on_open_download_page,
        |window: &MainWindow, st: &mut AppState| {
            let UpdateState::Done { html_url, .. } = &st.update_state else {
                return;
            };
            let url = html_url.clone();
            match open_url(&url) {
                Ok(()) => st.update_link_error.clear(),
                Err(message) => st.update_link_error = message,
            }
            refresh_update_ui(window, st);
        }
    );

    // Settings > About (batch 4): copy confirmation,
    // real links (home-rail targets), log/config folders.
    on!(
        on_system_info_copied,
        |window: &MainWindow, st: &mut AppState| {
            let text = i18n::tr(st.lang, Key::SetSystemInfoCopied);
            window.set_about_status(text.into());
            set_status(window, text);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_about_link(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            let Some(url) = HOME_LINKS.get(index.max(0) as usize) else {
                return;
            };
            if let Err(message) = open_url(url) {
                window
                    .set_about_status(i18n::trf(st.lang, Key::HomeLinkFailed, &[&message]).into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_open_about_folder(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            let dir = if index == 0 {
                strandcut_core::diag::log_dir()
            } else {
                i18n::user_config_dir()
            };
            let result = dir
                .filter(|dir| dir.is_dir())
                .ok_or_else(|| "folder no longer exists".to_string())
                .and_then(|dir| open_url(&dir.to_string_lossy()));
            if let Err(message) = result {
                window.set_about_status(
                    i18n::trf(st.lang, Key::SetOpenFolderFailed, &[&message]).into(),
                );
            }
            // Re-gate the buttons on current existence.
            refresh_system_info(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_pref_bool(move |key, value| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            // Keys: 0 click-seek, 1 proxy (snapping is
            // toggled only from the editing tray).
            let name = match key {
                0 => {
                    st.click_seek = value;
                    "click_seek"
                }
                _ => {
                    // The settings switch is the only proxy
                    // toggle (single-entry #8); it carries
                    // the full side effects the old library
                    // button had: re-request on enable,
                    // drop cached preview frames so the
                    // editor re-decodes from the right
                    // source on return.
                    st.proxies.set_enabled(value);
                    if value {
                        request_proxies(&mut st);
                    }
                    st.proxy_summary = String::new();
                    st.shown_frame = None;
                    st.frame_cache.clear();
                    #[cfg(feature = "libav")]
                    {
                        st.shown_libav_frame = None;
                    }
                    "proxy"
                }
            };
            let _ = i18n::save_pref(name, if value { "1" } else { "0" });
            refresh(&window, &mut st);
            if key != 0 {
                set_status(
                    &window,
                    i18n::tr(
                        st.lang,
                        if value {
                            Key::ProxiesOnMsg
                        } else {
                            Key::ProxiesOffMsg
                        },
                    ),
                );
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_log_level(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let _st = state.borrow_mut();
            strandcut_core::diag::set_min_log_level(match index {
                0 => strandcut_core::diag::LogLevel::Error,
                1 => strandcut_core::diag::LogLevel::Warn,
                3 => strandcut_core::diag::LogLevel::Debug,
                _ => strandcut_core::diag::LogLevel::Info,
            });
            let _ = i18n::save_pref("log_level", &index.to_string());
            window.set_pref_log_level(index);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_accent(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let _st = state.borrow_mut();
            apply_accent(&window, index);
            let _ = i18n::save_pref("accent", &index.to_string());
            window.set_pref_accent(index);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_autosave_pref(move |key, index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            // key 0 = interval choice, 1 = versions choice;
            // persisted values are seconds / count.
            if key == 0 {
                let choices = strandcut_app::settings::AUTOSAVE_INTERVAL_CHOICES;
                st.autosave_interval_secs = choices[(index.max(0) as usize).min(choices.len() - 1)];
                let _ =
                    i18n::save_pref("autosave_interval", &st.autosave_interval_secs.to_string());
                window.set_pref_autosave_interval(index);
            } else {
                let choices = strandcut_app::settings::AUTOSAVE_VERSION_CHOICES;
                st.autosave_versions = choices[(index.max(0) as usize).min(choices.len() - 1)];
                let _ = i18n::save_pref("autosave_versions", &st.autosave_versions.to_string());
                window.set_pref_autosave_versions(index);
            }
            let (interval, versions) = autosave_config_of(&st);
            st.session.set_autosave_config(interval, versions);
        });
    }

    // Settings > Models: explicit download only (click =
    // confirmation, size shown in the row), catalog-verified
    // by strandcut-ai; delete removes files + partials.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_download_model(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.model_events.is_some() {
                return;
            }
            let Some(dir) = strandcut_ai::models_dir() else {
                set_status(&window, i18n::tr(st.lang, Key::AiModelCorrupt));
                return;
            };
            st.ai_cancel
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let cancel = st.ai_cancel.clone();
            let (sender, receiver) = std::sync::mpsc::channel();
            st.model_events = Some(receiver);
            window.set_model_busy_index(index);
            window.set_model_progress_frac(-1.0);
            let idx = index.max(0) as usize;
            std::thread::spawn(move || {
                let progress_sender = sender.clone();
                let mut progress = move |phase: strandcut_ai::DownloadPhase| {
                    let (message, frac) = match phase {
                        strandcut_ai::DownloadPhase::Downloading { received, total } => (
                            format!(
                                "{:.0} / {:.0} MB",
                                received as f64 / 1_000_000.0,
                                total as f64 / 1_000_000.0
                            ),
                            if total > 0 {
                                (received as f64 / total as f64) as f32
                            } else {
                                -1.0
                            },
                        ),
                        strandcut_ai::DownloadPhase::Verifying => ("SHA-256…".to_string(), -1.0),
                    };
                    let _ = progress_sender.send(ModelEvent::Progress(message, frac));
                };
                let result = if idx < strandcut_ai::SPEECH_MODELS.len() {
                    strandcut_ai::download_model(
                        &dir,
                        &strandcut_ai::SPEECH_MODELS[idx],
                        &cancel,
                        &mut progress,
                    )
                    .map(|_| ())
                } else if let Some(model) =
                    strandcut_ai::AI_MODELS.get(idx - strandcut_ai::SPEECH_MODELS.len())
                {
                    strandcut_ai::download_ai_model(&dir, model, &cancel, &mut progress)
                } else {
                    Err(format!("no model at index {idx}"))
                };
                let _ = sender.send(ModelEvent::Done(result));
            });
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_delete_model(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow_mut();
            if st.model_events.is_some() {
                return;
            }
            let idx = index.max(0) as usize;
            let result = strandcut_ai::models_dir()
                .ok_or_else(|| "no models directory".to_string())
                .and_then(|dir| {
                    if idx < strandcut_ai::SPEECH_MODELS.len() {
                        strandcut_ai::delete_model(&dir, &strandcut_ai::SPEECH_MODELS[idx])
                    } else if let Some(model) =
                        strandcut_ai::AI_MODELS.get(idx - strandcut_ai::SPEECH_MODELS.len())
                    {
                        strandcut_ai::delete_ai_model(&dir, model)
                    } else {
                        Err(format!("no model at index {idx}"))
                    }
                });
            match result {
                Ok(()) => {
                    refresh_model_cards(&window, &st);
                    refresh_ai_panel(&window, &st);
                    refresh_ai_tool_panel(&window, &st);
                }
                Err(message) => set_status(&window, &message),
            }
        });
    }

    on!(
        on_cancel_model_download,
        |_window: &MainWindow, st: &mut AppState| {
            st.ai_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    );

    // Transcriber single-select (settings batch 2): persist
    // caption_model=<id> and mirror into the captions
    // panel picker. Selecting an undownloaded tier only
    // preselects it; generation still goes through the
    // panel's explicit download-and-generate confirmation.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_caption_model(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.caption_model_index = index.clamp(0, 3) as usize;
            let _ = i18n::save_pref(
                "caption_model",
                strandcut_app::settings::caption_model_id(st.caption_model_index),
            );
            window.set_ai_model_index(st.caption_model_index as i32);
            refresh_model_cards(&window, &st);
            refresh_ai_panel(&window, &st);
        });
    }

    on!(on_zoom_in, |window: &MainWindow, st: &mut AppState| {
        zoom_by(window, st, 1.25);
    });

    on!(on_zoom_out, |window: &MainWindow, st: &mut AppState| {
        zoom_by(window, st, 0.8);
    });

    on!(
        on_jump_to_start,
        |window: &MainWindow, st: &mut AppState| {
            jump_playhead(window, st, 0.0);
        }
    );

    on!(on_jump_to_end, |window: &MainWindow, st: &mut AppState| {
        let end = st.session.duration_secs();
        jump_playhead(window, st, end);
    });

    on!(on_cancel_drag, |window: &MainWindow, st: &mut AppState| {
        cancel_pointer(window, st);
    });

    // Argument-carrying callbacks are wired manually.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_marker(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let markers = st.session.markers();
            if let Some(marker) = markers.get(index.max(0) as usize) {
                st.selected_marker = Some(marker.id);
                let time = marker.time_secs;
                jump_playhead(&window, &mut st, time);
                refresh(&window, &mut st);
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_marker(move |name, time_text, duration_text, color_index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(marker_id) = st.selected_marker else {
                return;
            };
            let parsed = (
                time_text.trim().parse::<f64>(),
                duration_text.trim().parse::<f64>(),
            );
            let (Ok(time_secs), Ok(duration_secs)) = parsed else {
                set_status(&window, i18n::tr(st.lang, Key::MarkerBadNumber));
                return;
            };
            if !time_secs.is_finite()
                || time_secs < 0.0
                || !duration_secs.is_finite()
                || duration_secs < 0.0
            {
                set_status(&window, i18n::tr(st.lang, Key::MarkerBadNumber));
                return;
            }
            let color = MARKER_COLORS
                .get(color_index.max(0) as usize)
                .copied()
                .unwrap_or(MARKER_COLORS[0]);
            let marker = Marker {
                id: marker_id,
                time_secs,
                duration_secs,
                name: name.to_string(),
                color: color.to_string(),
            };
            match st.session.update_marker(marker) {
                Ok(()) => {
                    after_edit(&window, &mut st);
                    set_status(&window, i18n::tr(st.lang, Key::MarkerUpdated));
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
        window.on_history_jump(move |position| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.jump_to_history(position.max(0) as usize) {
                Ok(moved) => {
                    after_edit(&window, &mut st);
                    set_status(
                        &window,
                        i18n::trf(st.lang, Key::HistoryJumped, &[&moved.to_string()]),
                    );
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
        window.on_fit_zoom(move |width_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.viewport_width_px = width_px;
            let duration = st.session.duration_secs().max(1.0);
            let available = (width_px - geometry::TRACK_HEADER_WIDTH_PX - 24.0).max(80.0);
            st.px_per_sec = (available / duration as f32)
                .clamp(geometry::MIN_PX_PER_SEC, geometry::MAX_PX_PER_SEC);
            st.scroll_offset_secs = 0.0;
            refresh(&window, &mut st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_resized(move |width_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if (st.viewport_width_px - width_px).abs() > 0.5 {
                st.viewport_width_px = width_px;
                refresh(&window, &mut st);
            }
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_down(move |x_px, y_px, _alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            pointer_down(&window, &mut st, x_px, y_px);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_move(move |x_px, y_px, alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            pointer_move(&window, &mut st, x_px, y_px, alt);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_up(move |x_px, y_px, alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            pointer_up(&window, &mut st, x_px, y_px, alt);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_cancel(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            cancel_pointer(&window, &mut st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_scroll(move |delta_x, delta_y, shift, width_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.viewport_width_px = width_px;
            timeline_scroll(&window, &mut st, delta_x, delta_y, shift);
        });
    }

    // ---- Workspace layout skeleton ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_workspace(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            switch_workspace(&window, &mut st, index.max(0) as usize);
            refresh(&window, &mut st);
            update_preview(&window, &mut st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_layout_resized(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            sync_layout_from_window(&window, &mut st);
            persist_layout(&st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_library_category_changed(move |category| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.layout.active_mut().library_category = category.clamp(0, 4);
            persist_layout(&st);
            let _ = &window;
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_section(move |section| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            window.set_inspector_section(section.clamp(-1, 5));
            st.layout.active_mut().inspector_section = section.clamp(-1, 5);
            persist_layout(&st);
            refresh(&window, &mut st);
        });
    }

    // ---- Shortcut editor ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_begin_capture(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.shortcut_capturing = Some(index.max(0) as usize);
            refresh_shortcut_rows(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_unbind_shortcut(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(meta) = bindable_commands().nth(index.max(0) as usize) else {
                return;
            };
            let _ = st.keymap.rebind(meta.id, None);
            st.shortcut_capturing = None;
            persist_keymap(&window, &st);
            window.set_shortcut_status(
                i18n::trf(
                    st.lang,
                    Key::ScBound,
                    &[
                        meta.label(ui_lang(st.lang)),
                        i18n::tr(st.lang, Key::ScUnbound),
                    ],
                )
                .into(),
            );
            refresh_shortcut_rows(&window, &st);
            refresh_command_tooltips(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_reset_shortcuts(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.keymap.reset();
            st.shortcut_capturing = None;
            persist_keymap(&window, &st);
            window.set_shortcut_status(i18n::tr(st.lang, Key::ScResetDone).into());
            refresh_shortcut_rows(&window, &st);
            refresh_command_tooltips(&window, &st);
        });
    }
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_capture_shortcut(move |key, ctrl, shift, alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(index) = st.shortcut_capturing else {
                return;
            };
            // Plain Escape cancels the capture.
            if key.as_str() == "Escape" && !ctrl && !shift && !alt {
                st.shortcut_capturing = None;
                window.set_shortcut_status("".into());
                refresh_shortcut_rows(&window, &st);
                return;
            }
            let Some(shortcut) = Shortcut::new(ctrl, shift, alt, key.as_str()) else {
                return; // modifier alone: keep waiting
            };
            let Some(meta) = bindable_commands().nth(index) else {
                st.shortcut_capturing = None;
                refresh_shortcut_rows(&window, &st);
                return;
            };
            match st.keymap.rebind(meta.id, Some(shortcut.clone())) {
                Ok(()) => {
                    st.shortcut_capturing = None;
                    persist_keymap(&window, &st);
                    window.set_shortcut_status(
                        i18n::trf(
                            st.lang,
                            Key::ScBound,
                            &[meta.label(ui_lang(st.lang)), &shortcut.to_string()],
                        )
                        .into(),
                    );
                    refresh_shortcut_rows(&window, &st);
                    refresh_command_tooltips(&window, &st);
                }
                Err(conflict) => {
                    let other = registry_command(conflict.other_id)
                        .map(|other| other.label(ui_lang(st.lang)))
                        .unwrap_or(conflict.other_id);
                    window.set_shortcut_status(
                        i18n::trf(st.lang, Key::ScConflict, &[&shortcut.to_string(), other]).into(),
                    );
                    // Stay in capture mode so another key can
                    // be tried immediately.
                    refresh_shortcut_rows(&window, &st);
                }
            }
        });
    }

    // ---- Keyboard dispatch through the registry keymap ----
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_handle_key(move |key, ctrl, shift, alt| {
            let Some(window) = weak.upgrade() else {
                return false;
            };
            let Some(shortcut) = Shortcut::new(ctrl, shift, alt, key.as_str()) else {
                return false;
            };
            // Resolve under the borrow, execute after dropping
            // it (invoked callbacks borrow the state again).
            let command_id = {
                let mut st = state.borrow_mut();
                let Some(meta) = st.keymap.lookup(&shortcut) else {
                    return false;
                };
                // Home page: editor commands must not fire
                // against the placeholder session. Settings
                // page: only the toggle (exit) fires.
                if st.page == 0 && !home_command_allowed(meta.id) {
                    return false;
                }
                if st.page == 2 && !settings_command_allowed(meta.id) {
                    return false;
                }
                if let Some(reason) = meta.disabled_reason(&command_context(&st)) {
                    set_status(&window, reason.text(ui_lang(st.lang)));
                    return true;
                }
                if let Some(index) = WORKSPACE_COMMANDS.iter().position(|id| *id == meta.id) {
                    switch_workspace(&window, &mut st, index);
                    return true;
                }
                meta.id
            };
            dispatch_command(&window, command_id);
            true
        });
    }
}

/// Execute a registry command by invoking the matching GUI
/// callback (the same entry the buttons use).
fn dispatch_command(window: &MainWindow, id: &str) {
    match id {
        "file.new" => window.invoke_new_project(),
        "file.open" => window.invoke_open_project(),
        "file.save" => window.invoke_save_project(),
        "file.home" => window.invoke_go_home(),
        "file.import_media" => window.invoke_import_media(),
        "file.export_video" => window.invoke_open_export_settings(),
        "file.canvas" => window.invoke_open_canvas_settings(),
        "app.settings" => window.invoke_toggle_settings(),
        "edit.undo" => window.invoke_undo(),
        "edit.redo" => window.invoke_redo(),
        "edit.split" => window.invoke_split_clip(),
        "edit.delete" => window.invoke_delete_clip(),
        "edit.ripple_delete" => window.invoke_delete_clip(),
        "edit.add_title" => window.invoke_add_title(),
        "edit.add_subtitle" => window.invoke_add_subtitle(),
        "edit.import_subtitles" => window.invoke_import_subtitles(),
        "edit.export_subtitles" => window.invoke_export_subtitles(),
        "edit.cancel" => window.invoke_cancel_drag(),
        "edit.ripple_trim_head" => window.invoke_ripple_trim_head(),
        "edit.ripple_trim_tail" => window.invoke_ripple_trim_tail(),
        "edit.nudge_left" => window.invoke_nudge_left(),
        "edit.nudge_right" => window.invoke_nudge_right(),
        "edit.insert" => window.invoke_insert_edit(),
        "edit.overwrite" => window.invoke_overwrite_edit(),
        "edit.lift" => window.invoke_lift_range(),
        "edit.extract" => window.invoke_extract_range(),
        "edit.mark_in" => window.invoke_program_mark_in(),
        "edit.mark_out" => window.invoke_program_mark_out(),
        "edit.clear_marks" => window.invoke_program_clear_marks(),
        "source.mark_in" => window.invoke_program_mark_in(),
        "source.mark_out" => window.invoke_program_mark_out(),
        "source.clear_marks" => window.invoke_program_clear_marks(),
        "source.play_pause" => window.invoke_play_pause(),
        "tool.selection" => window.invoke_select_tool(0),
        "tool.roll" => window.invoke_select_tool(1),
        "tool.slip" => window.invoke_select_tool(2),
        "tool.slide" => window.invoke_select_tool(3),
        "tool.rate_stretch" => window.invoke_select_tool(4),
        "playback.play_pause" => window.invoke_play_pause(),
        "playback.shuttle_reverse" => window.invoke_shuttle_j(),
        "playback.shuttle_stop" => window.invoke_shuttle_k(),
        "playback.shuttle_forward" => window.invoke_shuttle_l(),
        "playback.jump_start" => window.invoke_jump_to_start(),
        "playback.jump_end" => window.invoke_jump_to_end(),
        "marker.add" => window.invoke_add_marker(),
        "marker.next" => window.invoke_next_marker(),
        "marker.prev" => window.invoke_prev_marker(),
        "marker.list" => window.invoke_open_markers(),
        "history.panel" => window.invoke_open_history(),
        "view.toggle_snap" => window.invoke_toggle_snap(),
        "view.zoom_in" => window.invoke_zoom_in(),
        "view.zoom_out" => window.invoke_zoom_out(),
        "view.fit" => window.invoke_fit_zoom(window.get_timeline_width()),
        "ai.auto_captions" => window.invoke_open_ai_captions(),
        "ai.tts_voiceover" => window.invoke_open_ai_tool(0),
        "ai.denoise_clip" => window.invoke_open_ai_tool(1),
        "ai.remove_background" => window.invoke_open_ai_tool(2),
        "ai.upscale_clip" => window.invoke_open_ai_tool(3),
        "ai.stabilize_clip" => window.invoke_open_ai_tool(4),
        "ai.separate_clip" => window.invoke_open_ai_tool(5),
        _ => {}
    }
}

/// Reset scroll/drag state (new/open/recovered project).
fn reset_view(st: &mut AppState) {
    st.scroll_offset_secs = 0.0;
    st.pointer = PointerMode::Idle;
    st.follow_playhead = true;
    st.shuttle.set_rate(0.0);
    st.selected_marker = None;
    st.shown_source_frame = None;
    st.pending_frames.clear();
    st.last_program_frame = None;
    st.scopes_frame_sig = 0;
    st.has_scopes = false;
    st.curve_selected_point = None;
    st.mixer_levels.clear();
}

/// Zoom by `factor`, anchored on the playhead when it is visible.
fn zoom_by(window: &MainWindow, st: &mut AppState, factor: f32) {
    let new_px = geometry::zoomed_px_per_sec(st.px_per_sec, factor);
    st.scroll_offset_secs = geometry::zoom_scroll_offset(
        st.scroll_offset_secs,
        st.px_per_sec,
        new_px,
        st.session.playhead_secs,
        st.viewport_width_px,
    );
    st.px_per_sec = new_px;
    refresh(window, st);
}

/// Home/End: move the playhead and scroll it into view.
fn jump_playhead(window: &MainWindow, st: &mut AppState, secs: f64) {
    st.session.playhead_secs = secs.clamp(0.0, st.session.duration_secs().max(0.0));
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    st.scroll_offset_secs =
        geometry::follow_scroll_offset(st.scroll_offset_secs, st.session.playhead_secs, viewport);
    #[cfg(feature = "libav")]
    if st.playing {
        let playhead = st.session.playhead_secs;
        if let Some(player) = &mut st.player {
            player.seek(playhead, Instant::now());
        }
    }
    refresh(window, st);
    update_preview(window, st);
}

/// Wheel over the timeline. Shift+wheel or a dominant horizontal
/// delta (trackpad) scrolls; plain wheel zooms at the playhead.
/// Slint reports wheel-up / swipe-right as positive deltas, so
/// scrolling right (offset grows) subtracts the delta.
fn timeline_scroll(
    window: &MainWindow,
    st: &mut AppState,
    delta_x: f32,
    delta_y: f32,
    shift: bool,
) {
    if shift || delta_x.abs() > delta_y.abs() {
        let delta = if delta_x.abs() > delta_y.abs() {
            delta_x
        } else {
            delta_y
        };
        st.scroll_offset_secs -= (delta / st.px_per_sec) as f64;
        if st.playing {
            // Manual scroll during playback: stop following until
            // the next Play press.
            st.follow_playhead = false;
        }
        refresh(window, st);
    } else if delta_y != 0.0 {
        // ~1.16x per wheel notch (120px), clamped per event.
        let factor = (1.0013f32).powf(delta_y).clamp(0.5, 2.0);
        zoom_by(window, st, factor);
    }
}

/// Hit-test a clip block at (x, y): (track row, clip, grab zone).
/// The right edge of the last clip on a row stays grabbable even
/// though the half-open time interval excludes its end point.
fn clip_hit(
    st: &AppState,
    x_px: f32,
    y_px: f32,
) -> Option<(usize, strandcut_core::Clip, GrabZone)> {
    if x_px < geometry::TRACK_HEADER_WIDTH_PX {
        return None;
    }
    let timeline = st.session.project().active_timeline().ok()?;
    let row = geometry::track_index_at_y(y_px, timeline.tracks.len())?;
    let track_index = *strandcut_app::session::display_track_order(timeline).get(row)?;
    let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs);
    let track = &timeline.tracks[track_index];
    let clip = track
        .clips
        .iter()
        .find(|c| time >= c.start_secs && time < c.end_secs())
        .or_else(|| {
            track.clips.iter().find(|c| {
                let end_x = geometry::time_to_x(c.end_secs(), st.px_per_sec, st.scroll_offset_secs);
                (x_px - end_x).abs() <= drag::TRIM_EDGE_PX && time >= c.start_secs
            })
        })?
        .clone();
    let (clip_x, _, clip_width, _) = geometry::clip_rect(
        clip.start_secs,
        clip.duration_secs,
        row,
        st.px_per_sec,
        st.scroll_offset_secs,
    );
    Some((track_index, clip, drag::grab_zone(x_px, clip_x, clip_width)))
}

/// Scrub the playhead to a pointer x (ruler / empty-area drag).
fn scrub_to(window: &MainWindow, st: &mut AppState, x_px: f32) {
    let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs)
        .clamp(0.0, st.session.duration_secs().max(0.0));
    st.session.playhead_secs = time;
    #[cfg(feature = "libav")]
    if st.playing {
        if let Some(player) = &mut st.player {
            player.seek(time, Instant::now());
        }
    }
    refresh(window, st);
    update_preview(window, st);
}

/// Scrollbar strip geometry check + thumb, if currently shown.
fn scrollbar_thumb(st: &AppState) -> Option<(f32, f32)> {
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    geometry::scrollbar_thumb(
        st.scroll_offset_secs,
        st.session.duration_secs(),
        viewport,
        st.viewport_width_px,
    )
}

fn pointer_down(window: &MainWindow, st: &mut AppState, x_px: f32, y_px: f32) {
    // Scrollbar strip (bottom 12px) wins over clip hit-testing.
    let track_count = st
        .session
        .project()
        .active_timeline()
        .map(|t| t.tracks.len())
        .unwrap_or(0);
    let content_height = geometry::content_height_px(track_count);
    if x_px >= geometry::TRACK_HEADER_WIDTH_PX && y_px >= content_height {
        if let Some((thumb_x, thumb_width)) = scrollbar_thumb(st) {
            // Click outside the thumb pages it to the click first.
            let grab_dx = if x_px >= thumb_x && x_px <= thumb_x + thumb_width {
                x_px - thumb_x
            } else {
                let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
                st.scroll_offset_secs = geometry::scroll_offset_for_thumb_x(
                    x_px - thumb_width / 2.0,
                    st.session.duration_secs(),
                    viewport,
                    st.viewport_width_px,
                );
                thumb_width / 2.0
            };
            if st.playing {
                st.follow_playhead = false;
            }
            st.pointer = PointerMode::Scrollbar {
                grab_dx_px: grab_dx,
            };
            refresh(window, st);
            return;
        }
    }
    match clip_hit(st, x_px, y_px) {
        Some((track_index, clip, zone)) => {
            // Press on a clip selects it; the playhead does not
            // move (scrubbing is the ruler/empty area's job). The
            // drag itself starts past the movement threshold.
            st.session.selected_clip = Some(clip.id);
            if st.click_seek {
                scrub_to(window, st, x_px);
            }
            let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs);
            st.pointer = PointerMode::Clip(Box::new(ClipDrag {
                clip_id: clip.id,
                kind: match st.tool {
                    ToolMode::Selection => match zone {
                        GrabZone::Body => DragKind::Move,
                        GrabZone::LeftEdge => DragKind::TrimLeft,
                        GrabZone::RightEdge => DragKind::TrimRight,
                    },
                    ToolMode::Roll => DragKind::Roll,
                    ToolMode::Slip => DragKind::Slip,
                    ToolMode::Slide => DragKind::Slide,
                    ToolMode::RateStretch => DragKind::RateStretch,
                },
                active: false,
                press_x_px: x_px,
                press_y_px: y_px,
                orig_track_index: track_index,
                orig: (clip.start_secs, clip.duration_secs, clip.source_in_secs),
                grab_offset_secs: time - clip.start_secs,
                source_duration_secs: st.session.clip_source_duration(&clip),
                orig_p1: clip.p1.clone(),
                preview_track_index: track_index,
                preview: (clip.start_secs, clip.duration_secs, clip.source_in_secs),
                snap_line_secs: None,
                tool_delta_secs: 0.0,
                tool_raw_delta_secs: 0.0,
                preview_overrides: Vec::new(),
            }));
            refresh(window, st);
        }
        None => {
            st.pointer = PointerMode::Scrub;
            scrub_to(window, st, x_px);
        }
    }
}

fn pointer_move(window: &MainWindow, st: &mut AppState, x_px: f32, y_px: f32, alt: bool) {
    match st.pointer.clone() {
        PointerMode::Idle => {
            // Hover: trim-edge cursor over clip edges.
            let cursor = match clip_hit(st, x_px, y_px) {
                Some((_, _, GrabZone::LeftEdge | GrabZone::RightEdge)) => 1,
                _ => 0,
            };
            window.set_timeline_cursor(cursor);
        }
        PointerMode::Scrub => scrub_to(window, st, x_px),
        PointerMode::Scrollbar { grab_dx_px } => {
            let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
            st.scroll_offset_secs = geometry::scroll_offset_for_thumb_x(
                x_px - grab_dx_px,
                st.session.duration_secs(),
                viewport,
                st.viewport_width_px,
            );
            refresh(window, st);
        }
        PointerMode::Clip(mut drag_state) => {
            if !drag_state.active {
                let dx = x_px - drag_state.press_x_px;
                let dy = y_px - drag_state.press_y_px;
                if (dx * dx + dy * dy).sqrt() < drag::DRAG_THRESHOLD_PX {
                    return;
                }
                drag_state.active = true;
                // Dragging is an edit: stop playback (the player's
                // segment snapshot is about to be invalidated).
                stop_playback(window, st);
            }
            update_drag_preview(st, &mut drag_state, x_px, y_px, alt);
            let (start, duration, _) = drag_state.preview;
            let status = match drag_state.kind {
                DragKind::Move => i18n::trf(
                    st.lang,
                    Key::MoveStatus,
                    &[
                        &format!("{start:.2}"),
                        &format!("{duration:.2}"),
                        if drag_state.preview_track_index != drag_state.orig_track_index {
                            i18n::tr(st.lang, Key::OtherTrack)
                        } else {
                            ""
                        },
                    ],
                ),
                DragKind::TrimLeft | DragKind::TrimRight => i18n::trf(
                    st.lang,
                    Key::TrimStatus,
                    &[
                        &format!("{start:.2}"),
                        &format!("{:.2}", start + duration),
                        &format!("{duration:.2}"),
                    ],
                ),
                DragKind::Roll => i18n::trf(
                    st.lang,
                    Key::Rolled,
                    &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                ),
                DragKind::Slip => i18n::trf(
                    st.lang,
                    Key::Slipped,
                    &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                ),
                DragKind::Slide => i18n::trf(
                    st.lang,
                    Key::Slid,
                    &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                ),
                DragKind::RateStretch => {
                    i18n::trf(st.lang, Key::RateStretched, &[&format!("{duration:.2}")])
                }
            };
            st.pointer = PointerMode::Clip(drag_state);
            window.set_timeline_cursor(2);
            refresh(window, st);
            set_status(window, status);
        }
    }
}

/// Resolve the drag preview placement from the pointer position
/// (snap + collision/source clamping in `drag.rs`). Alt or the
/// tray snapping toggle disables snapping. The model is untouched until pointer-up.
fn update_drag_preview(st: &AppState, drag_state: &mut ClipDrag, x_px: f32, y_px: f32, alt: bool) {
    let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs);
    let snap_threshold = if alt || !st.snap_enabled {
        0.0
    } else {
        (drag::SNAP_THRESHOLD_PX / st.px_per_sec) as f64
    };
    let candidates = drag::snap_candidates(
        st.session.playhead_secs,
        &st.session.all_clip_spans(),
        drag_state.clip_id,
    );
    match drag_state.kind {
        DragKind::Move => {
            // Target row: the row under the pointer if it accepts
            // this clip kind, else keep the last legal row (the
            // clip visually bounces off illegal rows).
            if let Ok(timeline) = st.session.project().active_timeline() {
                if let Some(row) = geometry::track_index_at_y(y_px, timeline.tracks.len()) {
                    let row = strandcut_app::session::display_track_order(timeline)
                        .get(row)
                        .copied()
                        .unwrap_or(row);
                    let kind = timeline
                        .find_clip(drag_state.clip_id)
                        .map(|(_, c)| c.kind)
                        .unwrap_or(ClipKind::Video);
                    if drag::track_accepts(
                        kind,
                        &timeline.tracks[row].name,
                        strandcut_app::session::TITLE_TRACK_NAME,
                        strandcut_app::session::SUBTITLE_TRACK_NAME,
                    ) {
                        drag_state.preview_track_index = row;
                    }
                }
            }
            let target_spans: Vec<drag::ClipSpan> = st
                .session
                .track_clip_spans(drag_state.preview_track_index)
                .into_iter()
                .filter(|span| span.clip_id != drag_state.clip_id)
                .collect();
            let resolution = drag::resolve_move_start(
                time - drag_state.grab_offset_secs,
                drag_state.orig.1,
                &target_spans,
                &candidates,
                snap_threshold,
            );
            drag_state.preview = (resolution.start_secs, drag_state.orig.1, drag_state.orig.2);
            drag_state.snap_line_secs = resolution.snap_line_secs;
        }
        DragKind::TrimLeft => {
            let spans = st.session.track_clip_spans(drag_state.orig_track_index);
            let (prev_end, _) = drag::neighbour_bounds(
                &spans,
                drag_state.clip_id,
                drag_state.orig.0,
                drag_state.orig.0 + drag_state.orig.1,
            );
            let (placement, snap_line) = drag::resolve_trim_left_with_speed(
                drag_state.orig,
                time,
                prev_end,
                drag_state.source_duration_secs.is_some(),
                &drag_state.orig_p1,
                &candidates,
                snap_threshold,
            );
            drag_state.preview = placement;
            drag_state.snap_line_secs = snap_line;
        }
        DragKind::TrimRight => {
            let spans = st.session.track_clip_spans(drag_state.orig_track_index);
            let (_, next_start) = drag::neighbour_bounds(
                &spans,
                drag_state.clip_id,
                drag_state.orig.0,
                drag_state.orig.0 + drag_state.orig.1,
            );
            let (placement, snap_line) = drag::resolve_trim_right_with_speed(
                drag_state.orig,
                time,
                next_start,
                drag_state.source_duration_secs,
                &drag_state.orig_p1,
                &candidates,
                snap_threshold,
            );
            drag_state.preview = placement;
            drag_state.snap_line_secs = snap_line;
        }
        DragKind::Roll | DragKind::Slip | DragKind::Slide | DragKind::RateStretch => {
            // Trim tool group (#4): delta from the press point,
            // clamped so preview and commit agree; the core
            // command revalidates source limits exactly.
            let press_time = drag_state.orig.0 + drag_state.grab_offset_secs;
            let raw_delta = time - press_time;
            drag_state.tool_raw_delta_secs = raw_delta;
            drag_state.snap_line_secs = None;
            drag_state.preview_overrides.clear();
            let timeline = st.session.project().active_timeline().ok();
            let track_clips: Vec<strandcut_core::Clip> = timeline
                .and_then(|t| t.tracks.get(drag_state.orig_track_index))
                .map(|track| {
                    track
                        .clips_sorted()
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let orig_end = drag_state.orig.0 + drag_state.orig.1;
            let prev = track_clips
                .iter()
                .find(|c| (c.end_secs() - drag_state.orig.0).abs() <= 1e-9)
                .cloned();
            let next = track_clips
                .iter()
                .find(|c| (c.start_secs - orig_end).abs() <= 1e-9)
                .cloned();
            let min_dur = drag::MIN_CLIP_DURATION_SECS;
            match drag_state.kind {
                DragKind::Roll => {
                    let (min_delta, max_delta) = match &next {
                        Some(next) => (
                            (-(drag_state.orig.1 - min_dur)).max(-next.source_in_secs),
                            next.duration_secs - min_dur,
                        ),
                        None => (0.0, 0.0),
                    };
                    let delta = drag::clamp_tool_delta(raw_delta, min_delta, max_delta);
                    drag_state.tool_delta_secs = delta;
                    if let Some(next) = &next {
                        let (left, right) = drag::roll_preview(
                            drag_state.orig,
                            (next.start_secs, next.duration_secs, next.source_in_secs),
                            delta,
                        );
                        drag_state.preview = left;
                        drag_state.preview_overrides = vec![(next.id, right)];
                    } else {
                        drag_state.preview = drag_state.orig;
                    }
                }
                DragKind::Slip => {
                    let span = drag_state.orig_p1.source_span_secs(drag_state.orig.1);
                    let max_delta = drag_state
                        .source_duration_secs
                        .map(|duration| duration - drag_state.orig.2 - span)
                        .unwrap_or(f64::MAX);
                    let delta = drag::clamp_tool_delta(raw_delta, -drag_state.orig.2, max_delta);
                    drag_state.tool_delta_secs = delta;
                    drag_state.preview = drag::slip_preview(drag_state.orig, delta);
                }
                DragKind::Slide => {
                    let (min_delta, max_delta) = match (&prev, &next) {
                        (Some(prev), Some(next)) => (
                            (-(prev.duration_secs - min_dur)).max(-next.source_in_secs),
                            next.duration_secs - min_dur,
                        ),
                        _ => (0.0, 0.0),
                    };
                    let delta = drag::clamp_tool_delta(raw_delta, min_delta, max_delta);
                    drag_state.tool_delta_secs = delta;
                    if let (Some(prev), Some(next)) = (&prev, &next) {
                        let (prev_p, clip_p, next_p) = drag::slide_preview(
                            (prev.start_secs, prev.duration_secs, prev.source_in_secs),
                            drag_state.orig,
                            (next.start_secs, next.duration_secs, next.source_in_secs),
                            delta,
                        );
                        drag_state.preview = clip_p;
                        drag_state.preview_overrides = vec![(prev.id, prev_p), (next.id, next_p)];
                    } else {
                        drag_state.preview = drag_state.orig;
                    }
                }
                DragKind::RateStretch => {
                    // Slower stretch may not overlap the next
                    // clip (core rejects); clamp flush to it.
                    let spans = st.session.track_clip_spans(drag_state.orig_track_index);
                    let (_, next_start) = drag::neighbour_bounds(
                        &spans,
                        drag_state.clip_id,
                        drag_state.orig.0,
                        orig_end,
                    );
                    let max_delta = next_start.map(|start| start - orig_end).unwrap_or(f64::MAX);
                    let delta = drag::clamp_tool_delta(
                        raw_delta,
                        -(drag_state.orig.1 - min_dur),
                        max_delta,
                    );
                    drag_state.tool_delta_secs = delta;
                    drag_state.preview = drag::rate_stretch_preview(drag_state.orig, delta);
                }
                _ => unreachable!(),
            }
        }
    }
}

fn pointer_up(window: &MainWindow, st: &mut AppState, x_px: f32, y_px: f32, alt: bool) {
    let mode = std::mem::replace(&mut st.pointer, PointerMode::Idle);
    window.set_timeline_cursor(0);
    match mode {
        PointerMode::Clip(mut drag_state) if drag_state.active => {
            // Final resolve at the release point, then commit as
            // ONE command (one undo step, dirty + autosave debounce
            // start here — never during the drag).
            update_drag_preview(st, &mut drag_state, x_px, y_px, alt);
            // Trim tools commit the clamped delta; a fully
            // clamped drag (missing neighbour) commits the raw
            // delta so the core error surfaces explicitly.
            let tool_delta = if drag_state.tool_delta_secs.abs() < 1e-9
                && drag_state.tool_raw_delta_secs.abs() >= 1e-9
            {
                drag_state.tool_raw_delta_secs
            } else {
                drag_state.tool_delta_secs
            };
            let result = match drag_state.kind {
                DragKind::Move => st.session.move_clip(
                    drag_state.clip_id,
                    drag_state.preview_track_index,
                    drag_state.preview.0,
                ),
                DragKind::TrimLeft | DragKind::TrimRight => {
                    st.session.trim_clip(drag_state.clip_id, drag_state.preview)
                }
                DragKind::Roll => st.session.roll_selected(tool_delta),
                DragKind::Slip => st.session.slip_selected(tool_delta),
                DragKind::Slide => st.session.slide_selected(tool_delta),
                DragKind::RateStretch => st.session.rate_stretch_selected(drag_state.preview.1),
            };
            match result {
                Ok(true) => {
                    after_edit(window, st);
                    set_status(
                        window,
                        match drag_state.kind {
                            DragKind::Roll => i18n::trf(
                                st.lang,
                                Key::Rolled,
                                &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                            ),
                            DragKind::Slip => i18n::trf(
                                st.lang,
                                Key::Slipped,
                                &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                            ),
                            DragKind::Slide => i18n::trf(
                                st.lang,
                                Key::Slid,
                                &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                            ),
                            DragKind::RateStretch => i18n::trf(
                                st.lang,
                                Key::RateStretched,
                                &[&format!("{:.2}", drag_state.preview.1)],
                            ),
                            DragKind::Move => i18n::tr(st.lang, Key::ClipMoved).to_string(),
                            _ => i18n::tr(st.lang, Key::ClipTrimmed).to_string(),
                        },
                    );
                }
                Ok(false) => refresh(window, st),
                Err(message) => {
                    refresh(window, st);
                    set_status(window, i18n::localize_error(st.lang, &message));
                }
            }
        }
        // Click-select (below threshold), scrub end, scrollbar end:
        // selection/playhead/offset already applied live.
        _ => refresh(window, st),
    }
}

/// Esc / pointer-cancel: drop any in-progress drag preview; the
/// model was never touched, so there is nothing to roll back.
fn cancel_pointer(window: &MainWindow, st: &mut AppState) {
    let was_dragging = matches!(&st.pointer, PointerMode::Clip(d) if d.active);
    st.pointer = PointerMode::Idle;
    window.set_timeline_cursor(0);
    refresh(window, st);
    if was_dragging {
        set_status(window, i18n::tr(st.lang, Key::DragCancelled));
    }
}

fn save(window: &MainWindow, st: &mut AppState) {
    if st.session.project_path.is_some() {
        match st.session.save() {
            Ok(path) => {
                record_recent_for_session(st);
                refresh(window, st);
                set_status(
                    window,
                    i18n::trf(st.lang, Key::Saved, &[&path.display().to_string()]),
                );
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
        return;
    }
    let picked = rfd::FileDialog::new()
        .set_title(i18n::tr(st.lang, Key::DialogSave))
        .add_filter(i18n::tr(st.lang, Key::FilterProject), &["json"])
        .set_file_name("untitled.strandcut.json")
        .save_file();
    if let Some(path) = picked {
        let path = ensure_project_extension(&path);
        match st.session.save_as(&path) {
            Ok(()) => {
                record_recent_for_session(st);
                refresh(window, st);
                set_status(
                    window,
                    i18n::trf(st.lang, Key::Saved, &[&path.display().to_string()]),
                );
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    }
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
