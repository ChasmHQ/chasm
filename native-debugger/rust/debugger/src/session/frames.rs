//! Live frame state: EVM frames, the Solidity (internal) frames inside them, and the
//! source-level backtrace.
//!
//! Ported from `src/chasm_debugger/frames.py` (frame classes), `session/revm.py`
//! (`_advance_internal`, `_reconcile_internal`, `_breakpoint_hits`) and
//! `session/snapshots.py` (`build_backtrace`). Two stacks are in play: an EVM frame per
//! CALL/DELEGATECALL/STATICCALL/CREATE, and Solidity internal calls, which compile to
//! JUMP and only show up in the source map's `i`/`o` jump markers.

use std::collections::BTreeMap;
use std::sync::Arc;

use revm::primitives::{Address, U256};

use crate::breakpoints::BreakpointSet;
use crate::frames::FunctionInfo;
use crate::locals::index::{LocalVar, LocalsIndex};
use crate::mapping::{Location, PcMap};

pub use super::framelocals::{InternalFrame, SlotPositions};

/// One live EVM computation, plus the internal call stack running inside it.
#[derive(Clone)]
pub struct EvmFrameState {
    pub depth: usize,
    /// storage_address: the account whose storage is in play.
    pub address: Address,
    pub code_address: Address,
    pub sender: Address,
    pub value: U256,
    pub calldata: Vec<u8>,
    pub is_static: bool,
    pub is_create: bool,
    /// call | delegatecall | staticcall | create | tx
    pub kind: String,
    pub artifact_name: Option<String>,
    pub artifact_source_key: Option<String>,
    /// Program counter of the frame's next instruction (the engine reports it pre-op),
    /// matching Python's `computation.code.program_counter`.
    pub pc: usize,
    pub pc_map: Option<Arc<PcMap>>,
    /// pc -> the local variable that instruction allocates.
    pub decl_pcs: Arc<BTreeMap<usize, LocalVar>>,
    pub internal: Vec<InternalFrame>,
}

impl EvmFrameState {
    pub fn location(&self, pc: usize) -> Option<&Location> {
        self.pc_map.as_ref()?.at(pc)
    }

    pub fn internal_depth(&self) -> usize {
        self.internal.len()
    }

    /// The live part local recovery reads.
    pub fn frame_view(&self) -> super::framelocals::Frame<'_> {
        super::framelocals::Frame::new(&self.internal, &self.decl_pcs, self.pc_map.as_deref())
    }

    fn location_at(&self, pc: i64) -> Option<&Location> {
        usize::try_from(pc).ok().and_then(|pc| self.location(pc))
    }
}

/// One line of `bt`, structured so the TUI can style it rather than parse it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktraceRow {
    pub index: usize,
    pub name: String,
    pub line: usize,
    pub pc: i64,
    /// solidity | evm
    pub kind: String,
    pub detail: String,
    pub address: Address,
    /// Index into the session's EVM frame stack, for `frame N`.
    pub evm_index: usize,
    /// Index into that frame's internal stack, for locals; -1 on EVM rows.
    pub internal_index: i64,
    pub source_key: Option<String>,
}

impl BacktraceRow {
    pub fn render(&self) -> String {
        let where_ = if self.line != 0 {
            format!("line {}", self.line)
        } else if self.pc < 0 {
            // Python formats a negative pc as "0x-1", not two's complement.
            format!("pc 0x-{:x}", -self.pc)
        } else {
            format!("pc 0x{:x}", self.pc)
        };
        let suffix = if self.detail.is_empty() { String::new() } else { format!(" [{}]", self.detail) };
        format!("#{}  {} at {where_}{suffix}", self.index, self.name)
    }
}

/// Interleaved EVM and internal frames, innermost first, gdb ordering.
///
/// Each Solidity frame is shown at the line it is currently executing, which for an outer
/// frame is the call site of the frame it called. Compiler-generated helper frames are
/// collapsed unless execution is inside one.
pub fn build_backtrace(frames: &[EvmFrameState], functions: &crate::frames::FunctionIndex) -> Vec<BacktraceRow> {
    let mut rows = Vec::new();
    let mut index = 0;
    for (evm_index, frame) in frames.iter().enumerate().rev() {
        let source_key = frame.artifact_source_key.clone();
        let pc_here = frame.pc as i64;
        let internals = &frame.internal;
        for k in (0..internals.len()).rev() {
            let innermost = k == internals.len() - 1;
            if internals[k].is_generated() && !innermost {
                continue;
            }
            let show_pc = if innermost { pc_here } else { internals[k + 1].call_site_pc };
            let loc = frame.location_at(show_pc);
            let line = loc.filter(|loc| !loc.is_generated()).map(|loc| loc.line).unwrap_or(0);
            rows.push(BacktraceRow {
                index,
                name: internals[k].name(),
                line,
                pc: show_pc,
                kind: "solidity".to_string(),
                detail: if internals[k].is_generated() { "compiler-generated".to_string() } else { String::new() },
                address: frame.address,
                evm_index,
                internal_index: k as i64,
                source_key: source_key.clone(),
            });
            index += 1;
        }

        // The EVM frame boundary. With internal frames present, the outermost of them
        // already named the function, so this row is the call.
        let loc = frame.location_at(pc_here);
        let (name, line) = if internals.is_empty() {
            let function = loc.and_then(|loc| functions.at_location(Some(loc)));
            let name = function.map(FunctionInfo::signature).unwrap_or_else(|| frame.artifact_name.clone().unwrap_or_else(|| short_address(&frame.address)));
            (name, loc.filter(|loc| !loc.is_generated()).map(|loc| loc.line).unwrap_or(0))
        } else {
            (frame.artifact_name.clone().unwrap_or_else(|| short_address(&frame.address)), 0)
        };
        rows.push(BacktraceRow {
            index,
            name,
            line,
            pc: if internals.is_empty() { pc_here } else { internals[0].call_site_pc },
            kind: "evm".to_string(),
            detail: format!("{} depth={}", frame.kind, frame.depth),
            address: frame.address,
            evm_index,
            internal_index: -1,
            source_key,
        });
        index += 1;
    }
    rows
}

