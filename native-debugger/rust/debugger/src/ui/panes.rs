//! The panes themselves.
//!
//! Ported from `src/chasm_debugger/tui/panes.py`. Each renderer takes a [`FrameView`]
//! (plus, where it needs more, the data the session gathered) and returns a
//! [`TextContent`]. They never touch a session: these are pure render functions, which
//! is what lets every row be replayed against the Python reference.
//!
//! The Solidity highlighter reproduces what `Rich`'s `Syntax(text, "solidity",
//! theme="monokai")` produces: Pygments' `SolidityLexer` tokenisation, followed by
//! Rich's mapping of Pygments token types through monokai. It is deliberately a small
//! hand-written lexer rather than a regex engine; the rule order is the lexer's rule
//! order, including its quirks (`pragma solidity` one token, `uint256 public x` three,
//! decimal literals unstyled because monokai has no `Number.Decimal` entry).

use std::collections::{BTreeMap, BTreeSet};

use revm::primitives::U256;

use crate::ui::layout::{
    local_stack_labels, memory_page, page, stack_filler, stack_row, DisassemblyRow, FrameView,
    Span, StackEntry, StorageRow, TextContent,
};
use crate::ui::theme::{
    syntax_style, Style, SyntaxToken, C_ERROR, C_FLOW, C_GAS, C_SOURCE, C_STACK, C_STORAGE,
    SYNTAX_BACKGROUND,
};

/// `SourcePane.render_source`'s empty-state text.
const NO_SOURCE_MESSAGE: &str = concat!(
    "no Solidity source for the code in this frame.\n\n",
    "The low-level views still work:\n",
    "  disas          disassembly around the pc\n",
    "  x/32xb 0x40    examine memory\n",
    "  p $stack[0]    read the stack",
);

/// `CommandLog.MAX_LINES`: bounded scrollback, or a long `continue` grows without limit.
pub const MAX_LOG_LINES: usize = 2000;

// ==================================================================
// opcodes
// ==================================================================

/// What an opcode does, shown inline in the status bar.
pub fn opcode_hint(mnemonic: &str) -> Option<&'static str> {
    Some(match mnemonic {
        "SSTORE" => "write storage: slot <- value",
        "SLOAD" => "read storage at slot",
        "TSTORE" => "write transient storage",
        "TLOAD" => "read transient storage",
        "MSTORE" => "write 32 bytes to memory",
        "MSTORE8" => "write 1 byte to memory",
        "MLOAD" => "read 32 bytes from memory",
        "CALL" => "call another contract (new frame)",
        "STATICCALL" => "call another contract, read-only",
        "DELEGATECALL" => "run their code against OUR storage",
        "CALLCODE" => "run their code against OUR storage (legacy)",
        "CREATE" => "deploy a new contract",
        "CREATE2" => "deploy at a deterministic address",
        "REVERT" => "abort and undo this frame",
        "RETURN" => "return from this frame",
        "SELFDESTRUCT" => "destroy this contract",
        "JUMP" => "unconditional jump",
        "JUMPI" => "jump if the condition is non-zero",
        "JUMPDEST" => "a legal jump target",
        "KECCAK256" => "hash a memory range",
        "CALLDATALOAD" => "read 32 bytes of calldata",
        "CALLDATACOPY" => "copy calldata into memory",
        "LOG0" => "emit an anonymous event",
        "LOG1" => "emit an event",
        "LOG2" => "emit an event",
        "LOG3" => "emit an event",
        "LOG4" => "emit an event",
        _ => return None,
    })
}

/// How many stack items the next opcode consumes.
pub fn operand_count(mnemonic: &str) -> usize {
    match mnemonic {
        "SSTORE" | "TSTORE" | "MSTORE" | "MSTORE8" | "JUMPI" | "RETURN" | "REVERT"
        | "KECCAK256" | "ADD" | "SUB" | "MUL" | "DIV" | "SDIV" | "MOD" | "SMOD" | "EXP"
        | "LT" | "GT" | "SLT" | "SGT" | "EQ" | "AND" | "OR" | "XOR" | "SHL" | "SHR"
        | "SAR" | "BYTE" | "LOG0" => 2,
        "SLOAD" | "TLOAD" | "MLOAD" | "JUMP" | "ISZERO" | "NOT" | "BALANCE"
        | "EXTCODESIZE" | "EXTCODEHASH" | "BLOCKHASH" | "CALLDATALOAD" => 1,
        "CALL" | "CALLCODE" => 7,
        "DELEGATECALL" | "STATICCALL" | "LOG4" => 6,
        "CREATE" => 3,
        "CREATE2" => 4,
        "LOG1" => 3,
        "LOG2" => 4,
        "LOG3" => 5,
        "CALLDATACOPY" | "CODECOPY" | "RETURNDATACOPY" => 3,
        _ => 0,
    }
}

