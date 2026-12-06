//! Cell, row, page and pane-region construction.
//!
//! Ported from `src/chasm_debugger/tui/layout.py`, with the row builders that live in
//! `panes.py`'s render methods. The Python code builds Textual `Content`; this module
//! builds [`TextContent`], the same plain text plus ordered spans, so a row can be
//! compared cell-for-cell before any terminal is involved.
//!
//! Wide cells are truncated here by hand, not by a table layout: in a `Table.grid` an
//! unwrappable ratio column reports a minimum width equal to its longest line, and Rich
//! then shrinks the fixed columns to make room, eating the breakpoint gutter and the
//! program counter. `_cell` ellipsises and pads instead, exactly as the Python does.
//!
//! The region resolver mirrors Textual's box model for the selectors in `chasm.tcss`:
//! percentages resolve against the parent's content size, `fr` units split the
//! integer remainder, `min-height`/`min-width` clamp *content* boxes, and every
//! rectangle is the difference of floored cumulative offsets. That flooring is what
//! makes 67/33 of 150 be 100/50 rather than 101/50.

use revm::primitives::U256;

use crate::ui::theme::{Style, C_DIM, C_FLOW, C_GAS, C_MEMORY_TEXT, C_MEMORY_ZERO, C_SOURCE, C_STACK, C_STORAGE};

// ==================================================================
// styled text
// ==================================================================

/// A style applied to a character range, exactly as `textual.content.Span`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub style: Style,
}

/// Plain text plus ordered spans over character offsets.
///
/// `cell_length` mirrors `Content._cell_length`: usually `None` (computed from the
/// characters), but `truncate` records the requested width even when a wide grapheme
/// left the visible text a cell short. `_cell` relies on that when it decides how much
/// padding to add.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextContent {
    chars: Vec<char>,
    spans: Vec<Span>,
    cell_length: Option<usize>,
}

pub use super::cells::character_width;

fn text_cell_length(chars: &[char]) -> usize {
    super::cells::cell_len(chars)
}

impl TextContent {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_plain(plain: &str) -> Self {
        Self {
            chars: plain.chars().collect(),
            spans: Vec::new(),
            cell_length: None,
        }
    }

    /// `Content.styled`: an empty string or empty style produces no span.
    pub fn styled(plain: &str, style: Style) -> Self {
        let mut content = Self::from_plain(plain);
        if !content.is_empty() && !style.is_empty() {
            content.spans.push(Span {
                start: 0,
                end: content.chars.len(),
                style,
            });
        }
        content
    }

    pub fn from_spans(plain: &str, spans: Vec<Span>) -> Self {
        Self {
            chars: plain.chars().collect(),
            spans,
            cell_length: None,
        }
    }

