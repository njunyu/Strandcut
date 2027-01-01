//! Workspace layout skeleton (FilmCraft adaptation §3 / #1):
//! six workspaces over the fixed three-zone skeleton. A
//! workspace is data — which existing library category and
//! inspector section the side panes show, plus their widths —
//! not a dock tree. Switching workspaces swaps the side-pane
//! contents (real panels only: color/effects/audio/subtitles
//! assemble the existing effects, audio and subtitle panels
//! until dedicated panes land in later batches) and restores
//! that workspace's remembered widths/category/section.
//! Persisted in preferences.txt as `workspace=` +
//! `layout.<n>=left,right,category,section,source` lines.

/// Workspace indices, in top-bar tab order.
pub const WORKSPACE_COUNT: usize = 6;
pub const WS_EDITING: usize = 0;
pub const WS_ASSEMBLY: usize = 1;
pub const WS_COLOR: usize = 2;
pub const WS_EFFECTS: usize = 3;
pub const WS_AUDIO: usize = 4;
pub const WS_SUBTITLES: usize = 5;

/// Registry command id per workspace (labels/shortcuts live
/// in the core command registry).
pub const WORKSPACE_COMMANDS: [&str; WORKSPACE_COUNT] = [
    "workspace.editing",
    "workspace.assembly",
    "workspace.color",
    "workspace.effects",
    "workspace.audio",
    "workspace.subtitles",
];

/// Workspaces showing Source|Program side by side by default.
/// Single-preview mode is the default across all workspaces
/// so the Program viewer keeps clean horizontal room; users
/// can still toggle the Source monitor on per workspace.
pub fn workspace_shows_source(_workspace: usize) -> bool {
    false
}

pub const LEFT_WIDTH_MIN: i32 = 180;
pub const LEFT_WIDTH_MAX: i32 = 560;
pub const RIGHT_WIDTH_MIN: i32 = 220;
pub const RIGHT_WIDTH_MAX: i32 = 560;
pub const TIMELINE_HEIGHT_MIN: i32 = 140;
pub const TIMELINE_HEIGHT_MAX: i32 = 480;
pub const TIMELINE_HEIGHT_DEFAULT: i32 = 240;

/// Library category indices (left-pane tabs). The transition
/// category was removed in single-entry batch 2 (#6:
/// transition type + duration live in the inspector), so
/// effects moved 5 -> 4; see `migrate_library_category`.
pub const LIBRARY_CATEGORY_EFFECTS: i32 = 4;

/// Map a persisted library category to the current numbering:
/// old 4 (transition, removed) and old 5 (effects) both land
/// on effects (4) — a workspace that was showing transitions
/// opens on the nearest remaining category instead of a blank
/// pane, and transition parameters stay adjustable in the
/// inspector's transition section. Idempotent for current
/// values (4 stays 4), out-of-range values clamp.
pub fn migrate_library_category(category: i32) -> i32 {
    category.clamp(0, LIBRARY_CATEGORY_EFFECTS)
}

/// One workspace's remembered side-pane arrangement.
/// `library_category`: 0 media, 1 audio, 2 text, 3 subtitles,
/// 4 effects. `inspector_section`: 0 basic, 1 speed,
/// 2 keyframes, 3 transition, 4 effects, 5 text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceLayout {
    pub left_width: i32,
    pub right_width: i32,
    pub library_category: i32,
    pub inspector_section: i32,
    /// Source monitor shown beside Program (user-toggleable
    /// per workspace; defaults from workspace_shows_source).
    pub source_visible: bool,
}

impl WorkspaceLayout {
    pub fn clamped(mut self) -> WorkspaceLayout {
        self.left_width = self.left_width.clamp(LEFT_WIDTH_MIN, LEFT_WIDTH_MAX);
        self.right_width = self.right_width.clamp(RIGHT_WIDTH_MIN, RIGHT_WIDTH_MAX);
        self.library_category = migrate_library_category(self.library_category);
        self.inspector_section = self.inspector_section.clamp(-1, 5);
        self
    }
}

