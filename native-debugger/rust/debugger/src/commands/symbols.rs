//! Selectors, signatures, and the dispatcher route a call takes into a contract.
//!
//! Ported from `src/chasm_debugger/commands/symbols.py`. `sig` is the lookup (`cast sig`
//! both ways: name or signature -> selector, selector -> signature), `info address` the
//! routing (selector -> the internal JUMPDEST the external wrapper calls).
//!
//! `dispatch.py` is ported beside this module ([`super::dispatch`]) because these verbs
//! are its only consumer.

use std::sync::Arc;

use crate::artifact::Artifact;
use crate::commands::dispatch::{Entry, entries, find_selector};
use crate::commands::processor::{CommandProcessor, build_line_indexes};
use crate::commands::render;
use crate::commands::result::{CmdError, CmdResult, CommandResult};
use crate::disasm::Disassembly;

pub fn cmd_sig(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    let (contract, target) = split_contract(&args.join(""));
    let (artifact, _code) = address_code(proc, &contract, &target)?;
    if target.is_empty() {
        let Some(artifact) = artifact else {
            return Err(CmdError::Session("no ABI for the code in view; give a signature to hash".to_string()));
        };
        return Ok(signature_listing(&artifact));
    }
    let mut result = CommandResult::new();
    let matches = match &artifact {
        Some(artifact) => matching_signatures(artifact, &target),
        None => Vec::new(),
    };
    if artifact.is_some() && !matches.is_empty() {
        let artifact = artifact.as_ref().unwrap();
        let width = matches.iter().map(|signature| signature.chars().count()).max().unwrap_or(0);
        for signature in matches.iter() {
            let selector = selector_of(artifact, signature);
            result.add(signature_row(signature, selector, width));
        }
        return Ok(result);
    }
    let (selector, signature, declared) = address_selector(artifact.as_ref(), &target)?;
    if signature.is_empty() {
        let name = artifact.as_ref().map(|artifact| artifact.name.clone()).unwrap_or_else(|| "this code".to_string());
        result.add(format!("[cyan]0x{selector:08x}[/cyan] [dim]no function with this selector in {name}[/dim]"));
        return Ok(result);
    }
    let note = if declared { "" } else { "  [dim](hashed here; not in this ABI)[/dim]" };
    result.add(format!("{}{note}", signature_row(&signature, selector, 0)));
    Ok(result)
}

fn selector_of(artifact: &Artifact, signature: &str) -> u32 {
    u32::from_str_radix(artifact.method_identifiers.get(signature).map(|text| text.trim_start_matches("0x")).unwrap_or("0"), 16).unwrap_or(0)
}

fn signature_row(signature: &str, selector: u32, width: usize) -> String {
    let pad = width.saturating_sub(signature.chars().count());
    format!("[bold]{}[/bold]{}  [cyan]0x{selector:08x}[/cyan]", render::escape(signature), " ".repeat(pad))
}

fn signature_listing(artifact: &Artifact) -> CommandResult {
    let mut result = CommandResult::new();
    result.add(format!("[dim]{}[/dim]", artifact.qualified_name()));
    let width = artifact.method_identifiers.keys().map(|signature| signature.chars().count()).max().unwrap_or(0);
    for (signature, selector) in &artifact.method_identifiers {
        let selector = u32::from_str_radix(selector.trim_start_matches("0x"), 16).unwrap_or(0);
        result.add(signature_row(signature, selector, width));
    }
    result
}

/// gdb's `info address`: where a symbol lives.
pub fn info_address(proc: &mut CommandProcessor, args: &[String]) -> CmdResult {
    let (contract, target) = split_contract(&args.join(""));
    let (artifact, code) = address_code(proc, &contract, &target)?;
    let disassembly: Arc<Disassembly> = proc.session.code_index().disassembly_shared(&code).clone();
    if target.is_empty() {
        return Ok(address_listing(artifact.as_ref(), &disassembly));
    }
    let (selector, signature, declared) = address_selector(artifact.as_ref(), &target)?;
    Ok(address_route(proc, artifact.as_ref(), &disassembly, selector, &signature, declared))
}

/// `Bank.withdraw(uint256)` -> ('Bank', 'withdraw(uint256)'). A selector has no dot.
fn split_contract(text: &str) -> (String, String) {
    match text.split_once('.') {
        Some((head, tail)) if is_identifier(head) && !tail.is_empty() => (head.to_string(), tail.to_string()),
        _ => (String::new(), text.to_string()),
    }
}

fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) if first.is_alphabetic() || first == '_' => {}
        _ => return false,
    }
    characters.all(|character| character.is_alphanumeric() || character == '_')
}

