//! Timeline drag editing: pure constraint math for moving and
//! trimming clips with the pointer.
//!
//! Everything here is a pure function over plain numbers/spans so
//! the rules that decide where a dragged clip may land — snapping,
//! collision clamping, source-media limits, cross-track legality —
//! are unit-tested headlessly. The Slint layer forwards pointer
//! positions; `main.rs` owns the drag state machine; the actual
//! edit is committed on pointer-up as ONE core command
//! (`MoveClip` / `TrimClip`), so a whole drag is one undo step and
//! Esc / pointer-cancel simply drops the preview state.
//!
//! Rules (P0):
//! - Move: the clip follows the pointer; its start and end snap to
//!   the playhead, other clips' edges (any track) and 0 within
//!   [`SNAP_THRESHOLD_PX`]. On collision with a clip on the target
//!   track the position clamps flush against the nearest blocking
//!   edge instead of rejecting the drop — the clip slides along
//!   neighbours and can never overlap or go negative.
//! - Cross-track: title clips may only live on the Titles track,
//!   subtitle cues only on the Subtitles track, media clips on
//!   neither. An illegal target row keeps the clip on its current
//!   row (visual bounce).
//! - Trim: left edge moves start+source_in together (source_in
//!   clamped to `[0, source_duration - min]` for media; titles and
//!   subtitles have no source limit), right edge moves duration
//!   (media clamped to the remaining source). Both clamp against
//!   neighbours and a minimum duration. Edges snap like move edges.
//! - Speed: trims are speed-aware (`*_with_speed`). Head trim
//!   advances `source_in` by the speed integral over the trimmed
//!   fraction (extending the head extrapolates at the start
//!   speed, so the source-head limit is `source_in / start_speed`
//!   timeline seconds); tail trim limits the new duration by the
//!   remaining source divided by the clip's average speed (the
//!   fraction-keyframed curve stretches with the new duration, so
//!   its average is unchanged).

use strandcut_core::{ClipKind, ClipP1};

/// Pointer must move at least this many px before a press on a clip
/// becomes a drag (below it, the press is a click-select / scrub).
pub const DRAG_THRESHOLD_PX: f32 = 4.0;
/// Snap distance in screen pixels (converted to seconds at the
/// current zoom, so snapping feels constant at any zoom).
pub const SNAP_THRESHOLD_PX: f32 = 8.0;
/// Width of the trim hot zone at each clip edge, in screen pixels.
pub const TRIM_EDGE_PX: f32 = 7.0;
/// Minimum clip duration after a trim (seconds).
pub const MIN_CLIP_DURATION_SECS: f64 = 0.1;

/// One clip's occupied span on a track, for collision checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipSpan {
    pub clip_id: u64,
    pub start_secs: f64,
    pub end_secs: f64,
}

/// Which part of a clip the pointer grabbed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabZone {
    Body,
    LeftEdge,
    RightEdge,
}

/// Classify a pointer x inside a clip block `[clip_x, clip_x+width]`.
/// Edge zones shrink for very narrow clips so the body stays
/// grabbable; a clip narrower than two edge zones is all body.
pub fn grab_zone(pointer_x_px: f32, clip_x_px: f32, clip_width_px: f32) -> GrabZone {
    if clip_width_px < TRIM_EDGE_PX * 3.0 {
        return GrabZone::Body;
    }
    if pointer_x_px - clip_x_px <= TRIM_EDGE_PX {
        GrabZone::LeftEdge
    } else if clip_x_px + clip_width_px - pointer_x_px <= TRIM_EDGE_PX {
        GrabZone::RightEdge
    } else {
        GrabZone::Body
    }
}

/// Snap `value_secs` to the nearest candidate within
/// `threshold_secs`. Returns (snapped value, candidate hit).
pub fn snap_value(value_secs: f64, candidates: &[f64], threshold_secs: f64) -> (f64, Option<f64>) {
    let mut best: Option<(f64, f64)> = None; // (distance, candidate)
    for &candidate in candidates {
        let distance = (value_secs - candidate).abs();
        if distance <= threshold_secs && best.map(|(d, _)| distance < d).unwrap_or(true) {
            best = Some((distance, candidate));
        }
    }
    match best {
        Some((_, candidate)) => (candidate, Some(candidate)),
        None => (value_secs, None),
    }
}

