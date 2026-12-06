//! Looking at things: expressions, memory, the backtrace, source and disassembly.
//!
//! Ported from `src/chasm_debugger/commands/inspecting.py`.

use revm::primitives::U256;

use crate::commands::parsing;
use crate::commands::processor::{CommandProcessor, EvalValue, build_line_indexes};
use crate::commands::result::{CmdError, CmdResult, CommandResult};
use crate::commands::render;
use crate::commands::values::memory_region;
use crate::session::provenance::{Origin, WhyResult, why_stack};

pub fn cmd_print(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let expr = rest.trim();
    if expr.is_empty() {
        return Ok(CommandResult { error: Some("usage: print <solidity expression>".to_string()), ..CommandResult::new() });
    }
    let result = proc.evaluate(expr, false)?;
    proc.history.push(result.clone());
    let mut out = CommandResult::new();
    out.add(format!(
        "[bold]${}[/bold] = {}  [dim]({})[/dim]",
        proc.history.len(),
        render::escape(&result.display),
        result.type_name
    ));
    Ok(out)
}

/// gdb's `call`: evaluate and KEEP the side effects.
pub fn cmd_call(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let expr = rest.trim();
    if expr.is_empty() {
        return Ok(CommandResult { error: Some("usage: call <solidity expression>".to_string()), ..CommandResult::new() });
    }
    let result = proc.evaluate(expr, true)?;
    if result.void {
        let mut out = CommandResult { mutated: true, ..CommandResult::new() };
        out.add(format!("[green]done[/green] [dim](gas {})[/dim]", result.gas_used));
        return Ok(out);
    }
    proc.history.push(result.clone());
    let mut out = CommandResult { mutated: true, ..CommandResult::new() };
    out.add(format!(
        "[bold]${}[/bold] = {}  [dim]({})[/dim]",
        proc.history.len(),
        render::escape(&result.display),
        result.type_name
    ));
    Ok(out)
}

pub fn cmd_ptype(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let expr = rest.trim();
    if expr.is_empty() {
        return Ok(CommandResult { error: Some("usage: ptype <expression>".to_string()), ..CommandResult::new() });
    }
    let type_name = proc.type_of(expr)?;
    let mut out = CommandResult::new();
    out.add(format!("type = [bold]{type_name}[/bold]"));
    Ok(out)
}

pub fn cmd_display(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let expr = rest.trim();
    if expr.is_empty() {
        return Ok(CommandResult { lines: proc.render_displays(), ..CommandResult::new() });
    }
    proc.display_counter += 1;
    let number = proc.display_counter;
    proc.displays.push((number, expr.to_string()));
    let mut rendered = proc.render_displays();
    let last = rendered.pop();
    Ok(CommandResult { lines: last.into_iter().collect(), ..CommandResult::new() })
}

pub fn cmd_undisplay(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let mut out = CommandResult::new();
    if args.is_empty() {
        proc.displays.clear();
        out.add("all displays removed");
        return Ok(out);
    }
    let targets: Vec<i64> = parsing::breakpoint_numbers(args, "undisplay")?;
    proc.displays.retain(|(number, _)| !targets.iter().any(|target| *target >= 0 && *target as u64 == *number));
    out.add("removed");
    Ok(out)
}

