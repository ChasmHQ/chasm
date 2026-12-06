//! `info <topic>`: the state of the machine, the frame, and the contract.
//!
//! Ported from `src/chasm_debugger/commands/info.py`. `registers`, `frame`, `args`,
//! `locals`, `address` and `breakpoints` are gdb's. `storage`, `gas`, `logs`, `sources`
//! and `functions` have no gdb equivalent and are ours.

use crate::commands::processor::{CommandProcessor, build_line_indexes};
use crate::commands::render;
use crate::commands::result::{CmdResult, CommandResult};
use crate::commands::values::{addr, calldata, event_name, grouped, python_bool, short, wei};
use crate::decode::{ArgValue, decode_calldata};

/// Topics and aliases accepted by `info`, also used by the TUI's Tab completion.
pub const INFO_TOPICS: &[&str] = &[
    "registers", "r", "reg", "breakpoints", "b", "break", "watchpoints", "frame",
    "args", "locals", "storage", "gas", "logs", "sources", "functions", "address",
];

pub fn cmd_info(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    if args.is_empty() {
        return Ok(CommandResult {
            error: Some(
                "usage: info <registers|breakpoints|frame|args|locals|storage|gas|logs|sources|functions|address|watchpoints>"
                    .to_string(),
            ),
            ..CommandResult::new()
        });
    }
    let topic = args[0].as_str();
    let rest = &args[1..];
    match topic {
        "registers" | "r" | "reg" => info_registers(proc),
        "breakpoints" | "b" | "break" | "watchpoints" => info_breakpoints(proc),
        "frame" => info_frame(proc),
        "args" => info_args(proc),
        "locals" => info_locals(proc),
        "storage" => info_storage(proc, rest),
        "gas" => info_gas(proc),
        "logs" => info_logs(proc),
        "sources" => info_sources(proc),
        "functions" => info_functions(proc, rest),
        "address" => crate::commands::symbols::info_address(proc, rest),
        _ => Ok(CommandResult { error: Some(format!("unknown info topic {}", crate::commands::parsing::python_repr(topic))), ..CommandResult::new() }),
    }
}

fn info_registers(proc: &mut CommandProcessor) -> CmdResult {
    let snap = proc.require_stop()?;
    let mut result = CommandResult::new();
    let rows: Vec<(&str, String)> = vec![
        ("pc", format!("0x{:04x}", snap.pc)),
        ("opcode", format!("{} (0x{:02x})", snap.mnemonic, snap.opcode)),
        ("gas", format!("{} remaining / {} used of {}", grouped(snap.gas_remaining), grouped(snap.gas_used), grouped(snap.gas_limit))),
        ("refund", grouped(snap.gas_refund)),
        ("depth", snap.depth.to_string()),
        ("sp", format!("{} items", snap.stack.len())),
        ("memory", format!("{} bytes", grouped(snap.memory_size))),
        ("calldatasize", format!("{} bytes", grouped(snap.calldata.len()))),
        ("address", addr(snap.address.as_slice())),
        ("code", addr(snap.code_address.as_slice())),
        ("msg.sender", addr(snap.sender.as_slice())),
        ("msg.value", wei(snap.value)),
        ("tx.origin", addr(snap.origin.as_slice())),
        ("static", if snap.is_static { "yes" } else { "no" }.to_string()),
        ("step", snap.step.to_string()),
    ];
    for (name, value) in rows {
        result.add(format!("[cyan]{name:<12}[/cyan] {value}"));
    }
    Ok(result)
}

fn info_breakpoints(proc: &mut CommandProcessor) -> CmdResult {
    let rows = proc.session.breakpoints.listing();
    let mut result = CommandResult::new();
    if rows.is_empty() {
        result.add("[dim]no breakpoints or watchpoints[/dim]");
        return Ok(result);
    }
    result.add("[dim]Num Type     What[/dim]");
    for row in rows {
        result.add(render::escape(&row));
    }
    Ok(result)
}

fn info_frame(proc: &mut CommandProcessor) -> CmdResult {
    let info = proc.inspect_frame_info()?;
    let mut result = CommandResult::new();
    let artifact = match &info.artifact {
        Some(name) => name.clone(),
        None => "None".to_string(),
    };
    let rows: Vec<(&str, String)> = vec![
        ("depth", info.depth.to_string()),
        ("kind", info.kind.clone()),
        ("artifact", artifact),
        ("is_static", python_bool(info.is_static).to_string()),
        ("gas_remaining", info.gas_remaining.to_string()),
    ];
    for (key, value) in rows {
        result.add(format!("[cyan]{key:<14}[/cyan] {value}"));
    }
    // Python's `session.estimations`; transact-driven sessions never estimate.
    let estimations: usize = 0;
    if estimations != 0 {
        result.add(format!(
            "[cyan]{:<14}[/cyan] {estimations} gas-estimation pass(es) skipped [dim](they re-run the tx; not debugged)[/dim]",
            "estimates"
        ));
    }
    let rows: Vec<(&str, String)> = vec![
        ("address", addr(info.address.as_slice())),
        ("code_address", addr(info.code_address.as_slice())),
        ("sender", addr(info.sender.as_slice())),
    ];
    for (key, value) in rows {
        result.add(format!("[cyan]{key:<14}[/cyan] {value}"));
    }
    result.add(format!("[cyan]{:<14}[/cyan] {}", "value", wei(info.value)));
    result.add(format!("[cyan]{:<14}[/cyan] {}", "calldata", calldata(&info.calldata, 128)));
    if !info.internal.is_empty() {
        let chain = info.internal.iter().rev().cloned().collect::<Vec<_>>().join(" <- ");
        result.add(format!("[cyan]{:<14}[/cyan] {chain}", "internal"));
    }
    Ok(result)
}