/// Snap candidates for a drag: 0, the playhead, and every other
/// clip's start/end on every track (edges align across tracks in
/// every mainstream editor). The dragged clip's own edges are
/// excluded by id.
pub fn snap_candidates(playhead_secs: f64, spans: &[ClipSpan], dragged_clip_id: u64) -> Vec<f64> {
    let mut candidates = vec![0.0, playhead_secs.max(0.0)];
    for span in spans {
        if span.clip_id != dragged_clip_id {
            candidates.push(span.start_secs);
            candidates.push(span.end_secs);
        }
    }
    candidates
}

/// Result of resolving a move drag position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveResolution {
    pub start_secs: f64,
    /// Snap line to draw (timeline seconds), if a snap engaged.
    pub snap_line_secs: Option<f64>,
}

/// Resolve a dragged clip's start: snap start-or-end to the
/// nearest candidate, clamp to >= 0, then clamp flush against
/// neighbours on the target track (`target_spans`, excluding the
/// dragged clip) so the result never overlaps.
///
/// Collision clamping: if the desired span overlaps a neighbour,
/// the clip stops flush on the side it approached from (desired
/// start before the neighbour's centre -> stop at
/// `neighbour.start - duration`; otherwise at `neighbour.end`).
/// Repeated until stable, so a clip dragged into a packed row
/// settles in the nearest legal slot instead of tunnelling.
pub fn resolve_move_start(
    desired_start_secs: f64,
    duration_secs: f64,
    target_spans: &[ClipSpan],
    candidates: &[f64],
    snap_threshold_secs: f64,
) -> MoveResolution {
    // Snap whichever edge (start or end) is closer to a candidate.
    let (snapped_start, hit_start) =
        snap_value(desired_start_secs, candidates, snap_threshold_secs);
    let (snapped_end, hit_end) = snap_value(
        desired_start_secs + duration_secs,
        candidates,
        snap_threshold_secs,
    );
    let (mut start, snap_line) = match (hit_start, hit_end) {
        (Some(_), Some(_)) => {
            if (snapped_start - desired_start_secs).abs()
                <= (snapped_end - duration_secs - desired_start_secs).abs()
            {
                (snapped_start, hit_start)
            } else {
                (snapped_end - duration_secs, hit_end)
            }
        }
        (Some(_), None) => (snapped_start, hit_start),
        (None, Some(_)) => (snapped_end - duration_secs, hit_end),
        (None, None) => (desired_start_secs, None),
    };
    start = start.max(0.0);

    // Collision clamp: candidate legal positions are the desired
    // start itself plus flush against every neighbour edge (and
    // 0); pick the legal candidate nearest the desired start.
    // This never overlaps, never tunnels through a packed row,
    // and the clip flips to a neighbour's far side only once the
    // pointer passes the midpoint — predictable sliding.
    let legal = |candidate: f64| {
        candidate >= 0.0
            && target_spans.iter().all(|span| {
                candidate + duration_secs <= span.start_secs || candidate >= span.end_secs
            })
    };
    if !legal(start) {
        let mut candidates = vec![0.0];
        for span in target_spans {
            candidates.push(span.start_secs - duration_secs);
            candidates.push(span.end_secs);
        }
        start = candidates
            .into_iter()
            .filter(|c| legal(*c))
            .min_by(|a, b| {
                (a - start)
                    .abs()
                    .total_cmp(&(b - start).abs())
                    .then(a.total_cmp(b))
            })
            .unwrap_or(start.max(0.0));
    }
    MoveResolution {
        start_secs: start.max(0.0),
        snap_line_secs: snap_line,
    }
}

/// Whether a clip of `kind` may live on a track. The Titles
/// track holds only title clips, the Subtitles track only
/// subtitle cues (both identified by name, matching session
/// constants); every other track holds only media clips.
pub fn track_accepts(
    kind: ClipKind,
    track_name: &str,
    title_track_name: &str,
    subtitle_track_name: &str,
) -> bool {
    match kind {
        ClipKind::Text => track_name == title_track_name,
        ClipKind::Subtitle => track_name == subtitle_track_name,
        _ => track_name != title_track_name && track_name != subtitle_track_name,
    }
}

/// Placement triple (start, duration, source_in) — mirrors core's
/// `ClipPlacement`.
pub type Placement = (f64, f64, f64);

