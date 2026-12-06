//! The fullscreen app shell: state, bindings, prompt, log and pane anchoring.
//!
//! Ported from `src/chasm_debugger/tui/app.py` and `tui/pane.py`. The Python app is a
//! Textual application; this is the same state machine with no event loop of its own.
//! Keys and mouse events mutate state and queue [`Effect`]s (a command to run, a copy,
//! a quit); [`App::execute_effects`] runs those through the [`CommandExecutor`] seam the
//! command layer will implement. Rendering lives in [`render`] and is a pure function of
//! the state, so a `TestBackend` can compare it cell by cell with the Python screens.
//!
//! Two deliberate shape differences from Textual, both invisible in the recorded state:
//!
//! * Textual runs a command on a worker thread and posts the result back. Here the
//!   executor is called synchronously by `execute_effects`; the state transitions
//!   (busy, echo, log append, startup queue draining, pane refresh) are the same.
//! * The Input's block cursor is drawn into the buffer and the terminal cursor is
//!   placed at the Input's logical cursor offset, exactly as Textual does. Cursor
//!   blinking is a driver concern (`terminal.rs`) and is always on for headless tests.

pub mod render;
pub mod toast;
mod keys_panel;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::ui::layout::{
    resolve_layout, DisassemblyRow, FrameView, LayoutSpec, PaneId, Rect, Regions, StorageRow,
    TextContent,
};
use crate::ui::panes;

/// `CommandLog.MAX_LINES`.
const MAX_LOG_LINES: usize = 2000;

/// `App.scroll_sensitivity_y`.
pub const SCROLL_SENSITIVITY: f32 = 2.0;

/// One prompt command's output, the subset the app renders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandResult {
    pub lines: Vec<String>,
    pub notice: Option<String>,
    pub error: Option<String>,
    pub quit: bool,
}

impl CommandResult {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_lines(lines: Vec<String>) -> Self {
        Self { lines, ..Self::default() }
    }
}

/// A breakpoint as the F9 toggle sees it (`BreakpointSet`'s rows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakpointView {
    pub number: u64,
    pub file_id: i64,
    pub line: usize,
}

/// What the panes need from one trip to the VM thread (`_gather`'s payload).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatheredPaneData {
    pub disassembly: Vec<DisassemblyRow>,
    pub storage: Vec<StorageRow>,
    pub state_vars: Vec<(String, String, String)>,
    pub args: Vec<(String, String, String)>,
    pub locals: Vec<(String, String, String)>,
    pub displays: Vec<(String, String)>,
    pub selected: i64,
}

/// The seam the command layer plugs into.
///
/// `snapshot` is `DebugSession.last_snapshot`, `file_id` its `file_id` (the app filters
/// breakpoints and gas by it), and `gather` the single VM trip the panes read from.
/// The real implementation is `CommandProcessor`/`DebugSession`; the parity test replays
/// recorded values through the same trait.
pub trait CommandExecutor: Send {
    fn execute(&mut self, line: &str) -> CommandResult;
    fn snapshot(&self) -> Option<&FrameView>;
    fn file_id(&self) -> i64;
    fn finished(&self) -> bool;
    /// `CommandProcessor.describe_stop` for the first event's log lines.
    fn describe_stop(&mut self, frame: &FrameView) -> Vec<String>;
    /// Collect everything the panes need in one trip to the VM thread.
    fn gather(&mut self, frame: &FrameView) -> GatheredPaneData;
    /// `session.project.sources[key].text`.
    fn source_text(&self, source_key: &str) -> Option<String>;
    /// `session.breakpoints.breakpoints.values()`.
    fn breakpoints(&self) -> Vec<BreakpointView>;
    /// `session.gas_by_line`: `(file_id, line) -> gas spent`.
    fn gas_by_line(&self) -> BTreeMap<(i64, usize), u64>;
    fn detach(&mut self) {}
    /// `session.exit_error`, which decides `chasm run`'s exit code after the app quits.
    fn exit_error(&self) -> Option<String> {
        None
    }
}

/// What the app asks the driver to do after a key or command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Run `line` on the executor. `echo` adds the `(chasm)` line when done.
    RunCommand { line: String, echo: bool },
    Copy(String),
    Quit,
    Bell,
}

/// The first event the session surfaced before the app mounted (`on_mount`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InitialEvent {
    Paused,
    Finished,
    None,
}

/// A key, normalised the way Textual names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    Tab,
    PageUp,
    PageDown,
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl KeyEvent {
    pub const fn new(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            shift: false,
            alt: false,
            super_key: false,
        }
    }

    pub const fn ctrl(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: true,
            shift: false,
            alt: false,
            super_key: false,
        }
    }

    pub const fn super_key(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            shift: false,
            alt: false,
            super_key: true,
        }
    }

}

// ==================================================================
// panes
// ==================================================================

pub const PANE_ORDER: [PaneId; 8] = [
    PaneId::Source,
    PaneId::Disasm,
    PaneId::Stack,
    PaneId::Memory,
    PaneId::Callstack,
    PaneId::Variables,
    PaneId::Storage,
    PaneId::Log,
];

fn pane_index(id: PaneId) -> usize {
    match id {
        PaneId::Source => 0,
        PaneId::Disasm => 1,
        PaneId::Stack => 2,
        PaneId::Memory => 3,
        PaneId::Callstack => 4,
        PaneId::Variables => 5,
        PaneId::Storage => 6,
        PaneId::Log => 7,
    }
}

/// The static half of a pane: its title, anchor hint, border colour and behaviour.
#[derive(Clone, Copy, Debug)]
pub struct PaneSpec {
    pub title: &'static str,
    pub anchor_hint: &'static str,
    pub follows_pc: bool,
    /// Border and border-title colour; `None` is the terminal default (`$panel` for
    /// the log's top rule).
    pub border_color: Option<crate::ui::theme::Color>,
    /// `#source` is the only pane with `border-title-style: bold`.
    pub title_bold: bool,
    pub log: bool,
}

pub fn pane_spec(id: PaneId) -> PaneSpec {
    pane_spec_themed(id, &crate::ui::theme::ANSI_DARK)
}

/// `chasm.tcss`: each pane's border is a theme role (`$success`, `$warning`, ...).
pub fn pane_spec_themed(id: PaneId, theme: &crate::ui::theme::ThemeColors) -> PaneSpec {
    let (title, hint, follows, color, bold) = match id {
        PaneId::Source => ("SOURCE", "back to pc", true, Some(theme.success), true),
        PaneId::Disasm => ("DISASSEMBLY", "back to pc", true, Some(theme.warning), false),
        PaneId::Stack => ("STACK", "back to top", false, Some(theme.accent), false),
        PaneId::Memory => ("MEMORY", "back to top", false, Some(theme.primary), false),
        PaneId::Callstack => ("CALL STACK", "back to top", false, Some(theme.secondary), false),
        PaneId::Variables => ("VARIABLES", "back to top", false, Some(theme.accent), false),
        PaneId::Storage => ("STORAGE", "back to top", false, Some(theme.warning), false),
        PaneId::Log => ("", "back to newest", false, None, false),
    };
    PaneSpec {
        title,
        anchor_hint: hint,
        follows_pc: follows,
        border_color: color,
        title_bold: bold,
        log: id == PaneId::Log,
    }
}

/// `Pane`'s anchoring and scroll state plus the rendered body.
#[derive(Clone, Debug, Default)]
pub struct PaneState {
    pub scroll_x: f32,
    pub scroll_y: f32,
    /// `ScrollBar.position`: a separate reactive, updated only while the bar is shown.
    /// A resize can clamp `scroll_y` while the bar is hidden, leaving this stale; the
    /// recorded screen (and Textual) show the stale thumb.
    pub scrollbar_position: f32,
    pub anchor_line: Option<usize>,
    pub user_scrolled: bool,
    pub subtitle: String,
    pub visible_rows: usize,
    pub lines: Vec<TextContent>,
    /// The body's laid-out size; `virtual_size` is the max of this and the viewport.
    pub body_width: usize,
    pub body_height: usize,
    pub virtual_width: usize,
    pub virtual_height: usize,
    /// Hidden by a maximized widget: its size is 0x0, so `Pane.visible_rows` is 1,
    /// while the scroll limits keep the last container size.
    pub maximized_away: bool,
}

impl PaneState {
    /// `Pane.visible_rows`, as the anchor logic sees it.
    fn anchor_rows(&self) -> usize {
        if self.maximized_away { 1 } else { self.visible_rows }
    }

    pub fn anchor_target(&self) -> usize {
        let anchor = self.anchor_line.unwrap_or(0);
        anchor.saturating_sub(self.anchor_rows() / 2)
    }

    pub fn at_anchor(&self) -> bool {
        match self.anchor_line {
            None => true,
            Some(line) => {
                let top = self.scroll_y.max(0.0) as usize;
                top <= line && line < top + self.anchor_rows()
            }
        }
    }

    pub fn max_scroll_y(&self) -> usize {
        self.virtual_height.saturating_sub(self.visible_rows)
    }

