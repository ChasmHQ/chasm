//! Synthetic input and accessibility tests for the panel controls shown in the contract view.
//! The testing backend does not expose Windows UIA or exercise a screen reader.
//! This deliberately does not start the application or connect controller services.

use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

mod fixture {
    slint::slint! {
        import { PanelData, PanelLogic, PanelHeader, Splitter } from "../../ui-slint/panels.slint";
        import { ActionControl } from "../../ui-slint/theme.slint";
        export { PanelData, PanelLogic } from "../../ui-slint/panels.slint";

        export component PanelInteractionWindow inherits Window {
            width: 400px;
            height: 180px;
            callback action();
            in-out property <bool> owner-a-floating: false;
            out property <bool> action-focused: action-control.has-focus;
            out property <bool> other-focused: other-control.has-focus;
            public function focus-action() { action-control.focus(); }
            public function focus-other() { other-control.focus(); }
            public function focus-splitter() { splitter.focus(); }
            public function focus-bottom-splitter() { bottom-splitter.focus(); }
            PanelHeader {
                x: 0px; y: 0px; width: 400px;
                title: "Request A"; pane-id: "document:owner-a"; floating: root.owner-a-floating;
            }
            PanelHeader {
                x: 0px; y: 50px; width: 400px;
                title: "Request B"; pane-id: "document:owner-b"; floating: true;
            }
            action-control := ActionControl {
                x: 0px; y: 110px; width: 120px; height: 32px;
                label: "Synthetic action";
                show-tooltip: true;
                enabled: !PanelData.blocked;
                clicked => { root.action(); }
            }
            other-control := ActionControl {
                x: 250px; y: 110px; width: 120px; height: 32px;
                label: "Other action";
            }
            splitter := Splitter {
                x: 180px; y: 110px; width: 8px; height: 32px;
                zone: 0; extent: 250;
            }
            bottom-splitter := Splitter {
                x: 180px; y: 150px; width: 80px; height: 8px;
                zone: 3; horizontal: true; extent: 140;
            }
        }
    }
}

fn click(window: &slint::Window, x: f32, y: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

// PanelHeader does not expose the geometry of its private buttons. Probe from
// the outside edge toward the desired button, stopping at the first callback.
// This avoids assumptions about font metrics, rem size, or layout spacing. The
// float/dock button is the first button from the left; hide is first from the
// right, so a successful probe never needs to open the position popup.
fn find_button(
    window: &slint::Window,
    calls: &RefCell<Vec<String>>,
    y: f32,
    from_right: bool,
    expected: &str,
) -> f32 {
    calls.borrow_mut().clear();
    for step in 0..400 {
        let x = if from_right { 399.5 - step as f32 } else { step as f32 + 0.5 };
        click(window, x, y);
        let observed = calls.borrow();
        if !observed.is_empty() {
            assert_eq!(observed.as_slice(), &[expected], "unexpected control at x={x}");
            return x;
        }
    }
    panic!("could not find {expected} in header at y={y}");
}

fn key(window: &slint::Window, key: slint::platform::Key) {
    use slint::platform::WindowEvent;
    window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

#[test]
fn tooltip_hover_keeps_keyboard_focus_and_renders() {
    use slint::platform::WindowEvent;
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            mock_time: true,
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = fixture::PanelInteractionWindow::new().unwrap();
    ui.show().unwrap();
    let calls = Rc::new(RefCell::new(0));
    let captured = calls.clone();
    ui.on_action(move || *captured.borrow_mut() += 1);
    ui.invoke_focus_action();
    assert!(ui.get_action_focused());
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(60.0, 126.0) });
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::ZERO);
    let before = ui.window().take_snapshot().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(600));
    let after = ui.window().take_snapshot().unwrap();
    assert!(ui.get_action_focused(), "tooltip stole keyboard focus");
    assert!(before.as_slice().iter().zip(after.as_slice()).any(|(a, b)| (a.r, a.g, a.b) != (b.r, b.g, b.b)), "tooltip was not visible in the test render");
    key(ui.window(), slint::platform::Key::Return);
    assert_eq!(*calls.borrow(), 1);
    ui.hide().unwrap();
}