fn info_args(proc: &mut CommandProcessor) -> CmdResult {
    let snap = proc.require_stop()?;
    let params: Vec<crate::session::evm::LocalRow> = proc.read_locals()?.into_iter().filter(|row| row.kind == "param").collect();
    if !params.is_empty() {
        // The arguments of the frame we are *in*, which for an internal call is not what
        // calldata holds.
        let name = snap.backtrace.get(proc.selected_row).map(|row| row.name.clone()).unwrap_or_default();
        let mut result = CommandResult::new();
        result.add(format!("[bold cyan]{}[/bold cyan]", render::escape(&name)));
        for row in params {
            let body = if row.available {
                format!("[bold]{}[/bold]", render::escape(&row.value))
            } else {
                format!("[dim]{}[/dim]", render::escape(&row.value))
            };
            result.add(format!("  [cyan]{:<14}[/cyan] [dim]{:<18}[/dim] = {body}", row.name, row.type_label));
        }
        return Ok(result);
    }
    let info = proc.inspect_frame_info()?;
    let artifact = snap.contract_name.as_deref().and_then(|name| proc.session.project().artifact(name)).cloned();
    let Some(artifact) = artifact else {
        let mut result = CommandResult::new();
        result.add("[dim]no ABI for this frame[/dim]");
        return Ok(result);
    };
    let Some((signature, decoded_params)) = decode_calldata(&artifact.abi, &info.calldata) else {
        let mut result = CommandResult::new();
        result.add("[dim]calldata does not match any function in the ABI[/dim]");
        return Ok(result);
    };
    let mut result = CommandResult::new();
    result.add(format!("[bold cyan]{signature}[/bold cyan]"));
    if decoded_params.is_empty() {
        result.add("[dim](no arguments)[/dim]");
    }
    for (type_name, name, value) in decoded_params {
        let shown = match &value {
            ArgValue::Bytes(bytes) if bytes.len() == 20 => format!("0x{}", crate::artifact::hex_lower(bytes)),
            other => other.shown(),
        };
        let name = if name.is_empty() { "_".to_string() } else { name };
        result.add(format!("  [cyan]{name:<14}[/cyan] [dim]{type_name}[/dim] = {}", render::escape(&shown)));
    }
    if snap.backtrace.first().is_some_and(|row| row.kind == "solidity")
        && snap.function.as_ref().is_some_and(|function| !signature.contains(&function.name))
    {
        result.add(
            "[dim]note: these are the arguments of the external call, not of the internal function you are stopped in[/dim]",
        );
    }
    Ok(result)
}

fn info_locals(proc: &mut CommandProcessor) -> CmdResult {
    let snap = proc.require_stop()?;
    let rows = proc.read_locals()?;
    let mut result = CommandResult::new();
    if rows.is_empty() {
        result.add(format!("[dim]{}[/dim]", no_locals_reason(proc, &snap)));
        return Ok(result);
    }
    for row in rows {
        let kind = if row.kind == "local" { String::new() } else { format!(" [dim]({})[/dim]", row.kind) };
        let body = if row.available {
            format!("[bold]{}[/bold]", render::escape(&row.value))
        } else {
            format!("[dim]{}[/dim]", render::escape(&row.value))
        };
        let note = if row.reason.is_empty() { String::new() } else { format!("  [dim]{}[/dim]", render::escape(&row.reason)) };
        result.add(format!("  [cyan]{:<14}[/cyan] [dim]{:<18}[/dim] = {body}{kind}{note}", row.name, row.type_label));
    }
    Ok(result)
}

/// gdb prints "No symbol table info available"; say which of the two it is.
fn no_locals_reason(proc: &CommandProcessor, snap: &crate::session::evm::SnapshotView) -> String {
    if let Some(row) = snap.backtrace.get(proc.selected_row) {
        if row.kind == "solidity" && !row.detail.contains("compiler-generated") {
            return format!("no locals in {}", row.name);
        }
    }
    "no locals here: this frame has no Solidity source, or execution is in compiler-generated code".to_string()
}