fn short_address(address: &Address) -> String {
    format!("0x{}", crate::artifact::hex_lower(&address.as_slice()[..4]))
}

/// What the engine reports for one live frame when a pause arrives.
#[derive(Clone, Debug)]
pub struct FrameInput {
    pub depth: usize,
    /// call | delegatecall | staticcall | create | create2 | tx
    pub kind: String,
    pub address: Address,
    pub code_address: Address,
    pub caller: Address,
    pub value: U256,
    pub calldata: Vec<u8>,
    pub is_static: bool,
    /// Program counter of the frame's next instruction (the engine reports it pre-op).
    pub pc: usize,
    pub code: Vec<u8>,
}

/// Rebuild the live frame list from the engine's frames, reusing frames whose identity
/// did not change so internal stacks and observed slots survive.
///
/// A frame that gains its first named source location starts its internal stack at that
/// declaration, mirroring Python's `_sync_frames`. Only the current (last) frame has a
/// live stack, so only it can report a nonzero entry stack height.
pub fn sync_frames(
    old: Vec<EvmFrameState>,
    contexts: &[FrameInput],
    current_stack_len: usize,
    code: &mut crate::code::CodeIndex,
    locals: &LocalsIndex,
    functions: &crate::frames::FunctionIndex,
) -> Vec<EvmFrameState> {
    let mut frames = Vec::with_capacity(contexts.len());
    for (index, item) in contexts.iter().enumerate() {
        let is_create = item.kind == "create" || item.kind == "create2";
        let (artifact_name, artifact_source_key, source_map) = match code.artifact_for(&item.code, is_create) {
            Some(artifact) => (
                Some(artifact.name.clone()),
                Some(artifact.source_key.clone()),
                Some(if is_create { artifact.source_map.clone() } else { artifact.deployed_source_map.clone() }),
            ),
            None => (None, None, None),
        };
        let previous = old.get(index);
        let reusable = previous.is_some_and(|previous| {
            previous.address == item.address && previous.code_address == item.code_address && previous.kind == item.kind
        });
        if let Some(previous) = previous.filter(|_| reusable) {
            let mut frame = previous.clone();
            frame.depth = item.depth;
            frame.sender = item.caller;
            frame.value = item.value;
            frame.calldata = item.calldata.clone();
            frame.is_static = item.is_static;
            frame.pc = item.pc;
            frames.push(frame);
            continue;
        }
        let pcmap = code.pcmap_from_map(&item.code, source_map.as_deref(), is_create);
        let decl_pcs = code.declarations_shared(&item.code, pcmap.as_deref(), is_create, locals);
        frames.push(EvmFrameState {
            depth: item.depth,
            address: item.address,
            code_address: item.code_address,
            sender: item.caller,
            value: item.value,
            calldata: item.calldata.clone(),
            is_static: item.is_static,
            is_create,
            kind: item.kind.clone(),
            artifact_name,
            artifact_source_key,
            pc: item.pc,
            pc_map: pcmap,
            decl_pcs,
            internal: Vec::new(),
        });
    }
    let last_index = frames.len().saturating_sub(1);
    for (index, frame) in frames.iter_mut().enumerate() {
        if !frame.internal.is_empty() {
            continue;
        }
        let loc = frame.location(frame.pc);
        let function = loc.and_then(|loc| functions.at_location(Some(loc))).cloned();
        if let (Some(function), Some(loc)) = (function, loc) {
            let stack_len = if index == last_index { current_stack_len } else { 0 };
            frame.internal.push(InternalFrame { function: Some(function), entry_pc: loc.pc, call_site_pc: -1, return_pc: None, entry_sp: Some(stack_len as i64), slots: SlotPositions::new() });
        }
    }
    frames
}