/// Which code to read, and the artifact that names its functions (None if unknown).
fn address_code(proc: &CommandProcessor, contract: &str, target: &str) -> Result<(Option<Artifact>, Vec<u8>), CmdError> {
    if !contract.is_empty() {
        let Some(artifact) = proc.session.project().artifact(contract) else {
            return Err(CmdError::Session(format!("no compiled contract named {}", crate::commands::parsing::python_repr(contract))));
        };
        if artifact.deployed_bytecode.is_empty() {
            return Err(CmdError::Session(format!("no compiled contract named {}", crate::commands::parsing::python_repr(contract))));
        }
        return Ok((Some(artifact.clone()), artifact.deployed_bytecode.clone()));
    }
    let snap = proc.snapshot().cloned();
    let here = snap.as_ref().and_then(|snap| snap.contract_name.as_deref()).and_then(|name| proc.session.project().artifact(name)).cloned();
    if let Some(here) = &here {
        if target.is_empty() || !matching_signatures(here, target).is_empty() {
            return Ok((Some(here.clone()), here.deployed_bytecode.clone()));
        }
    }
    let elsewhere: Vec<Artifact> = if target.is_empty() {
        Vec::new()
    } else {
        proc.session
            .project()
            .artifacts
            .values()
            .filter(|artifact| !artifact.deployed_bytecode.is_empty() && !matching_signatures(artifact, target).is_empty())
            .cloned()
            .collect()
    };
    if elsewhere.len() > 1 {
        let mut names: Vec<String> = elsewhere.iter().map(|artifact| format!("{}.{target}", artifact.name)).collect();
        names.sort();
        return Err(CmdError::Session(format!("{} is in several contracts: {}", crate::commands::parsing::python_repr(target), names.join(", "))));
    }
    if let Some(found) = elsewhere.into_iter().next() {
        return Ok((Some(found.clone()), found.deployed_bytecode));
    }
    if let Some(here) = here {
        return Ok((Some(here.clone()), here.deployed_bytecode));
    }
    if let Some(snap) = snap {
        // Stopped in code with no artifact: read it back off the chain and work on that.
        let code = proc.read_code(snap.code_address)?;
        if !code.is_empty() {
            return Ok((None, code));
        }
    }
    Err(CmdError::Session(
        "no contract in view; qualify the target as Contract.name, or run to a stop".to_string(),
    ))
}

/// The bare hex of a 4-byte selector, or '' if the target is not one.
fn is_selector(target: &str) -> &str {
    let raw = target.strip_prefix("0x").or_else(|| target.strip_prefix("0X")).unwrap_or(target);
    if raw.len() == 8 && raw.chars().all(|character| character.is_ascii_hexdigit()) { raw } else { "" }
}