#[test]
fn splitter_keyboard_respects_axis_and_blocked_state() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            mock_time: true,
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = fixture::PanelInteractionWindow::new().unwrap();
    ui.show().unwrap();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let captured = calls.clone();
    ui.global::<fixture::PanelLogic>().on_resize(move |zone, extent| captured.borrow_mut().push((zone, extent)));
    ui.invoke_focus_splitter();
    key(ui.window(), slint::platform::Key::LeftArrow);
    key(ui.window(), slint::platform::Key::RightArrow);
    key(ui.window(), slint::platform::Key::UpArrow);
    assert_eq!(&*calls.borrow(), &[(0, 230.0), (0, 270.0)]);
    calls.borrow_mut().clear();
    ui.global::<fixture::PanelData>().set_blocked(true);
    key(ui.window(), slint::platform::Key::LeftArrow);
    use slint::platform::{PointerEventButton, WindowEvent};
    let start = slint::LogicalPosition::new(184.0, 126.0);
    let end = slint::LogicalPosition::new(204.0, 126.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: start });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position: start, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: end });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position: end, button: PointerEventButton::Left });
    assert!(calls.borrow().is_empty(), "blocked splitter emitted resize");
    ui.global::<fixture::PanelData>().set_blocked(false);
    ui.invoke_focus_splitter();
    key(ui.window(), slint::platform::Key::RightArrow);
    assert_eq!(&*calls.borrow(), &[(0, 270.0)], "unblocked splitter did not resume resizing");
    calls.borrow_mut().clear();
    ui.invoke_focus_bottom_splitter();
    key(ui.window(), slint::platform::Key::LeftArrow);
    key(ui.window(), slint::platform::Key::UpArrow);
    key(ui.window(), slint::platform::Key::DownArrow);
    assert_eq!(&*calls.borrow(), &[(3, 160.0), (3, 120.0)], "bottom splitter accepted a key on the wrong axis");
    calls.borrow_mut().clear();
    ui.global::<fixture::PanelData>().set_blocked(true);
    key(ui.window(), slint::platform::Key::DownArrow);
    assert!(calls.borrow().is_empty(), "blocked bottom splitter emitted resize");
    ui.hide().unwrap();
}

#[test]
fn focus_changes_and_blocked_action_rejects_retained_keyboard_input() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            mock_time: true,
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = fixture::PanelInteractionWindow::new().unwrap();
    ui.show().unwrap();
    let calls = Rc::new(RefCell::new(0));
    let captured = calls.clone();
    ui.on_action(move || *captured.borrow_mut() += 1);
    ui.invoke_focus_action();
    assert!(ui.get_action_focused());
    ui.invoke_focus_other();
    assert!(ui.get_other_focused());
    assert!(!ui.get_action_focused(), "moving focus left the old action focused");
    key(ui.window(), slint::platform::Key::Return);
    assert_eq!(*calls.borrow(), 0, "unfocused action received a key");
    ui.invoke_focus_action();
    ui.global::<fixture::PanelData>().set_blocked(true);
    key(ui.window(), slint::platform::Key::Return);
    key(ui.window(), slint::platform::Key::Space);
    assert_eq!(*calls.borrow(), 0, "blocked action accepted retained keyboard focus");
    ui.global::<fixture::PanelData>().set_blocked(false);
    ui.invoke_focus_action();
    key(ui.window(), slint::platform::Key::Space);
    assert_eq!(*calls.borrow(), 1, "re-enabled action did not respond to focus and Space");
    ui.hide().unwrap();
}