    fn scroll_to_anchor(&mut self, hint: &str) {
        self.user_scrolled = false;
        let old = self.scroll_y;
        self.scroll_y = self.anchor_target().min(self.max_scroll_y()) as f32;
        self.sync_scrollbar_position(old);
        self.update_marker(hint);
    }

    fn sync_scrollbar_position(&mut self, old_scroll: f32) {
        if self.scroll_y != old_scroll && self.virtual_height > self.visible_rows {
            self.scrollbar_position = self.scroll_y;
        }
    }

    fn update_marker(&mut self, hint: &str) {
        self.subtitle = if self.at_anchor() {
            String::new()
        } else {
            // Textual normalises the markup it was handed, so the closing tag is spelled
            // out rather than `[/]`.
            format!("[@click=jump_to_anchor] {hint} [/@click=jump_to_anchor]")
        };
    }

    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ==================================================================
// selection
// ==================================================================

/// Textual's `Selection`: content offsets, `None` meaning the edge of the widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start: Option<(usize, usize)>,
    pub end: Option<(usize, usize)>,
}

impl Selection {
    pub const ALL: Self = Self { start: None, end: None };

    pub fn cursor(line: usize, character: usize) -> Self {
        Self {
            start: Some((line, character)),
            end: Some((line, character)),
        }
    }

    pub fn from_offsets(first: (usize, usize), second: (usize, usize)) -> Self {
        let mut offsets = [first, second];
        offsets.sort();
        Self {
            start: Some(offsets[0]),
            end: Some(offsets[1]),
        }
    }

    /// `Selection.get_span`: character offsets selected on line `y`.
    pub fn span(&self, y: usize) -> Option<(usize, isize)> {
        let (start, end) = (self.start, self.end);
        match (start, end) {
            (None, None) => Some((0, -1)),
            (Some(start), Some(end)) => {
                if y < start.0 || y > end.0 {
                    return None;
                }
                if y == start.0 && start.0 == end.0 {
                    return Some((start.1, end.1 as isize));
                }
                if y == end.0 {
                    return Some((0, end.1 as isize));
                }
                if y == start.0 {
                    return Some((start.1, -1));
                }
                Some((0, -1))
            }
            (None, Some(end)) => {
                if y == end.0 {
                    Some((0, end.1 as isize))
                } else if y > end.0 {
                    None
                } else {
                    Some((0, -1))
                }
            }
            (Some(start), None) => {
                if y == start.0 {
                    Some((start.1, -1))
                } else if y > start.0 {
                    Some((0, -1))
                } else {
                    None
                }
            }
        }
    }

    /// `Selection.extract` over a widget's full text.
    pub fn extract(&self, text: &str) -> String {
        let lines: Vec<&str> = text.split('\n').collect();
        if lines.is_empty() {
            return String::new();
        }
        let (start_line, start_offset) = match self.start {
            None => (0, 0),
            Some((line, offset)) => (line, offset),
        };
        let (mut end_line, end_offset) = match self.end {
            None => (lines.len(), lines[lines.len() - 1].len()),
            Some((line, offset)) => (line, offset),
        };
        end_line = end_line.min(lines.len());
        if start_line == end_line {
            return lines
                .get(start_line)
                .map(|line| {
                    let chars: Vec<char> = line.chars().collect();
                    chars
                        .get(start_offset..end_offset.min(chars.len()))
                        .unwrap_or(&[])
                        .iter()
                        .collect()
                })
                .unwrap_or_default();
        }
        let mut selected: Vec<String> = Vec::new();
        if let Some(first) = lines.get(start_line) {
            selected.push(first.chars().skip(start_offset).collect());
        }
        if end_line >= start_line + 2 {
            for line in &lines[start_line + 1..end_line] {
                selected.push((*line).to_string());
            }
        }
        if let Some(last) = lines.get(end_line) {
            selected.push(last.chars().take(end_offset).collect());
        }
        selected.join("\n")
    }
}

// ==================================================================
// prompt
// ==================================================================

/// Textual's `Input`: a value, a selection whose `end` is the cursor, and a
/// horizontal scroll in cells.
#[derive(Clone, Debug, Default)]
pub struct Prompt {
    value: Vec<char>,
    /// `(start, end)`; the cursor is `end`, an empty selection is a bare cursor.
    selection: (usize, usize),
    pub scroll_x: usize,
}

impl Prompt {
    pub fn value(&self) -> String {
        self.value.iter().collect()
    }

    pub fn cursor(&self) -> usize {
        self.selection.1
    }

