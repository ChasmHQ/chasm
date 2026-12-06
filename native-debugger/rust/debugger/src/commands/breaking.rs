//! Breakpoints and watchpoints.
//!
//! Ported from `src/chasm_debugger/commands/breaking.py`. A location is a line, a `*pc`,
//! an opcode mnemonic, or a function name; a watch target is a Solidity lvalue resolved
//! to its storage slot, or `*0xOFFSET` for memory.

use revm::primitives::U256;

use crate::breakpoints::{WATCH_ACCESS, WATCH_READ, WATCH_WRITE};
use crate::commands::parsing;
use crate::commands::processor::CommandProcessor;
use crate::commands::result::{CmdError, CmdResult, CommandResult};
use crate::commands::values::short;
use crate::decode::{MappingKey, dynamic_array_slot, mapping_slot};
use crate::session::evm::SnapshotView;

fn make_break(proc: &mut CommandProcessor, args: &[String], rest: &str, temporary: bool) -> CmdResult {
    let mut condition: Option<String> = None;
    let mut args: Vec<String> = args.to_vec();
    if let Some((head, tail)) = rest.split_once(" if ") {
        condition = Some(tail.trim().to_string());
        args = head.split_whitespace().map(str::to_string).collect();
    }
    let mut result = CommandResult::new();
    if args.is_empty() {
        let snap = proc.require_stop()?;
        let Some(source_key) = snap.source_key.clone().filter(|_key| snap.has_source()) else {
            return Ok(CommandResult { error: Some("no source here; use `break *0xPC`".to_string()), ..CommandResult::new() });
        };
        let (number, line) = proc.session.break_at_line(&source_key, snap.line, temporary, condition).map_err(CmdError::Session)?;
        result.add(format!("Breakpoint {number} at {source_key}:{line}"));
        return Ok(result);
    }

    let spec = &args[0];
    if let Some(text) = spec.strip_prefix('*') {
        let pc = parsing::integer(text, "break")? as usize;
        let number = proc.session.break_at_pc(pc, temporary, condition);
        result.add(format!("Breakpoint {number} at pc {text}"));
        return Ok(result);
    }
    let upper = spec.to_uppercase();
    if parsing::known_opcode(&upper) {
        let number = proc.session.break_at_opcode(&upper, temporary, condition);
        result.add(format!("Breakpoint {number} on every {upper}"));
        return Ok(result);
    }
    if spec.contains(':') || (!spec.is_empty() && spec.chars().all(|character| character.is_ascii_digit())) {
        let (source_key, line) = proc.parse_location(spec, proc.snapshot())?;
        let (number, snapped) = proc.session.break_at_line(&source_key, line, temporary, condition).map_err(CmdError::Session)?;
        let mut note = if snapped == line {
            String::new()
        } else {
            format!(" [dim](line {line} has no code; moved to {snapped})[/dim]")
        };
        let pending = proc.session.breakpoints.breakpoints()[&number].pending;
        if pending {
            note.push_str(" [yellow]<pending: no compiled code at that line>[/yellow]");
        }
        result.add(format!("Breakpoint {number} at {source_key}:{snapped}{note}"));
        return Ok(result);
    }
    let (number, line) = proc.session.break_at_function(spec, temporary, condition).map_err(CmdError::Session)?;
    let location = proc.session.breakpoints.breakpoints()[&number].location.clone();
    result.add(format!("Breakpoint {number} at {location} (line {line})"));
    Ok(result)
}

/// Python's `source_key` is already the project key; the parameter keeps the borrow clear.
pub fn cmd_break(proc: &mut CommandProcessor, args: &[String], rest: &str) -> CmdResult {
    make_break(proc, args, rest, false)
}

pub fn cmd_tbreak(proc: &mut CommandProcessor, args: &[String], rest: &str) -> CmdResult {
    make_break(proc, args, rest, true)
}

