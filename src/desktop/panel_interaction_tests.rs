//! Synthetic input tests for the panel controls shown in the contract view.
//! This deliberately does not start the application or connect controller services.

use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

mod fixture {
    slint::slint! {
        import { PanelData, PanelLogic, PanelHeader } from "../../ui-slint/panels.slint";
        import { ActionControl } from "../../ui-slint/theme.slint";
        export { PanelData, PanelLogic } from "../../ui-slint/panels.slint";

        export component PanelInteractionWindow inherits Window {
            width: 400px;
            height: 180px;
            callback action();
            out property <bool> action-focused: action-control.has-focus;
            public function focus-action() { action-control.focus(); }
            public function focus-other() { other-control.focus(); }
            PanelHeader {
                x: 0px; y: 0px; width: 400px;
                title: "Request A"; pane-id: "document:owner-a";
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
    ui.hide().unwrap();
}