    pub fn selection(&self) -> (usize, usize) {
        self.selection
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    /// `validate_selection`: both ends clamped to the value.
    fn select(&mut self, start: isize, end: isize) {
        let length = self.value.len() as isize;
        self.selection = (start.clamp(0, length) as usize, end.clamp(0, length) as usize);
    }

    fn set_cursor(&mut self, position: isize) {
        self.select(position, position);
    }

    fn has_selection(&self) -> bool {
        self.selection.0 != self.selection.1
    }

    pub fn selected_text(&self) -> String {
        let (start, end) = sorted(self.selection);
        self.value[start..end].iter().collect()
    }

    fn set(&mut self, text: &str) {
        self.value = text.chars().collect();
        let length = self.value.len() as isize;
        self.set_cursor(length);
    }

    /// `replace(text, start, end)`: the cursor lands after the new text.
    fn replace(&mut self, text: &[char], start: isize, end: isize) {
        let length = self.value.len() as isize;
        let (low, high) = if start.max(0) <= end.min(length) { (start.max(0), end.min(length)) } else { (end.min(length), start.max(0)) };
        let (low, high) = (low.max(0) as usize, (high.max(0) as usize).min(self.value.len()));
        let high = high.max(low);
        self.value.splice(low..high, text.iter().copied());
        self.set_cursor((low + text.len()) as isize);
    }

    fn delete(&mut self, start: isize, end: isize) {
        self.replace(&[], start, end);
    }

    fn delete_selection(&mut self) {
        let (start, end) = self.selection;
        self.delete(start as isize, end as isize);
    }

    fn insert(&mut self, ch: char) {
        let (start, end) = self.selection;
        self.replace(&[ch], start as isize, end as isize);
    }

    fn paste(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let (start, end) = self.selection;
        self.replace(&chars, start as isize, end as isize);
    }

    fn cursor_left(&mut self, select: bool) {
        let (start, end) = self.selection;
        if select {
            self.select(start as isize, end as isize - 1);
        } else if !self.has_selection() {
            self.set_cursor(self.cursor() as isize - 1);
        } else {
            self.set_cursor(start.min(end) as isize);
        }
    }

    fn cursor_right(&mut self, select: bool) {
        let (start, end) = self.selection;
        if select {
            self.select(start as isize, end as isize + 1);
        } else if !self.has_selection() {
            self.set_cursor(self.cursor() as isize + 1);
        } else {
            self.set_cursor(start.max(end) as isize);
        }
    }

    fn home(&mut self, select: bool) {
        if select {
            self.select(self.cursor() as isize, 0);
        } else {
            self.set_cursor(0);
        }
    }

    fn end(&mut self, select: bool) {
        let length = self.value.len() as isize;
        if select {
            self.select(self.cursor() as isize, length);
        } else {
            self.set_cursor(length);
        }
    }

    fn select_all(&mut self) {
        self.select(0, self.value.len() as isize);
    }

    /// The last `(?<=\W)\w` match in `value[..limit]`, or 0.
    fn last_word_start(&self, limit: usize) -> usize {
        (1..limit).rev().find(|index| is_word_char(self.value[*index]) && !is_word_char(self.value[index - 1])).unwrap_or(0)
    }

    /// The first `(?<=\W)\w` match in `value[from..]`, relative to `from`. The
    /// lookbehind cannot see before the slice, so its first character never matches.
    fn next_word_start(&self, from: usize) -> Option<usize> {
        (from + 1..self.value.len()).find(|index| is_word_char(self.value[*index]) && !is_word_char(self.value[index - 1])).map(|index| index - from)
    }

    fn word_left(&mut self, select: bool) {
        let target = self.last_word_start(self.cursor()) as isize;
        if select {
            self.select(self.selection.0 as isize, target);
        } else {
            self.set_cursor(target);
        }
    }

    fn word_right(&mut self, select: bool) {
        let (start, end) = self.selection;
        let target = match self.next_word_start(self.cursor()) {
            Some(offset) => (end + offset) as isize,
            None => self.value.len() as isize,
        };
        if select {
            self.select(start as isize, target);
        } else {
            self.set_cursor(target);
        }
    }

    fn delete_left(&mut self) {
        if self.has_selection() {
            return self.delete_selection();
        }
        let cursor = self.cursor() as isize;
        self.delete(cursor - 1, cursor);
    }

    fn delete_right(&mut self) {
        if self.has_selection() {
            return self.delete_selection();
        }
        let cursor = self.cursor() as isize;
        self.delete(cursor, cursor + 1);
    }

    fn delete_left_all(&mut self) {
        if self.has_selection() {
            return self.delete_selection();
        }
        self.delete(0, self.cursor() as isize);
    }

    fn delete_right_all(&mut self) {
        if self.has_selection() {
            return self.delete_selection();
        }
        self.delete(self.cursor() as isize, self.value.len() as isize);
    }

    fn delete_word_left(&mut self) {
        if self.has_selection() {
            return self.delete_selection();
        }
        let target = self.last_word_start(self.cursor());
        self.delete(target as isize, self.cursor() as isize);
    }

    /// `action_delete_right_word`: up to the next word's first character, which the
    /// `end = start + hit.end() - 1` arithmetic leaves in place.
    fn delete_word_right(&mut self) {
        if self.has_selection() {
            return self.delete_selection();
        }
        let cursor = self.cursor();
        match self.next_word_start(cursor) {
            None => self.delete_right_all(),
            Some(offset) => self.delete(cursor as isize, (cursor + offset) as isize),
        }
    }

    /// `_cursor_offset`: the cursor's cell, one past the text when at the end.
    pub fn cursor_offset(&self) -> usize {
        // `_position_to_cell`: the width of the text before the cursor, measured as a string.
        let cells = crate::ui::cells::cell_len(&self.value[..self.cursor()]);
        cells + usize::from(self.cursor() == self.value.len())
    }

    /// `content_width`: the value's cells plus one for the end cursor.
    fn content_width(&self) -> usize {
        crate::ui::cells::cell_len(&self.value) + 1
    }

    /// `scroll_to_region(Region(cursor_offset, 0, 1, 1))` in a `width`-cell window.
    fn scroll_to_cursor(&mut self, width: usize) {
        let offset = self.cursor_offset();
        if offset < self.scroll_x {
            self.scroll_x = offset;
        } else if offset + 1 > self.scroll_x + width {
            self.scroll_x = offset + 1 - width;
        }
        self.clamp_scroll(width);
    }

    fn clamp_scroll(&mut self, width: usize) {
        self.scroll_x = self.scroll_x.min(self.content_width().saturating_sub(width));
    }
}

fn sorted(pair: (usize, usize)) -> (usize, usize) {
    if pair.0 <= pair.1 { pair } else { (pair.1, pair.0) }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

// ==================================================================
// the app
// ==================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Prompt,
    PaletteInput,
}

mod palette;
pub mod screenshot;
pub(crate) mod scrollbar_mouse;
pub use palette::{PaletteKind, PaletteOption, PaletteState};

/// The fullscreen app state.
pub struct App {
    /// Shared with the command worker thread; the UI thread only locks it between commands.
    executor: std::sync::Arc<std::sync::Mutex<Box<dyn CommandExecutor>>>,
    pub width: u16,
    pub height: u16,
    pub show_lowlevel: bool,
    pub busy: bool,
    /// `@work(thread=True)` `_execute`: the command in flight on the worker thread.
    worker: Option<std::sync::mpsc::Receiver<CommandResult>>,
    pub status_running: bool,
    pub quit_requested: bool,
    pub detached: bool,
    pub frame: Option<FrameView>,
    pub file_id: i64,
    pub finished: bool,
    pub prompt: Prompt,
    /// `screen.maximized`: the prompt alone, centred (the palette's Maximize).
    pub maximized: bool,
    /// `App.theme`; the palette's Theme picker changes it.
    pub theme: crate::ui::theme::ThemeColors,
    /// The palette's Keys panel (`HelpPanel`), docked right.
    pub keys_panel: bool,
    pub keys_scroll: usize,
    pub keys_scrollbar: usize,
    /// Textual's `app.clipboard`: set only when the OSC 52 fallback ran.
    pub local_clipboard: String,
    /// Optional output location and clock supplied by the screenshot harness.
    pub screenshot_dir: Option<std::path::PathBuf>,
    pub screenshot_time: Option<String>,
    pub prompt_focused: bool,
    pub history: Vec<String>,
    pub history_pos: usize,
    pub last_command: String,
    pub log_lines: Vec<TextContent>,
    pub panes: Vec<PaneState>,
    pub pending_startup: VecDeque<String>,
    pub effects: Vec<Effect>,
    pub pending_echo: Option<bool>,
    pub bells: u64,
    pub copied: Vec<String>,
    pub focus: Focus,
    pub palette: Option<PaletteState>,
    /// Selected ranges per pane index, in the order Textual's `selections` holds them.
    pub selections: Vec<(usize, Selection)>,
    pub cursor_visible: bool,
    pub clock: std::time::Duration,
    toasts: Vec<toast::Toast>,
    /// Queued drag anchor, in content coordinates: `(pane index, line, character)`.
    drag_anchor: Option<(usize, usize, usize)>,
    drag_pointer: Option<(u16, u16)>,
    mouse_pointer: Option<(u16, u16)>,
    scrollbar_pressed: bool,
    scrollbar_drag: Option<scrollbar_mouse::ScrollbarDrag>,
    /// `Screen._auto_select_scroll_timer`: the pane a selection drag is scrolling.
    auto_scroll: Option<scrollbar_mouse::AutoScroll>,
    auto_scroll_elapsed: std::time::Duration,
    /// True while `on_mount` refreshes the panes before Textual has laid them out.
    prelayout: bool,
}

impl App {
    /// Build the app and run the equivalent of Textual's `on_mount`.
    pub fn new(
        executor: Box<dyn CommandExecutor>,
        first_event: InitialEvent,
        startup_commands: Vec<String>,
        width: u16,
        height: u16,
    ) -> Self {
        let executor = std::sync::Arc::new(std::sync::Mutex::new(executor));
        let mut app = Self {
            executor,
            width,
            height,
            show_lowlevel: true,
            busy: false,
            worker: None,
            status_running: false,
            quit_requested: false,
            detached: false,
            frame: None,
            file_id: -1,
            finished: false,
            prompt: Prompt::default(),
            maximized: false,
            theme: crate::ui::theme::ANSI_DARK,
            keys_panel: false,
            keys_scroll: 0,
            keys_scrollbar: 0,
            local_clipboard: String::new(),
            screenshot_dir: None,
            screenshot_time: None,
            prompt_focused: true,
            history: Vec::new(),
            history_pos: 0,
            last_command: String::new(),
            log_lines: Vec::new(),
            panes: (0..PANE_ORDER.len()).map(|_| PaneState::default()).collect(),
            pending_startup: VecDeque::new(),
            effects: Vec::new(),
            pending_echo: None,
            bells: 0,
            copied: Vec::new(),
            focus: Focus::Prompt,
            palette: None,
            selections: Vec::new(),
            cursor_visible: true,
            clock: std::time::Duration::ZERO,
            toasts: Vec::new(),
            drag_anchor: None,
            drag_pointer: None,
            mouse_pointer: None,
            scrollbar_pressed: false,
            scrollbar_drag: None,
            auto_scroll: None,
            auto_scroll_elapsed: std::time::Duration::ZERO,
            prelayout: false,
        };
        app.mount(first_event, startup_commands);
        app
    }

    /// The executor, locked. A command running on the worker thread holds the lock, so
    /// this waits for it; the UI never reads the session mid-command.
    fn exec(&self) -> std::sync::MutexGuard<'_, Box<dyn CommandExecutor>> {
        // A command that panicked poisons the lock; the worker already turned that into an
        // error line, and the session is as usable as Python's after a caught exception.
        self.executor.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `session.exit_error` once the app has quit.
    pub fn exit_error(&self) -> Option<String> {
        self.exec().exit_error()
    }

    // ---------------------------------------------------------------- mount

    fn mount(&mut self, first_event: InitialEvent, startup_commands: Vec<String>) {
        self.write_log("[bold]Chasm[/bold]  Solidity/EVM debugger on REVM");
        {
            let executor = self.exec();
            let (frame, file_id, finished) = (executor.snapshot().cloned(), executor.file_id(), executor.finished());
            drop(executor);
            self.frame = frame;
            self.file_id = file_id;
            self.finished = finished;
        }
        match first_event {
            InitialEvent::Paused => {
                if let Some(frame) = self.frame.clone() {
                    let lines = self.exec().describe_stop(&frame);
                    for line in lines {
                        self.write_log(&line);
                    }
                }
            }
            InitialEvent::Finished => {
                self.write_log("[yellow]the script finished without entering any known contract[/yellow]");
            }
            InitialEvent::None => {}
        }
        self.prompt_focused = true;
        self.focus = Focus::Prompt;
        self.pending_startup = startup_commands.into_iter().collect();
        if !self.pending_startup.is_empty() {
            self.dispatch_next_startup();
        } else {
            // Textual anchors these panes before the first layout, when each pane is
            // 0x0 and `visible_rows` is 1, so the scroll lands on the anchor line itself.
            // It is applied after the layout, outside `_anchoring`, and so reads as the
            // user's own scroll. The panes keep that until the next stop re-anchors them.
            self.prelayout = true;
            self.refresh_panes();
            self.prelayout = false;
        }
    }

    // ------------------------------------------------------------- effect io

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// Text the app has copied since the last call, for the terminal clipboard.
    pub fn take_copied(&mut self) -> Vec<String> {
        std::mem::take(&mut self.copied)
    }