    pub fn plain(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// `Content.cell_length`.
    pub fn cell_length(&self) -> usize {
        self.cell_length.unwrap_or_else(|| text_cell_length(&self.chars))
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// `Content.stylize`: append a span, clamped to the text.
    pub fn stylize(&self, style: Style, start: usize, end: usize) -> Self {
        if style.is_empty() {
            return self.clone();
        }
        let length = self.chars.len();
        let end = end.min(length);
        if start >= length || end <= start {
            return self.clone();
        }
        let mut content = self.clone();
        content.spans.push(Span { start, end, style });
        // `Content.stylize` builds a fresh Content, so the cached cell length is dropped.
        content.cell_length = None;
        content
    }

    /// `Content.stylize_before`: prepend a span, as `from_rich_text` does for base styles.
    pub fn stylize_before(&self, style: Style) -> Self {
        if style.is_empty() || self.chars.is_empty() {
            return self.clone();
        }
        let mut content = self.clone();
        content.spans.insert(
            0,
            Span {
                start: 0,
                end: content.chars.len(),
                style,
            },
        );
        content.cell_length = None;
        content
    }

    /// `textual.content.Content.assemble`: concatenate parts, keeping zero-length spans.
    pub fn assemble(parts: &[(&str, Style)]) -> Self {
        let mut chars = Vec::new();
        let mut spans = Vec::new();
        for (text, style) in parts {
            let start = chars.len();
            chars.extend(text.chars());
            if !style.is_empty() {
                spans.push(Span {
                    start,
                    end: chars.len(),
                    style: style.clone(),
                });
            }
        }
        Self {
            chars,
            spans,
            cell_length: None,
        }
    }

    /// `Content("\n" | " ").join(items)`; an empty item is skipped but keeps its slot.
    pub fn join(separator: &TextContent, items: &[TextContent]) -> Self {
        let mut chars = Vec::new();
        let mut spans = Vec::new();
        let separator_text = separator.plain();
        for (index, item) in items.iter().enumerate() {
            if index > 0 && !separator_text.is_empty() {
                chars.extend(separator.chars.iter().copied());
            }
            if item.is_empty() {
                continue;
            }
            let offset = chars.len();
            chars.extend(item.chars.iter().copied());
            for span in &item.spans {
                if span.style.is_empty() {
                    continue;
                }
                spans.push(Span {
                    start: offset + span.start,
                    end: offset + span.end,
                    style: span.style.clone(),
                });
            }
        }
        Self {
            chars,
            spans,
            cell_length: None,
        }
    }

    /// `Content.append_text`: append styled text with no separator.
    pub fn append_text(&self, text: &str, style: Style) -> Self {
        let appended = TextContent::styled(text, style);
        Self::join(&TextContent::new(), &[self.clone(), appended])
    }

    /// `Content.truncate(width, ellipsis=True)`.
    pub fn truncate(&self, width: usize, ellipsis: bool) -> Self {
        let cell_size = self.cell_length();
        if cell_size <= width {
            return self.clone();
        }
        if width == 0 {
            return Self::default();
        }
        let chars = if ellipsis {
            let mut chars = super::cells::take_cells(&self.chars, width - 1);
            chars.push('…');
            chars
        } else {
            super::cells::take_cells(&self.chars, width)
        };
        let max_offset = chars.len();
        let spans = self
            .spans
            .iter()
            .filter(|span| span.start < max_offset)
            .map(|span| Span {
                start: span.start,
                end: span.end.min(max_offset),
                style: span.style.clone(),
            })
            .collect();
        Self {
            chars,
            spans,
            // Textual records the requested width, even when a wide grapheme was left
            // out of the visible prefix.
            cell_length: Some(width),
        }
    }

    pub fn pad_right(&self, count: usize) -> Self {
        if count == 0 {
            return self.clone();
        }
        let mut chars = self.chars.clone();
        chars.extend(std::iter::repeat_n(' ', count));
        Self {
            chars,
            spans: self.spans.clone(),
            cell_length: self.cell_length.map(|length| length + count),
        }
    }

    pub fn pad_left(&self, count: usize) -> Self {
        if count == 0 {
            return self.clone();
        }
        let mut chars: Vec<char> = std::iter::repeat_n(' ', count).collect();
        chars.extend(self.chars.iter().copied());
        let spans = self
            .spans
            .iter()
            .map(|span| Span {
                start: span.start + count,
                end: span.end + count,
                style: span.style.clone(),
            })
            .collect();
        Self {
            chars,
            spans,
            cell_length: self.cell_length.map(|length| length + count),
        }
    }

    /// `Content.split("\n")`: drop a single trailing blank line, as Textual does.
    pub fn split_lines(&self) -> Vec<Self> {
        if !self.chars.contains(&'\n') {
            return vec![self.clone()];
        }
        let mut lines: Vec<Vec<char>> = vec![Vec::new()];
        for &ch in &self.chars {
            if ch == '\n' {
                lines.push(Vec::new());
            } else if let Some(line) = lines.last_mut() {
                line.push(ch);
            }
        }
        let ends_with_newline = self.chars.last() == Some(&'\n');
        if ends_with_newline {
            lines.pop();
        }
        let mut ranges = Vec::with_capacity(lines.len());
        let mut start = 0usize;
        for chars in &lines {
            let end = start + chars.len();
            ranges.push((start, end, chars.clone()));
            start = end + 1;
        }
        ranges
            .into_iter()
            .map(|(line_start, line_end, chars)| {
                let mut spans = Vec::new();
                for span in &self.spans {
                    let new_start = span.start.saturating_sub(line_start).min(line_end - line_start);
                    let new_end = (span.end.saturating_sub(line_start)).min(line_end - line_start);
                    if new_end > new_start {
                        spans.push(Span {
                            start: new_start,
                            end: new_end,
                            style: span.style.clone(),
                        });
                    }
                }
                Self {
                    chars,
                    spans,
                    cell_length: None,
                }
            })
            .collect()
    }
}

/// `_fit`: truncate to `width` with an ellipsis, never below one cell.
pub fn fit(content: &TextContent, width: i64) -> TextContent {
    content.truncate(width.max(1) as usize, true)
}

/// `_fit_str`.
pub fn fit_str(value: &str, width: i64, style: Style) -> TextContent {
    fit(&TextContent::styled(value, style), width)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// `_cell` for a string value.
pub fn cell_text(value: &str, width: Option<i64>, style: Style, align: Align) -> TextContent {
    let content = TextContent::styled(value, style);
    cell_content(content, width, align)
}

/// `_cell` for an already-styled value.
pub fn cell_content(content: TextContent, width: Option<i64>, align: Align) -> TextContent {
    let Some(width) = width else { return content };
    let width = width.max(1) as usize;
    let content = if content.cell_length() > width {
        content.truncate(width, true)
    } else {
        content
    };
    let padding = width.saturating_sub(content.cell_length());
    if padding == 0 {
        content
    } else if align == Align::Right {
        content.pad_left(padding)
    } else {
        content.pad_right(padding)
    }
}

/// `_row`: columns joined by a single space.
pub fn row(cells: &[TextContent]) -> TextContent {
    TextContent::join(&TextContent::from_plain(" "), cells)
}

/// `_page`: rows joined by a newline.
pub fn page(lines: &[TextContent]) -> TextContent {
    TextContent::join(&TextContent::from_plain("\n"), lines)
}

// ==================================================================
// formatting helpers
// ==================================================================

/// `f"{value:,}"` for the gas columns.
pub fn format_commas(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `_hex_compact`: full hex when it fits, otherwise head..tail so magnitude stays readable.
///
/// Python formats the value with `f"0x{value:x}"`, which does not pad: `0x7`, not
/// `0x07`. Padding by byte changes both the text and where the head..tail cut lands.
pub fn hex_compact(value: U256, budget: usize) -> String {
    let text = format!("0x{value:x}");
    if text.chars().count() <= budget {
        return text;
    }
    let keep = (budget.saturating_sub(4) / 2).max(4);
    let characters: Vec<char> = text.chars().collect();
    let head: String = characters.iter().take(2 + keep).collect();
    let tail: String = characters.iter().rev().take(keep).rev().collect();
    format!("{head}..{tail}")
}

/// `_is_zero`: a word made only of zero digits and spaces.
pub fn is_zero(word: &str) -> bool {
    word.chars().all(|ch| ch == '0' || ch == ' ')
}

/// `memory_region`: Solidity's fixed memory layout, so a beginner can orient themselves.
pub fn memory_region(offset: usize) -> &'static str {
    if offset < 0x40 {
        "scratch"
    } else if offset < 0x60 {
        "free mem ptr"
    } else if offset < 0x80 {
        "zero slot"
    } else {
        ""
    }
}

// ==================================================================
// pane inputs
// ==================================================================

/// One stack word as the panes see it (`frames.StackEntry`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackEntry {
    pub index: usize,
    pub value: U256,
}

/// A named local's words on the stack (`locals.LocalValue` subset the panes use).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalView {
    pub name: String,
    pub kind: String,
    pub available: bool,
    /// Absolute position counted from the bottom of the stack.
    pub position: Option<usize>,
    pub words: usize,
}

/// One backtrace row (`frames.BacktraceRow`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktraceRow {
    pub index: i64,
    pub name: String,
    pub line: usize,
    pub pc: u64,
    pub kind: String,
    pub detail: String,
    pub source_key: Option<String>,
}