/// Resolve a left-edge trim. `desired_start_secs` is where the
/// pointer wants the new start; the end stays fixed, duration and
/// source_in move with the start. Clamps, in order: snap, previous
/// neighbour's end, source head (`source_in >= 0`, media only —
/// pass `has_source_limit: false` for titles/images/subtitles),
/// minimum duration, and 0.
pub fn resolve_trim_left(
    original: Placement,
    desired_start_secs: f64,
    prev_end_secs: Option<f64>,
    has_source_limit: bool,
    candidates: &[f64],
    snap_threshold_secs: f64,
) -> (Placement, Option<f64>) {
    resolve_trim_left_with_speed(
        original,
        desired_start_secs,
        prev_end_secs,
        has_source_limit,
        &ClipP1::default(),
        candidates,
        snap_threshold_secs,
    )
}

/// Speed-aware left trim (see module docs): trimming the head
/// by `delta` timeline seconds advances `source_in` by the
/// speed integral over the trimmed fraction; extending it
/// reveals source at the start speed.
pub fn resolve_trim_left_with_speed(
    original: Placement,
    desired_start_secs: f64,
    prev_end_secs: Option<f64>,
    has_source_limit: bool,
    speed: &ClipP1,
    candidates: &[f64],
    snap_threshold_secs: f64,
) -> (Placement, Option<f64>) {
    let (start0, duration0, source_in0) = original;
    let end = start0 + duration0;
    let (snapped, snap_line) = snap_value(desired_start_secs, candidates, snap_threshold_secs);
    let mut start = snapped.max(0.0);
    if let Some(prev_end) = prev_end_secs {
        start = start.max(prev_end);
    }
    if has_source_limit {
        // Cannot reveal source before 0: extending the head
        // consumes source at the start speed.
        let start_speed = speed.speed_at_fraction(0.0).max(1e-9);
        start = start.max(start0 - source_in0 / start_speed);
    }
    // Minimum duration: start <= end - MIN.
    start = start.min(end - MIN_CLIP_DURATION_SECS);
    // Re-apply lower bounds in case min-duration pushed past them
    // (can only happen for an already-sub-minimum clip; keep the
    // neighbour/source clamps authoritative).
    if let Some(prev_end) = prev_end_secs {
        start = start.max(prev_end.min(end - MIN_CLIP_DURATION_SECS));
    }
    let delta = start - start0;
    let source_in = if delta >= 0.0 {
        // Source consumed by the trimmed-away head fraction.
        source_in0 + speed.source_offset_at_fraction(duration0, delta / duration0.max(1e-9))
    } else {
        // Revealed head extrapolates at the start speed.
        source_in0 + delta * speed.speed_at_fraction(0.0)
    };
    ((start, duration0 - delta, source_in.max(0.0)), snap_line)
}

/// Resolve a right-edge trim. `desired_end_secs` is where the
/// pointer wants the new end; start and source_in stay fixed.
/// Clamps: snap, next neighbour's start, remaining source
/// (`source_in + duration <= source_duration`, media only),
/// minimum duration.
pub fn resolve_trim_right(
    original: Placement,
    desired_end_secs: f64,
    next_start_secs: Option<f64>,
    source_duration_secs: Option<f64>,
    candidates: &[f64],
    snap_threshold_secs: f64,
) -> (Placement, Option<f64>) {
    resolve_trim_right_with_speed(
        original,
        desired_end_secs,
        next_start_secs,
        source_duration_secs,
        &ClipP1::default(),
        candidates,
        snap_threshold_secs,
    )
}

/// Speed-aware right trim: the stretched curve keeps its
/// average speed, so the source limit is the remaining source
/// divided by that average (2x clip: half the timeline room).
pub fn resolve_trim_right_with_speed(
    original: Placement,
    desired_end_secs: f64,
    next_start_secs: Option<f64>,
    source_duration_secs: Option<f64>,
    speed: &ClipP1,
    candidates: &[f64],
    snap_threshold_secs: f64,
) -> (Placement, Option<f64>) {
    let (start0, duration0, source_in0) = original;
    let (snapped, snap_line) = snap_value(desired_end_secs, candidates, snap_threshold_secs);
    let mut end = snapped;
    if let Some(next_start) = next_start_secs {
        end = end.min(next_start);
    }
    if let Some(source_duration) = source_duration_secs {
        let average_speed = if duration0 > 0.0 {
            speed.source_span_secs(duration0) / duration0
        } else {
            1.0
        }
        .max(1e-9);
        end = end.min(start0 + (source_duration - source_in0).max(0.0) / average_speed);
    }
    end = end.max(start0 + MIN_CLIP_DURATION_SECS);
    ((start0, end - start0, source_in0), snap_line)
}

