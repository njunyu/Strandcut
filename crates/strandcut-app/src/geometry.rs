//! Timeline geometry: pure pixel <-> time conversions and layout math.
//!
//! Kept free of Slint types so the mapping that decides where a clip
//! block is drawn and where a scrub click lands is unit-tested
//! headlessly. The Slint layer only renders the rectangles computed
//! here and forwards pointer x-coordinates back.

/// Width of the track-header gutter on the left of the timeline
/// (label + eye/mute/lock/sync-lock icons, adaptation #13).
pub const TRACK_HEADER_WIDTH_PX: f32 = 140.0;
/// Height of the time ruler strip above the tracks.
pub const RULER_HEIGHT_PX: f32 = 22.0;
/// Height of one track row.
pub const TRACK_HEIGHT_PX: f32 = 44.0;
/// Vertical gap between track rows.
pub const TRACK_GAP_PX: f32 = 4.0;
/// Default horizontal zoom.
pub const DEFAULT_PX_PER_SEC: f32 = 40.0;
pub const MIN_PX_PER_SEC: f32 = 4.0;
pub const MAX_PX_PER_SEC: f32 = 400.0;

/// Timeline seconds -> x pixel (including the track-header gutter),
/// with the viewport scrolled so `scroll_offset_secs` sits at the
/// gutter edge. The offset is stored in SECONDS (not pixels) so it
/// survives zoom changes and maps directly onto timeline time;
/// rendering clips are culled against the visible window instead.
pub fn time_to_x(secs: f64, px_per_sec: f32, scroll_offset_secs: f64) -> f32 {
    TRACK_HEADER_WIDTH_PX + ((secs - scroll_offset_secs) as f32) * px_per_sec
}

/// X pixel -> timeline seconds at the given scroll offset. Clicks
/// inside the gutter clamp to the offset (never before it).
pub fn x_to_time(x_px: f32, px_per_sec: f32, scroll_offset_secs: f64) -> f64 {
    let px_per_sec = px_per_sec.max(1.0);
    scroll_offset_secs + ((x_px - TRACK_HEADER_WIDTH_PX).max(0.0) / px_per_sec) as f64
}

/// Tail room past the content end the viewport may scroll into, so
/// the last clip is never flush against the right edge.
pub const SCROLL_TAIL_SECS: f64 = 2.0;

/// Clamp a scroll offset to `[0, max(0, duration + tail - viewport)]`.
/// When the whole content fits the viewport the only legal offset
/// is 0.
pub fn clamp_scroll_offset(offset_secs: f64, duration_secs: f64, viewport_secs: f64) -> f64 {
    let max_offset = (duration_secs.max(0.0) + SCROLL_TAIL_SECS - viewport_secs.max(0.0)).max(0.0);
    offset_secs.clamp(0.0, max_offset)
}

/// Seconds visible in a viewport `viewport_width_px` wide (the
/// track-header gutter does not show timeline time).
pub fn viewport_secs(viewport_width_px: f32, px_per_sec: f32) -> f64 {
    ((viewport_width_px - TRACK_HEADER_WIDTH_PX).max(0.0) / px_per_sec.max(1.0)) as f64
}

/// New scroll offset after zooming, anchored on the playhead: the
/// playhead keeps its on-screen x across the zoom. If the playhead
/// is outside the current viewport the offset is kept (clamped by
/// the caller), so zooming never yanks the view to a far playhead.
pub fn zoom_scroll_offset(
    offset_secs: f64,
    old_px_per_sec: f32,
    new_px_per_sec: f32,
    playhead_secs: f64,
    viewport_width_px: f32,
) -> f64 {
    let playhead_x = time_to_x(playhead_secs, old_px_per_sec, offset_secs);
    if playhead_x < TRACK_HEADER_WIDTH_PX || playhead_x > viewport_width_px {
        return offset_secs;
    }
    playhead_secs - ((playhead_x - TRACK_HEADER_WIDTH_PX) / new_px_per_sec.max(1.0)) as f64
}

/// Scroll offset that keeps the playhead visible during playback
/// (follow mode): unchanged while the playhead is inside the
/// viewport (with a small right margin), otherwise pages so the
/// playhead lands near the left edge. Returns the (possibly same)
/// offset; caller clamps.
pub fn follow_scroll_offset(offset_secs: f64, playhead_secs: f64, viewport_secs: f64) -> f64 {
    if viewport_secs <= 0.0 {
        return offset_secs;
    }
    let right_edge = offset_secs + viewport_secs;
    // Keep a 10%-of-viewport margin before paging.
    if playhead_secs < offset_secs || playhead_secs > right_edge - viewport_secs * 0.1 {
        (playhead_secs - viewport_secs * 0.1).max(0.0)
    } else {
        offset_secs
    }
}

