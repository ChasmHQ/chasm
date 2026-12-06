use super::{App, KeyCode, KeyEvent};

// System command provider order also breaks ties for non-empty queries.
const COMMANDS: [(&str, &str); 5] = [
    ("Theme", "Change the current theme"),
    (
        "Keys",
        "Show help for the focused widget and a summary of available keys",
    ),
    ("Maximize", "Maximize the focused widget"),
    ("Quit", "Quit the application as soon as possible"),
    (
        "Screenshot",
        "Save an SVG 'screenshot' of the current screen",
    ),
];

#[derive(Clone, Debug)]
pub struct PaletteOption {
    pub text: &'static str,
    pub score: f64,
    pub id: Option<&'static str>,
    pub disabled: bool,
    pub(super) help: &'static str,
    pub(super) matches: Vec<usize>,
}

/// Which provider the palette searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteKind {
    /// The system commands.
    Commands,
    /// `search_themes`: the theme names, placeholder "Search for themes…".
    Themes,
}

#[derive(Clone, Debug)]
pub struct PaletteState {
    pub kind: PaletteKind,
    pub query: String,
    pub cursor: usize,
    pub options: Vec<PaletteOption>,
    pub highlighted: Option<usize>,
    pub list_visible: bool,
    /// The option list's `scroll_y`, in lines.
    pub scroll: f32,
    /// Its `ScrollBar.position`, which only follows while the bar is shown.
    pub scrollbar: f32,
    no_matches_remaining: Option<f64>,
    input_positioned: bool,
    /// `get_system_commands` offers Minimize instead of Maximize while maximized.
    maximized: bool,
    /// Keys hides the panel when it is already shown.
    keys_shown: bool,
}

/// `FuzzySearch.score`: every `\w+` start that is matched is boosted.
fn score(name: &str, offsets: &[usize]) -> f64 {
    let bytes = name.as_bytes();
    let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let first_letters = offsets.iter().filter(|&&at| is_word(bytes[at]) && (at == 0 || !is_word(bytes[at - 1]))).count();
    let n = offsets.len() as f64;
    let gaps = offsets.windows(2).filter(|w| w[1] != w[0] + 1).count();
    (n + first_letters as f64) * (1.0 + ((n - gaps as f64) / n).powi(2))
}