/// Neighbour bounds of a clip on its track: (previous clip's end,
/// next clip's start), for trim clamping.
pub fn neighbour_bounds(
    spans: &[ClipSpan],
    clip_id: u64,
    start_secs: f64,
    end_secs: f64,
) -> (Option<f64>, Option<f64>) {
    let mut prev_end: Option<f64> = None;
    let mut next_start: Option<f64> = None;
    for span in spans {
        if span.clip_id == clip_id {
            continue;
        }
        if span.end_secs <= start_secs {
            prev_end = Some(prev_end.map_or(span.end_secs, |p: f64| p.max(span.end_secs)));
        }
        if span.start_secs >= end_secs {
            next_start = Some(next_start.map_or(span.start_secs, |n: f64| n.min(span.start_secs)));
        }
    }
    (prev_end, next_start)
}

/// Timeline tool mode (adaptation #4/#5): selection (move +
/// edge trim) plus the trim tool group. The tray flyout
/// shows one slot for the group; the registry ids are
/// `tool.selection` / `tool.roll` / `tool.slip` /
/// `tool.slide` / `tool.rate_stretch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolMode {
    #[default]
    Selection,
    Roll,
    Slip,
    Slide,
    RateStretch,
}

impl ToolMode {
    /// Tray slot index (0 selection, 1 roll, 2 slip, 3 slide,
    /// 4 rate stretch).
    pub fn index(self) -> i32 {
        match self {
            ToolMode::Selection => 0,
            ToolMode::Roll => 1,
            ToolMode::Slip => 2,
            ToolMode::Slide => 3,
            ToolMode::RateStretch => 4,
        }
    }

    pub fn from_index(index: i32) -> ToolMode {
        match index {
            1 => ToolMode::Roll,
            2 => ToolMode::Slip,
            3 => ToolMode::Slide,
            4 => ToolMode::RateStretch,
            _ => ToolMode::Selection,
        }
    }

    pub fn registry_id(self) -> &'static str {
        match self {
            ToolMode::Selection => "tool.selection",
            ToolMode::Roll => "tool.roll",
            ToolMode::Slip => "tool.slip",
            ToolMode::Slide => "tool.slide",
            ToolMode::RateStretch => "tool.rate_stretch",
        }
    }
}

/// Clamp a tool-drag delta so no affected clip drops below
/// the minimum duration. `min_delta`/`max_delta` are the
/// caller's geometric limits (neighbour durations, source
/// head room); the result is the delta the preview shows
/// and the commit applies, so preview and commit agree.
pub fn clamp_tool_delta(delta_secs: f64, min_delta: f64, max_delta: f64) -> f64 {
    if min_delta > max_delta {
        return 0.0;
    }
    delta_secs.clamp(min_delta, max_delta)
}

/// Roll preview placements for (left, right) at `delta`
/// (already clamped): left tail and right head move
/// together; right source_in follows at unity speed for the
/// ghost (the core command recomputes it speed-exactly).
pub fn roll_preview(left: Placement, right: Placement, delta_secs: f64) -> (Placement, Placement) {
    (
        (left.0, left.1 + delta_secs, left.2),
        (
            right.0 + delta_secs,
            right.1 - delta_secs,
            (right.2 + delta_secs).max(0.0),
        ),
    )
}

/// Slip preview: placement fixed, source window moves.
pub fn slip_preview(placement: Placement, delta_source_secs: f64) -> Placement {
    (
        placement.0,
        placement.1,
        (placement.2 + delta_source_secs).max(0.0),
    )
}

/// Slide preview placements for (prev, clip, next).
pub fn slide_preview(
    prev: Placement,
    clip: Placement,
    next: Placement,
    delta_secs: f64,
) -> (Placement, Placement, Placement) {
    (
        (prev.0, prev.1 + delta_secs, prev.2),
        (clip.0 + delta_secs, clip.1, clip.2),
        (
            next.0 + delta_secs,
            next.1 - delta_secs,
            (next.2 + delta_secs).max(0.0),
        ),
    )
}

