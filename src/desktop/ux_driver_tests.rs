//! Drives the production `run()` in a headless Slint window: real gateway,
//! Anvil and compiler, with pointer and key events instead of callbacks.
//!
//! Commands are JSON files dropped in `CHASM_UX_DIR` by `tests/live/ux.py`.
//! Build with `SLINT_EMIT_DEBUG_INFO=1`; element lookup needs it.
use super::*;
use i_slint_backend_testing::{ElementHandle, ElementRoot};
use serde_json::{json, Value};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

thread_local! { static MAIN: RefCell<Option<Weak<MainWindow>>> = const { RefCell::new(None) }; }

/// Called by `run()` in test builds so the driver can reach the window it made.
pub(super) fn attach(ui: &MainWindow) {
    MAIN.with(|main| *main.borrow_mut() = Some(ui.as_weak()));
}

fn click(window: &slint::Window, x: f32, y: f32, button: PointerEventButton) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn key(name: &str) -> slint::SharedString {
    match name {
        "ctrl" => Key::Control.into(),
        "shift" => Key::Shift.into(),
        "enter" => Key::Return.into(),
        "tab" => Key::Tab.into(),
        "esc" => Key::Escape.into(),
        "up" => Key::UpArrow.into(),
        "down" => Key::DownArrow.into(),
        "backspace" => Key::Backspace.into(),
        "f5" => Key::F5.into(),
        "f7" => Key::F7.into(),
        "f8" => Key::F8.into(),
        "f10" => Key::F10.into(),
        other => other.into(),
    }
}

/// `ctrl+k` style chords.
fn chord(window: &slint::Window, text: &str) {
    let keys: Vec<_> = text.split('+').map(key).collect();
    for text in &keys {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    }
    for text in keys.into_iter().rev() {
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
}

fn labelled(ui: &MainWindow) -> Vec<(ElementHandle, String)> {
    let mut found = Vec::new();
    ui.root_element().visit_descendants(|element| {
        if let Some(label) = element.accessible_label().filter(|label| !label.is_empty()) {
            found.push((element, label.to_string()));
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

fn describe(element: &ElementHandle, label: &str) -> Value {
    let (position, size) = (element.absolute_position(), element.size());
    json!({"label": label, "role": element.accessible_role().map(|role| format!("{role:?}")),
        "enabled": element.accessible_enabled(), "value": element.accessible_value().map(|value| value.to_string()),
        "checked": element.accessible_checked(),
        "x": position.x, "y": position.y, "w": size.width, "h": size.height})
}

fn execute(ui: &MainWindow, command: &Value) -> Result<Value, String> {
    let window = ui.window();
    let text = |name: &str| command[name].as_str().unwrap_or_default();
    let number = |name: &str| command[name].as_f64().unwrap_or_default() as f32;
    match text("op") {
        "dump" => Ok(labelled(ui).iter().map(|(element, label)| describe(element, label)).collect()),
        "click" => {
            click(window, number("x"), number("y"), if command["right"] == true { PointerEventButton::Right } else { PointerEventButton::Left });
            Ok(Value::Null)
        }
        "move" => {
            window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(number("x"), number("y")) });
            Ok(Value::Null)
        }
        "scroll" => {
            let position = slint::LogicalPosition::new(number("x"), number("y"));
            window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: number("dy") });
            Ok(Value::Null)
        }
        "type" => {
            for character in text("text").chars() {
                window.dispatch_event(WindowEvent::KeyPressed { text: character.into() });
                window.dispatch_event(WindowEvent::KeyReleased { text: character.into() });
            }
            Ok(Value::Null)
        }
        "key" => {
            chord(window, text("text"));
            Ok(Value::Null)
        }
        "resize" => {
            window.set_size(slint::LogicalSize::new(number("w"), number("h")));
            Ok(Value::Null)
        }
        "shot" => {
            let pixels = window.take_snapshot().map_err(|error| error.to_string())?;
            let file = std::fs::File::create(text("path")).map_err(|error| error.to_string())?;
            let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), pixels.width(), pixels.height());
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().and_then(|mut writer| writer.write_image_data(pixels.as_bytes())).map_err(|error| error.to_string())?;
            Ok(Value::Null)
        }
        "close" => {
            window.dispatch_event(WindowEvent::CloseRequested);
            Ok(Value::Null)
        }
        other => Err(format!("unknown op {other}")),
    }
}

fn publish(path: &Path, value: &Value) {
    let pending = path.with_extension("pending");
    std::fs::write(&pending, value.to_string()).unwrap();
    std::fs::rename(pending, path).unwrap();
}

#[test]
#[ignore = "interactive: started by tests/live/ux.py, runs the real app on ports 3000 and 8545"]
fn ux_session() {
    let directory = PathBuf::from(std::env::var_os("CHASM_UX_DIR").expect("CHASM_UX_DIR is required"));
    let workspace = directory.join("workspace");
    assert!(directory.is_absolute() && workspace.is_dir());
    for name in ["CHASM_KEYSTORE_DIR", "CHASM_CASE_DIR", "LOCALAPPDATA"] {
        let path = std::env::var_os(name).map(PathBuf::from).unwrap_or_default();
        assert!(path.starts_with(&directory), "{name} must stay inside the session folder");
    }
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions { renderer_name: Some("software".into()), threading: true, ..Default::default() },
    ))).unwrap();
    let timer = slint::Timer::default();
    let watched = directory.clone();
    let next = std::cell::Cell::new(0u64);
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(20), move || {
        let request = watched.join(format!("in-{}.json", next.get()));
        let Ok(raw) = std::fs::read(&request) else { return };
        let Some(ui) = MAIN.with(|main| main.borrow().as_ref().and_then(Weak::upgrade)) else { return };
        let result = serde_json::from_slice::<Value>(&raw).map_err(|error| error.to_string()).and_then(|command| execute(&ui, &command));
        publish(&watched.join(format!("out-{}.json", next.get())), &match result {
            Ok(value) => json!({"ok": value}),
            Err(error) => json!({"error": error}),
        });
        next.set(next.get() + 1);
    });
    use clap::Parser;
    let mut cli = Cli::try_parse_from([std::ffi::OsStr::new("chasm"), workspace.as_os_str()]).unwrap();
    cli.control_token_file = std::env::var_os("CHASM_UX_TOKEN_FILE").map(PathBuf::from);
    // Without an explicit path the app starts on its welcome screen.
    run(cli, std::env::var_os("CHASM_UX_WELCOME").is_none()).unwrap();
}