/// gdb's `x/NFU addr` over EVM memory.
///
/// Like gdb, an `x` with no address (or a bare format such as `x/4xg`) resumes just past
/// the last examination and reuses its format.
pub fn cmd_examine(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let snap = proc.require_stop()?;
    let mut spec = String::new();
    let mut addr_text = String::new();
    let trimmed = rest.trim();
    if !trimmed.is_empty() {
        let (first, remainder) = parsing::split_verb(trimmed);
        if first.starts_with('/') {
            spec = first.to_string();
            addr_text = remainder.to_string();
        } else {
            addr_text = trimmed.to_string();
        }
    }
    if spec.is_empty() {
        spec = proc.last_x_spec.clone().unwrap_or_else(|| "/8xg".to_string());
    }
    let Some(format) = parsing::x_format(&spec) else {
        return Ok(CommandResult { error: Some(format!("bad format {}; try x/32xb 0x40", parsing::python_repr(&spec))), ..CommandResult::new() });
    };
    let count = format.count.unwrap_or(8) as usize;
    let fmt = format.format;
    let unit = parsing::unit_size(format.unit);

    let offset = if !addr_text.is_empty() {
        match proc.evaluate(addr_text.trim(), false) {
            Ok(outcome) => match eval_usize(&outcome.value) {
                Some(value) => value,
                None => parsing::python_int(addr_text.trim())? as usize,
            },
            Err(_) => parsing::python_int(addr_text.trim())? as usize,
        }
    } else {
        proc.last_x_next
    };

    let total = count.saturating_mul(unit);
    proc.last_x_spec = Some(spec);
    proc.last_x_next = offset.saturating_add(total);
    let data = proc.read_memory(offset, total)?;
    let mut result = CommandResult::new();
    if fmt == 's' {
        let bytes = data.split(|byte| *byte == 0).next().unwrap_or(&[]);
        let text = String::from_utf8_lossy(bytes).to_string();
        result.add(format!("0x{offset:04x}: \"{}\"", render::escape(&text)));
        return Ok(result);
    }
    let mut per_row = if unit <= 32 { (32 / unit).max(1).min(count) } else { 1 };
    if unit == 1 {
        per_row = 16;
    }
    let step = per_row.saturating_mul(unit).max(1);
    let mut row_start = 0usize;
    while row_start < total {
        let chunk = &data[row_start.min(data.len())..(row_start + step).min(data.len())];
        let mut cells: Vec<String> = Vec::new();
        for cell in chunk.chunks(unit.max(1)) {
            let value = U256::from_be_slice(cell);
            match fmt {
                'd' => cells.push(signed_bytes(cell).to_string()),
                'u' => cells.push(value.to_string()),
                'o' => cells.push(format!("0o{:o}", value)),
                't' => cells.push(format!("0b{value:b}")),
                'c' => cells.push(cell.iter().map(|byte| if (32..127).contains(byte) { *byte as char } else { '.' }).collect()),
                _ => cells.push(format!("{:0width$x}", value, width = cell.len() * 2)),
            }
        }
        let row_addr = offset.saturating_add(row_start);
        let annotation = if row_addr >= snap.memory_size { "beyond memory" } else { memory_region(row_addr) };
        let mut line = format!("[cyan]0x{:04x}[/cyan]: {}", offset + row_start, cells.join(" "));
        if !annotation.is_empty() {
            line.push_str(&format!("  [dim]{annotation}[/dim]"));
        }
        result.add(line);
        row_start += step;
    }
    if offset.saturating_add(total) > snap.memory_size {
        result.add(format!("[dim](memory is {} bytes; the rest reads as zero)[/dim]", snap.memory_size));
    }
    Ok(result)
}

/// Python's `f"pc 0x{pc:x}"`: a negative sentinel prints `0x-1`, not two's complement.
fn pc_text(pc: i64) -> String {
    if pc < 0 {
        format!("pc 0x{pc}")
    } else {
        format!("pc 0x{pc:x}")
    }
}

fn eval_usize(value: &EvalValue) -> Option<usize> {
    match value {
        EvalValue::Word(word) => usize::try_from(*word).ok(),
        EvalValue::Int(value) => usize::try_from(*value).ok(),
        EvalValue::Bool(flag) => Some(*flag as usize),
        EvalValue::Text(text) => text.parse::<usize>().ok(),
        _ => None,
    }
}

/// `int.from_bytes(word, "big", signed=True)` for a 1-, 2-, 4- or 8-byte cell.
fn signed_bytes(cell: &[u8]) -> i128 {
    let mut bytes = [0u8; 16];
    let tail = &cell[cell.len().saturating_sub(16)..];
    bytes[16 - tail.len()..].copy_from_slice(tail);
    let mut value = i128::from_be_bytes(bytes);
    if !cell.is_empty() && cell[0] & 0x80 != 0 {
        let bits = cell.len() as u32 * 8;
        value -= 1i128 << bits;
    }
    value
}

