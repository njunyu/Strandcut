<!-- GENERATED FILE — do not edit by hand. Source: crates/strandcut-app/ui/tokens.json
Regenerate: STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract -->

# Design tokens

`crates/strandcut-app/ui/tokens.json` is the single source. `ui/theme.slint` and this
document are generated from it. `crates/strandcut-app/tests/ui_contract.rs` fails when
either output is stale or when any declared contrast pair drops below its threshold.

## Colour tokens

| Token | Value | Role | Usage |
| --- | --- | --- | --- |
| `bg-window` | `#0a0a0a` | surface | app window backdrop |
| `bg-pane` | `#121212` | surface | pane surfaces (library, inspector, timeline) |
| `bg-panel` | `#181818` | surface | raised panel surfaces |
| `bg-row` | `#1c1c1c` | surface | list rows and cards |
| `bg-button` | `#222222` | surface | resting button surface |
| `bg-hover` | `#282828` | surface | hover wash |
| `bg-hover-strong` | `#303030` | surface | stronger hover wash (selected/hover stack) |
| `bg-pressed` | `#161616` | surface | pressed state wash |
| `preview-bg` | `#050505` | surface | video preview backdrop |
| `scrollbar-bg` | `#0a0a0a` | surface | timeline scrollbar trough |
| `banner-bg` | `#2e2612` | surface | recovery banner tint |
| `scrim` | `#000000b3` | surface | modal scrim (black 70%) |
| `badge-bg` | `#000000aa` | surface | overlay badge backdrop |
| `tooltip-bg` | `#141414` | surface | tooltip surface |
| `primary` | `#2c2c2c` | accent (in-out) | primary button / selected fill (accent colour override) |
| `on-primary` | `#f4f4f5` | accent (in-out) | text/icon on primary |
| `primary-wash` | `#ffffff14` | accent (in-out) | primary tint wash |
| `primary-hover` | `#383838` | accent | primary hover |
| `primary-pressed` | `#202020` | accent | primary pressed |
| `accent-warn` | `#ffd97a` | text | warning / solo accents |
| `accent-light` | `#e4e4e7` | graphic | keyboard focus ring |
| `error` | `#ff8888` | text | error text and icons |
| `playhead` | `#e33b3b` | graphic | timeline playhead |
| `border` | `#262626` | border | default hairline border |
| `border-strong` | `#363636` | border | emphasised border / selected hover |
| `clip-border` | `#121212` | border | clip outline against timeline |
| `text-primary` | `#f4f4f5` | text | primary text |
| `text-secondary` | `#b8b8b8` | text | secondary text |
| `text-status` | `#a8a8a8` | text | status bar text |
| `text-track` | `#a3a3a3` | text | timeline track labels |
| `text-dim` | `#9c9c9c` | text | dimmed labels |
| `text-muted` | `#949494` | text | hints, empty states |
| `text-faint` | `#8c8c8c` | text | weakest legible caption |
| `clip-media` | `#2b2b2b` | domain | media clip fill |
| `clip-title` | `#383838` | domain | title clip fill |
| `clip-title-selected` | `#4a4a4a` | domain | selected title clip fill |
| `clip-subtitle` | `#24332d` | domain | subtitle clip fill |
| `clip-subtitle-selected` | `#2e453c` | domain | selected subtitle clip fill |
| `transition-band` | `#ffffff2e` | domain | transition band overlay |
| `thumb-placeholder` | `#1f1f1f` | domain | thumbnail placeholder fill |
| `waveform` | `#b0b0b0` | domain | audio waveform stroke |
| `waveform-bg` | `#00000066` | domain | waveform trough overlay |
| `meter-bg` | `#141414` | surface | meter trough |
| `meter-ok` | `#7ac74f` | graphic | meter nominal level |
| `meter-warn` | `#ffd97a` | graphic | meter warning level |
| `meter-hot` | `#e33b3b` | graphic | meter clipping level |
| `scope-bg` | `#101010` | surface | scope / curve canvas |
| `curve-grid` | `#333333` | domain | decorative curve grid |
| `curve-master` | `#e8e8e8` | graphic | master curve |
| `curve-red` | `#ff6b6b` | graphic | red channel curve |
| `curve-green` | `#7ac74f` | graphic | green channel curve |
| `curve-blue` | `#6ba8ff` | graphic | blue channel curve |
| `solo-on` | `#ffd97a` | graphic | mixer solo-on state |
| `mute-on` | `#e33b3b` | graphic | mixer mute-on state |

