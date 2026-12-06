//! Verbs that write to the live VM: `set`, inline assembly, `jump`, and the frame-model
//! re-seating (`reseat`/`bind`) for a pc reached outside solc's calling convention.
//!
//! Ported from `src/chasm_debugger/commands/mutation.py`.

use revm::primitives::U256;

use crate::commands::parsing;
use crate::commands::processor::{CommandProcessor, EvalValue};
use crate::commands::render;
use crate::commands::result::{CmdError, CmdResult, CommandResult};

/// `set var <lvalue> = <value>` plus the low-level `set $pc/$gas/$stack[n]`.
pub fn cmd_set(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let mut body = rest.trim();
    if let Some(stripped) = body.strip_prefix("var ") {
        body = stripped.trim();
    }
    let Some((lhs, rhs)) = body.split_once('=') else {
        return Ok(CommandResult { error: Some("usage: set var <lvalue> = <expression>".to_string()), ..CommandResult::new() });
    };
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    if lhs.starts_with('$') {
        return set_convenience(proc, lhs, rhs);
    }
    // A bare local name is a stack slot, not storage, and has to be written as one.
    if is_identifier(lhs) && proc.is_local(lhs) {
        let value = rhs_value(proc, rhs)?;
        let (_, display) = proc.write_local(lhs, value)?;
        let mut result = CommandResult { mutated: true, ..CommandResult::new() };
        result.add(format!("[yellow]{}[/yellow] = {}", render::escape(lhs), render::escape(&display)));
        return Ok(result);
    }
    // Everything else goes through solc, so packed slots, mappings, structs and arrays
    // are all written correctly without reimplementing the layout rules.
    let assigned = proc.evaluate(&format!("{lhs} = ({rhs})"), true)?;
    match proc.evaluate(lhs, false) {
        Ok(now) => {
            let mut result = CommandResult { mutated: true, ..CommandResult::new() };
            result.add(format!("[yellow]{}[/yellow] = {}", render::escape(lhs), render::escape(&now.display)));
            Ok(result)
        }
        Err(_) => {
            let mut result = CommandResult { mutated: true, ..CommandResult::new() };
            result.add(format!("[yellow]{}[/yellow] set  [dim](gas {})[/dim]", render::escape(lhs), assigned.gas_used));
            Ok(result)
        }
    }
}

fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) if first.is_alphabetic() || first == '_' || first == '$' => {}
        _ => return false,
    }
    characters.all(|character| character.is_alphanumeric() || character == '_' || character == '$')
}

/// A decimal or 0x-hex literal parses without solc; anything else evaluates.
fn rhs_value(proc: &mut CommandProcessor, rhs: &str) -> Result<U256, CmdError> {
    let text = rhs.trim();
    if let Some(value) = parsing::unsigned_literal(text) {
        return Ok(value);
    }
    let outcome = proc.evaluate(text, false)?;
    eval_to_word(&outcome.value)
}

fn eval_to_word(value: &EvalValue) -> Result<U256, CmdError> {
    match value {
        EvalValue::Word(word) => Ok(*word),
        EvalValue::Int(number) if *number >= 0 => Ok(U256::from(*number as u128)),
        EvalValue::Int(number) => Err(CmdError::Fatal(format!("can't convert negative int to unsigned ({number})"))),
        EvalValue::Bool(flag) => Ok(U256::from(*flag as u8)),
        EvalValue::Text(text) => text
            .parse::<U256>()
            .map_err(|_| CmdError::ValueError(format!("invalid literal for int() with base 10: {}", parsing::python_repr(text)))),
        EvalValue::Negative(magnitude) => Err(CmdError::Fatal(format!("can't convert negative int to unsigned (-{magnitude})"))),
        EvalValue::Bytes(bytes) => Err(CmdError::ValueError(format!("invalid literal for int() with base 10: {}", crate::decode::python_bytes_repr(bytes)))),
        EvalValue::None => Err(CmdError::ValueError("int() argument must be a string, a bytes-like object or a real number, not 'NoneType'".to_string())),
        EvalValue::List(_) => Err(CmdError::ValueError("int() argument must be a string, a bytes-like object or a real number, not 'list'".to_string())),
    }
}

fn set_convenience(proc: &mut CommandProcessor, lhs: &str, rhs: &str) -> CmdResult {
    let value = rhs_value(proc, rhs)?;
    let name = &lhs[1..];
    let mut result = CommandResult { mutated: true, ..CommandResult::new() };
    if name == "pc" {
        proc.set_pc(usize::try_from(value).unwrap_or(usize::MAX))?;
        result.add(format!("[yellow]$pc = 0x{value:x}[/yellow]"));
        return Ok(result);
    }
    if name == "gas" {
        let gas = u64::try_from(value).unwrap_or(u64::MAX);
        proc.set_gas(gas)?;
        result.add(format!("[yellow]$gas = {}[/yellow]", super::values::grouped(gas)));
        return Ok(result);
    }
    if let Some(index) = stack_index(name) {
        proc.write_stack(index, value)?;
        result.add(format!("[yellow]$stack[{index}] = 0x{value:x}[/yellow]"));
        return Ok(result);
    }
    if let Some(offset) = bracket_number(name, "mem") {
        proc.write_memory(usize::try_from(offset).unwrap_or(usize::MAX), value.to_be_bytes::<32>().to_vec())?;
        result.add(format!("[yellow]memory[0x{offset:x}] = 0x{value:x}[/yellow]"));
        return Ok(result);
    }
    if let Some(slot) = bracket_number(name, "storage") {
        proc.write_storage(slot, value)?;
        result.add(format!("[yellow]storage[0x{slot:x}] = 0x{value:x}[/yellow]"));
        return Ok(result);
    }
    Ok(CommandResult { error: Some(format!("unknown convenience variable {lhs}")), ..CommandResult::new() })
}