/// Signatures in `artifact` the target names: by selector, by signature, or by bare name.
fn matching_signatures(artifact: &Artifact, target: &str) -> Vec<String> {
    let selector = is_selector(target);
    if !selector.is_empty() {
        let found: Vec<String> = artifact
            .method_identifiers
            .iter()
            .filter(|(_, value)| value.trim_start_matches("0x").eq_ignore_ascii_case(selector))
            .map(|(signature, _)| signature.clone())
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    if target.contains('(') {
        return artifact.method_identifiers.keys().filter(|signature| signature.as_str() == target).cloned().collect();
    }
    artifact
        .method_identifiers
        .keys()
        .filter(|signature| signature.split('(').next() == Some(target))
        .cloned()
        .collect()
}

/// The selector the target means, the signature it came from, and whether the ABI has it.
fn address_selector(artifact: Option<&Artifact>, target: &str) -> Result<(u32, String, bool), CmdError> {
    let matches = artifact.map(|artifact| matching_signatures(artifact, target)).unwrap_or_default();
    if matches.len() > 1 {
        let mut names = matches;
        names.sort();
        return Err(CmdError::Session(format!(
            "{} is ambiguous; try one of: {}",
            crate::commands::parsing::python_repr(target),
            names.join(", ")
        )));
    }
    if let (Some(artifact), true) = (artifact, !matches.is_empty()) {
        return Ok((selector_of(artifact, &matches[0]), matches[0].clone(), true));
    }
    let selector = is_selector(target);
    if !selector.is_empty() {
        return Ok((u32::from_str_radix(selector, 16).unwrap_or(0), String::new(), false));
    }
    if target.ends_with(')') && target.contains('(') {
        let hash = revm::primitives::keccak256(target.as_bytes());
        return Ok((u32::from_be_bytes([hash.0[0], hash.0[1], hash.0[2], hash.0[3]]), target.to_string(), false));
    }
    let where_ = match artifact {
        Some(artifact) => format!(" in {}", artifact.name),
        None => String::new(),
    };
    Err(CmdError::Session(format!(
        "no function {}{where_}; `info functions` lists them. A signature (`withdraw(uint256)`) or a selector (`0x2e1a7d4d`) works on any code",
        crate::commands::parsing::python_repr(target)
    )))
}

fn address_route(
    proc: &CommandProcessor,
    artifact: Option<&Artifact>,
    disassembly: &Disassembly,
    selector: u32,
    signature: &str,
    declared: bool,
) -> CommandResult {
    let mut result = CommandResult::new();
    if !signature.is_empty() {
        let title = if let (Some(artifact), true) = (artifact, declared) {
            format!("{}.{}", artifact.name, signature)
        } else {
            signature.to_string()
        };
        result.add(format!("[bold cyan]{}[/bold cyan]", render::escape(&title)));
    }
    result.add(format!("[cyan]{:<12}[/cyan] 0x{selector:08x}", "selector"));
    let Some(entry) = find_selector(disassembly, selector) else {
        result.add("[dim]the dispatcher never tests this selector: a call carrying it lands in the fallback[/dim]");
        return result;
    };
    result.add(format!(
        "[cyan]{:<12}[/cyan] 0x{:04x}  [dim]where the dispatcher compares it[/dim]",
        "dispatch",
        entry.dispatch_pc
    ));
    result.add(format!(
        "[cyan]{:<12}[/cyan] 0x{:04x}  [dim]the external entry: guards, then decodes calldata[/dim]",
        "wrapper",
        entry.wrapper_pc
    ));
    match entry.internal_pc {
        None => {
            result.add(format!("[cyan]{:<12}[/cyan] [dim]{}[/dim]", "internal", entry.reason));
        }
        Some(internal) => {
            let where_ = address_source(proc, artifact, internal);
            let note = if where_.is_empty() { String::new() } else { format!("  [dim]{}[/dim]", render::escape(&where_)) };
            result.add(format!("[cyan]{:<12}[/cyan] 0x{internal:04x}{note}", "internal"));
        }
    }
    result.add(format!("[dim]break there with `b *0x{:x}`[/dim]", entry.entry_pc()));
    result
}

/// Every selector: named against the ABI when there is one, read off the code when not.
fn address_listing(artifact: Option<&Artifact>, disassembly: &Disassembly) -> CommandResult {
    let mut result = CommandResult::new();
    let Some(artifact) = artifact else {
        result.add("[dim]no artifact for this code; selectors only[/dim]");
        for found in entries(disassembly) {
            result.add(format!("[cyan]{}[/cyan]  {}", found.selector_hex(), address_pcs(&found)));
        }
        return result;
    };
    result.add(format!("[dim]{}[/dim]", artifact.qualified_name()));
    for (signature, selector) in &artifact.method_identifiers {
        let selector = u32::from_str_radix(selector.trim_start_matches("0x"), 16).unwrap_or(0);
        let entry = find_selector(disassembly, selector);
        let route = match entry {
            Some(entry) => address_pcs(&entry),
            None => "[dim]not in the dispatcher[/dim]".to_string(),
        };
        result.add(format!("[cyan]0x{selector:08x}[/cyan] [bold]{:<34}[/bold] {route}", render::escape(signature)));
    }
    result
}

fn address_pcs(entry: &Entry) -> String {
    let internal = match entry.internal_pc {
        Some(pc) => format!("0x{pc:04x}"),
        None => "[dim]-[/dim]".to_string(),
    };
    format!("[dim]wrapper[/dim] 0x{:04x} [dim]internal[/dim] {internal}", entry.wrapper_pc)
}

/// `Bank.sol:72` for the internal entry, when the artifact carries a source map.
fn address_source(proc: &CommandProcessor, artifact: Option<&Artifact>, pc: usize) -> String {
    let Some(artifact) = artifact else { return String::new() };
    if artifact.deployed_source_map.is_empty() {
        return String::new();
    }
    let indexes = build_line_indexes(proc.session.project());
    let pcmap = crate::mapping::PcMap::new(&artifact.deployed_bytecode, &artifact.deployed_source_map, &indexes);
    let Some(location) = pcmap.at(pc) else { return String::new() };
    if location.line == 0 {
        return String::new();
    }
    match proc.session.project().source_by_id(location.file_id) {
        Some(source) => format!("{}:{}", source.key, location.line),
        None => format!("line {}", location.line),
    }
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[("sig", cmd_sig), ("selector", cmd_sig)];
