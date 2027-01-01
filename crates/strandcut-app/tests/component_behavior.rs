//! Component behaviour tests (component engineering batch C).
//!
//! Drives the base components in `ui/test-harness.slint` through the
//! headless Slint testing backend (`i-slint-backend-testing`): pointer
//! events, Tab/Space keyboard activation, and accessibility-tree
//! contracts (role, label, enabled/checked/selected, default action,
//! slider value range). Source-level presence of these states is
//! guarded by `tests/component_guard.rs`; these tests exercise them at
//! runtime without starting the full application.

include!(concat!(env!("OUT_DIR"), "/test-harness.rs"));

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, ElementRoot};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};

fn init_backend() {
    i_slint_backend_testing::init_no_event_loop();
}

fn find_by_label(component: &impl ElementRoot, label: &str) -> ElementHandle {
    ElementQuery::from_root(component)
        .match_accessible_label(label)
        .find_first()
        .unwrap_or_else(|| panic!("no accessible element labelled `{label}`"))
}

fn click(component: &impl ComponentHandle, x: f32, y: f32) {
    let window = component.window();
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

fn drag(component: &impl ComponentHandle, from: (f32, f32), to: (f32, f32)) {
    let window = component.window();
    let start = LogicalPosition::new(from.0, from.1);
    let end = LogicalPosition::new(to.0, to.1);
    window.dispatch_event(WindowEvent::PointerMoved { position: start });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: start,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerMoved { position: end });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: end,
        button: PointerEventButton::Left,
    });
}

