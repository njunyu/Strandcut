<!-- GENERATED FILE — do not edit by hand. Source: crates/strandcut-app/ui/components/manifest.json
Regenerate: STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test -p strandcut-app --test ui_contract -->

# Component API reference

`crates/strandcut-app/ui/components/manifest.json` is the component contract; this
document is generated from it. Every entry is verified against its Slint source by
`crates/strandcut-app/tests/ui_contract.rs`, and the API snapshot
`crates/strandcut-app/ui/components/component-api.snapshot` guards breaking changes.
Conventions and change governance: [ui-components.md](ui-components.md).

## IconButton

`components/widgets.slint` · inherits `Rectangle` · base · stable

Icon (plus optional text) button; icon-only when label is empty.

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `icon` | `image` | in | `—` |
| `label` | `string` | in | `—` |
| `tooltip` | `string` | in | `root.label` |
| `enabled` | `bool` | in | `true` |
| `primary` | `bool` | in | `false` |
| `checked` | `bool` | in | `false` |
| `toggle` | `bool` | in | `false` |
| `btn-width` | `length` | in | `0px` |

| Callback | Arguments |
| --- | --- |
| `clicked` | — |

States: `hover`, `pressed`, `focus`, `disabled`, `selected`

Accessibility: role `button`; attributes `accessible-label`, `accessible-enabled`, `accessible-checkable`, `accessible-checked`, `accessible-action-default`

## ToolButton

`components/widgets.slint` · inherits `IconButton` · base · stable

Pure-icon tool button (IconButton with an empty label).

No declared properties.

No callbacks.

States: `hover`, `pressed`, `focus`, `disabled`, `selected`

Accessibility: role `button`; attributes `accessible-label`, `accessible-enabled`, `accessible-checkable`, `accessible-checked`, `accessible-action-default`

## TabButton

`components/widgets.slint` · inherits `Rectangle` · base · stable

Shared text tab/chip (workspace tabs, inspector sections, category chips, channel chips).

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `label` | `string` | in | `—` |
| `selected` | `bool` | in | `false` |
| `enabled` | `bool` | in | `true` |
| `font-size` | `length` | in | `Theme.font-body` |
| `font-weight` | `int` | in | `400` |
| `rest-background` | `color` | in | `transparent` |
| `text-color` | `color` | in | `Theme.text-secondary` |
| `padding-inline` | `length` | in | `10px` |
| `radius` | `length` | in | `Theme.radius-m` |

| Callback | Arguments |
| --- | --- |
| `clicked` | — |

States: `hover`, `pressed`, `focus`, `disabled`, `selected`

Accessibility: role `tab`; attributes `accessible-label`, `accessible-enabled`, `accessible-item-selected`, `accessible-action-default`

## Panel

`components/widgets.slint` · inherits `Rectangle` · base · stable

Pane surface (library / inspector columns).

No declared properties.

No callbacks.

States: none (non-interactive surface)

Accessibility: no own role (scenery or container)

## Separator

`components/widgets.slint` · inherits `Rectangle` · base · stable

Group separator; vertical by default, horizontal when vertical is false.

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `vertical` | `bool` | in | `true` |

No callbacks.

States: none (non-interactive surface)

Accessibility: no own role (scenery or container)

## SliderRow

`components/widgets.slint` · inherits `VerticalLayout` · base · stable

Label + value label + std Slider row (inspector properties).

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `label` | `string` | in | `—` |
| `value-label` | `string` | in | `—` |
| `minimum` | `float` | in | `0` |
| `maximum` | `float` | in | `1` |
| `value` | `float` | in-out | `—` |

| Callback | Arguments |
| --- | --- |
| `changed` | float |

States: delegated to the std widget

Accessibility: no own role; attributes `accessible-label`

## Dropdown

`components/widgets.slint` · inherits `ComboBox` · base · stable

String-list dropdown (std ComboBox behind the picked(index) interface).

No declared properties.

| Callback | Arguments |
| --- | --- |
| `picked` | int |

States: delegated to the std widget

Accessibility: no own role (scenery or container)

## Splitter

`components/widgets.slint` · inherits `Rectangle` · base · stable

Vertical draggable pane splitter (drags target-width within [min-target, max-target]).

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `target-width` | `length` | in-out | `—` |
| `min-target` | `length` | in | `180px` |
| `max-target` | `length` | in | `560px` |
| `invert` | `bool` | in | `false` |
| `label` | `string` | in | `—` |

| Callback | Arguments |
| --- | --- |
| `resized` | — |

States: `hover`, `pressed`, `dragged`

Accessibility: role `slider`; attributes `accessible-label`, `accessible-value`, `accessible-value-minimum`, `accessible-value-maximum`, `accessible-value-step`, `accessible-action-increment`, `accessible-action-decrement`

## HSplitter

`components/widgets.slint` · inherits `Rectangle` · base · stable

Horizontal draggable pane splitter (drags target-height, invert for bottom panes).

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `target-height` | `length` | in-out | `—` |
| `min-target` | `length` | in | `140px` |
| `max-target` | `length` | in | `480px` |
| `invert` | `bool` | in | `true` |
| `label` | `string` | in | `—` |

| Callback | Arguments |
| --- | --- |
| `resized` | — |

States: `hover`, `pressed`, `dragged`

Accessibility: role `slider`; attributes `accessible-label`, `accessible-value`, `accessible-value-minimum`, `accessible-value-maximum`, `accessible-value-step`, `accessible-action-increment`, `accessible-action-decrement`

## KeyframeToggle

`components/widgets.slint` · inherits `Rectangle` · base · stable

Compact filled-diamond keyframe trigger beside inspector sliders.

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `label` | `string` | in | `"Keyframe"` |
| `active` | `bool` | in | `false` |

| Callback | Arguments |
| --- | --- |
| `clicked` | — |

States: `hover`, `pressed`, `focus`, `selected`

Accessibility: role `button`; attributes `accessible-label`, `accessible-checkable`, `accessible-checked`, `accessible-action-default`

## ColorPalettePicker

`components/color-picker.slint` · inherits `Rectangle` · base · stable

Custom HSV colour picker with 32-swatch grid, alpha and None toggle.

| Property | Type | Direction | Default |
| --- | --- | --- | --- |
| `label` | `string` | in | `—` |
| `is-zh` | `bool` | in | `true` |
| `allow-none` | `bool` | in | `false` |
| `is-none` | `bool` | in | `false` |
| `current-color` | `color` | in | `—` |
| `hex-text` | `string` | in-out | `—` |
| `hue` | `float` | in | `0` |
| `sat` | `float` | in | `0` |
| `val` | `float` | in | `1` |
| `alpha` | `float` | in | `1` |
| `sv-image` | `image` | in | `—` |
| `hue-image` | `image` | in | `—` |
| `swatches` | `[SwatchView]` | in | `—` |
| `expanded` | `bool` | in-out | `false` |

| Callback | Arguments |
| --- | --- |
| `toggle-none` | — |
| `pick-swatch` | string |
| `set-sv` | float, float |
| `set-hue` | float |
| `set-alpha` | float |
| `commit-hex` | string |

States: `hover`, `pressed`, `expanded`

Accessibility: no own role (scenery or container)