/// Default arrangement per workspace (existing real panels):
/// Editing = media + basic; Assembly = wide media library +
/// basic; Color = scopes (left) + six-section color pane
/// (right, batch 6); Effects = effects browser + keyframes
/// inspector; Audio = mixer strips + loudness (left) + basic
/// (clip volume); Subtitles = subtitle library
/// (import/auto-captions) + text inspector.
pub const DEFAULT_LAYOUTS: [WorkspaceLayout; WORKSPACE_COUNT] = [
    WorkspaceLayout {
        left_width: 256,
        right_width: 304,
        library_category: 0,
        inspector_section: -1,
        source_visible: false,
    },
    WorkspaceLayout {
        left_width: 256,
        right_width: 304,
        library_category: 0,
        inspector_section: -1,
        source_visible: false,
    },
    WorkspaceLayout {
        left_width: 300,
        right_width: 340,
        library_category: LIBRARY_CATEGORY_EFFECTS,
        inspector_section: 4,
        source_visible: false,
    },
    WorkspaceLayout {
        left_width: 280,
        right_width: 320,
        library_category: LIBRARY_CATEGORY_EFFECTS,
        inspector_section: 2,
        source_visible: false,
    },
    WorkspaceLayout {
        left_width: 340,
        right_width: 300,
        library_category: 1,
        inspector_section: 0,
        source_visible: false,
    },
    WorkspaceLayout {
        left_width: 280,
        right_width: 320,
        library_category: 3,
        inspector_section: 5,
        source_visible: false,
    },
];

/// Current workspace + every workspace's remembered layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutState {
    pub current: usize,
    pub timeline_height: i32,
    pub layouts: [WorkspaceLayout; WORKSPACE_COUNT],
}

impl Default for LayoutState {
    fn default() -> Self {
        LayoutState {
            current: WS_EDITING,
            timeline_height: TIMELINE_HEIGHT_DEFAULT,
            layouts: DEFAULT_LAYOUTS,
        }
    }
}

impl LayoutState {
    pub fn active(&self) -> WorkspaceLayout {
        self.layouts[self.current]
    }

    pub fn active_mut(&mut self) -> &mut WorkspaceLayout {
        &mut self.layouts[self.current]
    }

    /// Switch workspace (clamped); returns the layout to apply.
    pub fn switch(&mut self, workspace: usize) -> WorkspaceLayout {
        self.current = workspace.min(WORKSPACE_COUNT - 1);
        self.active()
    }