/// Names for those operands, so the stack reads as arguments rather than as numbers.
pub fn operand_name(mnemonic: &str, index: usize) -> &'static str {
    let labels: &[&'static str] = match mnemonic {
        "SSTORE" => &["slot", "value"],
        "SLOAD" => &["slot"],
        "TSTORE" => &["slot", "value"],
        "TLOAD" => &["slot"],
        "MSTORE" => &["offset", "value"],
        "MSTORE8" => &["offset", "byte"],
        "MLOAD" => &["offset"],
        "JUMP" => &["dest"],
        "JUMPI" => &["dest", "cond"],
        "RETURN" => &["offset", "length"],
        "REVERT" => &["offset", "length"],
        "KECCAK256" => &["offset", "length"],
        "CALL" => &["gas", "to", "value", "in", "insize", "out", "outsize"],
        "STATICCALL" => &["gas", "to", "in", "insize", "out", "outsize"],
        "DELEGATECALL" => &["gas", "to", "in", "insize", "out", "outsize"],
        "CALLCODE" => &["gas", "to", "value", "in", "insize", "out", "outsize"],
        "CREATE" => &["value", "offset", "length"],
        "CREATE2" => &["value", "offset", "length", "salt"],
        "BALANCE" => &["address"],
        "CALLDATALOAD" => &["offset"],
        "LOG1" => &["offset", "length", "topic0"],
        "LOG2" => &["offset", "length", "topic0", "topic1"],
        "LOG3" => &["offset", "length", "topic0", "topic1", "topic2"],
        _ => return "",
    };
    labels.get(index).copied().unwrap_or("")
}

// ==================================================================
// source
// ==================================================================

/// `SourcePane.render_source`: syntax-highlighted Solidity with a gdb-style gutter.
pub fn render_source(
    frame: Option<&FrameView>,
    source_text: Option<&str>,
    breakpoints: &BTreeSet<usize>,
    gas_by_line: &BTreeMap<usize, u64>,
    inner_width: usize,
) -> TextContent {
    let (Some(frame), Some(source_text)) = (frame, source_text) else {
        return TextContent::styled(NO_SOURCE_MESSAGE, Style::parse("dim"));
    };
    if !frame.has_source() {
        return TextContent::styled(NO_SOURCE_MESSAGE, Style::parse("dim"));
    }

    let lines = highlight_solidity(source_text);
    let current = frame.line;
    let code_width = inner_width.saturating_sub(2 + 1 + 4 + 1 + 7 + 1).max(20);
    let mut rows = Vec::with_capacity(lines.len());
    for (index, line) in lines.into_iter().enumerate() {
        let number = index + 1;
        let spent = gas_by_line.get(&number).copied().unwrap_or(0);
        rows.push(crate::ui::layout::source_row(
            number == current,
            breakpoints.contains(&number),
            number,
            spent,
            line,
            code_width,
        ));
    }
    page(&rows)
}

// ==================================================================
// call stack
// ==================================================================

/// `CallStackPane.render_stack`.
pub fn render_call_stack(frame: Option<&FrameView>, selected: i64, inner_width: usize) -> TextContent {
    let Some(frame) = frame else {
        return TextContent::styled("no frames", Style::parse("dim"));
    };
    if frame.backtrace.is_empty() {
        return TextContent::styled("no frames", Style::parse("dim"));
    }
    let rows: Vec<TextContent> = frame
        .backtrace
        .iter()
        .map(|entry| {
            crate::ui::layout::call_stack_row(
                entry,
                frame.source_key.as_deref(),
                selected,
                inner_width,
            )
        })
        .collect();
    page(&rows)
}

// ==================================================================
// variables
// ==================================================================

/// `VariablesPane.render_variables`: args, locals, state variables and watches, in
/// that order, each group labelled on its first row.
pub fn render_variables(
    frame: Option<&FrameView>,
    state_vars: &[(String, String, String)],
    args: &[(String, String, String)],
    displays: &[(String, String)],
    locals: &[(String, String, String)],
    inner_width: usize,
) -> TextContent {
    if frame.is_none() {
        return TextContent::default();
    }
    let mut rows = Vec::new();
    for (index, (name, _type_name, value)) in args.iter().enumerate() {
        rows.push(crate::ui::layout::variables_row(
            "args",
            index == 0,
            name,
            Style::parse(C_STACK),
            value,
            inner_width,
        ));
    }
    for (index, (name, _type_name, value)) in locals.iter().enumerate() {
        let style = if value == "<unavailable>" {
            Style::parse("dim")
        } else {
            Style::parse(C_SOURCE)
        };
        rows.push(crate::ui::layout::variables_row(
            "local",
            index == 0,
            name,
            style,
            value,
            inner_width,
        ));
    }
    for (index, (name, _type_name, value)) in state_vars.iter().enumerate() {
        rows.push(crate::ui::layout::variables_row(
            "state",
            index == 0,
            name,
            Style::parse(C_STORAGE),
            value,
            inner_width,
        ));
    }
    for (index, (expr, value)) in displays.iter().enumerate() {
        rows.push(crate::ui::layout::variables_row(
            "watch",
            index == 0,
            expr,
            Style::parse(C_FLOW),
            value,
            inner_width,
        ));
    }
    if rows.is_empty() {
        return TextContent::styled(
            "nothing here yet; `display <expr>` pins an expression",
            Style::parse("dim"),
        );
    }
    page(&rows)
}