pub fn cmd_delete(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let mut result = CommandResult::new();
    if args.is_empty() {
        proc.session.breakpoints.clear();
        result.add("all breakpoints deleted");
        return Ok(result);
    }
    let numbers = parsing::breakpoint_numbers(args, "delete")?;
    let removed: Vec<i64> = numbers.into_iter().filter(|number| *number >= 0 && proc.session.breakpoints.remove(*number as u64)).collect();
    if removed.is_empty() {
        return Ok(CommandResult { error: Some("no such breakpoint".to_string()), ..CommandResult::new() });
    }
    result.add(format!("deleted {}", removed.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")));
    Ok(result)
}

pub fn cmd_disable(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let count = set_enabled(proc, args, "disable", false)?;
    let mut result = CommandResult::new();
    result.add(format!("disabled {count}"));
    Ok(result)
}

pub fn cmd_enable(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let count = set_enabled(proc, args, "enable", true)?;
    let mut result = CommandResult::new();
    result.add(format!("enabled {count}"));
    Ok(result)
}

/// Python passes the raw number to `set_enabled`: `None` means every breakpoint, and a
/// number that matches nothing changes nothing. A negative argument is the latter.
fn set_enabled(proc: &mut CommandProcessor, args: &[String], verb: &str, enabled: bool) -> Result<usize, CmdError> {
    if args.is_empty() {
        return Ok(proc.session.breakpoints.set_enabled(None, enabled));
    }
    let number = parsing::breakpoint_numbers(args, verb)?[0];
    match u64::try_from(number) {
        Ok(number) => Ok(proc.session.breakpoints.set_enabled(Some(number), enabled)),
        Err(_) => Ok(0),
    }
}

/// Break when a storage value changes.
pub fn cmd_watch(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    watch(proc, rest, WATCH_WRITE)
}

/// Break when a storage slot is READ (an SLOAD of it).
pub fn cmd_rwatch(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    watch(proc, rest, WATCH_READ)
}

/// Break on either a read or a write.
pub fn cmd_awatch(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    watch(proc, rest, WATCH_ACCESS)
}

/// `watch <state var or mapping element>` or `watch *0xOFFSET` for memory.
fn watch(proc: &mut CommandProcessor, rest: &str, mode: &str) -> CmdResult {
    let snap = proc.require_stop()?;
    let verb = match mode {
        WATCH_READ => "Read watchpoint",
        WATCH_ACCESS => "Access watchpoint",
        _ => "Watchpoint",
    };
    let expr = rest.trim();
    if expr.is_empty() {
        return Ok(CommandResult { error: Some("usage: watch <expression>".to_string()), ..CommandResult::new() });
    }
    if let Some(offset_text) = expr.strip_prefix('*') {
        if mode != WATCH_WRITE {
            return Ok(CommandResult {
                error: Some("read watchpoints apply to storage, not memory; use `watch *ADDR`".to_string()),
                ..CommandResult::new()
            });
        }
        let offset = parsing::python_int(offset_text)? as u64;
        let number = proc.session.watch_memory(expr, offset, 32);
        let mut result = CommandResult::new();
        result.add(format!("Watchpoint {number}: memory at {offset_text}"));
        return Ok(result);
    }
    let Some(slot) = slot_of(proc, expr, &snap)? else {
        return Ok(CommandResult {
            error: Some(format!(
                "cannot resolve {} to a storage slot; watch a state variable, a mapping element, or *0xOFFSET for memory",
                parsing::python_repr(expr)
            )),
            ..CommandResult::new()
        });
    };
    let number = proc.session.watch_storage(expr, slot, Some(snap.address), mode);
    let mut result = CommandResult::new();
    result.add(format!("{verb} {number}: {expr} (slot 0x{slot:x} of {})", short(snap.address.as_slice(), 4)));
    Ok(result)
}

/// Resolve a Solidity lvalue to its storage slot.
fn slot_of(proc: &mut CommandProcessor, expr: &str, snap: &SnapshotView) -> Result<Option<U256>, CmdError> {
    let Some(decoder) = proc.decoder(snap.contract_name.as_deref()) else {
        return Ok(None);
    };
    let base = expr.split('[').next().unwrap_or("").split('.').next().unwrap_or("").trim();
    let Some(var) = decoder.get(base).cloned() else { return Ok(None) };
    if !expr.contains('[') && !expr.contains('.') {
        return Ok(Some(var.slot));
    }
    // mapping/array element: compute the slot with the same helper solc would.
    let Some(inner) = expr.trim().strip_suffix(']') else { return Ok(None) };
    let Some((head, key_expr)) = inner.split_once('[') else { return Ok(None) };
    if head.is_empty() || head.contains(['[', ']']) || key_expr.is_empty() {
        return Ok(None);
    }
    let key_value = match proc.evaluate(key_expr, false) {
        Ok(outcome) => outcome.value,
        Err(_) => return Ok(None),
    };
    let encoding = decoder.type_encoding(&var.type_id).unwrap_or_else(|| "inplace".to_string());
    if encoding == "mapping" {
        let key = match &key_value {
            crate::commands::processor::EvalValue::Bytes(bytes) => MappingKey::Bytes(bytes),
            crate::commands::processor::EvalValue::Text(text) => MappingKey::Text(text),
            other => match int_word(other) {
                Some(word) => MappingKey::Word(word),
                None => return Ok(None),
            },
        };
        return Ok(Some(mapping_slot(key, var.slot)));
    }
    // Python adds `int(key)` to the slot; a negative index wraps nowhere sensible, so it
    // stays unresolved here as Python's `to_bytes` would reject it later.
    let index = match &key_value {
        crate::commands::processor::EvalValue::Int(number) if *number < 0 => return Ok(None),
        crate::commands::processor::EvalValue::Negative(_) => return Ok(None),
        other => match int_word(other) {
            Some(word) => word,
            None => return Ok(None),
        },
    };
    if encoding == "dynamic_array" {
        return Ok(Some(dynamic_array_slot(var.slot).wrapping_add(index)));
    }
    Ok(Some(var.slot.wrapping_add(index)))
}

/// Python's `int(key)` as the 32-byte word `to_bytes(32, "big", signed=key < 0)` writes.
fn int_word(value: &crate::commands::processor::EvalValue) -> Option<U256> {
    use crate::commands::processor::EvalValue;
    match value {
        EvalValue::Word(word) => Some(*word),
        EvalValue::Bool(flag) => Some(U256::from(*flag as u8)),
        EvalValue::Int(number) if *number >= 0 => Some(U256::from(*number as u128)),
        EvalValue::Int(number) => Some(U256::ZERO.wrapping_sub(U256::from(number.unsigned_abs()))),
        EvalValue::Negative(magnitude) => Some(U256::ZERO.wrapping_sub(*magnitude)),
        _ => None,
    }
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[
    ("break", cmd_break),
    ("b", cmd_break),
    ("br", cmd_break),
    ("tbreak", cmd_tbreak),
    ("delete", cmd_delete),
    ("d", cmd_delete),
    ("disable", cmd_disable),
    ("enable", cmd_enable),
    ("watch", cmd_watch),
    ("rwatch", cmd_rwatch),
    ("awatch", cmd_awatch),
];