pub fn cmd_backtrace(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    let snap = proc.require_stop()?;
    let mut result = CommandResult::new();
    for row in &snap.backtrace {
        let marker = if row.index == proc.selected_row { "[bold yellow]->[/bold yellow]" } else { "  " };
        let colour = if row.kind == "solidity" { "cyan" } else { "magenta" };
        let key = row.source_key.clone().or_else(|| snap.source_key.clone()).unwrap_or_else(|| "?".to_string());
        let where_ = if row.line != 0 { format!("{key}:{}", row.line) } else { pc_text(row.pc) };
        let detail = if row.detail.is_empty() { String::new() } else { format!(" [dim][{}][/dim]", row.detail) };
        result.add(format!(
            "{marker} [dim]#{}[/dim] [{colour}]{}[/{colour}] at [green]{where_}[/green]{detail}",
            row.index,
            render::escape(&row.name)
        ));
    }
    Ok(result)
}

/// `find <hex>` — every offset in the running code where the byte pattern occurs.
pub fn cmd_find(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    proc.require_stop()?;
    if args.is_empty() {
        return Ok(CommandResult { error: Some("usage: find <hex>   e.g. find 60515255".to_string()), ..CommandResult::new() });
    }
    let pattern = args[0].to_lowercase();
    let pattern = pattern.strip_prefix("0x").unwrap_or(&pattern).to_string();
    if pattern.is_empty() || pattern.len() % 2 != 0 || !pattern.chars().all(|character| character.is_ascii_hexdigit()) {
        return Ok(CommandResult { error: Some(format!("not a hex pattern: {}", parsing::python_repr(&args[0]))), ..CommandResult::new() });
    }
    let found = proc.find_needle(&pattern)?;
    let name = proc.snapshot().and_then(|snap| snap.contract_name.clone()).unwrap_or_else(|| "the running code".to_string());
    if found.hits.is_empty() {
        let mut result = CommandResult::new();
        result.add(format!("[dim]no occurrence of {pattern} in {name}[/dim]"));
        return Ok(result);
    }
    let mut result = CommandResult::new();
    result.add(format!("[dim]{} occurrence(s) of {pattern} in {name}[/dim]", found.total));
    for hit in found.hits.iter().take(20) {
        let mut flags: Vec<String> = Vec::new();
        if hit.jumpdest {
            flags.push("JUMPDEST".to_string());
        } else if hit.instruction_aligned {
            flags.push("aligned".to_string());
        } else {
            flags.push("inside operand".to_string());
        }
        if let Some(nearest) = hit.nearest_jumpdest {
            flags.push(format!("jump via 0x{nearest:04x}"));
        }
        let line = if hit.line != 0 { format!(" [dim]L{}[/dim]", hit.line) } else { String::new() };
        result.add(format!(
            "  [cyan]0x{:04x}[/cyan]  {}  [dim]({})[/dim]{line}",
            hit.pc,
            render::escape(&hit.text),
            flags.join(", ")
        ));
    }
    if found.total > found.hits.len() {
        result.add(format!("[dim]... and {} more[/dim]", found.total - found.hits.len()));
    }
    Ok(result)
}

/// `provenance on|off|status` — opt-in per-opcode recording for `why`.
pub fn cmd_provenance(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    if args.is_empty() || !matches!(args[0].as_str(), "on" | "off" | "status") {
        return Ok(CommandResult { error: Some("usage: provenance on|off|status".to_string()), ..CommandResult::new() });
    }
    if matches!(args[0].as_str(), "on" | "off") {
        proc.session.provenance.enabled = args[0] == "on";
    }
    let state = if proc.session.provenance.enabled { "on" } else { "off" };
    let mut result = CommandResult::new();
    result.add(format!(
        "[yellow]provenance recording {state}[/yellow] [dim]({} opcode(s) recorded)[/dim]",
        proc.session.provenance.records.len()
    ));
    Ok(result)
}