    /// Run every queued command through the executor, as the driver / tests do.
    /// Tell the session the frontend is going away (`on_unmount`).
    pub fn detach(&mut self) {
        if !self.detached {
            self.detached = true;
            self.exec().detach();
        }
    }

    /// Start every queued command on the worker thread and handle the other effects
    /// at once. The driver keeps painting while the command runs and collects the
    /// result with [`App::poll_worker`], as Textual's `CommandDone` message does.
    pub fn spawn_effects(&mut self) {
        let effects = self.take_effects();
        for effect in effects {
            match effect {
                Effect::RunCommand { line, echo: _ } => {
                    let executor = std::sync::Arc::clone(&self.executor);
                    let (sender, receiver) = std::sync::mpsc::channel();
                    self.worker = Some(receiver);
                    std::thread::spawn(move || {
                        // `_execute` turns anything that escapes into an error line, since a
                        // worker that never reports would leave `busy` set for good.
                        let outcome = crate::ui::terminal::catch_worker_panic(|| {
                            executor.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(&line)
                        });
                        let result = outcome.unwrap_or_else(|panic| {
                            let reason = panic
                                .downcast_ref::<&str>()
                                .map(|text| (*text).to_string())
                                .or_else(|| panic.downcast_ref::<String>().cloned())
                                .unwrap_or_else(|| "the command panicked".to_string());
                            CommandResult { error: Some(format!("panic: {reason}")), ..CommandResult::default() }
                        });
                        let _ = sender.send(result);
                    });
                }
                Effect::Copy(text) => self.copied.push(text),
                Effect::Quit => self.quit_requested = true,
                Effect::Bell => self.bells += 1,
            }
        }
    }

    /// Test seam: replace the worker with one that is gone without having reported, as
    /// when its thread is killed outside `catch_unwind`.
    #[doc(hidden)]
    pub fn orphan_worker(&mut self) {
        let (sender, receiver) = std::sync::mpsc::channel();
        drop(sender);
        self.worker = Some(receiver);
    }

    /// Whether a command is still running on the worker thread.
    pub fn worker_running(&self) -> bool {
        self.worker.is_some()
    }

    /// `_on_command_done` for a worker that has finished; `true` when one did.
    pub fn poll_worker(&mut self) -> bool {
        let Some(receiver) = &self.worker else { return false };
        match receiver.try_recv() {
            Ok(result) => {
                self.worker = None;
                self.finish_command(result);
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                self.finish_command(CommandResult { error: Some("the command worker stopped".to_string()), ..CommandResult::default() });
                true
            }
        }
    }

    pub fn execute_effects(&mut self) {
        self.execute_effects_timed(|_| {});
    }