// ==================================================================
// storage
// ==================================================================

/// `StoragePane.render_storage`, with the pending slot highlighted in place.
pub fn render_storage(
    frame: Option<&FrameView>,
    rows: &[StorageRow],
    pending_slot: Option<U256>,
    inner_width: usize,
) -> TextContent {
    if frame.is_none() || rows.is_empty() {
        return TextContent::styled("no storage layout for this contract", Style::parse("dim"));
    }
    let rendered: Vec<TextContent> = rows
        .iter()
        .map(|row| crate::ui::layout::storage_row(row, pending_slot.as_ref(), inner_width))
        .collect();
    page(&rendered)
}

// ==================================================================
// low level
// ==================================================================

/// `DisassemblyPane.render_disassembly`.
pub fn render_disassembly(
    rows: &[DisassemblyRow],
    frame: Option<&FrameView>,
    inner_width: usize,
) -> TextContent {
    if rows.is_empty() {
        return TextContent::default();
    }
    let static_gas = frame.and_then(|frame| frame.static_gas);
    let rendered: Vec<TextContent> = rows
        .iter()
        .map(|row| crate::ui::layout::disassembly_row(row, static_gas, inner_width))
        .collect();
    page(&rendered)
}

/// `StackPane.render_stack_values`.
pub fn render_stack_values(
    frame: Option<&FrameView>,
    limit: usize,
    inner_width: usize,
) -> TextContent {
    let Some(frame) = frame else {
        return TextContent::default();
    };
    if frame.stack.is_empty() {
        return TextContent::styled("empty", Style::parse("dim"));
    }
    let operands = operand_count(&frame.mnemonic);
    let entries: &[StackEntry] = if limit == 0 {
        &frame.stack
    } else {
        &frame.stack[..frame.stack.len().min(limit)]
    };
    let labels = local_stack_labels(frame);

    // Two different things want the note column: what the current opcode is about to
    // consume, and what the frame calls this slot. They share the column and are told
    // apart by colour: red for an operand about to be eaten, cyan for a named local.
    let mut notes: Vec<(String, String)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let operand = operand_name(&frame.mnemonic, entry.index);
        let local = labels.get(entry.index).cloned().flatten();
        if !operand.is_empty() {
            if let Some((name, _kind)) = &local {
                notes.push((format!("{operand} {name}"), "both".to_string()));
            } else {
                notes.push((operand.to_string(), "operand".to_string()));
            }
        } else if let Some((name, kind)) = &local {
            let kind = if kind.is_empty() {
                "local".to_string()
            } else {
                kind.clone()
            };
            notes.push((name.clone(), kind));
        } else {
            notes.push((String::new(), String::new()));
        }
    }

    let longest = notes.iter().map(|(note, _)| note.chars().count()).max().unwrap_or(0);
    let note_width = longest.min((6usize).max(inner_width / 3));
    let value_width = (inner_width as i64
        - 2
        - 1
        - if note_width == 0 { 0 } else { note_width as i64 + 1 }
        - 1)
        .max(10) as usize;

    let mut rows = Vec::with_capacity(entries.len() + 1);
    for (entry, (note, note_kind)) in entries.iter().zip(notes.iter()) {
        rows.push(stack_row(entry, note, note_kind, operands, note_width, value_width));
    }
    if limit != 0 && frame.stack.len() > limit {
        rows.push(stack_filler(frame.stack.len(), limit, note_width, value_width));
    }
    page(&rows)
}

/// `MemoryPane.render_memory`.
pub fn render_memory(frame: Option<&FrameView>, inner_width: usize) -> TextContent {
    let Some(frame) = frame else {
        return TextContent::default();
    };
    if frame.memory.is_empty() {
        return TextContent::styled("memory is empty", Style::parse("dim"));
    }
    memory_page(&frame.memory, frame.memory_size, inner_width)
}

// ==================================================================
// status bar
// ==================================================================