/// `why N` — what produced the value in `$stack[N]` (0 = top).
///
/// Walks the recording newest→oldest: constants, DUP/SWAP copies, consumed
/// operands, MSTORE→MLOAD and SSTORE→SLOAD chains, calldata windows, and the
/// frame-entry slots anything else traces back to.
pub fn cmd_why(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let snap = proc.require_stop()?;
    let Some(argument) = args.first() else {
        return Ok(CommandResult { error: Some("usage: why <stack index, 0 = top>".to_string()), ..CommandResult::new() });
    };
    let index = match why_index(argument)? {
        Some(index) => index,
        None => return Ok(CommandResult { error: Some("usage: why <stack index, 0 = top>".to_string()), ..CommandResult::new() }),
    };
    if proc.session.provenance.records.is_empty() {
        return Ok(CommandResult { error: Some("nothing recorded; `provenance on` first, then navigate".to_string()), ..CommandResult::new() });
    }

    let bottom_up: Vec<U256> = snap.stack.iter().rev().copied().collect();
    let origins = match why_stack(&proc.session.provenance.records, snap.depth, &bottom_up, index) {
        WhyResult::Error(error) => return Ok(CommandResult { error: Some(error), ..CommandResult::new() }),
        // Python indexes `origin["via"]` on the bare early dict; `execute` reports the
        // resulting KeyError verbatim, so the command does too.
        WhyResult::Unknown(_) => return Ok(CommandResult { error: Some("KeyError: 'via'".to_string()), ..CommandResult::new() }),
        WhyResult::Origins { origins, .. } => origins,
    };
    let mut out = CommandResult::new();
    out.add(format!("[dim]why $stack[{index}] ({} origin(s)):[/dim]", origins.len()));
    for origin in &origins {
        let Origin::Known { kind, detail, value, via } = origin else {
            return Ok(CommandResult { error: Some("KeyError: 'via'".to_string()), ..CommandResult::new() });
        };
        let chain = via.iter().take(6).map(|(pc, op)| format!("0x{pc:04x} {op}")).collect::<Vec<_>>().join(" <- ");
        let more = if via.len() > 6 { " …" } else { "" };
        let mut line = format!("  [{kind}] {}", render::escape(detail));
        if let Some(value) = value.as_deref().filter(|value| !value.is_empty()) {
            let head: String = value.chars().take(18).collect();
            line.push_str(&format!(" = {head}…"));
        }
        if !chain.is_empty() {
            line.push_str(&format!("  [dim]{chain}{more}[/dim]"));
        }
        out.add(line);
    }
    Ok(out)
}

/// Python's `args[0].lstrip("-").isdigit()` gate plus `int(args[0])`.
///
/// `None` is the usage line; a token that passes the digit gate but Python's `int`
/// rejects (only reachable with several leading `-`) raises the same `ValueError`.
fn why_index(argument: &str) -> Result<Option<i64>, CmdError> {
    let digits = argument.trim_start_matches('-');
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    argument.parse::<i64>().map(Some).map_err(|_| {
        CmdError::ValueError(format!("invalid literal for int() with base 10: {}", parsing::python_repr(argument)))
    })
}