/// Horizontal scrollbar thumb geometry: (thumb_x_px, thumb_width_px)
/// within a track `track_width_px` wide starting at the gutter.
/// `None` when everything fits (no scrollbar needed). The thumb
/// width is proportional to the visible fraction, minimum 24px.
pub fn scrollbar_thumb(
    offset_secs: f64,
    duration_secs: f64,
    viewport_secs: f64,
    viewport_width_px: f32,
) -> Option<(f32, f32)> {
    let content_secs = duration_secs.max(0.0) + SCROLL_TAIL_SECS;
    if viewport_secs <= 0.0 || content_secs <= viewport_secs {
        return None;
    }
    let track_width = (viewport_width_px - TRACK_HEADER_WIDTH_PX).max(0.0);
    let thumb_width = (track_width * (viewport_secs / content_secs) as f32).max(24.0);
    let max_offset = content_secs - viewport_secs;
    let frac = if max_offset > 0.0 {
        (offset_secs / max_offset).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let thumb_x = TRACK_HEADER_WIDTH_PX + frac * (track_width - thumb_width).max(0.0);
    Some((thumb_x, thumb_width))
}

/// Scroll offset for a scrollbar thumb dragged so its left edge is
/// at `thumb_x_px` (inverse of [`scrollbar_thumb`]).
pub fn scroll_offset_for_thumb_x(
    thumb_x_px: f32,
    duration_secs: f64,
    viewport_secs: f64,
    viewport_width_px: f32,
) -> f64 {
    let content_secs = duration_secs.max(0.0) + SCROLL_TAIL_SECS;
    let max_offset = (content_secs - viewport_secs).max(0.0);
    let track_width = (viewport_width_px - TRACK_HEADER_WIDTH_PX).max(0.0);
    let thumb_width = if content_secs > 0.0 {
        (track_width * (viewport_secs / content_secs) as f32).max(24.0)
    } else {
        track_width
    };
    let travel = (track_width - thumb_width).max(1.0);
    let frac = ((thumb_x_px - TRACK_HEADER_WIDTH_PX) / travel).clamp(0.0, 1.0) as f64;
    frac * max_offset
}

/// Y pixel of the top of track row `index`.
pub fn track_row_y(index: usize) -> f32 {
    RULER_HEIGHT_PX + index as f32 * (TRACK_HEIGHT_PX + TRACK_GAP_PX)
}

/// Which track row a y pixel falls in, if any.
pub fn track_index_at_y(y_px: f32, track_count: usize) -> Option<usize> {
    if y_px < RULER_HEIGHT_PX {
        return None;
    }
    let rel = y_px - RULER_HEIGHT_PX;
    let stride = TRACK_HEIGHT_PX + TRACK_GAP_PX;
    let index = (rel / stride) as usize;
    if index >= track_count {
        return None;
    }
    // Clicks in the gap below a row still count as that row; scrubbing
    // should not have dead zones.
    Some(index)
}

/// Rectangle (x, y, width, height) for a clip block. Width has a
/// minimum so very short clips stay visible/clickable.
pub fn clip_rect(
    start_secs: f64,
    duration_secs: f64,
    track_index: usize,
    px_per_sec: f32,
    scroll_offset_secs: f64,
) -> (f32, f32, f32, f32) {
    let x = time_to_x(start_secs, px_per_sec, scroll_offset_secs);
    let width = ((duration_secs.max(0.0) as f32) * px_per_sec).max(6.0);
    (x, track_row_y(track_index), width, TRACK_HEIGHT_PX)
}

/// Total pixel width the timeline content needs for `duration_secs`
/// (plus a little tail room so the last clip is not flush with the edge).
pub fn content_width_px(duration_secs: f64, px_per_sec: f32) -> f32 {
    time_to_x(duration_secs, px_per_sec, 0.0) + 120.0
}

/// Total pixel height for `track_count` rows plus the ruler.
pub fn content_height_px(track_count: usize) -> f32 {
    if track_count == 0 {
        RULER_HEIGHT_PX
    } else {
        track_row_y(track_count - 1) + TRACK_HEIGHT_PX + TRACK_GAP_PX
    }
}

/// Pick a ruler tick step (seconds) whose on-screen spacing is at
/// least ~64px at the current zoom.
pub fn ruler_tick_step_secs(px_per_sec: f32) -> f64 {
    const STEPS: [f64; 11] = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0];
    for step in STEPS {
        if step as f32 * px_per_sec >= 64.0 {
            return step;
        }
    }
    300.0
}