    /// Preferences-file lines for this state.
    pub fn to_pref_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("workspace={}", self.current),
            format!(
                "timeline_height={}",
                self.timeline_height
                    .clamp(TIMELINE_HEIGHT_MIN, TIMELINE_HEIGHT_MAX)
            ),
        ];
        for (index, layout) in self.layouts.iter().enumerate() {
            lines.push(format!(
                "layout.{index}={},{},{},{},{}",
                layout.left_width,
                layout.right_width,
                layout.library_category,
                layout.inspector_section,
                layout.source_visible as i32
            ));
        }
        lines
    }

    /// Parse from preferences-file text; unknown/malformed
    /// lines keep defaults, values are clamped.
    pub fn from_pref_text(text: &str) -> LayoutState {
        let mut state = LayoutState::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            if key == "workspace" {
                if let Ok(index) = value.parse::<usize>() {
                    state.current = index.min(WORKSPACE_COUNT - 1);
                }
                continue;
            }
            if key == "timeline_height" {
                if let Ok(height) = value.parse::<i32>() {
                    state.timeline_height = height.clamp(TIMELINE_HEIGHT_MIN, TIMELINE_HEIGHT_MAX);
                }
                continue;
            }
            let Some(index) = key
                .strip_prefix("layout.")
                .and_then(|rest| rest.parse::<usize>().ok())
                .filter(|index| *index < WORKSPACE_COUNT)
            else {
                continue;
            };
            let fields: Vec<i32> = value
                .split(',')
                .filter_map(|field| field.trim().parse::<i32>().ok())
                .collect();
            // 4 fields = pre-source-toggle prefs (keep the
            // workspace default); 5th field is source_visible.
            if fields.len() == 4 || fields.len() == 5 {
                let source_visible = if fields.len() == 5 {
                    fields[4] != 0
                } else {
                    workspace_shows_source(index)
                };
                state.layouts[index] = WorkspaceLayout {
                    left_width: fields[0],
                    right_width: fields[1],
                    library_category: migrate_library_category(fields[2]),
                    inspector_section: fields[3],
                    source_visible,
                }
                .clamped();
            }
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_assemble_real_panels_per_workspace() {
        let state = LayoutState::default();
        assert_eq!(state.current, WS_EDITING);
        // Every workspace shows a distinct real combination or
        // a distinct geometry (assembly's wide library).
        assert_eq!(DEFAULT_LAYOUTS[WS_COLOR].inspector_section, 4);
        assert_eq!(DEFAULT_LAYOUTS[WS_EFFECTS].inspector_section, 2);
        assert_eq!(DEFAULT_LAYOUTS[WS_AUDIO].library_category, 1);
        assert_eq!(
            DEFAULT_LAYOUTS[WS_COLOR].library_category,
            LIBRARY_CATEGORY_EFFECTS
        );
        assert_eq!(
            DEFAULT_LAYOUTS[WS_EFFECTS].library_category,
            LIBRARY_CATEGORY_EFFECTS
        );
        assert_eq!(DEFAULT_LAYOUTS[WS_SUBTITLES].library_category, 3);
        assert_eq!(DEFAULT_LAYOUTS[WS_SUBTITLES].inspector_section, 5);
        assert!(DEFAULT_LAYOUTS[WS_ASSEMBLY].left_width >= DEFAULT_LAYOUTS[WS_EDITING].left_width);
        for layout in DEFAULT_LAYOUTS {
            assert_eq!(layout, layout.clamped());
        }
        assert_eq!(WORKSPACE_COMMANDS.len(), WORKSPACE_COUNT);
    }

    #[test]
    fn switch_remembers_per_workspace_changes() {
        let mut state = LayoutState::default();
        state.active_mut().left_width = 300;
        let color = state.switch(WS_COLOR);
        assert_eq!(color.library_category, LIBRARY_CATEGORY_EFFECTS);
        state.active_mut().right_width = 400;
        assert_eq!(state.switch(WS_EDITING).left_width, 300);
        assert_eq!(state.switch(WS_COLOR).right_width, 400);
        assert_eq!(
            state.switch(99).left_width,
            DEFAULT_LAYOUTS[WS_SUBTITLES].left_width
        );
        assert_eq!(state.current, WS_SUBTITLES);
    }

    #[test]
    fn timeline_height_round_trips_and_clamps() {
        let mut state = LayoutState::default();
        assert_eq!(state.timeline_height, TIMELINE_HEIGHT_DEFAULT);
        state.timeline_height = 312;
        let loaded = LayoutState::from_pref_text(&state.to_pref_lines().join("\n"));
        assert_eq!(loaded.timeline_height, 312);
        let clamped_low = LayoutState::from_pref_text("timeline_height=10\n");
        assert_eq!(clamped_low.timeline_height, TIMELINE_HEIGHT_MIN);
        let clamped_high = LayoutState::from_pref_text("timeline_height=999\n");
        assert_eq!(clamped_high.timeline_height, TIMELINE_HEIGHT_MAX);
    }

    #[test]
    fn pref_lines_round_trip_and_clamp() {
        let mut state = LayoutState::default();
        state.switch(WS_AUDIO);
        state.active_mut().left_width = 9999; // clamped on load
        let text = format!("language=zh\n{}\n", state.to_pref_lines().join("\n"));
        let loaded = LayoutState::from_pref_text(&text);
        assert_eq!(loaded.current, WS_AUDIO);
        assert_eq!(loaded.active().left_width, LEFT_WIDTH_MAX);
        assert_eq!(loaded.layouts[WS_EDITING], DEFAULT_LAYOUTS[WS_EDITING]);
        // Malformed input keeps defaults.
        let loaded = LayoutState::from_pref_text(
            "workspace=x\nlayout.9=1,2,3,4\nlayout.1=a,b\nlayout.2=10,9999,9,-1\n",
        );
        assert_eq!(loaded.current, WS_EDITING);
        assert_eq!(loaded.layouts[WS_ASSEMBLY], DEFAULT_LAYOUTS[WS_ASSEMBLY]);
        assert_eq!(loaded.layouts[WS_COLOR].left_width, LEFT_WIDTH_MIN);
        assert_eq!(loaded.layouts[WS_COLOR].right_width, RIGHT_WIDTH_MAX);
        assert_eq!(
            loaded.layouts[WS_COLOR].library_category,
            LIBRARY_CATEGORY_EFFECTS
        );
        assert_eq!(loaded.layouts[WS_COLOR].inspector_section, -1);
    }
    #[test]
    fn workspaces_default_to_single_preview() {
        for ws in [
            WS_EDITING,
            WS_ASSEMBLY,
            WS_EFFECTS,
            WS_COLOR,
            WS_AUDIO,
            WS_SUBTITLES,
            99,
        ] {
            assert!(!workspace_shows_source(ws));
        }
    }

    #[test]
    fn source_visible_defaults_and_round_trips() {
        for (index, layout) in DEFAULT_LAYOUTS.iter().enumerate() {
            assert_eq!(layout.source_visible, workspace_shows_source(index));
        }
        let mut state = LayoutState::default();
        state.active_mut().source_visible = true;
        state.switch(WS_AUDIO);
        state.active_mut().source_visible = true;
        let loaded = LayoutState::from_pref_text(&state.to_pref_lines().join("\n"));
        assert!(loaded.layouts[WS_EDITING].source_visible);
        assert!(loaded.layouts[WS_AUDIO].source_visible);
        // Old 4-field lines keep workspace defaults (single preview).
        let loaded = LayoutState::from_pref_text("layout.0=228,284,0,0\nlayout.4=340,300,1,0\n");
        assert!(!loaded.layouts[WS_EDITING].source_visible);
        assert!(!loaded.layouts[WS_AUDIO].source_visible);
    }

    #[test]
    fn old_transition_category_migrates_to_effects() {
        // Pre-batch-2 prefs: category 4 was the transition
        // library tab, 5 was effects. Both must open on the
        // effects category (4) now; current values are
        // unchanged (idempotent), out-of-range clamps.
        for old in [4, 5, 9] {
            assert_eq!(migrate_library_category(old), LIBRARY_CATEGORY_EFFECTS);
        }
        for current in 0..=LIBRARY_CATEGORY_EFFECTS {
            assert_eq!(migrate_library_category(current), current);
        }
        assert_eq!(migrate_library_category(-1), 0);
        let loaded =
            LayoutState::from_pref_text("layout.0=228,284,4,3,1\nlayout.3=280,320,5,2,1\n");
        assert_eq!(
            loaded.layouts[WS_EDITING].library_category,
            LIBRARY_CATEGORY_EFFECTS
        );
        // The remembered inspector section is untouched, so a
        // workspace left on the transition section still opens
        // there with its parameters adjustable.
        assert_eq!(loaded.layouts[WS_EDITING].inspector_section, 3);
        assert_eq!(
            loaded.layouts[WS_EFFECTS].library_category,
            LIBRARY_CATEGORY_EFFECTS
        );
        // Re-saving writes the new numbering.
        assert!(loaded
            .to_pref_lines()
            .iter()
            .any(|line| line == "layout.0=228,284,4,3,1"));
    }
}