/// The parts of a raw VM step these transitions read, mirroring the Python event dict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawStep {
    pub pc: usize,
    pub depth: usize,
    pub address: Address,
    pub mnemonic: String,
    pub stack_len: usize,
    /// Gas used at this pause; `_record_gas` measures the next pause against it.
    pub gas_used: u64,
}

/// Advance internal frames across one raw step: allocation slots, then JUMP in/out.
pub fn advance_internal(frames: &mut [EvmFrameState], previous: Option<&RawStep>, current: &RawStep, functions: &crate::frames::FunctionIndex, locals: &LocalsIndex) {
    let Some(previous) = previous else { return };
    let Some(frame) = frames.last_mut() else { return };
    if previous.depth != current.depth || previous.address != current.address {
        return;
    }
    let pc = previous.pc;
    reconcile_internal(frame, pc, functions);
    if !frame.decl_pcs.is_empty() {
        if let Some(var) = frame.decl_pcs.get(&pc).cloned() {
            if let Some(internal) = frame.internal.last_mut() {
                let same_function = internal.function.as_ref().is_some_and(|function| function.ast_id == var.function_id);
                if same_function || locals.owned_by_modifier(&var) {
                    // Python reads len(frame.computation._stack), which is still the
                    // previous event's stack here: _advance_internal runs before
                    // _sync_frames updates the view.
                    internal.slots.insert(var.ast_id, previous.stack_len as i64);
                }
            }
        }
    }
    if previous.mnemonic != "JUMP" && previous.mnemonic != "JUMPI" {
        return;
    }
    let Some(loc) = frame.location(pc) else { return };
    if (loc.jump() != "i" && loc.jump() != "o") || current.pc == pc + 1 {
        return;
    }
    if loc.jump() == "o" {
        frame.internal.pop();
        return;
    }
    let destination = current.pc;
    let function = frame.location(destination).and_then(|loc| functions.at_location(Some(loc))).cloned();
    if let (Some(function), Some(top)) = (function.as_ref(), frame.internal.last()) {
        if top.function.as_ref().is_some_and(|top_function| top_function.ast_id == function.ast_id)
            && loc.entry.start == function.start
            && loc.entry.length == function.length
        {
            let top = frame.internal.last_mut().unwrap();
            top.entry_pc = destination;
            top.entry_sp = Some(current.stack_len as i64);
            return;
        }
    }
    frame.internal.push(InternalFrame { function, entry_pc: destination, call_site_pc: pc as i64, return_pc: None, entry_sp: Some(current.stack_len as i64), slots: SlotPositions::new() });
}

/// Drop internal frames deeper than the function the pc now belongs to.
pub fn reconcile_internal(frame: &mut EvmFrameState, pc: usize, functions: &crate::frames::FunctionIndex) {
    let function = frame.location(pc).and_then(|loc| functions.at_location(Some(loc))).cloned();
    let Some(function) = function else { return };
    for index in (0..frame.internal.len()).rev() {
        if frame.internal[index].function.as_ref().is_some_and(|candidate| candidate.ast_id == function.ast_id) {
            frame.internal.truncate(index + 1);
            return;
        }
    }
}

/// Whether the location sits exactly on a contract declaration range, which is what makes
/// a stop on the dispatcher's source attribution invisible.
pub fn is_dispatcher(functions: &crate::frames::FunctionIndex, location: Option<&Location>) -> bool {
    let Some(location) = location.filter(|location| !location.is_generated()) else { return false };
    let end = location.entry.start + location.entry.length;
    functions.is_contract_declaration(location.file_id, location.entry.start, end)
}

/// Matching breakpoints with conditions applied, hit and ignore counts updated, and
/// temporary breakpoints removed. `condition_holds` is the evaluator hook; `None` means no
/// hook is installed, which leaves conditions unchecked exactly as in Python.
pub fn breakpoint_hits(
    set: &mut BreakpointSet,
    pc: usize,
    mnemonic: &str,
    file_id: i64,
    line: usize,
    contract: Option<&str>,
    mut condition_holds: Option<&mut dyn FnMut(&str) -> Result<bool, String>>,
) -> Vec<u64> {
    let matches = set.matching(pc, mnemonic, file_id, line, contract);
    let mut hits = Vec::new();
    for number in matches {
        let Some(breakpoint) = set.breakpoint_mut(number) else { continue };
        if breakpoint.condition.is_some() {
            if let Some(hook) = condition_holds.as_deref_mut() {
                match hook(breakpoint.condition.as_deref().unwrap_or_default()) {
                    Ok(false) => continue,
                    Ok(true) => breakpoint.condition_error = None,
                    Err(error) => breakpoint.condition_error = Some(error),
                }
            }
        }
        breakpoint.hit_count += 1;
        if breakpoint.ignore_count != 0 {
            breakpoint.ignore_count -= 1;
            continue;
        }
        hits.push(number);
        if breakpoint.temporary {
            set.remove(number);
        }
    }
    hits
}