fn stack_index(name: &str) -> Option<usize> {
    let inside = name.strip_prefix("stack[")?.strip_suffix(']')?;
    if inside.is_empty() || !inside.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    inside.parse().ok()
}

fn bracket_number(name: &str, prefix: &str) -> Option<U256> {
    let inside = name.strip_prefix(prefix)?.strip_prefix('[')?.strip_suffix(']')?;
    if inside.starts_with("0x") || inside.starts_with("0X") {
        if inside.len() > 2 && inside[2..].chars().all(|character| character.is_ascii_hexdigit()) {
            return U256::from_str_radix(&inside[2..], 16).ok();
        }
        return None;
    }
    if !inside.is_empty() && inside.chars().all(|character| character.is_ascii_digit()) {
        return U256::from_str_radix(inside, 10).ok();
    }
    None
}

pub fn cmd_jump(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    if args.is_empty() {
        return Ok(CommandResult { error: Some("usage: jump <pc>".to_string()), ..CommandResult::new() });
    }
    let pc = parsing::integer(&args[0], "jump")? as usize;
    proc.set_pc(pc)?;
    let mut result = CommandResult { mutated: true, ..CommandResult::new() };
    result.add(format!("[yellow]program counter set to 0x{pc:x}[/yellow]"));
    Ok(result)
}

/// `reseat [<entry_sp>] [--push]`: name the frame at the current pc.
pub fn cmd_reseat(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let push = args.iter().any(|argument| argument == "--push");
    let positional: Vec<&String> = args.iter().filter(|argument| !argument.starts_with('-')).collect();
    let entry_sp = match positional.first() {
        Some(text) => Some(parsing::integer(text, "reseat")?),
        None => None,
    };
    let (name, base, _depth) = proc.reseat(entry_sp, push)?;
    let verb = if push { "pushed frame" } else { "reseated to" };
    let mut result = CommandResult { mutated: true, ..CommandResult::new() };
    result.add(format!("[yellow]{verb} {}[/yellow] [dim](frame base sp={base})[/dim]", render::escape(&name)));
    Ok(result)
}

/// `bind <local> = $stack[<n>]`: pin a local to a stack slot by hand.
pub fn cmd_bind(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let body = rest.trim();
    let (lhs, rhs) = match body.split_once('=') {
        Some((lhs, rhs)) => (lhs.to_string(), rhs.to_string()),
        None => match parsing::split_verb(body) {
            (lhs, rhs) if !rhs.is_empty() => (lhs.to_string(), rhs.to_string()),
            _ => return Ok(CommandResult { error: Some("usage: bind <local> = $stack[<n>]".to_string()), ..CommandResult::new() }),
        },
    };
    let name = lhs.trim();
    let rhs = rhs.trim();
    let Some(index) = bind_index(rhs) else {
        return Ok(CommandResult {
            error: Some("usage: bind <local> = $stack[<n>]  (n counts from the top, as the STACK pane shows)".to_string()),
            ..CommandResult::new()
        });
    };
    if name.is_empty() {
        return Ok(CommandResult {
            error: Some("usage: bind <local> = $stack[<n>]  (n counts from the top, as the STACK pane shows)".to_string()),
            ..CommandResult::new()
        });
    }
    let (_, index, display, available) = proc.bind(name, index)?;
    let tail = if available { String::new() } else { "  [dim](still unavailable here)[/dim]".to_string() };
    let mut result = CommandResult { mutated: true, ..CommandResult::new() };
    result.add(format!(
        "[yellow]{}[/yellow] = {} [dim](from $stack[{index}])[/dim]{tail}",
        render::escape(name),
        render::escape(&display)
    ));
    Ok(result)
}

fn bind_index(text: &str) -> Option<i64> {
    let raw = match text.strip_prefix('$') {
        Some(rest) => rest,
        None => text,
    };
    let inside = raw.strip_prefix("stack[")?.strip_suffix(']')?;
    if inside.is_empty() || !inside.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    inside.parse().ok()
}

/// `asm <yul>`: run inline assembly against the frame we are stopped in.
pub fn cmd_asm(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let source = rest.trim();
    if source.is_empty() {
        return Ok(CommandResult {
            error: Some("usage: asm <yul>, e.g. `asm mstore(0x80, 1)`; `help assembly` lists the builtins".to_string()),
            ..CommandResult::new()
        });
    }
    let substituted = proc.substitute(source)?;
    proc.assemble(&substituted)
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[
    ("set", cmd_set),
    ("asm", cmd_asm),
    ("assembly", cmd_asm),
    ("yul", cmd_asm),
    ("jump", cmd_jump),
    ("reseat", cmd_reseat),
    ("bind", cmd_bind),
];