/// `parity [Contract] 0x<hex>` — prove the compiled runtime matches a deployment.
pub fn cmd_parity(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let snap = proc.require_stop()?;
    let mut hex_arg: Option<String> = None;
    let mut contract: Option<String> = None;
    for arg in args {
        if arg.to_lowercase().starts_with("0x") && arg.len() > 2 {
            hex_arg = Some(arg[2..].to_string());
        } else if arg.chars().all(|character| character.is_ascii_hexdigit()) && arg.len() % 2 == 0 && !arg.is_empty() {
            hex_arg = Some(arg.clone());
        } else {
            contract = Some(arg.clone());
        }
    }
    let Some(hex_arg) = hex_arg else {
        return Ok(CommandResult { error: Some("usage: parity [Contract] 0x<deployed runtime hex>".to_string()), ..CommandResult::new() });
    };
    let reference = match crate::artifact::hex_decode(&hex_arg) {
        Ok(reference) => reference,
        Err(_) => {
            let head: String = hex_arg.chars().take(16).collect();
            return Ok(CommandResult { error: Some(format!("not hex: {head}…")), ..CommandResult::new() });
        }
    };
    let name = contract.or_else(|| snap.contract_name.clone());
    let artifact = name.as_deref().and_then(|name| proc.session.project().artifact(name)).cloned();
    let Some(artifact) = artifact.filter(|artifact| !artifact.deployed_bytecode.is_empty()) else {
        let shown = match name.as_deref() {
            Some(name) => parsing::python_repr(name),
            None => "None".to_string(),
        };
        return Ok(CommandResult { error: Some(format!("no compiled artifact for {shown}")), ..CommandResult::new() });
    };
    let verdict = crate::artifact::compare_runtime(&artifact, &reference);
    let mut result = CommandResult::new();
    if verdict.matched {
        result.add(format!(
            "[green]runtime matches {0}[/green] [dim](compiled {1}B, reference {2}B; metadata/immutables ignored)[/dim]",
            artifact.name, verdict.compiled_size, verdict.reference_size
        ));
    } else {
        result.add(format!(
            "[bold red]runtime DIVERGES from {0}[/bold red] at 0x{1:04x} [dim](compiled {2}B, reference {3}B; every pc past this point describes a different program — rebuild with the deployed solc/flags)[/dim]",
            artifact.name,
            verdict.first_diff_offset.unwrap_or(0),
            verdict.compiled_size,
            verdict.reference_size
        ));
    }
    Ok(result)
}

pub fn cmd_frame(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let snap = proc.require_stop()?;
    if args.is_empty() {
        return Ok(CommandResult { lines: proc.describe_stop(&snap), ..CommandResult::new() });
    }
    let digits = args[0].trim_start_matches('-');
    if digits.is_empty() || !digits.chars().all(|character| character.is_ascii_digit()) {
        return Err(CmdError::Session(format!("frame takes a number, not {}; see `bt`", parsing::python_repr(&args[0]))));
    }
    let index: i64 = args[0].parse().unwrap_or(-1);
    let rows = &snap.backtrace;
    if index < 0 || index as usize >= rows.len() {
        return Ok(CommandResult { error: Some(format!("no frame #{index}")), ..CommandResult::new() });
    }
    let index = index as usize;
    proc.selected_row = index;
    let row = &rows[index];
    proc.selected_frame = Some(row.evm_index);
    proc.selected_internal = (row.internal_index >= 0).then_some(row.internal_index as usize);
    let where_ = if row.line != 0 {
        format!("{}:{}", row.source_key.clone().or_else(|| snap.source_key.clone()).unwrap_or_default(), row.line)
    } else {
        pc_text(row.pc)
    };
    let mut result = CommandResult::new();
    result.add(format!("#{}  [cyan]{}[/cyan] at [green]{where_}[/green]", row.index, render::escape(&row.name)));
    Ok(result)
}

pub fn cmd_up(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    move_frame(proc, 1)
}

pub fn cmd_down(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    move_frame(proc, -1)
}

/// `up` moves toward the caller, `down` toward the callee, as in gdb.
fn move_frame(proc: &mut CommandProcessor, delta: i64) -> CmdResult {
    let snap = proc.require_stop()?;
    let target = proc.selected_row as i64 + delta;
    if target < 0 || target as usize >= snap.backtrace.len() {
        return Ok(CommandResult {
            error: Some(if delta > 0 { "already at the outermost frame" } else { "already at the innermost frame" }.to_string()),
            ..CommandResult::new()
        });
    }
    cmd_frame(proc, &[target.to_string()], "")
}

