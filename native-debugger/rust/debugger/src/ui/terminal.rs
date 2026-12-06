//! The real terminal driver: Crossterm input, Ratatui output, and a guaranteed restore.
//!
//! `run` owns raw mode, the alternate screen and (unless `--no-mouse`) mouse capture.
//! A [`TerminalGuard`] restores all three on normal exit and on an error return; a panic
//! hook restores them before the panic message is printed, so a crash cannot leave the
//! caller's terminal in raw mode. The loop is event-driven: `crossterm::event::poll`
//! blocks until input, a toast expiry, or a cursor blink, and every
//! event redraws the frame.
//!
//! Commands run on a worker thread ([`App::spawn_effects`]), as Python runs them on a
//! Textual worker, so the UI keeps painting `running ...` and reading input during a long
//! `continue`; [`App::poll_worker`] delivers the result like `CommandDone`.

use std::io::{self, Write};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode as CrosstermKeyCode,
    KeyEvent as CrosstermKeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::execute;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::ui::app::{App, KeyCode, KeyEvent};

/// Whether the process is inside the alternate screen / raw mode.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static MOUSE_CAPTURE: AtomicBool = AtomicBool::new(false);
static BRACKETED_PASTE: AtomicBool = AtomicBool::new(false);

thread_local! {
    // The command worker catches panics and reports them to the UI. Its panic must not
    // run the terminal's fatal-panic hook before catch_unwind gets a chance to handle it.
    static HANDLED_WORKER_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn catch_worker_panic<F, R>(command: F) -> std::thread::Result<R>
where
    F: FnOnce() -> R,
{
    HANDLED_WORKER_PANIC.with(|handling| {
        let previous = handling.replace(true);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(command));
        handling.set(previous);
        result
    })
}

/// Restore the terminal without going through the guard, so the panic hook can call it.
fn restore_terminal() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut stdout = io::stdout();
    // Windows saves the raw input mode when mouse capture is enabled. Unwind in
    // reverse order, and don't let a failed cleanup skip the remaining steps.
    if BRACKETED_PASTE.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout, DisableBracketedPaste);
    }
    if MOUSE_CAPTURE.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout, DisableMouseCapture);
    }
    let _ = execute!(stdout, LeaveAlternateScreen);
    let _ = execute!(stdout, Show);
    let _ = disable_raw_mode();
    let _ = stdout.flush();
}

/// Installs the panic hook once, chaining to whatever hook was there before.
fn install_panic_hook() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if HANDLED_WORKER_PANIC.with(std::cell::Cell::get) {
                return;
            }
            restore_terminal();
            previous(info);
        }));
    });
}

/// Raw mode + alternate screen + optional mouse capture, restored on drop.
pub struct TerminalGuard {
    mouse: bool,
}

impl TerminalGuard {
    pub fn enter(mouse: bool) -> io::Result<Self> {
        install_panic_hook();
        enable_raw_mode()?;
        // Mark the terminal as active before any further fallible step, and undo the
        // partial entry if one fails: raw mode must never be left on by a `?`.
        ACTIVE.store(true, Ordering::SeqCst);
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen) {
            restore_terminal();
            return Err(error);
        }
        if mouse {
            MOUSE_CAPTURE.store(true, Ordering::SeqCst);
            if let Err(error) = execute!(stdout, EnableMouseCapture) {
                restore_terminal();
                return Err(error);
            }
        }
        // Textual's drivers turn bracketed paste on; a terminal without it simply
        // types the text, so failing here is not fatal.
        if execute!(stdout, EnableBracketedPaste).is_ok() {
            BRACKETED_PASTE.store(true, Ordering::SeqCst);
        }
        Ok(Self { mouse })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.mouse;
        restore_terminal();
    }
}

/// Base64 for an OSC 52 clipboard payload (the terminal fallback Textual uses too).
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0] as u32;
        let second = chunk.get(1).copied().unwrap_or(0) as u32;
        let third = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (first << 16) | (second << 8) | third;
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// OSC 52 fallback for terminals without a working platform clipboard tool.
pub fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout();
    write!(stdout, "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    stdout.flush()
}