/// Ruler ticks covering the visible window
/// `[scroll_offset_secs, scroll_offset_secs + viewport_secs]`:
/// (x pixel, label). Ticks align to whole step multiples of
/// timeline time, so labels stay round numbers at any offset.
pub fn ruler_ticks(
    px_per_sec: f32,
    scroll_offset_secs: f64,
    viewport_secs: f64,
) -> Vec<(f32, String)> {
    let step = ruler_tick_step_secs(px_per_sec);
    let mut ticks = Vec::new();
    let mut t = (scroll_offset_secs.max(0.0) / step).floor() * step;
    let end = scroll_offset_secs + viewport_secs.max(0.0);
    // Cap the count so a huge duration at fine zoom cannot flood the UI.
    while t <= end + step && ticks.len() < 512 {
        ticks.push((
            time_to_x(t, px_per_sec, scroll_offset_secs),
            format_clock(t),
        ));
        t += step;
    }
    ticks
}

/// `M:SS` clock label for the ruler; hours appear when needed.
pub fn format_clock(secs: f64) -> String {
    let secs = secs.max(0.0);
    let total = secs.round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Frame-accurate timecode `HH:MM:SS:FF` at the timeline frame rate.
pub fn format_timecode(secs: f64, fps: f64) -> String {
    let fps = if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        30.0
    };
    let secs = secs.max(0.0);
    let total_frames = (secs * fps).floor() as u64;
    let fps_int = fps.round().max(1.0) as u64;
    let frames = total_frames % fps_int;
    let total_secs = total_frames / fps_int;
    let (h, m, s) = (total_secs / 3600, (total_secs % 3600) / 60, total_secs % 60);
    format!("{h:02}:{m:02}:{s:02}:{frames:02}")
}