pub fn cmd_list(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let snap = proc.snapshot().cloned();
    let source_key = snap
        .as_ref()
        .and_then(|snapshot| snapshot.source_key.clone())
        .or_else(|| proc.session.project().sources.keys().next().cloned());
    let mut centre = snap.as_ref().map(|snapshot| snapshot.line).filter(|line| *line != 0).unwrap_or(1);
    if let Some(first) = args.first() {
        if let Some((key, line_text)) = first.rsplit_once(':') {
            centre = line_text.parse().map_err(|_| CmdError::ValueError(format!("invalid literal for int() with base 10: {}", parsing::python_repr(line_text))))?;
            // `list File.sol:12` lists that file, as the reference does.
            return list_source(proc, Some(key), centre);
        } else if first.chars().all(|character| character.is_ascii_digit()) {
            centre = first.parse().unwrap_or(centre);
        }
    }
    list_source(proc, source_key.as_deref(), centre)
}

fn list_source(proc: &mut CommandProcessor, source_key: Option<&str>, centre: usize) -> CmdResult {
    let lines = proc.source_lines(source_key);
    if lines.is_empty() {
        return Ok(CommandResult { error: Some(format!("no source for {}", source_key.unwrap_or(""))), ..CommandResult::new() });
    }
    let snap = proc.snapshot().cloned();
    let start = centre.saturating_sub(5).max(1);
    let end = lines.len().min(start + 10);
    let mut result = CommandResult::new();
    result.add(format!("[dim]{}[/dim]", source_key.unwrap_or("")));
    let exec_lines = executable_lines(proc, snap.as_ref());
    for n in start..=end {
        let here = snap.as_ref().is_some_and(|snapshot| n == snapshot.line);
        let gutter = if here {
            "[bold yellow]->[/bold yellow]"
        } else if exec_lines.contains(&n) {
            "[dim] .[/dim]"
        } else {
            "  "
        };
        let body = render::escape(&lines[n - 1]);
        result.add(format!("{gutter} [dim]{n:>4}[/dim]  {}", if here { format!("[bold]{body}[/bold]") } else { body }));
    }
    proc.last_list_line = end;
    Ok(result)
}

fn executable_lines(proc: &CommandProcessor, snap: Option<&crate::session::evm::SnapshotView>) -> std::collections::BTreeSet<usize> {
    let Some(snap) = snap else { return Default::default() };
    let Some(contract) = snap.contract_name.as_deref() else { return Default::default() };
    let Some(artifact) = proc.session.project().artifact(contract) else { return Default::default() };
    if artifact.deployed_source_map.is_empty() {
        return Default::default();
    }
    let indexes = build_line_indexes(proc.session.project());
    let pcmap = crate::mapping::PcMap::new(&artifact.deployed_bytecode, &artifact.deployed_source_map, &indexes);
    pcmap.executable_lines(snap.file_id).into_iter().collect()
}

pub fn cmd_disassemble(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    proc.require_stop()?;
    let rows = proc.inspect_disassembly(8, 20)?;
    let mut result = CommandResult::new();
    for row in rows {
        let marker = if row.current { "[bold yellow]=>[/bold yellow]" } else { "  " };
        let (label, close) = if row.jumpdest { ("[magenta]", "[/magenta]") } else { ("", "") };
        let line = if row.line != 0 { format!(" [dim]L{}[/dim]", row.line) } else { String::new() };
        result.add(format!("{marker} [cyan]{:04x}[/cyan]  {label}{}{close}{line}", row.pc, row.text));
    }
    Ok(result)
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[
    ("print", cmd_print),
    ("p", cmd_print),
    ("inspect", cmd_print),
    ("call", cmd_call),
    ("ptype", cmd_ptype),
    ("display", cmd_display),
    ("undisplay", cmd_undisplay),
    ("x", cmd_examine),
    ("backtrace", cmd_backtrace),
    ("bt", cmd_backtrace),
    ("where", cmd_backtrace),
    ("frame", cmd_frame),
    ("f", cmd_frame),
    ("up", cmd_up),
    ("down", cmd_down),
    ("list", cmd_list),
    ("l", cmd_list),
    ("disassemble", cmd_disassemble),
    ("disas", cmd_disassemble),
    ("find", cmd_find),
    ("parity", cmd_parity),
    ("provenance", cmd_provenance),
    ("why", cmd_why),
];

/// Kept for callers that want the memory annotation without the examine loop.
pub fn region(offset: usize) -> &'static str {
    memory_region(offset)
}