#[test]
#[ignore = "requires SLINT_EMIT_DEBUG_INFO=1 when building the test binary; run this test explicitly"]
fn accessible_panel_controls_expose_state_and_guard_actions() {
    use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementRoot, Orientation};
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            mock_time: true,
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = fixture::PanelInteractionWindow::new().unwrap();
    ui.show().unwrap();
    assert!(ui.root_element().type_name().is_some(),
        "Accessibility assertions require Slint element debug info: set SLINT_EMIT_DEBUG_INFO=1 at build time and rebuild this test binary (setting it only when running tests is insufficient)");
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    let captured = calls.clone();
    let weak = ui.as_weak();
    ui.global::<fixture::PanelLogic>().on_float(move |id| {
        captured.borrow_mut().push(format!("float:{id}"));
        if id.as_str() == "document:owner-a" {
            if let Some(ui) = weak.upgrade() { ui.set_owner_a_floating(true); }
        }
    });
    let captured = calls.clone();
    let weak = ui.as_weak();
    ui.global::<fixture::PanelLogic>().on_dock(move |id, zone| {
        captured.borrow_mut().push(format!("dock:{id}:{zone}"));
        if id.as_str() == "document:owner-a" && zone == -1 {
            if let Some(ui) = weak.upgrade() { ui.set_owner_a_floating(false); }
        }
    });
    let captured = calls.clone();
    ui.global::<fixture::PanelLogic>().on_resize(move |zone, extent| captured.borrow_mut().push(format!("resize:{zone}:{extent}")));
    let captured = calls.clone();
    ui.on_action(move || captured.borrow_mut().push("action".into()));

    let undock = ElementHandle::find_by_accessible_label(&ui, "Undock panel").next().expect("docked header action");
    let dock = ElementHandle::find_by_accessible_label(&ui, "Dock panel").next().expect("floating header action");
    let action = ElementHandle::find_by_accessible_label(&ui, "Synthetic action").next().expect("action label");
    let slider = ElementHandle::find_by_accessible_label(&ui, "Resize left panel").next().expect("splitter label");
    let bottom = ElementHandle::find_by_accessible_label(&ui, "Resize bottom panel").next().expect("bottom splitter label");
    for button in [&undock, &dock, &action] {
        assert_eq!(button.accessible_role(), Some(AccessibleRole::Button));
        assert_eq!(button.accessible_enabled(), Some(true));
    }
    assert_eq!(slider.accessible_role(), Some(AccessibleRole::Slider));
    assert_eq!(bottom.accessible_role(), Some(AccessibleRole::Slider));
    assert_eq!(slider.accessible_orientation(), Some(Orientation::Horizontal));
    assert_eq!(bottom.accessible_orientation(), Some(Orientation::Vertical));
    assert_eq!(slider.accessible_enabled(), Some(true));
    assert_eq!(slider.accessible_value().expect("slider value").as_str().parse::<f32>().unwrap(), 250.0);
    assert_eq!(slider.accessible_value_step(), Some(20.0));
    ui.invoke_focus_action();
    assert!(ui.get_action_focused(), "action FocusScope did not receive keyboard focus");
    ui.invoke_focus_other();
    assert!(ui.get_other_focused() && !ui.get_action_focused(), "focus did not leave the action");
    undock.invoke_accessible_default_action();
    assert!(ui.get_owner_a_floating(), "undock callback did not update synthetic floating state");
    assert_eq!(undock.accessible_label().unwrap().as_str(), "Dock panel");
    assert_eq!(ElementHandle::find_by_accessible_label(&ui, "Undock panel").count(), 0);
    undock.invoke_accessible_default_action();
    assert!(!ui.get_owner_a_floating(), "dock callback did not restore synthetic floating state");
    assert_eq!(undock.accessible_label().unwrap().as_str(), "Undock panel");
    dock.invoke_accessible_default_action();
    slider.invoke_accessible_increment_action();
    slider.invoke_accessible_decrement_action();
    slider.set_accessible_value("not-a-number");
    slider.set_accessible_value("310");
    bottom.invoke_accessible_increment_action();
    bottom.invoke_accessible_decrement_action();
    action.invoke_accessible_default_action();
    assert!(ui.get_other_focused() && !ui.get_action_focused(), "accessible actions unexpectedly changed keyboard focus");
    assert_eq!(&*calls.borrow(), &[
        "float:document:owner-a", "dock:document:owner-a:-1", "dock:document:owner-b:-1",
        "resize:0:270", "resize:0:230", "resize:0:310", "resize:3:160", "resize:3:120", "action",
    ]);
    calls.borrow_mut().clear();
    ui.global::<fixture::PanelData>().set_blocked(true);
    assert_eq!(slider.accessible_enabled(), Some(false));
    assert_eq!(bottom.accessible_enabled(), Some(false));
    assert_eq!(undock.accessible_enabled(), Some(false));
    assert_eq!(dock.accessible_enabled(), Some(false));
    assert_eq!(action.accessible_enabled(), Some(false));
    undock.invoke_accessible_default_action();
    dock.invoke_accessible_default_action();
    slider.invoke_accessible_increment_action();
    slider.invoke_accessible_decrement_action();
    slider.set_accessible_value("310");
    bottom.invoke_accessible_increment_action();
    bottom.set_accessible_value("180");
    action.invoke_accessible_default_action();
    assert!(!ui.get_owner_a_floating(), "blocked header changed floating state");
    assert!(calls.borrow().is_empty(), "blocked accessibility action reached panel logic");
    ui.hide().unwrap();
}

