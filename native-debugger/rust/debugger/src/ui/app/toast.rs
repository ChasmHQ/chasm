use std::time::Duration;

use ratatui::{buffer::Buffer, layout::Rect};

use super::{App, render};
use crate::commands::values::describe_amount;
use crate::ui::{layout::TextContent, panes, theme::Style};

/// A notification's layout region, before clipping it to the screen.
pub struct ToastRegion {
    pub x: u16,
    pub y: i32,
    pub width: u16,
    pub height: u32,
}

pub struct Toast {
    pub message: String,
    pub title: String,
    pub severity: &'static str,
    pub timeout: u64,
    expires: Duration,
}

impl App {
    pub fn advance_time(&mut self, elapsed: Duration) {
        self.clock = self.clock.saturating_add(elapsed);
        self.toasts.retain(|toast| toast.expires > self.clock);
        self.advance_palette_time(elapsed.as_secs_f64());
    }

    pub(super) fn notify(&mut self, message: String, title: &str, severity: &'static str, timeout: u64) {
        self.toasts.push(Toast {
            message, title: title.into(), severity, timeout,
            expires: self.clock.saturating_add(Duration::from_secs(timeout)),
        });
    }

    pub fn clipboard_result(&mut self, text: &str, result: Result<&str, &str>) {
        let amount = describe_amount(text);
        match result {
            Ok(tool) => self.notify(format!("copied {amount} to the clipboard ({tool})"), "", "information", 3),
            Err(error) => {
                // `App.copy_to_clipboard` keeps the text for `ctrl+v`.
                self.local_clipboard = text.to_string();
                self.notify(format!("copied {amount} via the terminal (OSC 52)\n{error}"), "clipboard", "warning", 5)
            }
        }
    }

    pub(crate) fn next_toast_expiry(&self) -> Option<Duration> {
        self.toasts.iter().map(|toast| toast.expires.saturating_sub(self.clock)).min()
    }

    fn toast_layout(&self) -> Vec<(&Toast, Rect, i32, Vec<TextContent>)> {
        let width = (self.width.saturating_sub(2) / 2).min(60);
        let x = self.width.saturating_sub(width + 2);
        let mut bottom = i32::from(self.height) - 1;
        let mut layout = Vec::new();
        for toast in self.toasts.iter().rev() {
            if bottom <= 0 || width == 0 { break; }
            let message = toast.message.replace("$text-success", "ansi_green");
            let content = panes::render_log(&[&message]);
            let lines = render::wrap_content(&content, width.saturating_sub(3) as usize);
            let top = bottom - lines.len() as i32 - i32::from(!toast.title.is_empty()) - 2;
            let y = top.max(0);
            let rect = Rect::new(x, y as u16, width, (bottom - y) as u16);
            layout.push((toast, rect, top, lines));
            bottom = top - 1;
        }
        layout.reverse();
        layout
    }

    pub fn toast_regions(&self) -> Vec<(&Toast, ToastRegion)> {
        self.toast_layout().into_iter().map(|(toast, rect, top, _)| {
            (toast, ToastRegion { x: rect.x, y: top, width: rect.width, height: (i32::from(rect.bottom()) - top) as u32 })
        }).collect()
    }
}

pub(super) fn draw(app: &App, buf: &mut Buffer) {
    let theme = app.theme;
    let base = Style { bg: Some(theme.ansi_background), ..Style::new() };
    // A true-colour theme renders the accent and the title in their own shades.
    let text = Style { fg: theme.rgb.map(|rgb| rgb.toast_fg), ..base.clone() };
    for (toast, rect, top, lines) in app.toast_layout() {
        let (accent, title) = match (theme.rgb, &*toast.severity) {
            (Some(rgb), "warning") => (rgb.toast_warning, Some(rgb.toast_warning_title)),
            (Some(rgb), "error") => (rgb.toast_error, Some(rgb.toast_error_title)),
            (Some(rgb), _) => (rgb.toast_information, Some(rgb.toast_information_title)),
            (None, "warning") => (theme.warning, None),
            (None, "error") => (crate::ui::theme::Color::Ansi(1), None),
            (None, _) => (theme.success, None),
        };
        let title_color = title.unwrap_or(accent);
        let accent = Style { fg: Some(accent), ..base.clone() };
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                let (ch, style) = if x == rect.x { ('▌', &accent) } else { (' ', &base) };
                render::put(buf, x.into(), y.into(), ch, style);
            }
        }
        let x = i32::from(rect.x) + 2;
        let mut y = top + 1;
        let width = rect.width.saturating_sub(3) as usize;
        if !toast.title.is_empty() {
            let title = Style { bold: true, fg: Some(title_color), ..accent.clone() };
            render::paint_line(buf, x, y, width, &TextContent::from_plain(&toast.title), &title, None);
            y += 1;
        }
        for line in lines {
            render::paint_line(buf, x, y, width, &line, &text, None);
            y += 1;
        }
    }
}