/// `StatusBar.render_status`: the one-line summary above the panes.
pub fn render_status(frame: Option<&FrameView>, running: bool) -> TextContent {
    if running {
        return TextContent::styled("  running ...", Style::parse(&format!("bold {C_FLOW}")));
    }
    let Some(frame) = frame else {
        return TextContent::styled("  not running", Style::parse("dim"));
    };
    let function_name = match &frame.function {
        Some(function) => function.signature(),
        None => match frame.contract_name.as_deref() {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => "unknown code".to_string(),
        },
    };
    let mut parts: Vec<(String, Style)> = vec![
        ("  ".to_string(), Style::new()),
        (function_name, Style::parse(&format!("bold {C_STACK}"))),
    ];
    if frame.has_source() {
        let key = frame.source_key.as_deref().unwrap_or("");
        parts.push((
            format!("  {key}:{}", frame.line),
            Style::parse(C_SOURCE),
        ));
    }
    parts.extend([
        ("   gas ".to_string(), Style::parse("dim")),
        (
            crate::ui::layout::format_commas(frame.gas_remaining),
            Style::parse(C_GAS),
        ),
        (
            format!("/{}", crate::ui::layout::format_commas(frame.gas_limit)),
            Style::parse("dim"),
        ),
        ("   depth ".to_string(), Style::parse("dim")),
        (frame.depth.to_string(), Style::parse("white")),
        ("   pc ".to_string(), Style::parse("dim")),
        (format!("0x{:x}", frame.pc), Style::parse("white")),
        ("   ".to_string(), Style::new()),
        (
            frame.mnemonic.clone(),
            Style::parse(&format!("bold {C_FLOW}")),
        ),
    ]);
    if let Some(hint) = opcode_hint(&frame.mnemonic) {
        parts.push((format!("  ({hint})"), Style::parse("dim")));
    }
    if frame.is_static {
        parts.push(("   STATIC".to_string(), Style::parse("bold red")));
    }
    if frame.stop_reason == "error" {
        parts.push((format!("   {}", frame.annotation), Style::parse(C_ERROR)));
    }
    let references: Vec<(&str, Style)> = parts
        .iter()
        .map(|(text, style)| (text.as_str(), style.clone()))
        .collect();
    TextContent::assemble(&references)
}

// ==================================================================
// command log
// ==================================================================

/// `CommandLog.write` for a sequence of markup strings, then the visible page.
///
/// Values are never truncated in this pane; the newest `MAX_LINES` survive.
pub fn render_log(writes: &[&str]) -> TextContent {
    let mut lines: Vec<TextContent> = Vec::new();
    for markup in writes {
        let content = parse_markup(markup).unwrap_or_else(|_| TextContent::from_plain(markup));
        lines.extend(content.split_lines());
    }
    if lines.len() > MAX_LOG_LINES {
        lines.drain(..lines.len() - MAX_LOG_LINES);
    }
    page(&lines)
}

#[derive(Debug, PartialEq, Eq)]
struct MarkupError;

/// The subset of Textual's content markup the command log uses.
///
/// This follows `textual.markup.to_content`: `\[` escapes a bracket, tags nest,
/// `[/]` closes the most recent tag, a named close matches the most recent tag with
/// that normalised body, and spans are emitted in closing order, reversed, then
/// stably sorted by start offset.
fn parse_markup(markup: &str) -> Result<TextContent, MarkupError> {
    let chars: Vec<char> = markup.chars().collect();
    let mut text: Vec<char> = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let mut stack: Vec<(usize, String, String)> = Vec::new();
    let mut index = 0usize;

    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            let mut run = 0usize;
            while index + run < chars.len() && chars[index + run] == '\\' {
                run += 1;
            }
            if index + run < chars.len() && chars[index + run] == '[' {
                // Only the last backslash escapes the bracket; Textual keeps the rest.
                text.extend(std::iter::repeat_n('\\', run - 1));
                text.push('[');
                index += run + 1;
            } else {
                text.extend(std::iter::repeat_n('\\', run));
                index += run;
            }
            continue;
        }
        if ch != '[' {
            text.push(ch);
            index += 1;
            continue;
        }

        // Find the unescaped closing bracket.
        let tag_start = index + 1;
        let mut end = tag_start;
        let mut found = false;
        while end < chars.len() {
            if chars[end] == ']' && (end == tag_start || chars[end - 1] != '\\') {
                found = true;
                break;
            }
            end += 1;
        }
        if !found {
            // An unterminated tag is literal text, as Textual's tokenizer treats it.
            text.extend(chars[index..].iter().copied());
            index = chars.len();
            continue;
        }
        let body: String = chars[tag_start..end].iter().collect();
        index = end + 1;

        if let Some(closing) = body.strip_prefix('/') {
            let closing = closing.trim();
            if !closing.is_empty() && !valid_tag_body(closing) {
                // Textual's tokenizer cannot read this as a style tag, so it cannot
                // match an opening one either.
                return Err(MarkupError);
            }
            if closing.is_empty() {
                let Some((start, body, _normalized)) = stack.pop() else {
                    return Err(MarkupError);
                };
                if start != text.len() {
                    spans.push(Span {
                        start,
                        end: text.len(),
                        style: Style::parse(&body),
                    });
                }
            } else {
                let normalized = normalize_tag(closing);
                let mut matched = None;
                for (offset, (_, _, candidate)) in stack.iter().enumerate().rev() {
                    if *candidate == normalized {
                        matched = Some(offset);
                        break;
                    }
                }
                let Some(offset) = matched else {
                    return Err(MarkupError);
                };
                let (start, body, _normalized) = stack.remove(offset);
                if start != text.len() {
                    spans.push(Span {
                        start,
                        end: text.len(),
                        style: Style::parse(&body),
                    });
                }
            }
        } else if !valid_tag_body(&body) {
            // Not a tag; keep the text. `valid_tag_body` rejects the empty and
            // unparsable cases Textual's tokenizer treats as literal.
            text.push('[');
            text.extend(body.chars());
            text.push(']');
        } else {
            stack.push((text.len(), body.clone(), normalize_tag(&body)));
        }
    }

    let length = text.len();
    if !stack.is_empty() && length > 0 {
        for (start, body, _normalized) in stack.iter().rev() {
            if *start != length {
                spans.push(Span {
                    start: *start,
                    end: length,
                    style: Style::parse(body),
                });
            }
        }
    }
    spans.reverse();
    spans.sort_by_key(|span| span.start);
    Ok(TextContent::from_spans(&text.iter().collect::<String>(), spans))
}

