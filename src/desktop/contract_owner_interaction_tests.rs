//! Synthetic input coverage for owner routing in the contract result UI.
//! This exercises the Slint callback only, not transaction target selection.

use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

mod fixture {
    slint::slint! {
        import { ContractResult } from "../../ui-slint/contract.slint";
        export { ContractLogic } from "../../ui-slint/contract.slint";

        export component OwnerInteractionWindow inherits Window {
            width: 800px;
            height: 360px;
            in property <string> selected-owner: "owner-b";

            ContractResult {
                x: 0px; y: 0px; width: 800px; height: 180px;
                owner: "owner-a";
                view: { has-result: true, result-context: "Result A", simple-output: "A" };
            }
            ContractResult {
                x: 0px; y: 180px; width: 800px; height: 180px;
                owner: root.selected-owner;
                view: { has-result: true, result-context: "Result B", simple-output: "B" };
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

// ContractResult's buttons are private. Probe the result toolbar until its
// debug callback fires rather than depending on text metrics or button widths.
fn click_debug_steps(window: &slint::Window, calls: &RefCell<Vec<String>>, y: f32, owner: &str) {
    calls.borrow_mut().clear();
    for step in 0..400 {
        let x = step as f32 * 2.0 + 1.0;
        click(window, x, y);
        let observed = calls.borrow();
        if !observed.is_empty() {
            assert_eq!(observed.as_slice(), &[owner], "wrong debug-result owner at x={x}, y={y}");
            return;
        }
    }
    panic!("Debug steps did not emit a callback in toolbar at y={y}");
}

#[test]
fn debug_steps_uses_result_panel_owner_not_selected_context() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            mock_time: true,
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = fixture::OwnerInteractionWindow::new().unwrap();
    ui.set_selected_owner("owner-b".into());
    ui.show().unwrap();
    ui.window().take_snapshot().unwrap();

    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    let captured = calls.clone();
    ui.global::<fixture::ContractLogic>().on_debug_result(move |owner| {
        captured.borrow_mut().push(owner.to_string());
    });

    assert_eq!(ui.get_selected_owner(), "owner-b");
    click_debug_steps(ui.window(), &calls, 16.0, "owner-a");
    // The click focuses the actual ActionControl; Return must route identically.
    calls.borrow_mut().clear();
    use slint::platform::WindowEvent;
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Return.into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Return.into() });
    assert_eq!(calls.borrow().as_slice(), &["owner-a"]);

    click_debug_steps(ui.window(), &calls, 196.0, "owner-b");
    assert_eq!(ui.get_selected_owner(), "owner-b");
    ui.hide().unwrap();
}