/// Translate a Crossterm key into the app's key shape. `Ok(None)` means: not a press
/// (release/repeat) or a key the app has no opinion about.
pub fn translate_key(key: CrosstermKeyEvent) -> Option<KeyEvent> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    let code = match key.code {
        CrosstermKeyCode::Char(ch) => KeyCode::Char(ch),
        CrosstermKeyCode::Enter => KeyCode::Enter,
        CrosstermKeyCode::Esc => KeyCode::Escape,
        CrosstermKeyCode::Up => KeyCode::Up,
        CrosstermKeyCode::Down => KeyCode::Down,
        CrosstermKeyCode::Left => KeyCode::Left,
        CrosstermKeyCode::Right => KeyCode::Right,
        CrosstermKeyCode::Home => KeyCode::Home,
        CrosstermKeyCode::End => KeyCode::End,
        CrosstermKeyCode::Backspace => KeyCode::Backspace,
        CrosstermKeyCode::Delete => KeyCode::Delete,
        CrosstermKeyCode::Tab => KeyCode::Tab,
        CrosstermKeyCode::PageUp => KeyCode::PageUp,
        CrosstermKeyCode::PageDown => KeyCode::PageDown,
        CrosstermKeyCode::F(number) => KeyCode::F(number),
        _ => return None,
    };
    Some(KeyEvent {
        code,
        ctrl: key.modifiers.contains(KeyModifiers::CONTROL),
        shift: key.modifiers.contains(KeyModifiers::SHIFT),
        alt: key.modifiers.contains(KeyModifiers::ALT),
        super_key: key.modifiers.contains(KeyModifiers::SUPER),
    })
}

/// Run the app until it quits, drawing on every event.
pub fn run(app: &mut App, no_mouse: bool) -> io::Result<()> {
    let guard = TerminalGuard::enter(!no_mouse)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    let mut last_tick = Instant::now();
    let blink_period = Duration::from_millis(500);
    let mut next_blink = Instant::now() + blink_period;
    let mut last_row: Option<u16> = None;
    let mut sync_clock = |app: &mut App| {
        let now = Instant::now();
        app.advance_time(now - last_tick);
        app.advance_auto_scroll(now - last_tick);
        last_tick = now;
    };

    let result = (|| -> io::Result<()> {
        loop {
            sync_clock(app);
            // Commands run on a worker thread, so the loop keeps painting and reading
            // input while `continue` runs; the result is collected as `CommandDone`.
            app.spawn_effects();
            while app.poll_worker() {
                sync_clock(app);
                app.spawn_effects();
            }
            for text in app.take_copied() {
                let result = crate::clipboard::copy(&text);
                if result.is_err() {
                    copy_to_clipboard(&text)?;
                }
                sync_clock(app);
                app.clipboard_result(&text, result.as_ref().copied().map_err(|error| error.0.as_str()));
            }
            terminal.draw(|frame| crate::ui::app::render::draw_frame(app, frame))?;
            if app.quit_requested {
                break;
            }
            let now = Instant::now();
            if now >= next_blink {
                app.cursor_visible = !app.cursor_visible;
                next_blink = now + blink_period;
                continue;
            }
            let blink_in = next_blink.saturating_duration_since(now);
            let mut timeout = app.next_toast_expiry().unwrap_or(blink_in).min(blink_in);
            if app.worker_running() {
                timeout = timeout.min(Duration::from_millis(16));
            }
            if app.auto_scrolling() {
                timeout = timeout.min(Duration::from_millis(1000 / 60));
            }
            if !event::poll(timeout)? {
                continue;
            }
            sync_clock(app);
            match event::read()? {
                Event::Key(key) => {
                    if let Some(key) = translate_key(key) {
                        app.handle_key(key);
                    }
                }
                Event::Resize(width, height) => app.resize(width, height),
                Event::Paste(text) => app.paste(&text),
                Event::Mouse(mouse) => { let previous_row = last_row; last_row = Some(mouse.row); match mouse.kind {
                    MouseEventKind::ScrollUp => app.wheel(mouse.column, mouse.row, false),
                    MouseEventKind::ScrollDown => app.wheel(mouse.column, mouse.row, true),
                    MouseEventKind::Down(MouseButton::Left) => {
                        app.mouse_down(mouse.column, mouse.row)
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        app.mouse_up(mouse.column, mouse.row)
                    }
                    MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Moved => {
                        let delta = previous_row.map_or(0, |row| i32::from(mouse.row) - i32::from(row));
                        app.mouse_move_delta(mouse.column, mouse.row, delta)
                    }
                    _ => {}
                } }
                _ => {}
            }
        }
        Ok(())
    })();

    // Detaching may need to wait for a running command's session lock. Restore the
    // terminal first, so the alternate screen and raw mode are not left active while
    // that command finishes.
    drop(guard);
    app.detach();
    result
}

#[cfg(test)]
mod tests {
    use super::{HANDLED_WORKER_PANIC, catch_worker_panic};

    #[test]
    fn worker_panic_flag_is_scoped_and_restored() {
        assert!(!HANDLED_WORKER_PANIC.with(std::cell::Cell::get));
        let result = catch_worker_panic(|| {
            assert!(HANDLED_WORKER_PANIC.with(std::cell::Cell::get));
            assert!(catch_worker_panic(|| panic!("worker failure")).is_err());
            assert!(HANDLED_WORKER_PANIC.with(std::cell::Cell::get));
        });
        assert!(result.is_ok());
        assert!(!HANDLED_WORKER_PANIC.with(std::cell::Cell::get));
    }
}
