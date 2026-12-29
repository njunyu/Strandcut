# UI component conventions

The Slint UI under `crates/strandcut-app/ui/` is componentized:
`app.slint` is assembly only (window, the Rust-facing
property/callback API, keyboard handling, pane wiring). Layout
markup lives in panes; reusable controls live in components;
every color/size decision lives in theme tokens.

## Layout of the tree

| Path | Contents |
| --- | --- |
| `ui/app.slint` | `MainWindow` assembly + Rust API surface (properties/callbacks). No layout markup beyond pane placement. |
| `ui/theme.slint` | `Theme` global: color, spacing, radius, font-size and icon-size tokens. The only file allowed to contain color literals. |
| `ui/types.slint` | View-model structs (`ClipView`, `AssetView`, …) pushed from Rust. |
| `ui/components/widgets.slint` | Base components: `IconButton`, `ToolButton`, `TabButton`, `Panel`, `Separator`, `SliderRow`, `Dropdown`, `Splitter`. Catalogue + state matrix: docs/component-engineering.md. |
| `ui/panes/*.slint` | One file per workspace region: title bar, recovery banner, library, preview+transport, inspector, timeline tray (editing toolbar), timeline, status bar, the overlay panels (canvas, export, AI captions, AI tools), the home page, and the settings full page (`settings-page.slint`, page 2). |
| `ui/icons/` | Vendored Lucide SVGs (ISC/MIT, see LICENSE + NOTICE). Only icons actually used. |

Target: every `.slint` file under ~600 lines. `app.slint` is the
exception by construction — most of it is the flat
property/callback declaration list that forms the Rust API, not
markup.

## Interface convention: properties in, callbacks out

- A pane/component declares exactly the properties it reads or
  writes (`in-out property`) and the callbacks it emits. It
  never reaches into window state; `app.slint` binds each pane
  property two-way (`prop <=> root.prop`) and forwards each
  callback to the window callback of the same name.
- Property and callback names match the `MainWindow` API names
  verbatim, so wiring is mechanical and greppable.
- Conditional regions (recovery banner, overlay panels) are
  instantiated under `if` in `app.slint`, never hidden with
  `visible: false` inside a layout.
- Base components are state-free: `IconButton` takes
  `icon`/`label`/`tooltip`/`enabled`/`primary`/`checked`/`toggle`
  and emits `clicked`; `TabButton` is the one shared text
  tab/chip (workspace/section/category/channel).
  `SliderRow`/`Dropdown` wrap the std widgets behind
  `value`/`changed` and `model`/`picked`.
- Interactive base components implement the full state matrix
  (hover/pressed/keyboard-focus/disabled/selected) and
  accessible semantics; keyboard focus never comes from a
  mouse click (width-0 FocusScope, the std Button pattern),
  so Space=play survives toolbar clicks. Guarded by
  `tests/component_guard.rs` (naming, file size, tokens,
  accessibility, state matrix, docs catalogue).

## Theme tokens

- Colors: `Theme.bg-*`, `Theme.text-*`, `Theme.primary*`,
  `Theme.accent-*`, clip colors, etc. **No color literal
  (`#rrggbb`, named colors) may appear outside `theme.slint`**
  (`transparent` excepted). Enforced by
  `scripts/check-ui-tokens.sh`; run it after touching UI files.
- Spacing/radius/font/icon sizes have tokens too
  (`Theme.space-*`, `Theme.radius-*`, `Theme.font-*`,
  `Theme.icon-*`, `Theme.tool-button-size`). Components and
  toolbars must use them; pane-internal geometry that must
  match Rust constants (track row 44px, ruler 22px, gutter
  96px in `geometry.rs`) stays literal and commented.
- New visual value needed? Add a token first, then use it.
  Reusing an existing token with a different meaning is worse
  than adding one.

## Icon-only toolbars

- Title bar and editing toolbar (timeline tray) are pure-icon:
  no text labels except the project name in the title bar.
  Export is icon-only too, distinguished by the primary-button
  color. Transport controls are likewise pure-icon.
- Every icon button carries a tooltip: bilingual name plus
  shortcut where one exists (e.g. “分割 (S)”), supplied from
  the i18n string table (`src/i18n.rs`) so it follows the UI
  language. The same text is the accessible label.