/// One decoded storage variable (`layout.storage_rows` output shape).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageRow {
    pub slot: U256,
    pub offset: i128,
    pub name: String,
    pub value: String,
}

/// One disassembly row (`session.inspect("disassembly")` output shape).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisassemblyRow {
    pub pc: u64,
    pub text: String,
    pub current: bool,
    pub jumpdest: bool,
}

/// A function signature as the status bar displays it (`frames.FunctionInfo` subset).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionView {
    pub contract: String,
    pub name: String,
    pub kind: String,
    pub parameters: Vec<String>,
}

impl FunctionView {
    pub fn display_name(&self) -> String {
        match self.kind.as_str() {
            "constructor" => format!("{}.constructor", self.contract),
            "fallback" | "receive" => format!("{}.{}", self.contract, self.kind),
            _ => format!("{}.{}", self.contract, self.name),
        }
    }

    pub fn signature(&self) -> String {
        format!("{}({})", self.display_name(), self.parameters.join(", "))
    }
}

/// The immutable picture of the VM the panes render, detached from any session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameView {
    pub mnemonic: String,
    pub stack: Vec<StackEntry>,
    pub memory: Vec<u8>,
    pub memory_size: usize,
    pub source_key: Option<String>,
    pub line: usize,
    pub contract_name: Option<String>,
    pub function: Option<FunctionView>,
    pub backtrace: Vec<BacktraceRow>,
    pub locals: Vec<LocalView>,
    pub static_gas: Option<u64>,
    pub gas_remaining: u64,
    pub gas_limit: u64,
    pub depth: u64,
    pub pc: u64,
    pub is_static: bool,
    pub stop_reason: String,
    pub annotation: String,
}

impl FrameView {
    pub fn has_source(&self) -> bool {
        self.line > 0 && self.source_key.is_some()
    }
}

/// `pending_storage_slot`: the slot the next SSTORE/SLOAD is about to touch.
pub fn pending_storage_slot(frame: &FrameView) -> Option<U256> {
    if frame.stack.is_empty() {
        return None;
    }
    if frame.mnemonic == "SSTORE" || frame.mnemonic == "SLOAD" {
        return Some(frame.stack[0].value);
    }
    None
}

