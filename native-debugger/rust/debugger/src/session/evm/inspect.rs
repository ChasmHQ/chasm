//! The inspect API the command layer reads and writes the paused VM through.
//!
//! Ported from `RevmDebugSession._inspect` in `src/chasm_debugger/session/revm.py`. Each
//! Python `op` is one method here, with the same frame selection, the same refusal texts,
//! and the same rule that writes go to the innermost frame only. `cheat`, `assembly` and
//! `evaluate` are wired by the layers that own them.

use chasm_revm_core::{CommandValue, StateCommand};
use revm::primitives::{Address, Bytes, U256};

use super::LiveSession;
use crate::session::frames::EvmFrameState;
use crate::session::framelocals::{InternalFrame, SlotPositions, read_frame_locals};
use crate::locals::values::LocalValue;

/// `inspect("frame_info")`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub depth: usize,
    pub kind: String,
    pub address: Address,
    pub code_address: Address,
    pub sender: Address,
    pub value: U256,
    pub calldata: Vec<u8>,
    pub is_static: bool,
    pub artifact: Option<String>,
    pub internal: Vec<String>,
    pub gas_remaining: u64,
}

/// One row of `inspect("disassembly")`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisassemblyRow {
    pub pc: usize,
    pub text: String,
    pub current: bool,
    pub line: usize,
    pub jumpdest: bool,
}