/// What Textual's markup tokenizer will accept between brackets as a style tag.
///
/// Textual's grammar allows style words, colours, hex literals, numbers and `key=`
/// expressions. Anything with punctuation it has no token for (`;`, `:`, `<`, `>`)
/// makes the bracket literal text instead.
fn valid_tag_body(body: &str) -> bool {
    let body = body.trim();
    if body.is_empty() {
        return false;
    }
    body.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '_' | '-' | ' ' | '#' | ',' | '(' | ')' | '.' | '%' | '=' | '@'
                    | '"' | '\'' | '/'
            )
    })
}

fn normalize_tag(body: &str) -> String {
    let mut words: Vec<String> = body
        .split_whitespace()
        .map(|word| match word {
            "b" => "bold".to_string(),
            "d" => "dim".to_string(),
            "i" => "italic".to_string(),
            "u" => "underline".to_string(),
            "r" => "reverse".to_string(),
            other => other.to_lowercase(),
        })
        .collect();
    words.sort();
    words.join(" ")
}

// ==================================================================
// Solidity highlighting (Pygments SolidityLexer + Rich monokai)
// ==================================================================

/// Highlight a whole source file and split it into lines, as
/// `list(Syntax(text, "solidity", theme="monokai").highlight(text).split("\n"))`.
fn highlight_solidity(source: &str) -> Vec<TextContent> {
    let text = preprocess_lexer_input(source);
    let tokens = lex_solidity(&text);
    let mut lines: Vec<Vec<char>> = vec![Vec::new()];
    let mut spans: Vec<Vec<Span>> = vec![Vec::new()];
    let mut column = 0usize;

    for (token, segment) in tokens {
        let style = syntax_style(token).map(|(fg, bg, bold, italic, underline)| Style {
            fg: Some(fg),
            bg: Some(bg),
            bold,
            dim: false,
            italic,
            underline,
            reverse: false,
        });
        let mut run_start: Option<usize> = None;
        for ch in segment.chars() {
            if ch == '\n' {
                if let (Some(start), Some(style)) = (run_start.take(), style.clone()) {
                    spans.last_mut().unwrap().push(Span {
                        start,
                        end: column,
                        style,
                    });
                }
                lines.push(Vec::new());
                spans.push(Vec::new());
                column = 0;
            } else {
                if run_start.is_none() {
                    run_start = Some(column);
                }
                lines.last_mut().unwrap().push(ch);
                column += 1;
            }
        }
        if let (Some(start), Some(style)) = (run_start, style) {
            spans.last_mut().unwrap().push(Span {
                start,
                end: column,
                style,
            });
        }
    }

    // Pygments' preprocessing guarantees a trailing newline, so `Text.split("\n")`
    // drops the final empty piece.
    if text.ends_with('\n') && lines.len() > 1 {
        lines.pop();
        spans.pop();
    }

    lines
        .into_iter()
        .zip(spans)
        .map(|(chars, mut spans)| {
            if !chars.is_empty() {
                spans.insert(
                    0,
                    Span {
                        start: 0,
                        end: chars.len(),
                        style: Style {
                            bg: Some(SYNTAX_BACKGROUND),
                            ..Style::new()
                        },
                    },
                );
            }
            TextContent::from_spans(&chars.iter().collect::<String>(), spans)
        })
        .collect()
}