    pub(super) fn execute_effects_timed(&mut self, mut sync_clock: impl FnMut(&mut Self)) {
        loop {
            let effects = self.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    Effect::RunCommand { line, echo } => {
                        self.pending_echo = Some(echo);
                        let result = self.exec().execute(&line);
                        sync_clock(self);
                        self.finish_command(result);
                    }
                    Effect::Copy(text) => self.copied.push(text),
                    Effect::Quit => self.quit_requested = true,
                    Effect::Bell => self.bells += 1,
                }
            }
        }
    }

    pub fn execute_effects_with(
        &mut self,
        execute: &mut dyn FnMut(&str) -> CommandResult,
    ) {
        loop {
            let effects = self.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    Effect::RunCommand { line, echo } => {
                        self.pending_echo = Some(echo);
                        let result = execute(&line);
                        self.finish_command(result);
                    }
                    Effect::Copy(text) => self.copied.push(text),
                    Effect::Quit => self.quit_requested = true,
                    Effect::Bell => self.bells += 1,
                }
            }
        }
    }

    // ------------------------------------------------------------- prompt io

    fn submit(&mut self) {
        let raw = self.prompt.value().trim().to_string();
        let before = self.prompt.selection();
        self.prompt.set("");
        self.sync_prompt_scroll(before);
        // Bare Enter repeats the last command, as gdb does.
        let command = if raw.is_empty() { self.last_command.clone() } else { raw.clone() };
        if !raw.is_empty() {
            self.history.push(raw);
            self.history_pos = self.history.len();
        }
        self.run_command(&command, true);
    }

    fn recall(&mut self, text: &str) {
        let before = self.prompt.selection();
        self.prompt.set(text);
        self.sync_prompt_scroll(before);
    }

    /// The prompt's text width: the Input's content region.
    fn prompt_width(&self) -> usize {
        (self.prompt_rect().width as usize).saturating_sub(6)
    }

    /// `_watch_selection` scrolls to the cursor when the selection moved; the scroll
    /// is otherwise only kept within the value.
    fn sync_prompt_scroll(&mut self, before: (usize, usize)) {
        let width = self.prompt_width();
        if self.prompt.selection() != before {
            // `_watch_selection` also clears the screen's text selection.
            self.selections.clear();
            self.prompt.scroll_to_cursor(width);
        } else {
            self.prompt.clamp_scroll(width);
        }
    }

    fn history_previous(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history_pos = self.history_pos.saturating_sub(1);
        let text = self.history[self.history_pos].clone();
        self.recall(&text);
    }

    fn history_next(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history_pos = (self.history_pos + 1).min(self.history.len());
        let text = if self.history_pos >= self.history.len() {
            String::new()
        } else {
            self.history[self.history_pos].clone()
        };
        self.recall(&text);
    }

    // -------------------------------------------------------------- commands

    /// `run_command`: the busy guard, `_last_command`, the running status bar.
    pub fn run_command(&mut self, command: &str, echo: bool) {
        if self.busy {
            self.effects.push(Effect::Bell);
            return;
        }
        if command.trim().is_empty() {
            return;
        }
        self.busy = true;
        self.last_command = command.to_string();
        self.status_running = true;
        self.pending_echo = Some(echo);
        self.effects.push(Effect::RunCommand {
            line: command.to_string(),
            echo,
        });
    }

    fn dispatch_next_startup(&mut self) {
        if let Some(line) = self.pending_startup.pop_front() {
            if !self.busy {
                self.run_command(&line, true);
            }
        }
    }

    /// `_on_command_done`: echo, output, error, quit, startup dispatch or refresh.
    pub fn finish_command(&mut self, result: CommandResult) {
        self.busy = false;
        let echo = self.pending_echo.take();
        if let Some(_echo) = echo.filter(|echo| *echo) {
            let line = format!("[bold green](chasm)[/bold green] {}", escape_markup(&self.last_command));
            self.write_log(&line);
        }
        for line in &result.lines {
            self.write_log(line);
        }
        if let Some(notice) = result.notice {
            self.notify(notice, "", "information", 5);
        }
        if let Some(error) = result.error {
            let line = format!("[bold red]error:[/bold red] {}", escape_markup(&error));
            self.write_log(&line);
        }
        if result.quit {
            self.quit_requested = true;
            return;
        }
        if !self.pending_startup.is_empty() {
            self.dispatch_next_startup();
            return;
        }
        self.refresh_panes();
    }

    // ---------------------------------------------------------------- panes

    pub fn refresh_panes(&mut self) {
        if self.worker.is_some() {
            // The command in flight owns the session; its `CommandDone` refreshes the
            // panes (Textual queues the gather behind it on the same VM thread).
            return;
        }
        self.status_running = false;
        {
            let executor = self.exec();
            let (frame, file_id, finished) = (executor.snapshot().cloned(), executor.file_id(), executor.finished());
            drop(executor);
            self.frame = frame;
            self.file_id = file_id;
            self.finished = finished;
        }
        let Some(frame) = self.frame.clone() else {
            return;
        };
        if self.finished {
            return;
        }
        let gathered = self.exec().gather(&frame);
        self.apply_pane_data(&frame, gathered);
    }

    fn apply_pane_data(&mut self, frame: &FrameView, gathered: GatheredPaneData) {
        let regions = self.regions();
        let source_text = frame
            .source_key
            .as_deref()
            .and_then(|key| self.exec().source_text(key));
        let breakpoints: BTreeSet<usize> = self
            .exec()
            .breakpoints()
            .into_iter()
            .filter(|bp| bp.file_id == self.file_id && bp.line > 0)
            .map(|bp| bp.line)
            .collect();
        let gas_by_line: BTreeMap<usize, u64> = self
            .exec()
            .gas_by_line()
            .into_iter()
            .filter(|((file_id, _), _)| *file_id == self.file_id)
            .map(|((_, line), spent)| (line, spent))
            .collect();

        let show_lowlevel = self.show_lowlevel;
        let prelayout = self.prelayout;
        // Before the first layout every pane is 0x0, so its content is rendered at the
        // clamped `inner_width` of 12; the viewport itself lays out at the real size.
        let maximized = self.maximized;
        let metrics = |id: PaneId| {
            let mut geom = pane_metrics(id, regions.rect(id), show_lowlevel);
            // A pane hidden behind a maximized widget is 0x0, so it renders at the same
            // clamped width as before the first layout.
            if prelayout || maximized {
                geom.inner_width = 12;
            }
            geom
        };

        // source
        let id = PaneId::Source;
        let geom = metrics(id);
        let content = panes::render_source(
            Some(frame),
            source_text.as_deref(),
            &breakpoints,
            &gas_by_line,
            geom.inner_width,
        );
        let has_source = frame.has_source() && source_text.is_some();
        let anchor = if has_source && frame.line > 0 {
            Some(frame.line - 1)
        } else {
            None
        };
        self.set_pane(id, geom, content, if has_source { anchor } else { None }, !has_source);

        // call stack
        let id = PaneId::Callstack;
        let geom = metrics(id);
        let content = panes::render_call_stack(Some(frame), gathered.selected, geom.inner_width);
        let empty = frame.backtrace.is_empty();
        self.set_pane(id, geom, content, if empty { None } else { Some(0) }, empty);

        // variables
        let id = PaneId::Variables;
        let geom = metrics(id);
        let content = panes::render_variables(
            Some(frame),
            &gathered.state_vars,
            &gathered.args,
            &gathered.displays,
            &gathered.locals,
            geom.inner_width,
        );
        let empty = gathered.state_vars.is_empty()
            && gathered.args.is_empty()
            && gathered.displays.is_empty()
            && gathered.locals.is_empty();
        self.set_pane(id, geom, content, if empty { None } else { Some(0) }, empty);

        // storage
        let id = PaneId::Storage;
        let geom = metrics(id);
        let content = panes::render_storage(
            Some(frame),
            &gathered.storage,
            crate::ui::layout::pending_storage_slot(frame),
            geom.inner_width,
        );
        let empty = gathered.storage.is_empty();
        self.set_pane(id, geom, content, if empty { None } else { Some(0) }, empty);

        // disassembly
        let id = PaneId::Disasm;
        let geom = metrics(id);
        let content = panes::render_disassembly(&gathered.disassembly, Some(frame), geom.inner_width);
        let current_row = gathered.disassembly.iter().position(|row| row.current);
        let empty = gathered.disassembly.is_empty();
        self.set_pane(
            id,
            geom,
            content,
            if empty { None } else { current_row },
            empty,
        );

        // stack
        let id = PaneId::Stack;
        let geom = metrics(id);
        let content = panes::render_stack_values(Some(frame), 0, geom.inner_width);
        let empty = frame.stack.is_empty();
        self.set_pane(id, geom, content, if empty { None } else { Some(0) }, empty);

        // memory
        let id = PaneId::Memory;
        let geom = metrics(id);
        let content = panes::render_memory(Some(frame), geom.inner_width);
        let empty = frame.memory.is_empty();
        self.set_pane(id, geom, content, if empty { None } else { Some(0) }, empty);

        // log has its own write path; only its geometry changes here.
        let geom = metrics(PaneId::Log);
        self.update_log_metrics(geom);
    }

    fn set_pane(
        &mut self,
        id: PaneId,
        geom: PaneGeometry,
        content: TextContent,
        anchor: Option<usize>,
        cleared: bool,
    ) {
        let index = pane_index(id);
        let hidden = geom.rect.width == 0 || geom.rect.height == 0;
        let lines = content.split_lines();
        let body_width = lines.iter().map(TextContent::cell_length).max().unwrap_or(0);
        let mut pane = std::mem::take(&mut self.panes[index]);
        if self.maximized && !hidden {
            // Behind a maximized widget the body still updates; its layout (and so the
            // virtual size) waits for the view to be restored.
            pane.lines = lines;
            pane.body_width = body_width;
            pane.body_height = pane.lines.len();
        } else if !hidden {
            // A display:none pane keeps the last laid-out body and virtual size in
            // Textual; only its anchor/scroll state moves while it is hidden.
            pane.lines = lines;
            pane.body_width = body_width;
            pane.body_height = pane.lines.len();
            pane.virtual_height = pane.body_height.max(geom.content_height);
            pane.virtual_width = pane.body_width.max(
                geom.content_width
                    .saturating_sub(usize::from(pane.virtual_height > geom.content_height)),
            );
        }
        if !self.maximized {
            pane.visible_rows = geom.visible_rows;
        }
        if cleared {
            pane.anchor_line = None;
            pane.user_scrolled = false;
            if !hidden {
                pane.scroll_y = 0.0;
                pane.scroll_x = 0.0;
            }
            pane.update_marker(pane_spec(id).anchor_hint);
        } else {
            pane.anchor_line = anchor;
            let follows = pane_spec(id).follows_pc;
            if anchor.is_none() || (pane.user_scrolled && !follows) {
                pane.update_marker(pane_spec(id).anchor_hint);
            } else if self.prelayout {
                let old = pane.scroll_y;
                pane.user_scrolled = false;
                pane.scroll_y = anchor.unwrap_or(0).min(pane.max_scroll_y()) as f32;
                if pane.scroll_y as i64 != old as i64 {
                    pane.user_scrolled = pane.scroll_y as usize != pane.anchor_target();
                }
                pane.sync_scrollbar_position(old);
                pane.update_marker(pane_spec(id).anchor_hint);
            } else {
                pane.scroll_to_anchor(pane_spec(id).anchor_hint);
            }
        }
        // A scroll offset can outlive the content that allowed it.
        let old_scroll = pane.scroll_y;
        pane.scroll_y = pane.scroll_y.min(pane.max_scroll_y() as f32);
        pane.sync_scrollbar_position(old_scroll);
        self.panes[index] = pane;
    }

    fn update_log_metrics(&mut self, geom: PaneGeometry) {
        let index = pane_index(PaneId::Log);
        let body_width = self
            .log_lines
            .iter()
            .map(TextContent::cell_length)
            .max()
            .unwrap_or(0);
        let maximized = self.maximized;
        let pane = &mut self.panes[index];
        let anchor = self.log_lines.len().saturating_sub(1);
        pane.lines = Vec::new();
        // While another widget is maximized the log keeps its last layout.
        if maximized {
            pane.body_width = body_width;
            pane.body_height = self.log_lines.len();
        } else {
            pane.visible_rows = geom.visible_rows;
            pane.body_width = body_width;
            pane.body_height = self.log_lines.len();
            pane.virtual_height = pane.body_height.max(geom.content_height);
            pane.virtual_width = pane.body_width.max(
                geom.content_width
                    .saturating_sub(usize::from(pane.virtual_height > geom.content_height)),
            );
        }
        pane.anchor_line = if self.log_lines.is_empty() { None } else { Some(anchor) };
        let old_scroll = pane.scroll_y;
        pane.scroll_y = pane.scroll_y.min(pane.max_scroll_y() as f32);
        pane.sync_scrollbar_position(old_scroll);
    }

    // ------------------------------------------------------------------ log

    fn write_log(&mut self, markup: &str) {
        let parsed = panes::render_log(&[markup]);
        let mut lines = parsed.split_lines();
        self.log_lines.append(&mut lines);
        if self.log_lines.len() > MAX_LOG_LINES {
            let remove = self.log_lines.len() - MAX_LOG_LINES;
            self.log_lines.drain(..remove);
        }
        let index = pane_index(PaneId::Log);
        let geom = pane_metrics(PaneId::Log, self.pane_region(PaneId::Log), self.show_lowlevel);
        let body_width = self
            .log_lines
            .iter()
            .map(TextContent::cell_length)
            .max()
            .unwrap_or(0);
        let hidden = geom.rect.width == 0 || geom.rect.height == 0;
        let maximized = self.maximized;
        let pane = &mut self.panes[index];
        if !maximized {
            pane.visible_rows = geom.visible_rows;
        }
        // A hidden log keeps its last laid-out size, as a hidden pane does; behind a
        // maximized widget the body itself still grows.
        if maximized {
            pane.body_width = body_width;
            pane.body_height = self.log_lines.len();
        }
        if !hidden {
            pane.body_width = body_width;
            pane.body_height = self.log_lines.len();
            pane.virtual_height = pane.body_height.max(geom.content_height);
            pane.virtual_width = pane.body_width.max(
                geom.content_width
                    .saturating_sub(usize::from(pane.virtual_height > geom.content_height)),
            );
        }
        pane.anchor_line = Some(self.log_lines.len().saturating_sub(1));
        if pane.user_scrolled {
            pane.update_marker(pane_spec(PaneId::Log).anchor_hint);
        } else {
            pane.user_scrolled = false;
            let old_scroll = pane.scroll_y;
            pane.scroll_y = pane.max_scroll_y() as f32;
            pane.sync_scrollbar_position(old_scroll);
            pane.update_marker(pane_spec(PaneId::Log).anchor_hint);
        }
    }

    pub fn clear_log(&mut self) {
        self.log_lines.clear();
        let geom = pane_metrics(PaneId::Log, self.pane_region(PaneId::Log), self.show_lowlevel);
        let index = pane_index(PaneId::Log);
        let pane = &mut self.panes[index];
        pane.anchor_line = None;
        pane.user_scrolled = false;
        pane.scroll_y = 0.0;
        pane.scroll_x = 0.0;
        pane.lines = Vec::new();
        pane.visible_rows = geom.visible_rows;
        pane.body_width = 0;
        pane.body_height = 0;
        pane.virtual_height = geom.content_height;
        pane.virtual_width = geom.content_width;
        pane.update_marker(pane_spec(PaneId::Log).anchor_hint);
    }

    // ------------------------------------------------------------- lowlevel

    fn toggle_lowlevel(&mut self) {
        self.show_lowlevel = !self.show_lowlevel;
        self.refresh_panes();
        let text = if self.show_lowlevel {
            "[dim]low-level panes shown[/dim]"
        } else {
            "[dim]low-level panes hidden[/dim]"
        };
        self.write_log(text);
    }

    fn toggle_breakpoint(&mut self) {
        // The running command owns the executor lock. Match run_command's busy guard
        // before consulting breakpoints so F9 never blocks the terminal event loop.
        if self.busy {
            self.effects.push(Effect::Bell);
            return;
        }
        let Some(frame) = self.frame.clone() else {
            self.effects.push(Effect::Bell);
            return;
        };
        if !frame.has_source() {
            self.effects.push(Effect::Bell);
            return;
        }
        let line = frame.line;
        let existing = self
            .exec()
            .breakpoints()
            .into_iter()
            .find(|bp| bp.file_id == self.file_id && bp.line == line);
        let command = match existing {
            Some(bp) => format!("delete {}", bp.number),
            None => format!("break {}:{}", frame.source_key.as_deref().unwrap_or(""), line),
        };
        self.run_command(&command, true);
    }

    // --------------------------------------------------------------- layout

    /// Widget rectangles for the current size; hidden low-level panes have zero rects.
    /// Where the prompt is drawn: its layout slot, or centred alone when maximized.
    pub fn prompt_rect(&self) -> Rect {
        let prompt = self.regions().prompt;
        if !self.maximized {
            return prompt;
        }
        let height = prompt.height.min(self.height as u32);
        // The docked help panel takes its columns from the maximized view too.
        let width = (self.width as u32).saturating_sub(self.keys_panel_width());
        Rect { x: 0, y: (self.height as u32).saturating_sub(height) / 2, width, height }
    }

    pub fn regions(&self) -> Regions {
        let layout_width = (self.width as u32).saturating_sub(self.keys_panel_width());
        let mut regions = resolve_layout(&LayoutSpec::default(), layout_width, self.height as u32);
        if !self.show_lowlevel {
            let zero = Rect { x: 0, y: 0, width: 0, height: 0 };
            regions.lowlevel = zero;
            regions.disasm = zero;
            regions.stack = zero;
            regions.memory = zero;
            regions.source = Rect {
                x: regions.left.x,
                y: regions.main.y,
                width: regions.left.width,
                height: regions.main.height,
            };
        }
        regions
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
        // The Input keeps its scroll, clamped to the new window.
        let prompt_width = self.prompt_width();
        self.prompt.clamp_scroll(prompt_width);
        self.clamp_keys_scroll();
        // Hidden panes are not laid out until the view is restored.
        if !self.maximized {
            self.relayout_panes();
        }
    }

    /// Lay the panes out again after the usable width changed, as a resize does.
    fn relayout_after_resize(&mut self) {
        let (width, height) = (self.width, self.height);
        self.resize(width, height);
    }

    /// Fit every pane's viewport to the current regions.
    fn relayout_panes(&mut self) {
        let regions = self.regions();
        for id in PANE_ORDER {
            let geom = pane_metrics(id, regions.rect(id), self.show_lowlevel);
            let pane = &mut self.panes[pane_index(id)];
            let old_scroll = pane.scroll_y;
            pane.visible_rows = geom.visible_rows;
            // The body keeps its laid-out size (content is not re-rendered on a resize),
            // but virtual_size follows the new viewport.
            pane.virtual_height = pane.body_height.max(geom.content_height);
            pane.virtual_width = pane.body_width.max(
                geom.content_width
                    .saturating_sub(usize::from(pane.virtual_height > geom.content_height)),
            );
            pane.scroll_y = pane.scroll_y.min(pane.max_scroll_y() as f32);
            pane.sync_scrollbar_position(old_scroll);
            // `watch_scroll_y` counts any move it did not make itself as the user's; the
            // log's target is its bottom (`CommandLog.anchor_target`).
            if pane.scroll_y as i64 != old_scroll as i64 {
                let target = if id == PaneId::Log { pane.max_scroll_y() } else { pane.anchor_target() };
                pane.user_scrolled = pane.scroll_y as usize != target;
            }
        }
    }

    /// The Input's `cursor_screen_offset` for the current prompt layout.
    pub fn prompt_screen_cursor(&self) -> (u16, u16) {
        let rect = self.prompt_rect();
        let content_x = rect.x + 3;
        let offset = self.prompt.cursor_offset().saturating_sub(self.prompt.scroll_x);
        (
            (content_x + offset as u32).min(u16::MAX as u32) as u16,
            (rect.y + 1) as u16,
        )
    }

    pub fn selected_text(&self) -> Option<String> {
        // `app.screen.get_selected_text()` asks the active screen; the palette has none,
        // though the selection beneath it is kept and still drawn.
        if self.selections.is_empty() || self.palette.is_some() {
            return None;
        }
        let mut pieces = String::new();
        for (index, selection) in &self.selections {
            let text = if PANE_ORDER[*index] == PaneId::Log {
                self.log_lines.iter().map(TextContent::plain).collect::<Vec<_>>().join("\n")
            } else { self.panes[*index].text() };
            pieces.push_str(&selection.extract(&text));
            pieces.push('\n');
        }
        let text = pieces.trim_end_matches('\n').to_string();
        if text.is_empty() { None } else { Some(text) }
    }

    // ----------------------------------------------------------- key routing

    pub fn handle_key(&mut self, event: KeyEvent) {
        if self.palette.is_some() {
            if self.handle_palette_key(event) {
                return;
            }
        }
        // Global bindings first: Textual gives the app's priority bindings the first
        // look, and the F-keys are not consumed by the Input.
        match event.code {
            KeyCode::F(1) => {
                self.run_command("help", true);
                return;
            }
            KeyCode::F(2) => {
                self.toggle_lowlevel();
                return;
            }
            KeyCode::F(5) => {
                self.run_command("continue", true);
                return;
            }
            KeyCode::F(6) => {
                self.run_command("finish", true);
                return;
            }
            KeyCode::F(7) => {
                self.run_command("step", true);
                return;
            }
            KeyCode::F(8) => {
                self.run_command("next", true);
                return;
            }
            KeyCode::F(9) => {
                self.toggle_breakpoint();
                return;
            }
            KeyCode::F(10) => {
                self.run_command("stepi", true);
                return;
            }
            KeyCode::F(11) => {
                self.run_command("nexti", true);
                return;
            }
            _ => {}
        }
        if event.ctrl {
            match event.code {
                KeyCode::Char('c') => {
                    self.copy_or_quit();
                    return;
                }
                KeyCode::Char('q') => {
                    self.quit_requested = true;
                    self.effects.push(Effect::Quit);
                    return;
                }
                KeyCode::Char('l') => {
                    self.clear_log();
                    return;
                }
                _ => {}
            }
        }
        if event.super_key {
            match event.code {
                KeyCode::Char('c') => {
                    self.copy_selection();
                    return;
                }
                KeyCode::Char('p') => {
                    self.open_palette();
                    return;
                }
                KeyCode::Char('l') => {
                    self.clear_log();
                    return;
                }
                KeyCode::Char('q') => {
                    self.quit_requested = true;
                    self.effects.push(Effect::Quit);
                    return;
                }
                _ => {}
            }
        }
        if event.code == KeyCode::Escape && self.maximized {
            self.set_maximized(false);
            return;
        }
        if event.code == KeyCode::Escape {
            // Chasm binds `escape` to an action that does not exist, so Textual's
            // Screen clears the selection and nothing else moves; focus is already
            // on the prompt because panes cannot take it.
            self.selections.clear();
            return;
        }
        match event.code {
            KeyCode::Enter => {
                self.submit();
                return;
            }
            KeyCode::Up => {
                self.history_previous();
                return;
            }
            KeyCode::Down => {
                self.history_next();
                return;
            }
            _ => {}
        }
        // Everything else reaches the Input.
        self.handle_prompt_key(event);
    }

    fn handle_palette_key(&mut self, event: KeyEvent) -> bool {
        let (width, height) = (self.width, self.height);
        let Some(palette) = self.palette.as_mut() else { return false };
        if event.ctrl && event.code == KeyCode::Char('q') {
            self.quit_requested = true;
            self.effects.push(Effect::Quit);
        } else if event.code == KeyCode::Escape {
            self.palette = None;
            self.focus = Focus::Prompt;
        } else if event.code == KeyCode::Enter {
            if let Some(i) = palette.highlighted {
                let command = palette.options[i].text;
                let palette_kind = palette.kind;
                self.palette = None;
                self.focus = Focus::Prompt;
                if command == "Quit" {
                    self.quit_requested = true;
                    self.effects.push(Effect::Quit);
                } else if command == "Maximize" || command == "Minimize" {
                    self.set_maximized(command == "Maximize");
                } else if command == "Keys" {
                    self.toggle_keys_panel();
                } else if command == "Theme" {
                    // `search_themes`: a second palette listing the themes.
                    self.palette = Some(PaletteState::themes());
                    self.focus = Focus::PaletteInput;
                } else if command == "Screenshot" {
                    self.deliver_screenshot();
                } else if palette_kind == PaletteKind::Themes {
                    self.theme = crate::ui::theme::theme_colors(command);
                } else {
                    self.notify(format!("{command} is not available in the native frontend"), "Command palette", "warning", 3);
                }
            }
        } else {
            let layout = palette.list_layout(width, height);
            palette.key(event, &layout);
        }
        true
    }

    fn handle_prompt_key(&mut self, event: KeyEvent) {
        let before = self.prompt.selection();
        if event.code == KeyCode::Tab && !event.ctrl && !event.shift && !event.alt && !event.super_key {
            self.complete_prompt();
        } else {
            self.prompt_key(event);
        }
        self.sync_prompt_scroll(before);
    }

    /// Complete the command or `info` topic at the cursor without executing it. Only
    /// registered names are offered; completion never needs to lock the running session.
    fn complete_prompt(&mut self) {
        let (a, b) = self.prompt.selection();
        let (low, high) = (a.min(b), a.max(b));
        let chars = &self.prompt.value;
        let start = if low != high {
            low
        } else {
            chars[..low].iter().rposition(|ch| ch.is_whitespace()).map_or(0, |index| index + 1)
        };
        let prefix: String = chars[start..high].iter().collect();
        let before: String = chars[..start].iter().collect();
        let words: Vec<&str> = before.split_whitespace().collect();
        let names = match words.as_slice() {
            [] => crate::commands::processor::verb_names(),
            ["info" | "i"] => crate::commands::info::INFO_TOPICS.to_vec(),
            _ => Vec::new(),
        };
        let mut matches: Vec<&str> = names.into_iter().filter(|name| name.starts_with(&prefix)).collect();
        matches.sort_unstable();
        matches.dedup();
        // A complete alias can also prefix its full name (`cont` / `continue`).
        // Prefer longer completions so Tab can expand it, without changing Enter.
        if matches.iter().any(|name| name.len() > prefix.len()) {
            matches.retain(|name| name.len() > prefix.len());
        }
        if matches.is_empty() {
            self.effects.push(Effect::Bell);
            return;
        }
        // Names are ASCII, but count characters rather than bytes for Prompt::replace.
        let common: String = matches[0].chars().enumerate().take_while(|(index, ch)| {
            matches.iter().all(|name| name.chars().nth(*index) == Some(*ch))
        }).map(|(_, ch)| ch).collect();
        // If the text to the right is already part of the candidate, replace the whole
        // token so completing `con|tinue` does not duplicate `tinue`.
        let token_end = if low == high {
            chars[high..].iter().position(|ch| ch.is_whitespace()).map_or(chars.len(), |offset| high + offset)
        } else {
            high
        };
        let whole: String = chars[start..token_end].iter().collect();
        let already_present = whole.starts_with(&common) && matches.iter().any(|name| name.starts_with(&whole));
        let end = if common.starts_with(&whole) { token_end } else { high };
        let replacement: Vec<char> = if already_present { prefix.chars().collect() } else { common.chars().collect() };
        self.prompt.replace(&replacement, start as isize, end as isize);
        if matches.len() > 1 {
            // Keep the input visible and do not put suggestions into command history.
            let shown = matches.iter().take(12).copied().collect::<Vec<_>>().join("  ");
            let suffix = if matches.len() > 12 { format!("  … (+{})", matches.len() - 12) } else { String::new() };
            self.notify(format!("{shown}{suffix}"), "Completions", "information", 5);
        }
    }

    /// The Input's bindings, then printable characters.
    fn prompt_key(&mut self, event: KeyEvent) {
        let select = event.shift;
        if event.super_key {
            if event.code == KeyCode::Backspace {
                self.prompt.delete_left_all();
            }
            return;
        }
        if event.alt {
            if event.code == KeyCode::Backspace {
                self.prompt.delete_word_right();
            }
            return;
        }
        if event.ctrl {
            match event.code {
                KeyCode::Char('a') if select => self.prompt.select_all(),
                KeyCode::Char('a') => self.prompt.home(false),
                KeyCode::Char('e') => self.prompt.end(false),
                KeyCode::Char('u') => self.prompt.delete_left_all(),
                KeyCode::Char('k') => self.prompt.delete_right_all(),
                KeyCode::Char('w') => self.prompt.delete_word_left(),
                KeyCode::Char('d') => self.prompt.delete_right(),
                KeyCode::Char('x') => {
                    // `action_cut`: through Chasm's clipboard, then delete.
                    self.effects.push(Effect::Copy(self.prompt.selected_text()));
                    self.prompt.delete_selection();
                }
                KeyCode::Char('v') => {
                    let text = self.local_clipboard.clone();
                    self.prompt.paste(&text);
                }
                KeyCode::Backspace => self.prompt.delete_word_right(),
                KeyCode::Left => self.prompt.word_left(select),
                KeyCode::Right => self.prompt.word_right(select),
                _ => {}
            }
            return;
        }
        match event.code {
            KeyCode::Char(ch) if !ch.is_control() => self.prompt.insert(ch),
            KeyCode::Backspace => self.prompt.delete_left(),
            KeyCode::Delete => self.prompt.delete_right(),
            KeyCode::Left => self.prompt.cursor_left(select),
            KeyCode::Right => self.prompt.cursor_right(select),
            KeyCode::Home => self.prompt.home(select),
            KeyCode::End => self.prompt.end(select),
            _ => {}
        }
    }

    /// A bracketed paste: the first line, over the selection (`_on_paste`).
    pub fn paste(&mut self, text: &str) {
        if self.palette.is_some() {
            return;
        }
        let before = self.prompt.selection();
        if let Some(line) = text.lines().next() {
            self.prompt.paste(line);
        }
        self.sync_prompt_scroll(before);
    }

    // ------------------------------------------------------------- palette

    /// `screen.action_maximize` / `action_minimize` on the focused prompt.
    fn set_maximized(&mut self, maximized: bool) {
        self.maximized = maximized;
        let width = self.prompt_width();
        self.prompt.clamp_scroll(width);
        for pane in &mut self.panes {
            pane.maximized_away = maximized;
        }
        if !maximized {
            self.relayout_panes();
        }
    }

    fn open_palette(&mut self) {
        if self.palette.is_some() {
            return;
        }
        self.palette = Some(PaletteState::new(self.maximized, self.keys_panel));
        self.focus = Focus::PaletteInput;
    }

    pub fn palette_open(&self) -> bool {
        self.palette.is_some()
    }

    // -------------------------------------------------------------- mouse

    pub fn mouse_down(&mut self, x: u16, y: u16) {
        // The modal palette screen keeps the mouse off the panes beneath it.
        if self.scrollbar_down(x, y) || self.palette.is_some() { return; }
        // Textual retains the previous selection until the pointer moves or the click
        // is released; a mouse down alone does not replace it.
        self.drag_anchor = self.content_offset_at(x, y);
        self.drag_pointer = Some((x, y));
    }

    /// Mouse movement updates the highlight without copying it yet.
    pub fn mouse_move(&mut self, x: u16, y: u16) {
        self.mouse_move_delta(x, y, 0);
    }

    /// A move with the terminal's vertical delta; Textual only starts auto-scrolling a
    /// selection on a move that went up or down.
    pub fn mouse_move_delta(&mut self, x: u16, y: u16, delta_y: i32) {
        if self.scrollbar_move(x, y) || self.palette.is_some() { return; }
        self.update_drag(x, y);
        self.check_auto_scroll(x, y, delta_y);
    }

    pub fn mouse_up(&mut self, x: u16, y: u16) {
        // `_selecting` ends with every release, which stops the timer.
        self.auto_scroll = None;
        if self.scrollbar_up(x, y) || self.palette.is_some() { return; }
        if self.drag_pointer.is_none() {
            // The press went to another screen (the palette): nothing clears, but
            // Screen still posts TextSelected for whatever is selected.
            self.copy_selection();
            return;
        }
        if self.drag_anchor.is_none() || self.drag_pointer == Some((x, y)) {
            self.selections.clear();
            self.drag_anchor = None;
            self.drag_pointer = None;
            return;
        }
        self.update_drag(x, y);
        self.drag_anchor = None;
        self.drag_pointer = None;
        // Textual copies on selection release, including a release outside the body.
        self.copy_selection();
    }

    fn update_drag(&mut self, x: u16, y: u16) {
        let Some((pane, start_line, start_char)) = self.drag_anchor else {
            return;
        };
        let Some((end_pane, end_line, end_char)) = self.content_offset_at(x, y) else {
            return;
        };
        if pane == end_pane {
            // `content_offsets` sorts the endpoints before adding one to the end.
            let (start, end) = if (start_line, start_char) <= (end_line, end_char) {
                ((start_line, start_char), (end_line, end_char + 1))
            } else {
                ((end_line, end_char), (start_line, start_char + 1))
            };
            self.selections = vec![(pane, Selection::from_offsets(start, end))];
        } else {
            let pointer = self.drag_pointer.unwrap_or((x, y));
            let (first, last, first_content, last_content) = if (pointer.1, pointer.0) <= (y, x) {
                (pointer, (x, y), (pane, start_line, start_char), (end_pane, end_line, end_char))
            } else {
                ((x, y), pointer, (end_pane, end_line, end_char), (pane, start_line, start_char))
            };
            // `Shape.selection_bounds`: top row from the start to the right edge,
            // full-width middle rows, bottom row from the left edge to the end.
            let regions = self.regions();
            let group = |index: usize| if index <= pane_index(PaneId::Memory) { 0 } else if index <= pane_index(PaneId::Storage) { 1 } else { 2 };
            let common = if group(pane) == group(end_pane) {
                match group(pane) { 0 => regions.left, 1 => regions.right, _ => regions.log }
            } else if pane != pane_index(PaneId::Log) && end_pane != pane_index(PaneId::Log) {
                regions.main
            } else {
                Rect { x: 0, y: 0, width: self.width as u32, height: self.height as u32 }
            };
            let (sx, sy, ex, ey) = (first.0 as u32, first.1 as u32, last.0 as u32, last.1 as u32);
            let shapes = if sy == ey {
                vec![Rect { x: sx, y: sy, width: ex.saturating_sub(sx), height: 1 }]
            } else {
                vec![
                    Rect { x: sx, y: sy, width: (common.x + common.width).saturating_sub(sx), height: 1 },
                    Rect { x: common.x, y: sy + 1, width: common.width, height: ey.saturating_sub(sy + 1) },
                    Rect { x: common.x, y: ey, width: ex.saturating_sub(common.x), height: 1 },
                ]
            };
            let overlaps = |a: Rect, b: Rect| a.width > 0 && a.height > 0 && b.width > 0 && b.height > 0
                && a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
            let mut selections = Vec::new();
            for id in PANE_ORDER {
                let index = pane_index(id);
                let rect = self.pane_region(id);
                if !overlaps(rect, common) { continue; }
                let geom = pane_metrics(id, rect, self.show_lowlevel);
                let body = Rect { x: geom.content_x, y: geom.content_y, width: geom.content_width as u32, height: geom.content_height as u32 };
                if index == first_content.0 || index == last_content.0 || shapes.iter().any(|shape| overlaps(*shape, body)) {
                    let selection = if index == first_content.0 {
                        Selection { start: Some((first_content.1, first_content.2)), end: None }
                    } else if index == last_content.0 {
                        // `_apply_content_selections` uses an exclusive end here (unlike
                        // the single-widget case).
                        Selection { start: None, end: Some((last_content.1, last_content.2)) }
                    } else { Selection::ALL };
                    selections.push((index, selection));
                }
            }
            self.selections = selections;
        }
    }

    fn content_offset_at(&self, x: u16, y: u16) -> Option<(usize, usize, usize)> {
        let regions = self.regions();
        for id in PANE_ORDER.iter().rev() {
            let rect = regions.rect(*id);
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            let geom = pane_metrics(*id, rect, self.show_lowlevel);
            let pane = &self.panes[pane_index(*id)];
            let vscroll = pane.virtual_height > geom.content_height;
            let visible_width = geom.content_width.saturating_sub(usize::from(vscroll));
            if (x as u32) < geom.content_x
                || (x as u32) >= geom.content_x + visible_width as u32
                || (y as u32) < geom.content_y
                || (y as u32) >= geom.content_y + geom.content_height as u32
            {
                continue;
            }
            let line = (y as i32 - geom.content_y as i32 + pane.scroll_y.round() as i32).max(0)
                as usize;
            let character = (x as u32 - geom.content_x) as usize;
            let lines: &[TextContent] = if *id == PaneId::Log {
                &self.log_lines
            } else {
                &pane.lines
            };
            // Below the last line the offset lands in the empty rest of the widget, and
            // the selection runs to the end of the text above it.
            let below = line >= lines.len();
            let line = line.min(lines.len().saturating_sub(1));
            let length = lines.get(line).map(TextContent::len).unwrap_or(0);
            let character = if below { length } else { character.min(length) };
            return Some((pane_index(*id), line, character));
        }
        None
    }

    pub fn wheel(&mut self, x: u16, y: u16, down: bool) {
        if self.keys_panel_wheel(x, down) {
            return;
        }
        let regions = self.regions();
        for id in PANE_ORDER.iter().rev() {
            let rect = regions.rect(*id);
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            if (x as u32) < rect.x
                || (x as u32) >= rect.x + rect.width
                || (y as u32) < rect.y
                || (y as u32) >= rect.y + rect.height
            {
                continue;
            }
            let index = pane_index(*id);
            let max = self.panes[index].max_scroll_y() as f32;
            let pane = &mut self.panes[index];
            let new_scroll = if down {
                (pane.scroll_y + SCROLL_SENSITIVITY).min(max)
            } else {
                (pane.scroll_y - SCROLL_SENSITIVITY).max(0.0)
            };
            let changed = (pane.scroll_y as i64) != (new_scroll as i64);
            let old_scroll = pane.scroll_y;
            pane.scroll_y = new_scroll;
            pane.sync_scrollbar_position(old_scroll);
            if changed {
                pane.user_scrolled = new_scroll as i64 != pane.anchor_target() as i64;
            }
            pane.update_marker(pane_spec(*id).anchor_hint);
            return;
        }
    }

    // ---------------------------------------------------------------- copy

    fn copy_selection(&mut self) {
        if let Some(text) = self.selected_text() {
            self.effects.push(Effect::Copy(text));
        }
    }

    fn copy_or_quit(&mut self) {
        if let Some(text) = self.selected_text() {
            self.effects.push(Effect::Copy(text));
            return;
        }
        self.quit_requested = true;
        self.effects.push(Effect::Quit);
    }

    // ------------------------------------------------------------- accessors

    pub fn focused_name(&self) -> Option<String> {
        if self.palette.is_some() {
            Some("CommandInput".to_string())
        } else if self.prompt_focused {
            Some("prompt".to_string())
        } else {
            None
        }
    }

    pub fn screen_name(&self) -> &'static str {
        if self.palette.is_some() { "CommandPalette" } else { "Screen" }
    }

    pub fn pane(&self, id: PaneId) -> &PaneState {
        &self.panes[pane_index(id)]
    }

    /// A hidden (maximized-away) pane has an empty region.
    pub fn pane_region(&self, id: PaneId) -> Rect {
        if self.maximized {
            return Rect { x: 0, y: 0, width: 0, height: 0 };
        }
        self.regions().rect(id)
    }

    pub fn pane_geometry(&self, id: PaneId) -> PaneGeometry {
        pane_metrics(id, self.pane_region(id), self.show_lowlevel)
    }

    pub fn region_rects(&self) -> Regions {
        self.regions()
    }

}