/// Stack index (0 = top) -> (label, kind) for slots holding a named local.
///
/// `LocalValue.position` is absolute from the bottom of the stack; the stack pane
/// counts from the top. A local wider than one word labels each of its words so
/// neither looks like an anonymous temporary.
pub fn local_stack_labels(frame: &FrameView) -> Vec<Option<(String, String)>> {
    let depth = frame.stack.len();
    let mut labels: Vec<Option<(String, String)>> = vec![None; depth];
    for local in &frame.locals {
        let Some(position) = local.position else { continue };
        if local.name.is_empty() || !local.available {
            continue;
        }
        let words = local.words.max(1);
        for offset in 0..words {
            // Python's `0 <= depth - 1 - position`; at position == depth the index
            // would be -1, so the slot is simply absent.
            if position + offset >= depth {
                continue;
            }
            let index = depth - 1 - (position + offset);
            let suffix = if words == 1 {
                ""
            } else if offset == 0 {
                ".ptr"
            } else {
                ".len"
            };
            labels[index] = Some((format!("{}{suffix}", local.name), local.kind.clone()));
        }
    }
    labels
}

// ==================================================================
// rows
// ==================================================================

/// A source-pane row: gutter, line number, per-line gas and the highlighted code.
pub fn source_row(
    current: bool,
    breakpoint: bool,
    line_number: usize,
    spent: u64,
    code: TextContent,
    code_width: usize,
) -> TextContent {
    let red = Style::parse("bold red");
    let flow = Style::parse(&format!("bold {C_FLOW}"));
    let gutter = if breakpoint && current {
        cell_text("*>", Some(2), red, Align::Left)
    } else if breakpoint {
        cell_text(" *", Some(2), red, Align::Left)
    } else if current {
        cell_text("=>", Some(2), flow, Align::Left)
    } else {
        cell_text("", Some(2), Style::new(), Align::Left)
    };
    let number = cell_text(
        &line_number.to_string(),
        Some(4),
        Style::parse(C_DIM),
        Align::Right,
    );
    let gas = if spent != 0 {
        format_commas(spent)
    } else {
        String::new()
    };
    let gas = cell_text(&gas, Some(7), Style::parse(C_GAS), Align::Right);
    let mut code = cell_content(code, Some(code_width as i64), Align::Left);
    if current {
        code = code.stylize(Style::parse("on ansi_bright_black"), 0, code.len());
    }
    row(&[gutter, number, gas, code])
}

/// A call-stack row: selection marker plus `#index name  file:line` parts.
pub fn call_stack_row(
    entry: &BacktraceRow,
    fallback_source_key: Option<&str>,
    selected: i64,
    width: usize,
) -> TextContent {
    let flow = Style::parse(&format!("bold {C_FLOW}"));
    let marker = cell_text(
        if entry.index == selected { "->" } else { "" },
        Some(2),
        flow,
        Align::Left,
    );
    let mut parts: Vec<(String, Style)> = vec![
        (format!("#{} ", entry.index), Style::parse("dim")),
        (
            entry.name.clone(),
            Style::parse(if entry.kind == "solidity" {
                C_STACK
            } else {
                C_GAS
            }),
        ),
    ];
    if entry.line != 0 {
        // Python's `entry.source_key or snap.source_key or ""`: an empty string is
        // falsy, so the fallback is used for it too.
        let key = entry
            .source_key
            .as_deref()
            .filter(|key| !key.is_empty())
            .or(fallback_source_key.filter(|key| !key.is_empty()))
            .unwrap_or("");
        parts.push((
            format!("  {key}:{}", entry.line),
            Style::parse(C_SOURCE),
        ));
    } else {
        parts.push((format!("  pc 0x{:x}", entry.pc), Style::parse("dim")));
    }
    if !entry.detail.is_empty() {
        parts.push((format!("  [{}]", entry.detail), Style::parse("dim")));
    }
    let references: Vec<(&str, Style)> = parts
        .iter()
        .map(|(text, style)| (text.as_str(), style.clone()))
        .collect();
    let content = TextContent::assemble(&references);
    let body = cell_content(content, Some(width as i64 - 3), Align::Left);
    row(&[marker, body])
}

/// A variables row: five-column group label, name and value.
pub fn variables_row(
    kind: &str,
    first: bool,
    name: &str,
    style: Style,
    value: &str,
    width: usize,
) -> TextContent {
    let value_width = (width as i64 - 5 - 1 - 13 - 2).max(8);
    row(&[
        cell_text(
            if first { kind } else { "" },
            Some(5),
            Style::parse("dim"),
            Align::Left,
        ),
        cell_text(name, Some(13), style, Align::Left),
        cell_text(value, Some(value_width), Style::parse("white"), Align::Left),
    ])
}