/// `RegexLexer._preprocess_lexer_input` as Rich configures the lexer:
/// `stripnl=False`, `ensurenl=True`, `tabsize=4`.
fn preprocess_lexer_input(source: &str) -> String {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let mut text = expand_tabs(&normalized, 4);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Python's `str.expandtabs(4)`: tab stops every four columns, reset at a newline.
fn expand_tabs(text: &str, tab_size: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0usize;
    for ch in text.chars() {
        match ch {
            '\n' => {
                out.push('\n');
                column = 0;
            }
            '\t' => {
                let spaces = tab_size - column % tab_size;
                for _ in 0..spaces {
                    out.push(' ');
                }
                column += spaces;
            }
            other => {
                out.push(other);
                column += 1;
            }
        }
    }
    out
}

// Pygments keyword lists from `SolidityLexer`.
const KEYWORDS: &[&str] = &[
    "block", "break", "constant", "constructor", "continue", "contract", "do", "else",
    "external", "false", "for", "function", "if", "import", "inherited", "internal", "is",
    "library", "mapping", "memory", "modifier", "msg", "new", "payable", "private",
    "public", "require", "return", "returns", "struct", "suicide", "throw", "this", "true",
    "tx", "var", "while",
];

const DATATYPE_WIDTHS: &[&str] = &[
    "8", "16", "24", "32", "40", "48", "56", "64", "72", "80", "88", "96", "104", "112",
    "120", "128", "136", "144", "152", "160", "168", "176", "184", "192", "200", "208",
    "216", "224", "232", "240", "248", "256",
];

/// Python's `\w` (Unicode letters/digits/underscore); Pygments compiles with UNICODE.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// `SolidityLexer.get_tokens`, with the rule order preserved.
fn lex_solidity(text: &str) -> Vec<(SyntaxToken, String)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut pragma = false;

    let next = |pos: usize| text[pos..].chars().next();
    let prev_is_word = |pos: usize| {
        pos > 0 && text[..pos].chars().next_back().is_some_and(is_word_char)
    };

    while pos < text.len() {
        let rest = &text[pos..];
        let ch = next(pos).unwrap();

        if pragma {
            let whitespace = rest.chars().take_while(|ch| ch.is_whitespace()).count();
            let whitespace: usize = rest.chars().take(whitespace).map(char::len_utf8).sum();
            if whitespace > 0 {
                out.push((SyntaxToken::Whitespace, text[pos..pos + whitespace].to_string()));
                pos += whitespace;
                continue;
            }
            if let Some(length) = match_line_comment(text, pos) {
                out.push((SyntaxToken::Comment, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
            if let Some(length) = match_block_comment(text, pos) {
                out.push((SyntaxToken::Comment, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
            if let Some((operator, spaces, version)) = match_pragma_version(text, pos) {
                out.push((SyntaxToken::Operator, operator.to_string()));
                if !spaces.is_empty() {
                    out.push((SyntaxToken::Whitespace, spaces.to_string()));
                }
                out.push((SyntaxToken::Keyword, version.to_string()));
                pos += operator.len() + spaces.len() + version.len();
                continue;
            }
            if ch == ';' {
                out.push((SyntaxToken::Punctuation, ";".to_string()));
                pos += 1;
                pragma = false;
                continue;
            }
            if ch == '\n' {
                out.push((SyntaxToken::Whitespace, "\n".to_string()));
                pos += 1;
                pragma = false;
                continue;
            }
            out.push((SyntaxToken::Error, ch.to_string()));
            pos += ch.len_utf8();
            continue;
        }

        if ch.is_whitespace() {
            let mut end = pos;
            for ch in rest.chars() {
                if !ch.is_whitespace() {
                    break;
                }
                end += ch.len_utf8();
            }
            out.push((SyntaxToken::Whitespace, text[pos..end].to_string()));
            pos = end;
            continue;
        }
        if let Some(length) = match_line_comment(text, pos) {
            out.push((SyntaxToken::Comment, text[pos..pos + length].to_string()));
            pos += length;
            continue;
        }
        if let Some(length) = match_block_comment(text, pos) {
            out.push((SyntaxToken::Comment, text[pos..pos + length].to_string()));
            pos += length;
            continue;
        }

        // `\bpragma\s+solidity\b`, one Keyword token, then the pragma state.
        if !prev_is_word(pos) {
            if let Some((first, spaces, second)) = match_words(text, pos, "pragma", "solidity")
            {
                let length = first + spaces + second;
                out.push((SyntaxToken::Keyword, text[pos..pos + length].to_string()));
                pos += length;
                pragma = true;
                continue;
            }
        }

        // `\b(contract)(\s+)(identifier)` -> Keyword, Whitespace, Name.Entity.
        if !prev_is_word(pos) && rest.starts_with("contract") {
            let after = pos + "contract".len();
            let spaces = whitespace_len(text, after);
            if spaces > 0 {
                let name_start = after + spaces;
                if let Some(name_len) = ident_len(text, name_start) {
                    out.push((SyntaxToken::Keyword, "contract".to_string()));
                    out.push((
                        SyntaxToken::Whitespace,
                        text[after..name_start].to_string(),
                    ));
                    out.push((
                        SyntaxToken::NameEntity,
                        text[name_start..name_start + name_len].to_string(),
                    ));
                    pos = name_start + name_len;
                    continue;
                }
            }
        }

        // `datatype (\s+) (visibility \s+)? identifier`.
        if !prev_is_word(pos) {
            if let Some(datatype_len) = datatype_len(text, pos) {
                let after = pos + datatype_len;
                let spaces = whitespace_len(text, after);
                if spaces > 0 {
                    let mut name_start = after + spaces;
                    let mut visibility_len = 0usize;
                    for visibility in ["external", "public", "internal", "private"] {
                        if text[name_start..].starts_with(visibility) {
                            let after_visibility = name_start + visibility.len();
                            let after_spaces = whitespace_len(text, after_visibility);
                            if after_spaces > 0 {
                                visibility_len = visibility.len() + after_spaces;
                                name_start = after_visibility + after_spaces;
                                break;
                            }
                        }
                    }
                    if let Some(name_len) = ident_len(text, name_start) {
                        out.push((
                            SyntaxToken::KeywordType,
                            text[pos..after].to_string(),
                        ));
                        out.push((
                            SyntaxToken::Whitespace,
                            text[after..after + spaces].to_string(),
                        ));
                        if visibility_len > 0 {
                            let start = after + spaces;
                            out.push((
                                SyntaxToken::Keyword,
                                text[start..start + visibility_len].to_string(),
                            ));
                        }
                        out.push((
                            SyntaxToken::NameVariable,
                            text[name_start..name_start + name_len].to_string(),
                        ));
                        pos = name_start + name_len;
                        continue;
                    }
                }
            }
        }

        // `\b(enum|event|function|struct)(\s+)(identifier)`.
        if !prev_is_word(pos) {
            let mut declaration = None;
            for keyword in ["enum", "event", "function", "struct"] {
                if rest.starts_with(keyword) {
                    declaration = Some(keyword);
                    break;
                }
            }
            if let Some(keyword) = declaration {
                let after = pos + keyword.len();
                let spaces = whitespace_len(text, after);
                if spaces > 0 {
                    let name_start = after + spaces;
                    if let Some(name_len) = ident_len(text, name_start) {
                        out.push((SyntaxToken::KeywordType, keyword.to_string()));
                        out.push((
                            SyntaxToken::Whitespace,
                            text[after..name_start].to_string(),
                        ));
                        out.push((
                            SyntaxToken::NameVariable,
                            text[name_start..name_start + name_len].to_string(),
                        ));
                        pos = name_start + name_len;
                        continue;
                    }
                }
            }
        }

        // `\b(msg|block|tx)\.member\b`, the whole member access one Keyword.
        if !prev_is_word(pos) {
            let mut matched = None;
            for prefix in ["msg", "block", "tx"] {
                if rest.starts_with(prefix) && text[pos + prefix.len()..].starts_with('.') {
                    matched = Some(prefix);
                    break;
                }
            }
            if let Some(prefix) = matched {
                let member_start = pos + prefix.len() + 1;
                if let Some(member_len) = ident_len(text, member_start) {
                    let end = member_start + member_len;
                    let boundary = text[end..].chars().next().is_none_or(|ch| !is_word_char(ch));
                    if boundary {
                        out.push((SyntaxToken::Keyword, text[pos..end].to_string()));
                        pos = end;
                        continue;
                    }
                }
            }
        }

        if let Some(length) = ident_len(text, pos) {
            let word = &text[pos..pos + length];
            if KEYWORDS.contains(&word) {
                out.push((SyntaxToken::KeywordType, word.to_string()));
                pos += length;
                continue;
            }
            if word == "keccak256" {
                out.push((SyntaxToken::NameBuiltin, word.to_string()));
                pos += length;
                continue;
            }
        }

        if !prev_is_word(pos) {
            if let Some(length) = datatype_len(text, pos) {
                out.push((SyntaxToken::KeywordType, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
        }

        if ch == '"' {
            if let Some(length) = string_len(text, pos, '"') {
                out.push((SyntaxToken::StringDouble, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
        }
        if ch == '\'' {
            if let Some(length) = string_len(text, pos, '\'') {
                out.push((SyntaxToken::StringSingle, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
        }
        if !prev_is_word(pos) {
            if let Some(length) = hex_number_len(text, pos) {
                out.push((SyntaxToken::NumberHex, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
            if let Some(length) = decimal_number_len(text, pos) {
                out.push((SyntaxToken::NumberDecimal, text[pos..pos + length].to_string()));
                pos += length;
                continue;
            }
        }

        if let Some(length) = ident_len(text, pos) {
            out.push((SyntaxToken::Text, text[pos..pos + length].to_string()));
            pos += length;
            continue;
        }
        if "~!%^&*+=|?:<>/-".contains(ch) {
            out.push((SyntaxToken::Operator, ch.to_string()));
            pos += ch.len_utf8();
            continue;
        }
        if ".;{}(),[]".contains(ch) {
            out.push((SyntaxToken::Punctuation, ch.to_string()));
            pos += ch.len_utf8();
            continue;
        }
        if ch == '\n' {
            out.push((SyntaxToken::Whitespace, "\n".to_string()));
            pos += 1;
            continue;
        }
        out.push((SyntaxToken::Error, ch.to_string()));
        pos += ch.len_utf8();
    }
    out
}

fn whitespace_len(text: &str, pos: usize) -> usize {
    let mut length = 0usize;
    for ch in text[pos..].chars() {
        if !ch.is_whitespace() {
            break;
        }
        length += ch.len_utf8();
    }
    length
}

fn ident_len(text: &str, pos: usize) -> Option<usize> {
    let mut chars = text[pos..].char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut end = first.len_utf8();
    for (offset, ch) in chars {
        if !is_word_char(ch) {
            break;
        }
        end = offset + ch.len_utf8();
    }
    Some(end)
}

/// `\bpragma\s+solidity\b`; returns the byte lengths of the three pieces.
fn match_words<'a>(text: &'a str, pos: usize, first: &str, second: &str) -> Option<(usize, usize, usize)> {
    let rest = &text[pos..];
    if !rest.starts_with(first) {
        return None;
    }
    let after = pos + first.len();
    let spaces = whitespace_len(text, after);
    if spaces == 0 {
        return None;
    }
    let second_start = after + spaces;
    if !text[second_start..].starts_with(second) {
        return None;
    }
    let end = second_start + second.len();
    if text[end..].chars().next().is_some_and(is_word_char) {
        return None;
    }
    Some((first.len(), spaces, second.len()))
}

fn datatype_len(text: &str, pos: usize) -> Option<usize> {
    let rest = &text[pos..];
    for prefix in ["address", "bool", "bytes", "hash", "int", "string", "uint"] {
        if !rest.starts_with(prefix) {
            continue;
        }
        let mut length = prefix.len();
        if !matches!(prefix, "address" | "bool") {
            let mut width_end = length;
            for ch in rest[length..].chars() {
                if !ch.is_ascii_digit() {
                    break;
                }
                width_end += ch.len_utf8();
            }
            if width_end > length {
                if !DATATYPE_WIDTHS.contains(&&rest[length..width_end]) {
                    return None;
                }
                length = width_end;
            }
        }
        let boundary = rest[length..].chars().next().is_none_or(|ch| !is_word_char(ch));
        if boundary {
            return Some(length);
        }
    }
    None
}

/// `(*//*(\n|[\w\W]*?[^\\]\n)`: a line, including its newline.
fn match_line_comment(text: &str, pos: usize) -> Option<usize> {
    let rest = &text[pos..];
    if !rest.starts_with("//") {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut index = 2usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' && (index == 2 || bytes[index - 1] != b'\\') {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

/// `/(\*[\w\W]*?\*/|/\*[\w\W]*)`: closed or unclosed block comment.
fn match_block_comment(text: &str, pos: usize) -> Option<usize> {
    let rest = &text[pos..];
    if !rest.starts_with("/*") {
        return None;
    }
    if let Some(end) = rest[2..].find("*/") {
        return Some(2 + end + 2);
    }
    Some(rest.len())
}

/// `(\^|>=|<)(\s*)(\d+\.\d+\.\d+)` in the pragma state.
fn match_pragma_version<'a>(text: &'a str, pos: usize) -> Option<(&'a str, &'a str, &'a str)> {
    let rest = &text[pos..];
    let operator = if rest.starts_with(">=") {
        ">="
    } else if rest.starts_with('^') {
        "^"
    } else if rest.starts_with('<') {
        "<"
    } else {
        return None;
    };
    let spaces = whitespace_len(text, pos + operator.len());
    let version_start = pos + operator.len() + spaces;
    let version_len = version_parts_len(&text[version_start..])?;
    Some((
        operator,
        &text[pos + operator.len()..version_start],
        &text[version_start..version_start + version_len],
    ))
}

fn version_parts_len(rest: &str) -> Option<usize> {
    let mut length = 0usize;
    for part in 0..3 {
        let mut digits = 0usize;
        for ch in rest[length..].chars() {
            if !ch.is_ascii_digit() {
                break;
            }
            digits += ch.len_utf8();
        }
        if digits == 0 {
            return None;
        }
        length += digits;
        if part < 2 {
            if !rest[length..].starts_with('.') {
                return None;
            }
            length += 1;
        }
    }
    Some(length)
}

/// `("(\\"|.)*?")` / `('(\\'|.)*?')`: first closing quote, dot does not cross a line.
fn string_len(text: &str, pos: usize, quote: char) -> Option<usize> {
    debug_assert!(quote.is_ascii());
    let bytes = text.as_bytes();
    let mut index = pos + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => return None,
            b'\\' => {
                // The `\\"` alternative eats the quote, so it is not a terminator.
                if index + 1 < bytes.len() && bytes[index + 1] == quote as u8 {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            byte if byte == quote as u8 => return Some(index + 1 - pos),
            _ => index += 1,
        }
    }
    None
}

/// `\b0[xX][0-9a-fA-F]+\b`.
fn hex_number_len(text: &str, pos: usize) -> Option<usize> {
    let rest = &text[pos..];
    let digits = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))?;
    let mut length = 2usize;
    for ch in digits.chars() {
        if !ch.is_ascii_hexdigit() {
            break;
        }
        length += ch.len_utf8();
    }
    if length == 2 {
        return None;
    }
    if text[pos + length..].chars().next().is_some_and(is_word_char) {
        return None;
    }
    Some(length)
}

/// `\b\d+\b`.
fn decimal_number_len(text: &str, pos: usize) -> Option<usize> {
    let mut length = 0usize;
    for ch in text[pos..].chars() {
        if !ch.is_ascii_digit() {
            break;
        }
        length += ch.len_utf8();
    }
    if length == 0 {
        return None;
    }
    if text[pos + length..].chars().next().is_some_and(is_word_char) {
        return None;
    }
    Some(length)
}
