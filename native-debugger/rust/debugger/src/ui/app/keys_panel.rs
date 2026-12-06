//! The command palette's "Keys" panel: Textual's `HelpPanel` with its `KeyPanel`,
//! docked right at `33%` (min 30, max 60) of the screen.
//!
//! The panel lists the focused prompt's active bindings as `BindingsTable` renders
//! them: a Rich `SIMPLE` table (divider transparent, so blank dim rules), keys
//! right-aligned in bold magenta, descriptions word-wrapped to what is left. The
//! focused widget is always the prompt, so the rows are fixed.

use ratatui::buffer::Buffer;

use super::App;
use super::render::{paint_scrollbar_column, put};
use crate::ui::layout::Rect;
use crate::ui::theme::{Color, Style};

/// One `BindingsTable` row, in `screen.active_bindings` order.
enum Row {
    /// `BINDING_GROUP_TITLE`, underlined in the description column.
    Title(&'static str),
    Binding(&'static str, &'static str),
    /// `table.add_section()`: a blank rule before the next row.
    Section,
}

const ROWS: &[Row] = &[
    Row::Title("Input"),
    Row::Binding("↑", "Scroll Up"),
    Row::Binding("↓", "Scroll Down"),
    Row::Binding("←", "Move cursor left"),
    Row::Binding("→", "Move cursor right or accept the completion suggestion"),
    Row::Binding("home ^a", "Go to start"),
    Row::Binding("end ^e", "Go to end"),
    Row::Binding("pgup", "Page Up"),
    Row::Binding("pgdn", "Page Down"),
    Row::Binding("^pgup", "Page Left"),
    Row::Binding("^pgdn", "Page Right"),
    Row::Binding("shift+←", "Move cursor left and select"),
    Row::Binding("^←", "Move cursor left a word"),
    Row::Binding("shift+^←", "Move cursor left a word and select"),
    Row::Binding("shift+→", "Move cursor right and select"),
    Row::Binding("^→", "Move cursor right a word"),
    Row::Binding("shift+^→", "Move cursor right a word and select"),
    Row::Binding("⌫", "Delete character left"),
    Row::Binding("shift+^a", "Select all"),
    Row::Binding("shift+home", "Select line start"),
    Row::Binding("shift+end", "Select line end"),
    Row::Binding("del ^d", "Delete character right"),
    Row::Binding("⏎", "Submit"),
    Row::Binding("^w", "Delete left to start of word"),
    Row::Binding("^u super+⌫", "Delete all to the left"),
    Row::Binding("^⌫ alt+⌫", "Delete right to start of word"),
    Row::Binding("^k", "Delete all to the right"),
    Row::Binding("^x", "Cut selected text"),
    Row::Section,
    Row::Binding("^c", "copy/quit"),
    Row::Binding("super+c", "copy"),
    Row::Section,
    Row::Title("Input"),
    Row::Binding("^v", "Paste text from the clipboard"),
    Row::Section,
    Row::Binding("tab", "Focus Next"),
    Row::Binding("shift+tab", "Focus Previous"),
    Row::Section,
    Row::Binding("^q super+q", "quit"),
    Row::Binding("f5", "continue"),
    Row::Binding("f7", "step in"),
    Row::Binding("f8", "next"),
    Row::Binding("f10", "stepi"),
    Row::Binding("f11", "nexti"),
    Row::Binding("f6", "finish"),
    Row::Binding("f9", "breakpoint"),
    Row::Binding("f2", "low level"),
    Row::Binding("f1", "help"),
    Row::Binding("esc", "prompt"),
    Row::Binding("super+p", "palette"),
    Row::Binding("super+l ^l", "clear log"),
    Row::Section,
];

/// The vertical scrollbar's width in the panel.
pub(super) const SCROLLBAR: usize = 2;

type Cell = (char, Style);

fn cells(text: &str, style: &Style) -> Vec<Cell> {
    text.chars().map(|ch| (ch, style.clone())).collect()
}

fn cell_len(text: &str) -> usize {
    crate::ui::cells::cell_len(&text.chars().collect::<Vec<_>>())
}

/// Rich's word wrap for one description: greedy, words split on single spaces.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        if line.is_empty() {
            line = word.to_string();
        } else if cell_len(&line) + 1 + cell_len(word) <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        }
    }
    lines.push(line);
    lines
}

fn padded(mut row: Vec<Cell>, width: usize, fill: &Style) -> Vec<Cell> {
    let length = row.len();
    row.extend(std::iter::repeat_n((' ', fill.clone()), width.saturating_sub(length)));
    row
}