/// A storage row, with the pending-slot highlight and `<- writing` marker.
pub fn storage_row(row_value: &StorageRow, pending_slot: Option<&U256>, width: usize) -> TextContent {
    let hot = pending_slot == Some(&row_value.slot);
    let value_width = (width as i64 - 7 - 1 - 14 - 2).max(8);
    let red = Style::parse("bold red");
    let slot_style = if hot { red.clone() } else { Style::parse("dim") };
    let slot_text = row_value.slot.to_string();
    let mut value = cell_text(
        &row_value.value,
        Some(value_width - if hot { 12 } else { 0 }),
        Style::parse(if hot { "bold white" } else { "white" }),
        Align::Left,
    );
    if hot {
        value = value.append_text("  <- writing", red);
    }
    let name_style = if hot {
        Style::parse(&format!("bold {C_STORAGE}"))
    } else {
        Style::parse(C_STORAGE)
    };
    row(&[
        cell_text(
            &format!("{slot_text:>3}+{:<2}", row_value.offset),
            Some(7),
            slot_style,
            Align::Left,
        ),
        cell_text(&row_value.name, Some(14), name_style, Align::Left),
        value,
    ])
}

/// A disassembly row: current marker, pc, instruction text and static gas.
pub fn disassembly_row(
    entry: &DisassemblyRow,
    static_gas: Option<u64>,
    width: usize,
) -> TextContent {
    let text_width = (width as i64 - 2 - 1 - 4 - 1 - 4 - 2).max(10);
    let mut body = cell_text(
        &entry.text,
        Some(text_width),
        Style::parse(if entry.current { "bold white" } else { "white" }),
        Align::Left,
    );
    if entry.jumpdest {
        body = body.stylize(Style::parse(C_GAS), 0, 8);
    }
    let cost = if entry.current {
        static_gas.map(|gas| gas.to_string()).unwrap_or_default()
    } else {
        String::new()
    };
    row(&[
        cell_text(
            if entry.current { "=>" } else { "" },
            Some(2),
            Style::parse(&format!("bold {C_FLOW}")),
            Align::Left,
        ),
        cell_text(
            &format!("{:04x}", entry.pc),
            Some(4),
            Style::parse(C_DIM),
            Align::Left,
        ),
        body,
        cell_text(&cost, Some(4), Style::parse(C_GAS), Align::Right),
    ])
}

/// A stack-pane row: index, compact hex value and the shared note column.
pub fn stack_row(
    entry: &StackEntry,
    note: &str,
    note_kind: &str,
    operands: usize,
    note_width: usize,
    value_width: usize,
) -> TextContent {
    let hot = entry.index < operands;
    let named = !note.is_empty() && note_kind != "" && note_kind != "operand";
    let value_style = if hot {
        Style::parse(&format!("bold {C_STACK}"))
    } else if named {
        Style::parse(C_SOURCE)
    } else {
        Style::parse(C_STACK)
    };
    let mut cells = vec![
        cell_text(
            &entry.index.to_string(),
            Some(2),
            Style::parse(if hot { "bold white" } else { "dim" }),
            Align::Left,
        ),
        cell_text(
            &hex_compact(entry.value, value_width),
            Some(value_width as i64),
            value_style,
            Align::Left,
        ),
    ];
    if note_width != 0 {
        let style = match note_kind {
            "operand" => Style::parse(if hot { "bold red" } else { "dim" }),
            "both" => Style::parse("bold red"),
            "param" => Style::parse(&format!("bold {C_SOURCE}")),
            "" => Style::parse("dim"),
            _ => Style::parse(C_SOURCE),
        };
        cells.push(cell_text(note, Some(note_width as i64), style, Align::Left));
    }
    row(&cells)
}

/// The `+N more` row under a limited stack view.
pub fn stack_filler(
    total: usize,
    limit: usize,
    note_width: usize,
    value_width: usize,
) -> TextContent {
    let mut cells = vec![
        cell_text("", Some(2), Style::new(), Align::Left),
        cell_text(
            &format!("+{} more", total - limit),
            Some(value_width as i64),
            Style::parse("dim"),
            Align::Left,
        ),
    ];
    if note_width != 0 {
        cells.push(cell_text("", Some(note_width as i64), Style::new(), Align::Left));
    }
    row(&cells)
}