/// Clamp a zoom change into the supported range.
pub fn zoomed_px_per_sec(current: f32, factor: f32) -> f32 {
    (current * factor).clamp(MIN_PX_PER_SEC, MAX_PX_PER_SEC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_x_round_trip() {
        for secs in [0.0, 0.5, 3.25, 61.0, 3600.0] {
            let x = time_to_x(secs, DEFAULT_PX_PER_SEC, 0.0);
            let back = x_to_time(x, DEFAULT_PX_PER_SEC, 0.0);
            assert!((back - secs).abs() < 1e-4, "{secs} -> {x} -> {back}");
        }
        // Gutter clicks clamp to the offset, never before it.
        assert_eq!(x_to_time(0.0, DEFAULT_PX_PER_SEC, 0.0), 0.0);
        assert_eq!(x_to_time(TRACK_HEADER_WIDTH_PX - 10.0, 40.0, 0.0), 0.0);
        // With an offset, conversions shift by exactly the offset.
        assert_eq!(time_to_x(12.0, 40.0, 10.0), TRACK_HEADER_WIDTH_PX + 80.0);
        assert_eq!(x_to_time(TRACK_HEADER_WIDTH_PX + 80.0, 40.0, 10.0), 12.0);
        assert_eq!(x_to_time(0.0, 40.0, 10.0), 10.0);
    }

    #[test]
    fn clip_rect_scales_with_duration_and_zoom() {
        let (x, y, w, h) = clip_rect(2.0, 3.0, 1, 40.0, 0.0);
        assert_eq!(x, TRACK_HEADER_WIDTH_PX + 80.0);
        assert_eq!(w, 120.0);
        assert_eq!(y, track_row_y(1));
        assert_eq!(h, TRACK_HEIGHT_PX);
        // Tiny clips keep a minimum visible width.
        assert_eq!(clip_rect(0.0, 0.01, 0, 40.0, 0.0).2, 6.0);
        // Scrolled: clip starting before the offset renders left of
        // the gutter (the view clips it); x is exact, not clamped.
        assert_eq!(
            clip_rect(2.0, 3.0, 0, 40.0, 4.0).0,
            TRACK_HEADER_WIDTH_PX - 80.0
        );
    }

    #[test]
    fn track_rows_hit_test() {
        assert_eq!(track_index_at_y(0.0, 2), None); // ruler
        assert_eq!(track_index_at_y(track_row_y(0) + 5.0, 2), Some(0));
        assert_eq!(track_index_at_y(track_row_y(1) + 5.0, 2), Some(1));
        assert_eq!(track_index_at_y(track_row_y(5), 2), None);
    }

    #[test]
    fn ruler_step_and_ticks() {
        assert_eq!(ruler_tick_step_secs(40.0), 2.0); // 80px spacing
        assert_eq!(ruler_tick_step_secs(400.0), 0.25);
        assert_eq!(ruler_tick_step_secs(4.0), 30.0); // 15s would be only 60px
        let ticks = ruler_ticks(40.0, 0.0, 10.0);
        assert_eq!(ticks.first().unwrap().1, "0:00");
        assert!(ticks.iter().all(|(x, _)| *x >= TRACK_HEADER_WIDTH_PX));
        // Scrolled window: labels stay round, first tick at/before
        // the offset, x positions shifted by the offset.
        let ticks = ruler_ticks(40.0, 65.0, 10.0);
        assert_eq!(ticks.first().unwrap().1, "1:04");
        assert!(ticks.iter().any(|(_, label)| label == "1:10"));
        let x_70 = ticks.iter().find(|(_, l)| l == "1:10").unwrap().0;
        assert_eq!(x_70, TRACK_HEADER_WIDTH_PX + 5.0 * 40.0);
    }

    #[test]
    fn timecode_and_clock_formats() {
        assert_eq!(format_timecode(0.0, 30.0), "00:00:00:00");
        assert_eq!(format_timecode(61.5, 30.0), "00:01:01:15");
        assert_eq!(format_timecode(3661.0, 25.0), "01:01:01:00");
        assert_eq!(format_clock(9.0), "0:09");
        assert_eq!(format_clock(600.0), "10:00");
        assert_eq!(format_clock(3600.0), "1:00:00");
    }

    #[test]
    fn scroll_offset_clamps_to_content() {
        // Content 60s + 2s tail, viewport 20s -> max offset 42.
        assert_eq!(clamp_scroll_offset(-5.0, 60.0, 20.0), 0.0);
        assert_eq!(clamp_scroll_offset(10.0, 60.0, 20.0), 10.0);
        assert_eq!(clamp_scroll_offset(100.0, 60.0, 20.0), 42.0);
        // Everything fits: only offset 0 is legal.
        assert_eq!(clamp_scroll_offset(5.0, 10.0, 20.0), 0.0);
        assert_eq!(viewport_secs(TRACK_HEADER_WIDTH_PX + 800.0, 40.0), 20.0);
    }

    #[test]
    fn zoom_anchors_on_visible_playhead() {
        // Playhead 15s, offset 10s, 40px/s -> x = gutter + 200.
        // Zoom to 80px/s keeps that x: offset = 15 - 200/80 = 12.5.
        let width = TRACK_HEADER_WIDTH_PX + 800.0;
        assert_eq!(zoom_scroll_offset(10.0, 40.0, 80.0, 15.0, width), 12.5);
        // Playhead outside the viewport: offset unchanged.
        assert_eq!(zoom_scroll_offset(10.0, 40.0, 80.0, 100.0, width), 10.0);
        assert_eq!(zoom_scroll_offset(10.0, 40.0, 80.0, 5.0, width), 10.0);
    }

    #[test]
    fn follow_pages_when_playhead_leaves_viewport() {
        // Inside (with margin): unchanged.
        assert_eq!(follow_scroll_offset(10.0, 15.0, 20.0), 10.0);
        // Past the right margin (30 - 2 = 28): page to 29 - 2 = 27.
        assert_eq!(follow_scroll_offset(10.0, 29.0, 20.0), 27.0);
        // Before the viewport (seek back): page so it is visible.
        assert_eq!(follow_scroll_offset(10.0, 5.0, 20.0), 3.0);
        assert_eq!(follow_scroll_offset(10.0, 0.0, 20.0), 0.0);
    }

    #[test]
    fn scrollbar_thumb_round_trip() {
        let width = TRACK_HEADER_WIDTH_PX + 800.0;
        // Fits entirely: no scrollbar.
        assert_eq!(scrollbar_thumb(0.0, 10.0, 20.0, width), None);
        // Content 62s, viewport 20s: thumb ~258px, offset 42 = end.
        let (x0, w) = scrollbar_thumb(0.0, 60.0, 20.0, width).unwrap();
        assert_eq!(x0, TRACK_HEADER_WIDTH_PX);
        assert!((w - 800.0 * 20.0 / 62.0).abs() < 1.0);
        let (x_end, _) = scrollbar_thumb(42.0, 60.0, 20.0, width).unwrap();
        assert!((x_end + w - width).abs() < 1.0);
        // Inverse mapping round-trips.
        let (x_mid, _) = scrollbar_thumb(21.0, 60.0, 20.0, width).unwrap();
        let back = scroll_offset_for_thumb_x(x_mid, 60.0, 20.0, width);
        assert!((back - 21.0).abs() < 0.01, "{back}");
        assert_eq!(scroll_offset_for_thumb_x(-100.0, 60.0, 20.0, width), 0.0);
        assert_eq!(scroll_offset_for_thumb_x(99999.0, 60.0, 20.0, width), 42.0);
    }

    #[test]
    fn zoom_clamps() {
        assert_eq!(zoomed_px_per_sec(40.0, 2.0), 80.0);
        assert_eq!(zoomed_px_per_sec(400.0, 2.0), MAX_PX_PER_SEC);
        assert_eq!(zoomed_px_per_sec(4.0, 0.5), MIN_PX_PER_SEC);
    }
}