/// Rich's `cell_len` for one character.
/// `escape_markup` from `tui/app.py`: brackets inside echoed text are escaped.
pub fn escape_markup(text: &str) -> String {
    text.replace('[', "\\[")
}

// ==================================================================
// geometry
// ==================================================================

/// One pane's resolved boxes for the current terminal size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneGeometry {
    pub rect: Rect,
    /// Content region width (`Pane.size.width`): border and padding removed.
    pub size_width: usize,
    /// Content region height (`Pane.size.height`).
    pub size_height: usize,
    /// The pane's content area (after border and padding).
    pub content_x: u32,
    pub content_y: u32,
    pub content_width: usize,
    pub content_height: usize,
    /// `Pane.inner_width`: the width the renderers are handed.
    pub inner_width: usize,
    /// `Pane.visible_rows`.
    pub visible_rows: usize,
}

/// Resolve one pane's boxes. A zero rect (a hidden row) keeps the Python clamps:
/// `inner_width` floors at 12 and `visible_rows` at 1.
pub fn pane_metrics(id: PaneId, rect: Rect, _show_lowlevel: bool) -> PaneGeometry {
    let log = id == PaneId::Log;
    let horizontal_gutter = if log { 2 } else { 4 };
    let size_width = rect.width.saturating_sub(horizontal_gutter) as usize;
    let content_height = if log {
        rect.height.saturating_sub(1) as usize
    } else {
        rect.height.saturating_sub(2) as usize
    };
    let inner_width = size_width.saturating_sub(4).max(12);
    PaneGeometry {
        rect,
        size_width,
        size_height: content_height,
        content_x: rect.x + if log { 1 } else { 2 },
        content_y: rect.y + 1,
        content_width: size_width,
        content_height,
        inner_width,
        visible_rows: content_height.max(1),
    }
}