/// The memory pane: gdb's `x/g` shape, 8-byte giant words plus their ASCII preview.
pub fn memory_page(memory: &[u8], memory_size: usize, width: usize) -> TextContent {
    const GIANT: usize = 8;
    const ADDRESS_WIDTH: usize = 7;
    let address_width = ADDRESS_WIDTH;
    let giant_width = GIANT * 2;
    let budget = width as i64 - address_width as i64 - 1;
    let with_note = (giant_width + 1 + GIANT) as i64;
    let (per_row, note_width, show_notes) = if budget >= with_note {
        let per_row = (budget / with_note).min(4) as usize;
        (per_row, per_row * GIANT, true)
    } else {
        let per_row = (((budget + 1) / (giant_width as i64 + 1)).clamp(1, 4)) as usize;
        let note_width = budget - (per_row * giant_width) as i64 - per_row as i64;
        (per_row, note_width.max(0) as usize, note_width >= 6)
    };
    let per_row = per_row.max(1);
    let hex_width = per_row * giant_width + (per_row - 1);
    let step = per_row * GIANT;

    let mut lines: Vec<TextContent> = Vec::new();
    let mut last_region: Option<&'static str> = None;
    let mut add = |address: TextContent, body: TextContent, note: Option<TextContent>| {
        let mut cells = vec![address, body];
        if show_notes {
            cells.push(note.unwrap_or_else(|| cell_text("", Some(note_width as i64), Style::new(), Align::Left)));
        }
        lines.push(row(&cells));
    };

    let mut start = 0usize;
    while start < memory.len() {
        let end = (start + step).min(memory.len());
        let chunk = &memory[start..end];
        let giants: Vec<String> = chunk
            .chunks(GIANT)
            .map(|word| {
                let mut text: String = word.iter().map(|byte| format!("{byte:02x}")).collect();
                while text.len() < giant_width {
                    text.push(' ');
                }
                text
            })
            .collect();
        let region = memory_region(start);
        if !region.is_empty() && Some(region) != last_region {
            // A heading rather than a right-hand column: giant words leave no room
            // for one in a narrow pane.
            add(
                cell_text("", Some(address_width as i64), Style::new(), Align::Left),
                cell_text(
                    region,
                    Some(hex_width as i64),
                    Style::parse(&format!("dim {C_STORAGE}")),
                    Align::Left,
                ),
                None,
            );
        }
        last_region = if region.is_empty() { last_region } else { Some(region) };
        let note = if show_notes {
            let printable: String = chunk
                .iter()
                .map(|byte| {
                    if (32..127).contains(byte) {
                        *byte as char
                    } else {
                        '.'
                    }
                })
                .collect();
            Some(cell_text(
                &printable,
                Some(note_width as i64),
                Style::parse(if chunk.iter().all(|byte| *byte == 0) {
                    "dim"
                } else {
                    "white"
                }),
                Align::Left,
            ))
        } else {
            None
        };
        let words: Vec<TextContent> = giants
            .iter()
            .map(|word| {
                cell_text(
                    word,
                    Some(giant_width as i64),
                    Style::parse(if is_zero(word) {
                        C_MEMORY_ZERO
                    } else {
                        C_MEMORY_TEXT
                    }),
                    Align::Left,
                )
            })
            .collect();
        add(
            cell_text(
                &format!("0x{start:04x}:"),
                Some(address_width as i64),
                Style::parse(C_STACK),
                Align::Left,
            ),
            cell_content(
                TextContent::join(&TextContent::from_plain(" "), &words),
                Some(hex_width as i64),
                Align::Left,
            ),
            note,
        );
        start += step;
    }

    if memory_size > memory.len() {
        add(
            cell_text("", Some(address_width as i64), Style::new(), Align::Left),
            cell_text(
                &format!("... {} bytes total", format_commas(memory_size as u64)),
                Some(hex_width as i64),
                Style::parse("dim"),
                Align::Left,
            ),
            None,
        );
    }
    page(&lines)
}

// ==================================================================
// geometry
// ==================================================================

/// A rectangle in terminal cells, like `textual.geometry.Region`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// The pane selectors whose geometry the TUI tests compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneId {
    Source,
    Disasm,
    Stack,
    Memory,
    Callstack,
    Variables,
    Storage,
    Log,
}

/// Percentages, minimums and fr units from `chasm.tcss`, as recorded in
/// `inventory.json`'s `tui_layout`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutSpec {
    pub status_height: u32,
    pub log_height_percent: u32,
    pub log_min_height: u32,
    pub prompt_height: u32,
    pub left_width_percent: u32,
    pub right_width_percent: u32,
    pub source_min_height: u32,
    pub lowlevel_height_percent: u32,
    pub lowlevel_min_height: u32,
    pub disasm_width_percent: u32,
    pub stack_width_percent: u32,
    pub memory_width_percent: u32,
    pub callstack_height_percent: u32,
    pub callstack_min_height: u32,
    pub variables_height_percent: u32,
    pub variables_min_height: u32,
    pub storage_min_height: u32,
}

impl Default for LayoutSpec {
    fn default() -> Self {
        Self {
            status_height: 1,
            log_height_percent: 30,
            log_min_height: 4,
            prompt_height: 3,
            left_width_percent: 67,
            right_width_percent: 33,
            source_min_height: 6,
            lowlevel_height_percent: 45,
            lowlevel_min_height: 8,
            disasm_width_percent: 25,
            stack_width_percent: 31,
            memory_width_percent: 44,
            callstack_height_percent: 30,
            callstack_min_height: 5,
            variables_height_percent: 34,
            variables_min_height: 5,
            storage_min_height: 5,
        }
    }
}

/// Resolved widget rectangles for one terminal size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Regions {
    pub status: Rect,
    pub main: Rect,
    pub left: Rect,
    pub source: Rect,
    pub lowlevel: Rect,
    pub disasm: Rect,
    pub stack: Rect,
    pub memory: Rect,
    pub right: Rect,
    pub callstack: Rect,
    pub variables: Rect,
    pub storage: Rect,
    pub log: Rect,
    pub prompt: Rect,
}