## Length tokens — Spacing / radius / type / icons

| Token | Value | Usage |
| --- | --- | --- |
| `space-xs` | `4px` | tight inline gaps |
| `space-s` | `6px` | control internal spacing |
| `space-m` | `8px` | standard row/stack gap |
| `space-l` | `16px` | section gaps and page padding |
| `radius-s` | `4px` | small controls and tooltip |
| `radius-m` | `6px` | buttons, cards, tabs |
| `radius-l` | `8px` | panels |
| `font-caption` | `11px` | badges, dense captions |
| `font-small` | `12px` | secondary labels and hints |
| `font-body` | `13px` | body text and inputs |
| `font-title` | `15px` | section titles |
| `font-heading` | `17px` | page and dialog headings |
| `icon-s` | `14px` | inline icons |
| `icon-m` | `16px` | dense and card icons |
| `icon-l` | `18px` | toolbar icons |
| `tool-button-size` | `32px` | icon-only tool button hit area |
| `button-height` | `30px` | labelled button height |

## Contrast audit

Thresholds: text 4.5:1 (WCAG AA small text), graphic 3.0:1 (WCAG non-text).
Every `text` role token is audited against every text surface
(`bg-window`, `bg-pane`, `bg-panel`, `bg-row`, `bg-button`); every `graphic` token against the `on` surfaces declared next to it.