/// One row of `inspect("locals")`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalRow {
    pub name: String,
    pub type_label: String,
    pub value: String,
    pub available: bool,
    pub reason: String,
    pub kind: String,
    pub position: Option<i64>,
    pub writable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindHit {
    pub pc: usize,
    pub instruction_aligned: bool,
    pub jumpdest: bool,
    pub nearest_jumpdest: Option<usize>,
    pub text: String,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindResult {
    pub hits: Vec<FindHit>,
    pub total: usize,
    pub code_size: usize,
}

/// The engine's view of one live frame: Python's `_ComputationView`. Only the innermost
/// frame carries a stack and memory.
struct Computation {
    /// Python's `code.program_counter`: one past the paused pc.
    program_counter: usize,
    /// Bottom first, as Python's `_stack.values`.
    stack_values: Vec<U256>,
    memory: Vec<u8>,
    gas_remaining: u64,
}

fn word(value: CommandValue) -> Result<U256, String> {
    match value {
        CommandValue::Word(value) => Ok(value),
        CommandValue::Number(value) => Ok(U256::from(value)),
        other => Err(format!("unexpected engine reply: {other:?}")),
    }
}

impl LiveSession {
    fn ensure_stopped(&self) -> Result<(), String> {
        if !self.paused || self.last_snapshot.is_none() {
            return Err("not stopped; nothing to inspect".to_string());
        }
        Ok(())
    }

    /// Python's frame selection: `None` is the innermost frame.
    fn frame_index(&self, frame_index: Option<usize>) -> Result<usize, String> {
        self.ensure_stopped()?;
        let last = self.frames.len() as i64 - 1;
        let index = frame_index.map(|index| index as i64).unwrap_or(last);
        if !(0..=last).contains(&index) {
            return Err(format!("no such frame: {index}"));
        }
        Ok(index as usize)
    }

    fn innermost(&self, frame_index: Option<usize>, op: &str) -> Result<usize, String> {
        let index = self.frame_index(frame_index)?;
        if index != self.frames.len() - 1 {
            return Err(format!("inspect '{op}' requires the innermost REVM frame"));
        }
        Ok(index)
    }

    fn computation(&self, index: usize) -> Computation {
        let raw = self.last_core.as_ref().expect("a stopped session has a raw pause");
        let current = index + 1 == raw.frames.len();
        let context = &raw.frames[index];
        Computation {
            program_counter: context.pc + 1,
            stack_values: if current { raw.stack.iter().rev().copied().collect() } else { Vec::new() },
            memory: if current { raw.memory.to_vec() } else { Vec::new() },
            gas_remaining: context.gas_remaining,
        }
    }

    fn locals_of(&self, frame: &EvmFrameState, computation: &Computation, internal_index: Option<usize>) -> Vec<LocalValue> {
        let unsupported = self.fork_anchored && (self.project.optimized || self.project.compiler_settings.get("viaIR").and_then(serde_json::Value::as_bool).unwrap_or(false));
        let stack_top_first: Vec<U256> = computation.stack_values.iter().rev().copied().collect();
        let memory = &computation.memory;
        let reader = |offset: usize, size: usize| -> Vec<u8> {
            let end = offset.saturating_add(size).min(memory.len());
            if offset >= memory.len() { Vec::new() } else { memory[offset..end].to_vec() }
        };
        read_frame_locals(
            &self.locals,
            &frame.frame_view(),
            &stack_top_first,
            computation.program_counter,
            &reader,
            internal_index,
            unsupported.then_some("optimized/viaIR local reconstruction is unsupported"),
        )
    }

    /// Re-read the paused engine so the views follow a write, as the Python session's
    /// mutable computation views do.
    fn refresh_core(&mut self) -> Result<(), String> {
        let raw = self.engine.snapshot().map_err(|error| error.to_string())?;
        self.last_core = Some(raw);
        Ok(())
    }

    /// Python's `mark_diverged`, applied after `write_*`, `set_gas`, `set_pc`, `cheat`,
    /// `assembly` and a kept `evaluate`.
    pub fn mark_diverged(&mut self) {
        if self.fork_anchored {
            self.diverged = true;
        }
    }

    pub fn frame_info(&self, frame_index: Option<usize>) -> Result<FrameInfo, String> {
        let index = self.frame_index(frame_index)?;
        let frame = &self.frames[index];
        Ok(FrameInfo {
            depth: frame.depth,
            kind: frame.kind.clone(),
            address: frame.address,
            code_address: frame.code_address,
            sender: frame.sender,
            value: frame.value,
            calldata: frame.calldata.clone(),
            is_static: frame.is_static,
            artifact: frame.artifact_name.clone(),
            internal: frame.internal.iter().map(|item| item.name()).collect(),
            gas_remaining: self.computation(index).gas_remaining,
        })
    }

    pub fn disassembly(&mut self, before: usize, after: usize, pc: Option<usize>, frame_index: Option<usize>) -> Result<Vec<DisassemblyRow>, String> {
        let index = self.frame_index(frame_index)?;
        let current_pc = self.computation(index).program_counter.saturating_sub(1);
        let pc = pc.unwrap_or(current_pc);
        let code = self.frame_codes[index].clone();
        let disassembly = self.code.disassembly_shared(&code).clone();
        let frame = &self.frames[index];
        Ok(disassembly
            .window(pc, before, after)
            .iter()
            .map(|instruction| DisassemblyRow {
                pc: instruction.pc,
                text: instruction.render(),
                current: instruction.pc == current_pc,
                line: frame.location(instruction.pc).map(|location| location.line).unwrap_or(0),
                jumpdest: disassembly.jumpdests().contains(&instruction.pc),
            })
            .collect())
    }

    pub fn locals(&self, internal_index: Option<usize>, frame_index: Option<usize>) -> Result<Vec<LocalRow>, String> {
        let index = self.frame_index(frame_index)?;
        let computation = self.computation(index);
        Ok(self
            .locals_of(&self.frames[index], &computation, internal_index)
            .into_iter()
            .map(|value| LocalRow {
                name: value.name,
                type_label: value.type_label,
                value: value.display,
                available: value.available,
                reason: value.reason,
                kind: value.kind,
                position: value.position,
                writable: value.writable,
            })
            .collect())
    }

    /// The full local values, for the evaluator's bindings.
    pub fn local_values(&self, internal_index: Option<usize>, frame_index: Option<usize>) -> Result<Vec<LocalValue>, String> {
        let index = self.frame_index(frame_index)?;
        let computation = self.computation(index);
        Ok(self.locals_of(&self.frames[index], &computation, internal_index))
    }

    pub fn read_memory(&self, offset: usize, size: usize, frame_index: Option<usize>) -> Result<Vec<u8>, String> {
        let index = self.frame_index(frame_index)?;
        let memory = self.computation(index).memory;
        let start = offset.min(memory.len());
        let end = offset.saturating_add(size).min(memory.len());
        let mut data = memory[start..end].to_vec();
        data.resize(size, 0);
        Ok(data)
    }

    fn state_word(&self, command: StateCommand) -> Result<U256, String> {
        word(self.engine.state(command).map_err(|error| error.to_string())?)
    }

    pub fn read_code(&self, address: Address, frame_index: Option<usize>) -> Result<Vec<u8>, String> {
        self.frame_index(frame_index)?;
        match self.engine.state(StateCommand::ReadCode(address)).map_err(|error| error.to_string())? {
            CommandValue::Bytes(code) => Ok(code.to_vec()),
            other => Err(format!("unexpected engine reply: {other:?}")),
        }
    }

    pub fn read_balance(&self, address: Address, frame_index: Option<usize>) -> Result<U256, String> {
        self.frame_index(frame_index)?;
        self.state_word(StateCommand::ReadBalance(address))
    }

    pub fn read_nonce(&self, address: Address, frame_index: Option<usize>) -> Result<U256, String> {
        self.frame_index(frame_index)?;
        self.state_word(StateCommand::ReadNonce(address))
    }

    /// `(address, topics, data)` per log, as Python's `inspect("logs")`.
    pub fn logs(&self, frame_index: Option<usize>) -> Result<Vec<(Address, Vec<U256>, Vec<u8>)>, String> {
        self.frame_index(frame_index)?;
        match self.engine.state(StateCommand::Logs).map_err(|error| error.to_string())? {
            CommandValue::Logs(logs) => Ok(logs.into_iter().map(|log| (log.address, log.topics.iter().map(|topic| U256::from_be_bytes(topic.0)).collect(), log.data.to_vec())).collect()),
            other => Err(format!("unexpected engine reply: {other:?}")),
        }
    }

    pub fn is_warm(&self, slot: U256, address: Option<Address>, frame_index: Option<usize>) -> Result<bool, String> {
        let index = self.frame_index(frame_index)?;
        let address = address.unwrap_or(self.frames[index].address);
        match self.engine.state(StateCommand::IsStorageWarm { address, key: slot }).map_err(|error| error.to_string())? {
            CommandValue::Bool(warm) => Ok(warm),
            other => Err(format!("unexpected engine reply: {other:?}")),
        }
    }

    pub fn find_needle(&mut self, needle_hex: &str, limit: Option<usize>, frame_index: Option<usize>) -> Result<FindResult, String> {
        let index = self.innermost(frame_index, "find_needle")?;
        let needle = parse_hex(needle_hex)?;
        let limit = limit.map(|limit| limit.max(1)).unwrap_or(200);
        let code = self.frame_codes[index].clone();
        let disassembly = self.code.disassembly_shared(&code).clone();
        let jumpdests: Vec<usize> = disassembly.jumpdests().iter().copied().collect();
        let frame = &self.frames[index];
        let positions: Vec<usize> = find_all(&code, &needle);
        let mut hits = Vec::new();
        for pc in positions.iter().copied() {
            if hits.len() >= limit {
                break;
            }
            let instruction = disassembly.at(pc);
            let location = instruction.and_then(|_| frame.location(pc));
            hits.push(FindHit {
                pc,
                instruction_aligned: instruction.is_some(),
                jumpdest: disassembly.jumpdests().contains(&pc),
                nearest_jumpdest: jumpdests.iter().rev().find(|dest| **dest <= pc).copied(),
                text: match instruction {
                    Some(instruction) => instruction.render(),
                    None => crate::artifact::hex_lower(&code[pc..(pc + needle.len()).min(code.len())]),
                },
                line: location.filter(|location| !location.is_generated()).map(|location| location.line).unwrap_or(0),
            });
        }
        Ok(FindResult { hits, total: count_non_overlapping(&code, &needle), code_size: code.len() })
    }

    pub fn read_storage_at(&self, slot: U256, address: Option<Address>, frame_index: Option<usize>) -> Result<U256, String> {
        let index = self.innermost(frame_index, "read_storage")?;
        let address = address.unwrap_or(self.frames[index].address);
        self.state_word(StateCommand::ReadStorage { address, key: slot })
    }

    /// The 32-byte word, as Python's `get_transient_storage` returns bytes.
    pub fn read_transient(&self, slot: U256, address: Option<Address>, frame_index: Option<usize>) -> Result<[u8; 32], String> {
        let index = self.innermost(frame_index, "read_transient")?;
        let address = address.unwrap_or(self.frames[index].address);
        self.state_word(StateCommand::ReadTransient { address, key: slot }).map(|value| value.to_be_bytes())
    }

    pub fn write_storage_at(&mut self, slot: U256, value: U256, address: Option<Address>, frame_index: Option<usize>) -> Result<U256, String> {
        let index = self.innermost(frame_index, "write_storage")?;
        let address = address.unwrap_or(self.frames[index].address);
        self.engine.state(StateCommand::WriteStorage { address, key: slot, value }).map_err(|error| error.to_string())?;
        self.mark_diverged();
        self.state_word(StateCommand::ReadStorage { address, key: slot })
    }

    pub fn write_balance(&mut self, address: Address, value: U256, frame_index: Option<usize>) -> Result<U256, String> {
        self.innermost(frame_index, "write_balance")?;
        self.engine.state(StateCommand::WriteBalance { address, value }).map_err(|error| error.to_string())?;
        self.mark_diverged();
        self.state_word(StateCommand::ReadBalance(address))
    }

    /// `(name, display)` after writing a word-sized local's stack slot.
    pub fn write_local(&mut self, name: &str, value: U256, internal_index: Option<usize>, frame_index: Option<usize>) -> Result<(String, String), String> {
        let index = self.innermost(frame_index, "write_local")?;
        self.mark_diverged();
        let computation = self.computation(index);
        let Some(local) = self.locals_of(&self.frames[index], &computation, internal_index).into_iter().find(|local| local.name == name) else {
            return Err(format!("no local named `{name}` in scope here"));
        };
        let Some(position) = local.position.filter(|_| local.available) else {
            let reason = if local.reason.is_empty() { "unavailable" } else { local.reason.as_str() };
            return Err(format!("`{name}` is not writable here: {reason}"));
        };
        if !local.writable {
            return Err(format!(
                "`{name}` is a {}; its stack slot is a reference, not the value. Writing it would corrupt the pointer, so it is refused",
                local.type_label
            ));
        }
        let stack_index = computation.stack_values.len() as i64 - 1 - position;
        self.engine.set_stack(stack_index as usize, value).map_err(|error| error.to_string())?;
        self.refresh_core()?;
        let computation = self.computation(index);
        let display = self
            .locals_of(&self.frames[index], &computation, internal_index)
            .into_iter()
            .find(|item| item.name == name)
            .map(|item| item.display)
            .unwrap_or_else(|| value.to_string());
        Ok((name.to_string(), display))
    }

    pub fn write_stack(&mut self, stack_index: usize, value: U256, frame_index: Option<usize>) -> Result<U256, String> {
        self.innermost(frame_index, "write_stack")?;
        self.mark_diverged();
        let written = self.engine.set_stack(stack_index, value).map_err(|error| error.to_string())?;
        self.refresh_core()?;
        Ok(written)
    }

    pub fn write_memory_at(&mut self, offset: usize, data: Vec<u8>, frame_index: Option<usize>) -> Result<usize, String> {
        self.innermost(frame_index, "write_memory")?;
        self.mark_diverged();
        let written = self.engine.write_memory(offset, Bytes::from(data)).map_err(|error| error.to_string())?;
        self.refresh_core()?;
        Ok(written)
    }

    pub fn set_gas_at(&mut self, value: u64, frame_index: Option<usize>) -> Result<u64, String> {
        self.innermost(frame_index, "set_gas")?;
        self.mark_diverged();
        let written = self.engine.set_gas(value).map_err(|error| error.to_string())?;
        self.refresh_core()?;
        Ok(written)
    }

    pub fn set_pc_at(&mut self, value: usize, frame_index: Option<usize>) -> Result<usize, String> {
        self.innermost(frame_index, "set_pc")?;
        self.mark_diverged();
        let written = self.engine.set_pc(value).map_err(|error| error.to_string())?;
        self.refresh_core()?;
        Ok(written)
    }

    /// `(signature, entry_sp, depth)`: seat a Solidity frame at the current pc.
    pub fn reseat_frame(&mut self, entry_sp: Option<i64>, push: bool, frame_index: Option<usize>) -> Result<(String, i64, usize), String> {
        let index = self.innermost(frame_index, "reseat_frame")?;
        let computation = self.computation(index);
        let pc = computation.program_counter.saturating_sub(1);
        let frame = &self.frames[index];
        let Some(function) = frame.location(pc).and_then(|location| self.functions.at_location(Some(location))).cloned() else {
            return Err(format!("no Solidity function at pc 0x{pc:x}; nothing to reseat to"));
        };
        let base = entry_sp.unwrap_or(computation.stack_values.len() as i64);
        let signature = function.signature();
        let seat = InternalFrame { function: Some(function), entry_pc: pc, call_site_pc: -1, return_pc: None, entry_sp: Some(base), slots: SlotPositions::new() };
        let frame = &mut self.frames[index];
        if push || frame.internal.is_empty() {
            frame.internal.push(seat);
        } else {
            *frame.internal.last_mut().expect("checked non-empty") = seat;
        }
        Ok((signature, base, frame.internal.len()))
    }

    /// `(name, stack_index, display, available)`: pin a local to a stack slot.
    pub fn bind_local(&mut self, name: &str, stack_index: i64, internal_index: Option<i64>, frame_index: Option<usize>) -> Result<(String, i64, String, bool), String> {
        let index = self.innermost(frame_index, "bind_local")?;
        let computation = self.computation(index);
        let frame = &self.frames[index];
        if frame.internal.is_empty() {
            return Err("no Solidity frame here; `reseat` to a function first".to_string());
        }
        let internal_index = internal_index.unwrap_or(frame.internal.len() as i64 - 1);
        if !(0..frame.internal.len() as i64).contains(&internal_index) {
            return Err(format!("no such internal frame: {internal_index}"));
        }
        let internal = &frame.internal[internal_index as usize];
        let Some(function) = internal.function.clone() else {
            return Err("this frame has no function; `reseat` first".to_string());
        };
        let pc = computation.program_counter.saturating_sub(1);
        let offset = frame.location(pc).filter(|location| !location.is_generated()).map(|location| location.entry.start).unwrap_or(-1);
        let Some(var) = self.locals.visible(function.ast_id, offset).into_iter().find(|var| var.name == name) else {
            return Err(format!("no local named `{name}` in scope in {} here", function.signature()));
        };
        let depth = computation.stack_values.len() as i64;
        if !(0..depth).contains(&stack_index) {
            return Err(format!("stack index {stack_index} out of range (depth {depth})"));
        }
        self.frames[index].internal[internal_index as usize].slots.insert(var.ast_id, depth - 1 - stack_index);
        let reread = self.locals_of(&self.frames[index], &computation, Some(internal_index as usize)).into_iter().find(|value| value.name == name);
        Ok((
            name.to_string(),
            stack_index,
            reread.as_ref().map(|value| value.display.clone()).unwrap_or_else(|| "<unavailable>".to_string()),
            reread.is_some_and(|value| value.available),
        ))
    }

    /// Python's `refresh_snapshot`.
    pub fn refresh_snapshot(&mut self) -> Result<Option<super::SnapshotView>, String> {
        if !self.paused || self.last_snapshot.is_none() {
            return Ok(self.last_snapshot.clone());
        }
        self.snapshot().map(Some)
    }
}

/// Every match position, overlapping, as repeated `bytes.find(needle, start)`.
fn find_all(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() {
        return (0..=haystack.len()).collect();
    }
    haystack.windows(needle.len()).enumerate().filter(|(_, window)| *window == needle).map(|(index, _)| index).collect()
}

/// `bytes.count(needle)`: non-overlapping matches.
fn count_non_overlapping(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return haystack.len() + 1;
    }
    let mut count = 0;
    let mut start = 0;
    while start + needle.len() <= haystack.len() {
        if &haystack[start..start + needle.len()] == needle {
            count += 1;
            start += needle.len();
        } else {
            start += 1;
        }
    }
    count
}

/// Python's `bytes.fromhex`: whitespace between bytes is allowed, anything else fails
/// with its error text.
fn parse_hex(text: &str) -> Result<Vec<u8>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_whitespace() {
            index += 1;
            continue;
        }
        let high = chars[index].to_digit(16);
        let low = chars.get(index + 1).and_then(|character| character.to_digit(16));
        match (high, low) {
            (Some(high), Some(low)) => out.push((high * 16 + low) as u8),
            (None, _) => return Err(format!("non-hexadecimal number found in fromhex() arg at position {index}")),
            (Some(_), None) => return Err(format!("non-hexadecimal number found in fromhex() arg at position {}", index + 1)),
        }
        index += 2;
    }
    Ok(out)
}