// Command names are ASCII. Prefer the first substring, otherwise compare the
// scores of ordered subsequences, keeping their positions for underlining.
fn fuzzy(query: &str, name: &str) -> Option<(f64, Vec<usize>)> {
    if query.is_empty() {
        return Some((0.0, vec![]));
    }
    let name = name.to_ascii_lowercase();
    if let Some(start) = name.find(query) {
        let hits: Vec<_> = (start..start + query.len()).collect();
        let boost = if name == query { 2.0 } else { 1.5 };
        return Some((score(&name, &hits) * boost, hits));
    }
    let mut paths = vec![Vec::new()];
    for ch in query.bytes() {
        let mut next = Vec::new();
        for path in paths {
            let start = path.last().map_or(0, |i| i + 1);
            for (i, &c) in name.as_bytes().iter().enumerate().skip(start) {
                if c == ch {
                    let mut hits = path.clone();
                    hits.push(i);
                    next.push(hits);
                }
            }
        }
        if next.is_empty() {
            return None;
        }
        paths = next;
    }
    paths
        .into_iter()
        .rev()
        .map(|p| (score(&name, &p), p))
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

impl PaletteState {
    pub(super) fn themes() -> Self {
        let mut state = Self::new(false, false);
        state.kind = PaletteKind::Themes;
        state.search();
        state
    }

    pub(super) fn new(maximized: bool, keys_shown: bool) -> Self {
        let mut state = Self {
            kind: PaletteKind::Commands,
            maximized,
            keys_shown,
            query: String::new(),
            cursor: 0,
            options: vec![],
            highlighted: None,
            list_visible: false,
            scroll: 0.0,
            scrollbar: 0.0,
            no_matches_remaining: None,
            input_positioned: false,
        };
        state.search();
        state
    }

    fn search(&mut self) {
        let query = self.query.trim().to_ascii_lowercase();
        let maximized = self.maximized;
        let keys_shown = self.keys_shown;
        let themes: Vec<(&'static str, &'static str)> = crate::ui::theme::THEME_NAMES.iter().map(|name| (*name, "")).collect();
        let source: &[(&'static str, &'static str)] = if self.kind == PaletteKind::Themes { &themes } else { &COMMANDS };
        self.options = source
            .iter()
            .map(|&(text, help)| match text {
                "Maximize" if maximized => ("Minimize", "Minimize the widget and restore to normal size"),
                "Keys" if keys_shown => ("Keys", "Hide the keys and widget help panel"),
                _ => (text, help),
            })
            .filter_map(|(text, help)| {
                let (score, matches) = fuzzy(&query, text)?;
                Some(PaletteOption {
                    text,
                    help,
                    score,
                    matches,
                    disabled: false,
                    id: None,
                })
            })
            .collect();
        if query.is_empty() {
            self.options.sort_by_key(|o| o.text);
        } else {
            self.options.sort_by(|a, b| b.score.total_cmp(&a.score));
        }
        self.list_visible = !self.options.is_empty();
        // `clear_options` resets the scroll before the first option is highlighted.
        self.scroll = 0.0;
        self.scrollbar = 0.0;
        self.highlighted = self.list_visible.then_some(0);
        self.no_matches_remaining = (!self.list_visible).then_some(0.5);
    }

    pub fn screen_cursor(&self) -> (u16, u16) {
        if !self.input_positioned {
            return (2, 1);
        }
        let chars: Vec<_> = self.query.chars().collect();
        let cells = super::render::content_cell_length(&chars[..self.cursor]);
        (
            (5 + cells + usize::from(self.cursor == chars.len())).min(u16::MAX as usize) as u16,
            5,
        )
    }

    /// The option list's geometry at `width` x `height`: the visible line count,
    /// each option's line span, the total and whether the scrollbar shows.
    pub fn list_layout(&self, width: u16, height: u16) -> ListLayout {
        let max_lines = ((usize::from(height) * 7 / 10).saturating_sub(2)).max(1);
        let w = i32::from(width);
        let heights = |inner: i32| -> Vec<usize> {
            self.options
                .iter()
                .map(|o| {
                    // A theme hit has no help line.
                    let help = if o.disabled || o.help.is_empty() {
                        0
                    } else {
                        super::render::wrap_content(&crate::ui::layout::TextContent::from_plain(o.help), inner.max(1) as usize).len()
                    };
                    1 + help
                })
                .collect()
        };
        let mut lines = heights(w - 4);
        let scrollbar = lines.iter().sum::<usize>() > max_lines;
        if scrollbar {
            lines = heights(w - 6);
        }
        let total = lines.iter().sum();
        ListLayout { max_lines, lines, total, scrollbar }
    }

    /// `scroll_to_highlight`: the least scroll that shows the whole highlighted option.
    fn scroll_to_highlight(&mut self, layout: &ListLayout) {
        let Some(index) = self.highlighted else { return };
        let top: usize = layout.lines[..index].iter().sum();
        let height = layout.lines[index].min(layout.max_lines);
        let window_top = self.scroll.round() as i64;
        let window_bottom = window_top + layout.max_lines as i64;
        let (top, bottom) = (top as i64, (top + height) as i64 - 1);
        if window_bottom > top && top >= window_top && window_bottom > bottom && bottom >= window_top {
            return;
        }
        let delta = [top - window_top, top - (window_bottom - height as i64)]
            .into_iter()
            .min_by_key(|delta| delta.abs())
            .unwrap_or(0);
        let max = layout.total.saturating_sub(layout.max_lines) as f32;
        self.scroll_to(self.scroll + delta as f32, max, layout.scrollbar);
    }

    pub(super) fn scroll_to(&mut self, position: f32, max: f32, scrollbar: bool) {
        let old = self.scroll;
        self.scroll = position.clamp(0.0, max).round();
        if self.scroll != old && scrollbar {
            // `ScrollBar.validate_position`: a granularity of 1/8 of a cell.
            self.scrollbar = (self.scroll * 8.0).trunc() / 8.0;
        }
    }

    pub(super) fn key(&mut self, event: KeyEvent, layout: &ListLayout) {
        let old_cursor = self.cursor;
        let mut chars: Vec<_> = self.query.chars().collect();
        match (event.ctrl, event.code) {
            (true, KeyCode::Char('u')) => {
                chars.drain(..self.cursor);
                self.cursor = 0;
            }
            (false, KeyCode::Char(ch)) if !event.super_key && !event.alt => {
                chars.insert(self.cursor, ch);
                self.cursor += 1;
            }
            (false, KeyCode::Backspace) if self.cursor > 0 => {
                self.cursor -= 1;
                chars.remove(self.cursor);
            }
            (false, KeyCode::Delete) if self.cursor < chars.len() => {
                chars.remove(self.cursor);
            }
            (false, KeyCode::Left) => self.cursor = self.cursor.saturating_sub(1),
            (false, KeyCode::Right) => self.cursor = (self.cursor + 1).min(chars.len()),
            (false, KeyCode::Home) | (true, KeyCode::Char('a')) => self.cursor = 0,
            (false, KeyCode::End) | (true, KeyCode::Char('e')) => self.cursor = chars.len(),
            (false, KeyCode::Down) => {
                if let Some(i) = &mut self.highlighted {
                    *i = (*i + 1) % self.options.len();
                }
                self.scroll_to_highlight(layout);
            }
            (false, KeyCode::Up) => {
                if let Some(i) = &mut self.highlighted {
                    *i = (*i + self.options.len() - 1) % self.options.len();
                }
                self.scroll_to_highlight(layout);
            }
            _ => return,
        }
        let query: String = chars.into_iter().collect();
        self.input_positioned |= old_cursor != self.cursor || self.query != query;
        if self.query != query {
            self.query = query;
            self.search();
        }
    }
}

/// The palette option list's line geometry for one frame size.
pub struct ListLayout {
    pub max_lines: usize,
    /// Each option's height in lines: the name plus its wrapped help.
    pub lines: Vec<usize>,
    pub total: usize,
    pub scrollbar: bool,
}

impl App {
    pub fn advance_palette_time(&mut self, seconds: f64) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        let Some(left) = &mut palette.no_matches_remaining else {
            return;
        };
        *left -= seconds;
        if *left > 0.0 {
            return;
        }
        palette.no_matches_remaining = None;
        palette.list_visible = true;
        palette.options.push(PaletteOption {
            text: "",
            score: 0.0,
            id: Some("--no-matches"),
            disabled: true,
            help: "",
            matches: vec![],
        });
    }
}