| Foreground | Background | Kind | Threshold | Ratio | Result |
| --- | --- | --- | --- | --- | --- |
| `accent-warn` | `bg-window` | text | 4.5:1 | 14.57:1 | pass |
| `accent-warn` | `bg-pane` | text | 4.5:1 | 13.79:1 | pass |
| `accent-warn` | `bg-panel` | text | 4.5:1 | 13.07:1 | pass |
| `accent-warn` | `bg-row` | text | 4.5:1 | 12.54:1 | pass |
| `accent-warn` | `bg-button` | text | 4.5:1 | 11.71:1 | pass |
| `accent-light` | `bg-window` | graphic | 3.0:1 | 15.60:1 | pass |
| `accent-light` | `bg-pane` | graphic | 3.0:1 | 14.76:1 | pass |
| `accent-light` | `bg-panel` | graphic | 3.0:1 | 13.99:1 | pass |
| `accent-light` | `bg-row` | graphic | 3.0:1 | 13.43:1 | pass |
| `accent-light` | `bg-button` | graphic | 3.0:1 | 12.54:1 | pass |
| `error` | `bg-window` | text | 4.5:1 | 8.61:1 | pass |
| `error` | `bg-pane` | text | 4.5:1 | 8.14:1 | pass |
| `error` | `bg-panel` | text | 4.5:1 | 7.72:1 | pass |
| `error` | `bg-row` | text | 4.5:1 | 7.41:1 | pass |
| `error` | `bg-button` | text | 4.5:1 | 6.92:1 | pass |
| `playhead` | `bg-window` | graphic | 3.0:1 | 4.67:1 | pass |
| `playhead` | `bg-pane` | graphic | 3.0:1 | 4.42:1 | pass |
| `playhead` | `bg-panel` | graphic | 3.0:1 | 4.19:1 | pass |
| `text-primary` | `bg-window` | text | 4.5:1 | 18.01:1 | pass |
| `text-primary` | `bg-pane` | text | 4.5:1 | 17.04:1 | pass |
| `text-primary` | `bg-panel` | text | 4.5:1 | 16.15:1 | pass |
| `text-primary` | `bg-row` | text | 4.5:1 | 15.50:1 | pass |
| `text-primary` | `bg-button` | text | 4.5:1 | 14.47:1 | pass |
| `text-secondary` | `bg-window` | text | 4.5:1 | 9.98:1 | pass |
| `text-secondary` | `bg-pane` | text | 4.5:1 | 9.44:1 | pass |
| `text-secondary` | `bg-panel` | text | 4.5:1 | 8.95:1 | pass |
| `text-secondary` | `bg-row` | text | 4.5:1 | 8.59:1 | pass |
| `text-secondary` | `bg-button` | text | 4.5:1 | 8.02:1 | pass |
| `text-status` | `bg-window` | text | 4.5:1 | 8.33:1 | pass |
| `text-status` | `bg-pane` | text | 4.5:1 | 7.88:1 | pass |
| `text-status` | `bg-panel` | text | 4.5:1 | 7.47:1 | pass |
| `text-status` | `bg-row` | text | 4.5:1 | 7.17:1 | pass |
| `text-status` | `bg-button` | text | 4.5:1 | 6.69:1 | pass |
| `text-track` | `bg-window` | text | 4.5:1 | 7.85:1 | pass |
| `text-track` | `bg-pane` | text | 4.5:1 | 7.43:1 | pass |
| `text-track` | `bg-panel` | text | 4.5:1 | 7.04:1 | pass |
| `text-track` | `bg-row` | text | 4.5:1 | 6.76:1 | pass |
| `text-track` | `bg-button` | text | 4.5:1 | 6.31:1 | pass |
| `text-dim` | `bg-window` | text | 4.5:1 | 7.21:1 | pass |
| `text-dim` | `bg-pane` | text | 4.5:1 | 6.82:1 | pass |
| `text-dim` | `bg-panel` | text | 4.5:1 | 6.47:1 | pass |
| `text-dim` | `bg-row` | text | 4.5:1 | 6.21:1 | pass |
| `text-dim` | `bg-button` | text | 4.5:1 | 5.80:1 | pass |
| `text-muted` | `bg-window` | text | 4.5:1 | 6.53:1 | pass |
| `text-muted` | `bg-pane` | text | 4.5:1 | 6.18:1 | pass |
| `text-muted` | `bg-panel` | text | 4.5:1 | 5.85:1 | pass |
| `text-muted` | `bg-row` | text | 4.5:1 | 5.62:1 | pass |
| `text-muted` | `bg-button` | text | 4.5:1 | 5.24:1 | pass |
| `text-faint` | `bg-window` | text | 4.5:1 | 5.89:1 | pass |
| `text-faint` | `bg-pane` | text | 4.5:1 | 5.57:1 | pass |
| `text-faint` | `bg-panel` | text | 4.5:1 | 5.28:1 | pass |
| `text-faint` | `bg-row` | text | 4.5:1 | 5.07:1 | pass |
| `text-faint` | `bg-button` | text | 4.5:1 | 4.73:1 | pass |
| `meter-ok` | `meter-bg` | graphic | 3.0:1 | 8.87:1 | pass |
| `meter-warn` | `meter-bg` | graphic | 3.0:1 | 13.56:1 | pass |
| `meter-hot` | `meter-bg` | graphic | 3.0:1 | 4.35:1 | pass |
| `curve-master` | `scope-bg` | graphic | 3.0:1 | 15.53:1 | pass |
| `curve-red` | `scope-bg` | graphic | 3.0:1 | 6.86:1 | pass |
| `curve-green` | `scope-bg` | graphic | 3.0:1 | 9.16:1 | pass |
| `curve-blue` | `scope-bg` | graphic | 3.0:1 | 7.86:1 | pass |
| `solo-on` | `bg-button` | graphic | 3.0:1 | 11.71:1 | pass |
| `mute-on` | `bg-button` | graphic | 3.0:1 | 3.75:1 | pass |
| `on-primary` | `primary` | text | 4.5:1 | 12.71:1 | pass |