#[test]
fn panel_headers_and_action_control_route_synthetic_input() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            mock_time: true,
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = fixture::PanelInteractionWindow::new().unwrap();
    ui.show().unwrap();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    let captured = calls.clone();
    ui.global::<fixture::PanelLogic>().on_float(move |id| captured.borrow_mut().push(format!("float:{id}")));
    let captured = calls.clone();
    ui.global::<fixture::PanelLogic>().on_dock(move |id, zone| captured.borrow_mut().push(format!("dock:{id}:{zone}")));
    let captured = calls.clone();
    ui.global::<fixture::PanelLogic>().on_hide(move |id| captured.borrow_mut().push(format!("hide:{id}")));
    let captured = calls.clone();
    ui.on_action(move || captured.borrow_mut().push("action".into()));

    let float_x = find_button(ui.window(), &calls, 16.0, false, "float:document:owner-a");
    let hide_a_x = find_button(ui.window(), &calls, 16.0, true, "hide:document:owner-a");
    let dock_x = find_button(ui.window(), &calls, 66.0, false, "dock:document:owner-b:-1");
    let hide_b_x = find_button(ui.window(), &calls, 66.0, true, "hide:document:owner-b");

    // A pointer click focuses ActionControl, so subsequent keys exercise its
    // FocusScope rather than invoking the callback directly.
    calls.borrow_mut().clear();
    click(ui.window(), 60.0, 126.0);
    key(ui.window(), slint::platform::Key::Return);
    key(ui.window(), slint::platform::Key::Space);
    assert_eq!(&*calls.borrow(), &["action", "action", "action"]);

    calls.borrow_mut().clear();
    ui.global::<fixture::PanelData>().set_blocked(true);
    click(ui.window(), float_x, 16.0);
    click(ui.window(), hide_a_x, 16.0);
    click(ui.window(), dock_x, 66.0);
    click(ui.window(), hide_b_x, 66.0);
    click(ui.window(), 60.0, 126.0);
    key(ui.window(), slint::platform::Key::Return);
    key(ui.window(), slint::platform::Key::Space);
    assert!(calls.borrow().is_empty(), "blocked controls emitted actions: {:?}", *calls.borrow());
    ui.global::<fixture::PanelData>().set_blocked(false);
    ui.invoke_focus_action();
    key(ui.window(), slint::platform::Key::Return);
    assert_eq!(&*calls.borrow(), &["action"], "unblocked ActionControl did not resume accepting actions");
    ui.hide().unwrap();
}