fn press_key(component: &impl ComponentHandle, key: &str) {
    let window = component.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

#[test]
fn icon_button_exposes_button_semantics_and_activates() {
    init_backend();
    let ui = IconButtonHarness::new().unwrap();
    ui.show().unwrap();

    let button = find_by_label(&ui, "Test tooltip");
    assert_eq!(button.accessible_role(), Some(AccessibleRole::Button));
    assert_eq!(button.accessible_enabled(), Some(true));
    assert_eq!(button.accessible_checkable(), Some(false));

    button.invoke_accessible_default_action();
    assert_eq!(ui.get_clicks(), 1, "default action must emit clicked");

    ui.set_button_enabled(false);
    assert_eq!(button.accessible_enabled(), Some(false));
    button.invoke_accessible_default_action();
    assert_eq!(ui.get_clicks(), 1, "disabled button must not emit clicked");
}

#[test]
fn icon_button_pointer_click_and_toggle_state() {
    init_backend();
    let ui = IconButtonHarness::new().unwrap();
    ui.set_toggle_mode(true);
    ui.set_checked_state(false);
    ui.show().unwrap();

    let button = find_by_label(&ui, "Test tooltip");
    assert_eq!(button.accessible_checkable(), Some(true));
    assert_eq!(button.accessible_checked(), Some(false));

    click(&ui, 60.0, 35.0);
    assert_eq!(ui.get_clicks(), 1, "pointer click must emit clicked");

    ui.set_checked_state(true);
    assert_eq!(
        find_by_label(&ui, "Test tooltip").accessible_checked(),
        Some(true)
    );

    ui.set_button_enabled(false);
    click(&ui, 60.0, 35.0);
    assert_eq!(ui.get_clicks(), 1, "disabled button ignores pointer clicks");
}

#[test]
fn icon_button_activates_from_the_keyboard_without_click_focus() {
    init_backend();
    let ui = IconButtonHarness::new().unwrap();
    ui.show().unwrap();

    // Pointer clicks must not steal keyboard focus (Space = play in
    // the editor); the width-0 FocusScope is reached by Tab instead.
    click(&ui, 60.0, 35.0);
    assert_eq!(ui.get_clicks(), 1);
    press_key(&ui, " ");
    assert_eq!(ui.get_clicks(), 1, "click must not give the button focus");

    press_key(&ui, "\t");
    press_key(&ui, " ");
    assert_eq!(ui.get_clicks(), 2, "Tab then Space must activate");
    press_key(&ui, "\n");
    assert_eq!(ui.get_clicks(), 3, "Return must activate");
}

#[test]
fn tab_button_exposes_tab_semantics_and_click() {
    init_backend();
    let ui = TabButtonHarness::new().unwrap();
    ui.set_selected_state(true);
    ui.show().unwrap();

    let tab = find_by_label(&ui, "Test tab");
    assert_eq!(tab.accessible_role(), Some(AccessibleRole::Tab));
    assert_eq!(tab.accessible_item_selected(), Some(true));
    assert_eq!(tab.accessible_enabled(), Some(true));

    ui.set_selected_state(false);
    assert_eq!(
        find_by_label(&ui, "Test tab").accessible_item_selected(),
        Some(false)
    );

    click(&ui, 60.0, 35.0);
    assert_eq!(ui.get_clicks(), 1);

    ui.set_button_enabled(false);
    assert_eq!(
        find_by_label(&ui, "Test tab").accessible_enabled(),
        Some(false)
    );
    click(&ui, 60.0, 35.0);
    assert_eq!(ui.get_clicks(), 1, "disabled tab ignores pointer clicks");
}

#[test]
fn keyframe_toggle_exposes_checkable_state_and_activation() {
    init_backend();
    let ui = KeyframeToggleHarness::new().unwrap();
    ui.show().unwrap();

    let toggle = find_by_label(&ui, "Keyframe test");
    assert_eq!(toggle.accessible_role(), Some(AccessibleRole::Button));
    assert_eq!(toggle.accessible_checkable(), Some(true));
    assert_eq!(toggle.accessible_checked(), Some(false));

    toggle.invoke_accessible_default_action();
    assert_eq!(ui.get_clicks(), 1, "default action must emit clicked");

    ui.set_active_state(true);
    assert_eq!(
        find_by_label(&ui, "Keyframe test").accessible_checked(),
        Some(true)
    );

    click(&ui, 30.0, 30.0);
    assert_eq!(ui.get_clicks(), 2, "pointer click must emit clicked");
}

#[test]
fn splitter_drag_resizes_within_range_and_fires_resized() {
    init_backend();
    let ui = SplitterHarness::new().unwrap();
    ui.show().unwrap();

    let splitter = find_by_label(&ui, "Resize pane");
    assert_eq!(splitter.accessible_role(), Some(AccessibleRole::Slider));
    assert_eq!(splitter.accessible_value(), Some("200".into()));
    assert_eq!(splitter.accessible_value_minimum(), Some(120.0));
    assert_eq!(splitter.accessible_value_maximum(), Some(280.0));
    assert_eq!(splitter.accessible_value_step(), Some(8.0));

    drag(&ui, (103.0, 60.0), (143.0, 60.0));
    assert_eq!(ui.get_pane_width(), 240.0);
    assert_eq!(ui.get_resize_count(), 1, "release must fire resized");
    assert_eq!(
        find_by_label(&ui, "Resize pane").accessible_value(),
        Some("240".into())
    );

    drag(&ui, (103.0, 60.0), (400.0, 60.0));
    assert_eq!(ui.get_pane_width(), 280.0, "drag clamps at max-target");

    drag(&ui, (103.0, 60.0), (-200.0, 60.0));
    assert_eq!(ui.get_pane_width(), 120.0, "drag clamps at min-target");
}

#[test]
fn color_palette_picker_header_contract() {
    init_backend();
    let ui = ColorPickerHarness::new().unwrap();
    ui.show().unwrap();

    let trigger = find_by_label(&ui, "Fill FFD97A");
    assert_eq!(trigger.accessible_role(), Some(AccessibleRole::Button));
    assert!(!ui.get_picker_expanded());

    trigger.invoke_accessible_default_action();
    assert!(ui.get_picker_expanded(), "trigger toggles expanded");
    trigger.invoke_accessible_default_action();
    assert!(!ui.get_picker_expanded());

    let none = find_by_label(&ui, "No background");
    assert_eq!(none.accessible_role(), Some(AccessibleRole::Button));
    assert_eq!(none.accessible_checkable(), Some(true));
    assert_eq!(none.accessible_checked(), Some(false));
    none.invoke_accessible_default_action();
    assert_eq!(
        ui.get_toggle_none_count(),
        1,
        "None toggle must emit toggle-none"
    );

    ui.set_picker_none(true);
    assert_eq!(
        find_by_label(&ui, "No background").accessible_checked(),
        Some(true)
    );

    ui.set_hex_text("FFFFFF".into());
    let _ = find_by_label(&ui, "Fill FFFFFF");
    ui.set_hex_text("FFD97A".into());
    let _ = find_by_label(&ui, "Fill FFD97A");
}