/// Rate-stretch preview: duration follows the drag (clamped
/// to the minimum), start/source_in fixed.
pub fn rate_stretch_preview(placement: Placement, delta_secs: f64) -> Placement {
    (
        placement.0,
        (placement.1 + delta_secs).max(MIN_CLIP_DURATION_SECS),
        placement.2,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(id: u64, start: f64, end: f64) -> ClipSpan {
        ClipSpan {
            clip_id: id,
            start_secs: start,
            end_secs: end,
        }
    }

    #[test]
    fn grab_zones_and_narrow_clips() {
        assert_eq!(grab_zone(102.0, 100.0, 80.0), GrabZone::LeftEdge);
        assert_eq!(grab_zone(176.0, 100.0, 80.0), GrabZone::RightEdge);
        assert_eq!(grab_zone(140.0, 100.0, 80.0), GrabZone::Body);
        // Narrow clip: all body so it stays movable.
        assert_eq!(grab_zone(101.0, 100.0, 15.0), GrabZone::Body);
    }

    #[test]
    fn snap_hits_nearest_within_threshold_only() {
        let candidates = vec![0.0, 4.0, 8.0];
        assert_eq!(snap_value(4.15, &candidates, 0.2), (4.0, Some(4.0)));
        assert_eq!(snap_value(4.5, &candidates, 0.2), (4.5, None));
        // Nearest wins when two are in range.
        assert_eq!(snap_value(3.92, &[3.8, 4.0], 0.2), (4.0, Some(4.0)));
    }

    #[test]
    fn move_snaps_start_or_end_to_playhead_and_edges() {
        // Dragged 2s clip, playhead at 10, neighbour [4,6).
        let spans = vec![span(1, 0.0, 2.0), span(2, 4.0, 6.0)];
        let candidates = snap_candidates(10.0, &spans, 1);
        // Start near playhead snaps start onto it.
        let r = resolve_move_start(9.9, 2.0, &[], &candidates, 0.2);
        assert_eq!(r.start_secs, 10.0);
        assert_eq!(r.snap_line_secs, Some(10.0));
        // End near neighbour start (4) snaps end onto it: start 2.
        let r = resolve_move_start(2.1, 2.0, &[span(2, 4.0, 6.0)], &candidates, 0.2);
        assert_eq!(r.start_secs, 2.0);
        assert_eq!(r.snap_line_secs, Some(4.0));
        // Far from everything: no snap, exact desired position.
        let r = resolve_move_start(20.0, 2.0, &[], &candidates, 0.2);
        assert_eq!(r.start_secs, 20.0);
        assert_eq!(r.snap_line_secs, None);
        // Negative desired clamps to 0.
        assert_eq!(resolve_move_start(-3.0, 2.0, &[], &[], 0.2).start_secs, 0.0);
    }

    #[test]
    fn move_collision_clamps_flush_instead_of_overlapping() {
        // Neighbour [4,8); dragged clip is 2s.
        let target = vec![span(2, 4.0, 8.0)];
        // Approaching from the left, desired inside neighbour:
        // stops flush at 4 - 2 = 2.
        assert_eq!(
            resolve_move_start(3.5, 2.0, &target, &[], 0.0).start_secs,
            2.0
        );
        // Approaching from the right: stops flush at 8.
        assert_eq!(
            resolve_move_start(7.0, 2.0, &target, &[], 0.0).start_secs,
            8.0
        );
        // Free space: untouched.
        assert_eq!(
            resolve_move_start(10.0, 2.0, &target, &[], 0.0).start_secs,
            10.0
        );
        // Packed row [0,4) [4,8): a 2s clip dropped at 3 settles in
        // a legal slot (flush right of the pack) and never overlaps.
        let packed = vec![span(2, 0.0, 4.0), span(3, 4.0, 8.0)];
        let r = resolve_move_start(3.0, 2.0, &packed, &[], 0.0);
        assert!(packed
            .iter()
            .all(|s| r.start_secs + 2.0 <= s.start_secs || r.start_secs >= s.end_secs));
        assert_eq!(r.start_secs, 8.0);
        // Blocker at 0 approached from left flips to its right.
        let at_zero = vec![span(2, 0.0, 4.0)];
        assert_eq!(
            resolve_move_start(1.0, 2.0, &at_zero, &[], 0.0).start_secs,
            4.0
        );
    }

    #[test]
    fn cross_track_legality_rules() {
        let ok = |kind, track| track_accepts(kind, track, "Titles", "Subtitles");
        assert!(ok(ClipKind::Text, "Titles"));
        assert!(!ok(ClipKind::Text, "Track 1"));
        assert!(!ok(ClipKind::Text, "Subtitles"));
        assert!(ok(ClipKind::Subtitle, "Subtitles"));
        assert!(!ok(ClipKind::Subtitle, "Titles"));
        assert!(!ok(ClipKind::Subtitle, "Track 1"));
        assert!(!ok(ClipKind::Video, "Titles"));
        assert!(!ok(ClipKind::Video, "Subtitles"));
        assert!(!ok(ClipKind::Audio, "Titles"));
        assert!(ok(ClipKind::Video, "Track 2"));
        assert!(ok(ClipKind::Image, "Track 1"));
    }

    #[test]
    fn trim_left_moves_start_duration_and_source_in() {
        // Clip [4,8), source_in 2 (source [2,6) of a 10s file).
        let original = (4.0, 4.0, 2.0);
        // Drag left edge to 5: start 5, duration 3, source_in 3.
        let (p, _) = resolve_trim_left(original, 5.0, None, true, &[], 0.0);
        assert_eq!(p, (5.0, 3.0, 3.0));
        // Drag left past source head: source_in 0 floor -> start 2.
        let (p, _) = resolve_trim_left(original, 0.0, None, true, &[], 0.0);
        assert_eq!(p, (2.0, 6.0, 0.0));
        // Previous neighbour ends at 3: cannot cross it.
        let (p, _) = resolve_trim_left(original, 2.5, Some(3.0), true, &[], 0.0);
        assert_eq!(p.0, 3.0);
        // Minimum duration: start stops at end - 0.1.
        let (p, _) = resolve_trim_left(original, 99.0, None, true, &[], 0.0);
        assert!((p.1 - MIN_CLIP_DURATION_SECS).abs() < 1e-9);
        // Title (no source limit): can extend left to 0, source_in 0.
        let (p, _) = resolve_trim_left((4.0, 3.0, 0.0), 0.0, None, false, &[], 0.0);
        assert_eq!(p, (0.0, 7.0, 0.0));
        // Snap: desired 4.9 near playhead 5.0 snaps.
        let (p, line) = resolve_trim_left(original, 4.9, None, true, &[5.0], 0.2);
        assert_eq!(p.0, 5.0);
        assert_eq!(line, Some(5.0));
    }

    #[test]
    fn trim_right_clamps_to_neighbour_source_and_minimum() {
        // Clip [4,8), source_in 2, source duration 10 -> max end 12.
        let original = (4.0, 4.0, 2.0);
        let (p, _) = resolve_trim_right(original, 10.0, None, Some(10.0), &[], 0.0);
        assert_eq!(p, (4.0, 6.0, 2.0));
        // Past source end clamps to 12.
        let (p, _) = resolve_trim_right(original, 99.0, None, Some(10.0), &[], 0.0);
        assert_eq!(p, (4.0, 8.0, 2.0));
        // Next neighbour at 9 clamps before source limit.
        let (p, _) = resolve_trim_right(original, 11.0, Some(9.0), Some(10.0), &[], 0.0);
        assert_eq!(p, (4.0, 5.0, 2.0));
        // Minimum duration.
        let (p, _) = resolve_trim_right(original, 0.0, None, Some(10.0), &[], 0.0);
        assert!((p.1 - MIN_CLIP_DURATION_SECS).abs() < 1e-9);
        // Title: no source limit, extends freely.
        let (p, _) = resolve_trim_right((4.0, 3.0, 0.0), 20.0, None, None, &[], 0.0);
        assert_eq!(p, (4.0, 16.0, 0.0));
    }

    #[test]
    fn trim_with_speed_uses_source_integral_and_average() {
        use strandcut_core::{Keyframe, KeyframeProperty};
        // Constant 2x: clip [4,8), source_in 2 (source [2,10)).
        let p1 = ClipP1 {
            speed: 2.0,
            ..Default::default()
        };
        let original = (4.0, 4.0, 2.0);
        // Head trim 1 timeline second consumes 2 source seconds.
        let (p, _) = resolve_trim_left_with_speed(original, 5.0, None, true, &p1, &[], 0.0);
        assert_eq!(p, (5.0, 3.0, 4.0));
        // Extending head: source head allows 2/2 = 1s earlier.
        let (p, _) = resolve_trim_left_with_speed(original, 0.0, None, true, &p1, &[], 0.0);
        assert_eq!(p, (3.0, 5.0, 0.0));
        // Tail: source duration 14, remaining 12 source seconds
        // at average 2x = 6 timeline seconds -> max end 10.
        let (p, _) = resolve_trim_right_with_speed(original, 99.0, None, Some(14.0), &p1, &[], 0.0);
        assert_eq!(p, (4.0, 6.0, 2.0));

        // Curve 1x -> 3x over 4s (average 2x, span 8): trimming
        // the first half consumes integral of 1..2 = 3 source s.
        let mut curve = ClipP1::default();
        curve
            .keyframes
            .upsert(KeyframeProperty::Speed, Keyframe::new(0.0, 1.0));
        curve
            .keyframes
            .upsert(KeyframeProperty::Speed, Keyframe::new(1.0, 3.0));
        let (p, _) = resolve_trim_left_with_speed(original, 6.0, None, true, &curve, &[], 0.0);
        assert_eq!(p.0, 6.0);
        assert_eq!(p.1, 2.0);
        assert!((p.2 - 5.0).abs() < 1e-9, "source_in {}", p.2);
        // Extending the curve head extrapolates at start speed 1x:
        // source_in 2 allows 2 timeline seconds earlier.
        let (p, _) = resolve_trim_left_with_speed(original, 0.0, None, true, &curve, &[], 0.0);
        assert_eq!(p, (2.0, 6.0, 0.0));
    }

    #[test]
    fn neighbour_bounds_finds_adjacent_clips() {
        let spans = vec![span(1, 0.0, 4.0), span(2, 4.0, 8.0), span(3, 10.0, 12.0)];
        assert_eq!(
            neighbour_bounds(&spans, 2, 4.0, 8.0),
            (Some(4.0), Some(10.0))
        );
        assert_eq!(neighbour_bounds(&spans, 1, 0.0, 4.0), (None, Some(4.0)));
        assert_eq!(neighbour_bounds(&spans, 3, 10.0, 12.0), (Some(8.0), None));
    }
    #[test]
    fn tool_modes_and_previews() {
        for (index, mode, id) in [
            (0, ToolMode::Selection, "tool.selection"),
            (1, ToolMode::Roll, "tool.roll"),
            (2, ToolMode::Slip, "tool.slip"),
            (3, ToolMode::Slide, "tool.slide"),
            (4, ToolMode::RateStretch, "tool.rate_stretch"),
        ] {
            assert_eq!(ToolMode::from_index(index), mode);
            assert_eq!(mode.index(), index);
            assert_eq!(mode.registry_id(), id);
        }
        assert_eq!(ToolMode::from_index(99), ToolMode::Selection);
        assert_eq!(clamp_tool_delta(5.0, -1.0, 2.0), 2.0);
        assert_eq!(clamp_tool_delta(-5.0, -1.0, 2.0), -1.0);
        assert_eq!(clamp_tool_delta(1.0, 2.0, -2.0), 0.0);
        let (left, right) = roll_preview((0.0, 4.0, 1.0), (4.0, 4.0, 2.0), 1.5);
        assert_eq!(left, (0.0, 5.5, 1.0));
        assert_eq!(right, (5.5, 2.5, 3.5));
        assert_eq!(slip_preview((4.0, 4.0, 1.0), -3.0), (4.0, 4.0, 0.0));
        let (prev, clip, next) =
            slide_preview((0.0, 4.0, 0.0), (4.0, 4.0, 1.0), (8.0, 4.0, 0.0), -1.0);
        assert_eq!(prev, (0.0, 3.0, 0.0));
        assert_eq!(clip, (3.0, 4.0, 1.0));
        assert_eq!(next, (7.0, 5.0, 0.0));
        assert_eq!(
            rate_stretch_preview((4.0, 4.0, 1.0), -10.0),
            (4.0, MIN_CLIP_DURATION_SECS, 1.0)
        );
    }
}
