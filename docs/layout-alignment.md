# Layout alignment with Concat

Strandcut's window layout follows the same structural logic as
Concat's editor workspace, while keeping Strandcut's own name,
logo, colors, icons (Lucide, see `crates/strandcut-app/ui/icons/`)
and code. This is a structural alignment, not a pixel clone: no
Concat `.slint` code, icon assets, or UI copy were copied.

## Sources consulted (Concat public source, main branch)

- `src/crates/concat/ui/workspace/workspace.slint` — dockable
  pane tree: three boxes across the top, one along the bottom,
  splitters between panes.
- `src/crates/concat/ui/workspace/pane-switcher.slint` — pane
  kinds: media library, preview monitor, inspector, timeline,
  keyframes, speech.
- `src/crates/concat/ui/workspace/media-pane.slint` — library
  pane: page rail (Media/Audio/Text/Transitions/Effects/…)
  beside the catalogue/bin.
- `src/crates/concat/ui/workspace/preview-pane.slint` — monitor:
  header, stage, transport tray under it (timecode leading,
  transport buttons centre, output/zoom pickers trailing).
- `src/crates/concat/ui/workspace/config-pane.slint` — inspector
  column: project details when nothing is selected, clip
  inspector (Video/Audio/Effects, or Text) when a clip is.
- `src/crates/concat/ui/workspace/timeline-pane.slint` and
  `src/crates/concat/ui/timeline/tray.slint` — timeline pane:
  timeline tabs, tool tray (undo/redo, edit actions, snapping,
  view controls at the far end), track-header column beside
  the lanes, scrollbar under the lanes.
- `src/crates/concat/ui/title-bar.slint` — title strip: menus
  and project name with saved status, settings/export actions
  at the trailing edge.

## Difference list

| Area | Concat structure | Strandcut before | Alignment action |
| --- | --- | --- | --- |
| Window shell | Title bar; workspace = library / preview / inspector across the top, timeline along the bottom | Single column: toolbar, preview, transport, property rows, timeline, status | Three-pane top row (library, preview, inspector) + timeline tray + timeline + status bar |
| Title bar | Menus + project name/saved state; export at trailing edge | All actions in one toolbar row, export mid-row | File actions left, project label next, language + canvas + Export (primary) at the right edge |
| Library | Left pane, page rail + media bin with import | No library pane; import button in toolbar, assets invisible | Left library pane: import button, asset list (click appends to timeline), add-title, proxy controls at the foot |
| Preview | Centre monitor, transport tray beneath: timecode leading, play controls centre, zoom/output trailing | Full-width preview, transport row with edit tools mixed in | Centre preview; transport tray beneath with timecode left, skip/play/skip centre, duration + zoom/Fit right |
| Inspector | Right column; details when nothing selected, clip properties when selected | Property rows stacked between transport and timeline | Right inspector pane: selected-clip label, opacity, title editor, keyframes, transform/volume, transition, effects, vertically stacked and scrollable |
| Timeline tools | Tool tray above lanes: undo/redo, edit actions, view controls far end | Undo/redo in toolbar; split/delete in transport | Timeline tray directly above the timeline: undo/redo, split/delete/ripple-delete |
| Track headers | Fixed header column beside lanes | 96px label column | Kept (already aligned) |
| Export entry | Title-bar trailing edge, opens export sheet | Toolbar button opening settings panel | Right edge of title bar, same settings panel |

## Deliberately not aligned

- **Dockable panes / splitters / pane switcher**: Concat lets
  any pane go in any seat. Strandcut keeps a fixed arrangement
  (simpler, predictable); pane widths are fixed with the
  preview taking the slack. Revisit if users ask.
- **Library page rail** (Audio/Text/Stickers/Transitions/
  Effects catalogues): those catalogues do not exist in
  Strandcut yet, so no fake entries are shown. The library
  pane holds only real actions: import, asset list, add title.
- **AI/speech/captions panes, VU meters, timeline tabs**:
  features not implemented; no placeholder buttons.
- **Custom title bar / window controls / menus**: Strandcut
  keeps native window decorations and button rows instead of
  File/Edit/View menus; keyboard shortcuts are unchanged.
- **Brand visuals**: Strandcut name, colors and Lucide icons;
  nothing of Concat's logo, icon set or copy.

## Strandcut-only elements and where they live now

- Recovery banner: under the title bar (unchanged).
- Language picker: title bar, before Canvas/Export.
- Proxy toggle/clear + clip proxy badges: library pane foot /
  clip badges (unchanged).
- Dirty marker: project label in the title bar and status bar.
- Canvas settings: title-bar button + overlay panel (unchanged).

## 2026-12-28 UI restructure (user-directed)

- Timeline display rows: media tracks pinned at the top, then
  Titles / Subtitles / Voiceover. Display-only reorder
  (`display_track_order`); compositing keeps model order
  (index 0 topmost), so titles still render above video.
  Track headers carry eye (visible) / speaker (muted) toggles
  wired to the undoable `SetTrackFlags` command. No lock
  toggle: the model has no locked flag, so none is faked.
- Library categories: Media / Audio / Text / Subtitles /
  Transition / Effects (real functions only; no sticker or
  filter placeholder tabs). AI entries live in their
  category (captions→Subtitles, TTS/denoise→Audio,
  matte/upscale/stabilize→Effects). Transition/Effects
  categories act on the selected clip and open the matching
  inspector section.
- Inspector is a context panel: sections Basic / Speed /
  Keyframes / Transition / Effects / Text, switched from the
  editing tray or library categories; Basic is the default.
- Editing tray holds all clip tools; icon buttons are flat
  (transparent) until hovered, and the selected tool/category
  carries the brand-primary background.
- Settings overlay (title-bar gear): General (language,
  snapping, click-to-seek, proxies, log level), Appearance
  (accent color; dark is the only theme, stated in-panel),
  Shortcuts (read-only list), Model downloads (whole AI
  catalog, explicit download/delete, SHA-256 verified, never
  auto-download), About (version/license). Preferences
  persist in `preferences.txt` next to the language key.