fn info_storage(proc: &mut CommandProcessor, args: &[String]) -> CmdResult {
    let snap = proc.require_stop()?;
    let contract = args.first().cloned().or_else(|| snap.contract_name.clone());
    let decoder = proc.decoder(contract.as_deref());
    let Some(decoder) = decoder.filter(|decoder| !decoder.is_empty()) else {
        let mut result = CommandResult::new();
        result.add("[dim]no storage layout for this contract[/dim]");
        return Ok(result);
    };
    let mut result = CommandResult::new();
    result.add(format!("[dim]{} at {}[/dim]", contract.unwrap_or_default(), addr(snap.address.as_slice())));
    let rows = decoder.read_all(|slot| proc.read_storage(slot).map_err(|error| error.text()));
    for (variable, value) in rows {
        let warm = match proc.is_warm(variable.slot) {
            Ok(true) => " [dim](warm)[/dim]".to_string(),
            Ok(false) => " [dim](cold)[/dim]".to_string(),
            Err(_) => String::new(),
        };
        let display: String = value.display.chars().take(60).collect();
        result.add(format!(
            "  [dim]slot {:>3}+{:<2}[/dim] [cyan]{:<16}[/cyan] [dim]{:<22}[/dim] = [bold]{}[/bold]{warm}",
            variable.slot,
            variable.offset,
            variable.name,
            variable.type_label,
            render::escape(&display)
        ));
    }
    Ok(result)
}

fn info_gas(proc: &mut CommandProcessor) -> CmdResult {
    let snap = proc.require_stop()?;
    let mut result = CommandResult::new();
    result.add(format!("[cyan]{:<12}[/cyan] {}", "limit", grouped(snap.gas_limit)));
    result.add(format!("[cyan]{:<12}[/cyan] {}", "used", grouped(snap.gas_used)));
    result.add(format!("[cyan]{:<12}[/cyan] {}", "remaining", grouped(snap.gas_remaining)));
    result.add(format!("[cyan]{:<12}[/cyan] {}", "refund", grouped(snap.gas_refund)));
    let mut by_line = proc.session.gas_lines_ranked();
    by_line.truncate(12);
    if !by_line.is_empty() {
        result.add("");
        result.add("[dim]gas by source line (highest first)[/dim]");
        let lines = proc.source_lines(snap.source_key.as_deref());
        for ((_file_id, line), spent) in by_line {
            let text: String = if line > 0 && line <= lines.len() {
                lines[line - 1].trim().chars().take(46).collect()
            } else {
                String::new()
            };
            result.add(format!("  [magenta]{:>9}[/magenta] [dim]L{line:<4}[/dim] {}", grouped(spent), render::escape(&text)));
        }
    }
    let mut by_op = proc.session.gas_opcodes_ranked();
    by_op.truncate(8);
    if !by_op.is_empty() {
        result.add("");
        result.add("[dim]gas by opcode[/dim]");
        for (name, spent) in by_op {
            result.add(format!("  [magenta]{:>9}[/magenta] {name}", grouped(spent)));
        }
    }
    Ok(result)
}

fn info_logs(proc: &mut CommandProcessor) -> CmdResult {
    let snap = proc.require_stop()?;
    let records = proc.logs()?;
    if records.is_empty() {
        let mut result = CommandResult::new();
        result.add("[dim]no events emitted yet in this frame[/dim]");
        return Ok(result);
    }
    let artifact = snap.contract_name.as_deref().and_then(|name| proc.session.project().artifact(name)).cloned();
    let abi = artifact.map(|artifact| artifact.abi.clone()).unwrap_or_default();
    let mut result = CommandResult::new();
    for (address, topics, data) in records {
        let name = event_name(&abi, &topics);
        result.add(format!("[cyan]{name}[/cyan] [dim]from {}[/dim]", short(address.as_slice(), 4)));
        for (index, topic) in topics.iter().enumerate() {
            result.add(format!("    [dim]topic{index}[/dim] 0x{topic:064x}"));
        }
        if !data.is_empty() {
            result.add(format!("    [dim]data  [/dim] 0x{}", crate::artifact::hex_lower(&data)));
        }
    }
    Ok(result)
}

fn info_sources(proc: &mut CommandProcessor) -> CmdResult {
    let mut result = CommandResult::new();
    for (key, source) in &proc.session.project().sources {
        result.add(format!(
            "[cyan]{key}[/cyan] [dim]({} lines, id {})[/dim]",
            source.text.lines().count(),
            source.file_id
        ));
    }
    Ok(result)
}

fn info_functions(proc: &mut CommandProcessor, args: &[String]) -> CmdResult {
    let pattern = args.first().cloned();
    let mut result = CommandResult::new();
    let indexes = build_line_indexes(proc.session.project());
    for function in proc.session.functions().functions() {
        if function.kind == "modifier" {
            continue;
        }
        if let Some(pattern) = &pattern {
            if !function.display_name().contains(pattern) {
                continue;
            }
        }
        let line = indexes.get(&function.file_id).map(|index| index.line_col(function.start).0).unwrap_or(0);
        let visibility = if function.visibility.is_empty() { String::new() } else { format!("[dim]{}[/dim] ", function.visibility) };
        result.add(format!("{visibility}[cyan]{}[/cyan] [dim]line {line}[/dim]", render::escape(&function.signature())));
    }
    Ok(result)
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[("info", cmd_info), ("i", cmd_info)];