impl Regions {
    pub fn rect(&self, id: PaneId) -> Rect {
        match id {
            PaneId::Source => self.source,
            PaneId::Disasm => self.disasm,
            PaneId::Stack => self.stack,
            PaneId::Memory => self.memory,
            PaneId::Callstack => self.callstack,
            PaneId::Variables => self.variables,
            PaneId::Storage => self.storage,
            PaneId::Log => self.log,
        }
    }

    /// `Pane.inner_width`: content width (region minus border and padding), then the
    /// extra four cells the Python pane reserves, floored at 12.
    pub fn inner_width(&self, id: PaneId) -> usize {
        let horizontal_gutter = match id {
            PaneId::Log => 2,
            _ => 4,
        };
        let content = self.rect(id).width.saturating_sub(horizontal_gutter);
        content.saturating_sub(4).max(12) as usize
    }
}

/// Exact rational arithmetic for Textual's percentage/fr layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rat {
    num: i128,
    den: i128,
}

impl Rat {
    fn int(value: i128) -> Self {
        Self { num: value, den: 1 }
    }

    fn add(self, other: Self) -> Self {
        Self {
            num: self.num * other.den + other.num * self.den,
            den: self.den * other.den,
        }
    }

    fn sub(self, other: Self) -> Self {
        Self {
            num: self.num * other.den - other.num * self.den,
            den: self.den * other.den,
        }
    }

    fn mul(self, other: Self) -> Self {
        Self {
            num: self.num * other.num,
            den: self.den * other.den,
        }
    }

    fn div(self, other: Self) -> Self {
        Self {
            num: self.num * other.den,
            den: self.den * other.num,
        }
    }

    fn lt(self, other: Self) -> bool {
        self.num * other.den < other.num * self.den
    }

    fn max(self, other: Self) -> Self {
        if self.lt(other) { other } else { self }
    }

    fn is_positive(self) -> bool {
        self.num > 0
    }