- Tooltip implementation: Slint 1.19's built-in `Tooltip`
  element (input-transparent overlay). A hand-rolled
  `PopupWindow` tooltip flickered on Windows (showing it
  grabbed pointer input); do not reintroduce it.
- Tool buttons are a uniform 32×32px hit area with an 18px
  icon and hover/pressed/disabled/checked states from tokens.
  Toggle buttons (snapping) use `checked` (accent ring).
- Library/inspector rows keep icon+text labels — they are
  content lists and property editors, not toolbars.
- Icons are Lucide (ISC; some Feather-derived MIT), vendored
  per-icon under `ui/icons/` with LICENSE, registered in
  NOTICE, tinted at render time via `Image.colorize`. Add an
  icon only when a button uses it; never copy another
  product's icon assets.

## Adding a pane or component

1. New region → `ui/panes/<name>-pane.slint`, component name
   PascalCase, file name kebab-case.
2. Declare only the properties/callbacks it uses; bind and
   forward them in `app.slint`.
3. All strings through the i18n table (`t-*` properties);
   tooltips included. The i18n completeness test guards parity.
4. Colors/sizes from `Theme`; run `scripts/check-ui-tokens.sh`.
5. Verify with the Xvfb screenshot pass (zh + en) before
   committing UI changes.

## Official std-widgets (component plan batch 1)

Form controls are Slint's official std-widgets, not
hand-rolled: `Button`, `ComboBox`, `LineEdit`, `SpinBox`,
`Slider`, `CheckBox` (effect-enable semantics), `ScrollView`,
plus (batch 1) `Switch` (settings toggles),
`ProgressIndicator` (model download determinate; AI/export
indeterminate), `RadioGroup` (accent colour; note Slint 1.19
exposes no public `current-index` — bind `checked` per
`RadioButton` and guard `toggled` with `if (self.checked)`),
and `StandardButton` for confirm-dialog kinds
(cancel/apply/close/reset), plus (batch 2) `ListView`
virtualizing the library asset rows (audio category binds
a Rust-filtered `audio-assets` model; rows carry their
library index). Domain controls (IconButton, TabButton,
Splitter, timeline/mixer/scopes panes) stay custom; see
`docs/component-library-plan.md` for the per-component
ruling and `docs/component-engineering.md` for the batch
2 measurements and the batch 3 slint-kit pilot verdict
(measured, not adopted, closed).

- Widget style is pinned in `build.rs`:
  `CompilerConfiguration::with_style("fluent-dark")`, and
  `Palette.color-scheme` is forced dark in `app.slint` init.
  `Palette`'s colour properties are read-only `out` in the
  fluent style, so Theme tokens cannot be mapped into it and
  the accent colour does not recolour std widgets (their
  fluent-dark accent is a fixed light blue); Theme remains
  the single colour source for custom components.
- `StandardButton` labels come from Slint's `@tr`, not the
  i18n table. The zh strings ship as a bundled translation
  (`crates/strandcut-app/translations/zh/LC_MESSAGES/
  strandcut-app.po`, context `StandardButton`), selected in
  `apply_language` via `select_bundled_translation`. Adding
  a new StandardButton kind needs no new entry (all kinds are
  translated); a new `@tr` string elsewhere does.

## Settings page

Settings is a full page (`page == 2`), not an overlay:
entered from the home rail, the editor title-bar gear, or
Ctrl+, (`app.settings` toggles), exited with Esc / × /
Ctrl+, back to the page it was entered from; playback pauses
on entry. Nine categories (general / appearance / shortcuts /
transcriber / voice / enhance / automation / version /
about); the selected category persists across restarts
(`settings_category=` in preferences.txt). The 8 catalog
models are cards grouped transcriber (RadioGroup
single-select, persisted as `caption_model=<id>` and
mirrored in the auto-captions picker) / voice / enhance
(denoise included), with bilingual descriptions, an
installed/disk footer summary, and per-category
engine-missing notes sharing the AI panels' presence
checks. Automation and version state the real current
behaviour instead of placeholder controls. See
`docs/settings-page-plan.md`.