/// The table's lines at `width` cells.
fn table(width: usize) -> Vec<Vec<Cell>> {
    // A true-colour theme resolves the table's `$text-*` roles to its own colours.
    let rgb = super::render::theme().rgb;
    let text = Style { fg: rgb.map(|t| t.keys_text), bg: rgb.map(|t| t.keys_bg), ..Style::new() };
    let dim = match rgb {
        Some(t) => Style { fg: Some(t.keys_dim), ..text.clone() },
        None => Style { dim: true, ..Style::new() },
    };
    let key_style = Style { bold: true, fg: Some(rgb.map_or(Color::Ansi(5), |t| t.keys_key)), ..text.clone() };
    let underline = Style { underline: true, fg: rgb.map(|t| t.keys_header), ..text.clone() };
    let key_width = ROWS
        .iter()
        .filter_map(|row| match row {
            Row::Binding(keys, _) => Some(cell_len(keys)),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    // `shrink=True`: the description column gives up what the panel lacks.
    let description_width = width.saturating_sub(key_width + 3).max(1);
    let rule = vec![(' ', dim.clone()); width];
    let line = |key: Vec<Cell>, description: Vec<Cell>| -> Vec<Cell> {
        let mut out = vec![(' ', dim.clone())];
        out.extend(key);
        out.push((' ', dim.clone()));
        out.extend(padded(description, description_width, &text));
        out.push((' ', dim.clone()));
        out
    };
    let blank_key = || vec![(' ', text.clone()); key_width];
    let mut lines = vec![rule.clone()];
    let last_row = ROWS.iter().rposition(|row| !matches!(row, Row::Section)).unwrap_or(0);
    for (index, row) in ROWS.iter().enumerate() {
        match row {
            Row::Title(title) => lines.push(line(blank_key(), cells(title, &underline))),
            Row::Binding(keys, description) => {
                let padding = key_width.saturating_sub(cell_len(keys));
                let mut key = vec![(' ', key_style.clone()); padding];
                key.extend(cells(keys, &key_style));
                for (number, part) in wrap(description, description_width).into_iter().enumerate() {
                    let key = if number == 0 { key.clone() } else { blank_key() };
                    lines.push(line(key, cells(&part, &text)));
                }
            }
            // Rich draws no rule after the last row.
            Row::Section if index < last_row => lines.push(rule.clone()),
            Row::Section => {}
        }
    }
    lines.push(rule);
    lines
}

impl App {
    /// `HelpPanel` width: `33%`, clamped to `[30, 60]`, never wider than the screen.
    pub fn keys_panel_width(&self) -> u32 {
        if !self.keys_panel {
            return 0;
        }
        (u32::from(self.width) * 33 / 100).clamp(30, 60).min(u32::from(self.width))
    }

    /// The panel's lines and whether they overflow (and so show the scrollbar).
    pub(super) fn keys_table(&self) -> (Vec<Vec<Cell>>, bool) {
        let inner = (self.keys_panel_width() as usize).saturating_sub(3);
        let scrolled = table(inner.saturating_sub(SCROLLBAR));
        if scrolled.len() > usize::from(self.height) {
            return (scrolled, true);
        }
        (table(inner), false)
    }

    pub(super) fn keys_max_scroll(&self) -> usize {
        self.keys_table().0.len().saturating_sub(usize::from(self.height))
    }

    pub(super) fn toggle_keys_panel(&mut self) {
        self.keys_panel = !self.keys_panel;
        self.keys_scroll = 0;
        self.keys_scrollbar = 0;
        self.relayout_after_resize();
    }

    /// A resize clamps the scroll; like a pane's `ScrollBar.position`, the thumb only
    /// follows while the bar is shown, so it can be left stale.
    pub(super) fn clamp_keys_scroll(&mut self) {
        let old = self.keys_scroll;
        self.keys_scroll = self.keys_scroll.min(self.keys_max_scroll());
        self.sync_keys_scrollbar(old);
    }

    /// The thumb moves only when the scroll changed while the bar is shown.
    pub(super) fn sync_keys_scrollbar(&mut self, old: usize) {
        if self.keys_scroll != old && self.keys_table().1 {
            self.keys_scrollbar = self.keys_scroll;
        }
    }

    /// A wheel over the panel scrolls it; `true` when the point was on the panel.
    pub(super) fn keys_panel_wheel(&mut self, x: u16, down: bool) -> bool {
        let width = self.keys_panel_width();
        if width == 0 || u32::from(x) < u32::from(self.width) - width {
            return false;
        }
        let step = super::SCROLL_SENSITIVITY as usize;
        let old = self.keys_scroll;
        self.keys_scroll = if down { (self.keys_scroll + step).min(self.keys_max_scroll()) } else { self.keys_scroll.saturating_sub(step) };
        self.sync_keys_scrollbar(old);
        true
    }
}

pub(super) fn draw(app: &App, buf: &mut Buffer) {
    let width = app.keys_panel_width();
    if width == 0 {
        return;
    }
    let x = u32::from(app.width) - width;
    let height = usize::from(app.height);
    let rect = Rect { x, y: 0, width, height: height as u32 };
    let panel = super::render::base(|t| t.keys_bg, None);
    let border = Style { fg: Some(app.theme.border_blurred), ..panel.clone() };
    let (lines, scrollbar) = app.keys_table();
    let inner = (width as usize).saturating_sub(3) - if scrollbar { SCROLLBAR } else { 0 };
    for row in 0..height {
        let y = row as i32;
        put(buf, x as i32, y, '▏', &border);
        for column in 1..width as usize {
            put(buf, x as i32 + column as i32, y, ' ', &panel);
        }
        if let Some(line) = lines.get(app.keys_scroll + row) {
            for (column, (ch, style)) in line.iter().enumerate().take(inner) {
                put(buf, x as i32 + 2 + column as i32, y, *ch, style);
            }
        }
    }
    if scrollbar {
        let column = x + 2 + inner as u32;
        for offset in 0..SCROLLBAR as u32 {
            let color = app.bar_color(super::scrollbar_mouse::BarOwner::Keys);
            paint_scrollbar_column(buf, column + offset, rect.y, height, lines.len(), height, app.keys_scrollbar as f32, color);
        }
    }
}