    /// `Fraction.__floor__` for non-negative values; Textual's offsets are positive.
    fn floor(self) -> i128 {
        if self.num >= 0 {
            self.num / self.den
        } else {
            (self.num - self.den + 1) / self.den
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeSpec {
    Cells(u32),
    Percent(u32),
    Fr(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AxisItem {
    size: SizeSpec,
    min: Option<u32>,
    gutter: u32,
}

impl AxisItem {
    fn cells(value: u32) -> Self {
        Self {
            size: SizeSpec::Cells(value),
            min: None,
            gutter: 0,
        }
    }

    fn percent(value: u32) -> Self {
        Self {
            size: SizeSpec::Percent(value),
            min: None,
            gutter: 0,
        }
    }

    fn fr() -> Self {
        Self {
            size: SizeSpec::Fr(1),
            min: None,
            gutter: 0,
        }
    }

    fn min(mut self, value: u32) -> Self {
        self.min = Some(value);
        self
    }

    fn gutter(mut self, value: u32) -> Self {
        self.gutter = value;
        self
    }
}

/// `Widget._get_box_model` for a single dimension: border-box sizing, then the
/// content minimum, then the gutter added back.
fn box_model(item: &AxisItem, total: u32, fraction_unit: Rat) -> Rat {
    let base = match item.size {
        SizeSpec::Cells(value) => Rat::int(value as i128),
        SizeSpec::Percent(value) => {
            Rat::int(value as i128 * total as i128).div(Rat::int(100))
        }
        SizeSpec::Fr(value) => fraction_unit.mul(Rat::int(value as i128)),
    };
    let gutter = Rat::int(item.gutter as i128);
    let mut content = base.sub(gutter);
    if content.lt(Rat::int(0)) {
        content = Rat::int(0);
    }
    if let Some(minimum) = item.min {
        content = content.max(Rat::int(minimum as i128).sub(gutter));
    }
    content.add(gutter)
}

/// Textual's vertical/horizontal layout: resolve every child's size, then place
/// them in order at floored cumulative offsets.
fn resolve_axis(items: &[AxisItem], total: u32) -> Vec<(u32, u32)> {
    let zero = Rat::int(0);
    let mut models: Vec<Option<Rat>> = items
        .iter()
        .map(|item| match item.size {
            SizeSpec::Fr(_) => None,
            _ => Some(box_model(item, total, Rat::int(1))),
        })
        .collect();

    if models.iter().any(Option::is_none) {
        let fixed_total = models
            .iter()
            .flatten()
            .fold(zero, |sum, size| sum.add(*size));
        let mut remaining = Rat::int((total as i128 - fixed_total.floor()).max(0));
        let initial = remaining;
        let mut fraction_total = items
            .iter()
            .filter(|item| matches!(item.size, SizeSpec::Fr(_)))
            .fold(zero, |sum, item| {
                if let SizeSpec::Fr(value) = item.size {
                    sum.add(Rat::int(value as i128))
                } else {
                    sum
                }
            });

        while fraction_total.is_positive() {
            let unit = remaining.div(fraction_total);
            let mut changed = false;
            for (index, item) in items.iter().enumerate() {
                let SizeSpec::Fr(value) = item.size else {
                    continue;
                };
                if models[index].is_some() {
                    continue;
                }
                let proposed = unit.mul(Rat::int(value as i128));
                if let Some(minimum) = item.min {
                    let minimum = Rat::int(minimum as i128).sub(Rat::int(item.gutter as i128));
                    if proposed.lt(minimum) {
                        remaining = remaining.sub(minimum);
                        fraction_total = fraction_total.sub(Rat::int(value as i128));
                        models[index] = Some(minimum.add(Rat::int(item.gutter as i128)));
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let unit = if fraction_total.is_positive() {
            remaining.div(fraction_total)
        } else {
            initial
        };
        for (index, item) in items.iter().enumerate() {
            if models[index].is_none() {
                models[index] = Some(box_model(item, total, unit));
            }
        }
    }

    let mut placements = Vec::with_capacity(items.len());
    let mut position = zero;
    for model in models {
        let size = model.unwrap_or(zero);
        let start = position.floor();
        let end = position.add(size).floor();
        placements.push((start as u32, (end - start) as u32));
        position = position.add(size);
    }
    placements
}

/// Resolve the pane regions for a terminal size, as Textual lays out `ChasmApp`.
pub fn resolve_layout(spec: &LayoutSpec, width: u32, height: u32) -> Regions {
    let screen = resolve_axis(
        &[
            AxisItem::cells(spec.status_height),
            AxisItem::fr(),
            AxisItem::percent(spec.log_height_percent)
                .min(spec.log_min_height)
                .gutter(1),
            AxisItem::cells(spec.prompt_height).gutter(2),
        ],
        height,
    );
    let (status_y, status_h) = screen[0];
    let (main_y, main_h) = screen[1];
    let (log_y, log_h) = screen[2];
    let (prompt_y, prompt_h) = screen[3];

    let columns = resolve_axis(
        &[
            AxisItem::percent(spec.left_width_percent),
            AxisItem::percent(spec.right_width_percent),
        ],
        width,
    );
    let (left_x, left_w) = columns[0];
    let (right_x, right_w) = columns[1];

    let left_rows = resolve_axis(
        &[
            AxisItem::fr().min(spec.source_min_height).gutter(2),
            AxisItem::percent(spec.lowlevel_height_percent)
                .min(spec.lowlevel_min_height),
        ],
        main_h,
    );
    let (source_y, source_h) = left_rows[0];
    let (lowlevel_y, lowlevel_h) = left_rows[1];

    let lowlevel_columns = resolve_axis(
        &[
            AxisItem::percent(spec.disasm_width_percent).gutter(4),
            AxisItem::percent(spec.stack_width_percent).gutter(4),
            AxisItem::percent(spec.memory_width_percent).gutter(4),
        ],
        left_w,
    );
    let (disasm_x, disasm_w) = lowlevel_columns[0];
    let (stack_x, stack_w) = lowlevel_columns[1];
    let (memory_x, memory_w) = lowlevel_columns[2];

    let right_rows = resolve_axis(
        &[
            AxisItem::percent(spec.callstack_height_percent)
                .min(spec.callstack_min_height)
                .gutter(2),
            AxisItem::percent(spec.variables_height_percent)
                .min(spec.variables_min_height)
                .gutter(2),
            AxisItem::fr().min(spec.storage_min_height).gutter(2),
        ],
        main_h,
    );
    let (callstack_y, callstack_h) = right_rows[0];
    let (variables_y, variables_h) = right_rows[1];
    let (storage_y, storage_h) = right_rows[2];

    Regions {
        status: Rect::new(0, status_y, width, status_h),
        main: Rect::new(0, main_y, width, main_h),
        left: Rect::new(left_x, main_y, left_w, main_h),
        source: Rect::new(left_x, main_y + source_y, left_w, source_h),
        lowlevel: Rect::new(left_x, main_y + lowlevel_y, left_w, lowlevel_h),
        disasm: Rect::new(left_x + disasm_x, main_y + lowlevel_y, disasm_w, lowlevel_h),
        stack: Rect::new(left_x + stack_x, main_y + lowlevel_y, stack_w, lowlevel_h),
        memory: Rect::new(left_x + memory_x, main_y + lowlevel_y, memory_w, lowlevel_h),
        right: Rect::new(right_x, main_y, right_w, main_h),
        callstack: Rect::new(right_x, main_y + callstack_y, right_w, callstack_h),
        variables: Rect::new(right_x, main_y + variables_y, right_w, variables_h),
        storage: Rect::new(right_x, main_y + storage_y, right_w, storage_h),
        log: Rect::new(0, log_y, width, log_h),
        prompt: Rect::new(0, prompt_y, width, prompt_h),
    }
}
