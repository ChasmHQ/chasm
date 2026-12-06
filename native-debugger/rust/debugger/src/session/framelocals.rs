//! Recovering a Solidity frame's local variables from the EVM stack.
//!
//! Ported from `src/chasm_debugger/session/framelocals.py`. Locals have no runtime
//! representation: their stack position is inferred from where solc's source map says
//! each declaration executed. This module turns those positions back into values.
//!
//! Three things have to line up before a value is shown, and each one is a way the
//! naive version reads the wrong word:
//!
//!   * the frame must have been observed from its entry, so the base is real;
//!   * the slot must lie below the current stack top, which retires a variable whose
//!     block has already been popped;
//!   * the current instruction must be inside the declaration's scope, which stops a
//!     slot recorded in an exited block from resurfacing under a temporary at the same
//!     height.

use std::collections::BTreeMap;

use revm::primitives::U256;

use crate::frames::FunctionInfo;
use crate::locals::index::{LocalVar, LocalsIndex};
use crate::locals::values::{LocalValue, MemoryReader, read_local};
use crate::mapping::{Location, PcMap};

/// AST id -> absolute stack position, in the order the positions were recorded.
///
/// Python's `InternalFrame.slots` is a dict, so iterating it preserves insertion order;
/// that order is the display order of modifier locals, which are appended after the
/// function's own candidates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotPositions(Vec<(i64, i64)>);

impl SlotPositions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, ast_id: i64, position: i64) {
        match self.0.iter_mut().find(|(recorded, _)| *recorded == ast_id) {
            Some(entry) => entry.1 = position,
            None => self.0.push((ast_id, position)),
        }
    }

    pub fn get(&self, ast_id: i64) -> Option<i64> {
        self.0.iter().find(|(recorded, _)| *recorded == ast_id).map(|(_, position)| *position)
    }

    pub fn iter(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.0.iter().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl FromIterator<(i64, i64)> for SlotPositions {
    fn from_iter<I: IntoIterator<Item = (i64, i64)>>(iter: I) -> Self {
        let mut slots = Self::new();
        for (ast_id, position) in iter {
            slots.insert(ast_id, position);
        }
        slots
    }
}

impl From<Vec<(i64, i64)>> for SlotPositions {
    fn from(entries: Vec<(i64, i64)>) -> Self {
        entries.into_iter().collect()
    }
}

/// A Solidity-level call that did not create an EVM frame.
#[derive(Clone, Debug, Default)]
pub struct InternalFrame {
    pub function: Option<FunctionInfo>,
    pub entry_pc: usize,
    /// pc of the JUMP that entered this frame; gdb's caller line.
    pub call_site_pc: i64,
    pub return_pc: Option<usize>,
    /// Stack height at the frame's entry JUMPDEST: the base every parameter and local
    /// is measured from.
    pub entry_sp: Option<i64>,
    /// The absolute stack position each declaration's first word was observed at.
    pub slots: SlotPositions,
}

impl InternalFrame {
    pub fn name(&self) -> String {
        self.function.as_ref().map(|function| function.signature()).unwrap_or_else(|| "<compiler-generated>".to_string())
    }

    /// solc's ABI encode/decode helpers have no AST function, so they get no name.
    pub fn is_generated(&self) -> bool {
        self.function.is_none()
    }
}

/// The live part of an EVM frame that local recovery reads.
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub internal: &'a [InternalFrame],
    pub decl_pcs: &'a BTreeMap<usize, LocalVar>,
    pub pc_map: Option<&'a PcMap>,
}

impl<'a> Frame<'a> {
    pub fn new(internal: &'a [InternalFrame], decl_pcs: &'a BTreeMap<usize, LocalVar>, pc_map: Option<&'a PcMap>) -> Self {
        Self { internal, decl_pcs, pc_map }
    }

    pub fn location(&self, pc: usize) -> Option<&Location> {
        self.pc_map?.at(pc)
    }
}

/// Every local visible in one Solidity frame, decoded.
///
/// `stack` is top-first, matching Python's `FrameSnapshot.stack` order: index 0 is the
/// stack top. Python indexes the bottom-first list with `base + i`, so a bottom position
/// `p` here is `stack[sp - 1 - p]`. Reported positions stay bottom-based.
pub fn read_frame_locals(
    index: &LocalsIndex,
    frame: &Frame<'_>,
    stack: &[U256],
    program_counter: usize,
    read_memory: MemoryReader<'_>,
    internal_index: Option<usize>,
    unavailable_reason: Option<&str>,
) -> Vec<LocalValue> {
    let internals = frame.internal;
    if internals.is_empty() {
        return Vec::new();
    }
    let internal_index = match internal_index {
        Some(index) if index < internals.len() => index,
        _ => internals.len() - 1,
    };
    let internal = &internals[internal_index];
    let Some(function) = internal.function.as_ref() else {
        return Vec::new();
    };
    let Some(layout) = index.for_function(function.ast_id) else {
        return Vec::new();
    };
    if layout.all().is_empty() {
        return Vec::new();
    }

    let innermost = internal_index == internals.len() - 1;
    let pc_here = program_counter.saturating_sub(1);
    let show_pc = if innermost {
        Some(pc_here)
    } else {
        let call_site = internals[internal_index + 1].call_site_pc;
        (call_site >= 0).then_some(call_site as usize)
    };
    let Some(location) = show_pc.and_then(|pc| frame.location(pc)) else {
        return Vec::new();
    };
    if location.is_generated() {
        return Vec::new();
    }
    let offset = location.entry.start;

    if let Some(reason) = unavailable_reason.filter(|reason| !reason.is_empty()) {
        return index
            .visible(function.ast_id, offset)
            .into_iter()
            .filter(|var| !var.name.is_empty())
            .map(|var| unavailable(&var, reason))
            .collect();
    }

    let sp = stack.len();
    let mut positions = param_positions(&layout.params, internal.entry_sp);
    for var in layout.returns.iter().chain(layout.body.iter()) {
        if let Some(recorded) = internal.slots.get(var.ast_id) {
            positions.insert(var.ast_id, recorded);
        }
    }

    // A modifier's locals sit in this same frame, so anything recorded here that the
    // function does not own is a modifier's, and the scope check below decides whether
    // the user is currently standing inside that modifier's body.
    let mut extra: Vec<LocalVar> = Vec::new();
    for (ast_id, position) in internal.slots.iter() {
        if let Some(var) = index.by_ast_id(ast_id) {
            if var.function_id != function.ast_id && var.visible_at(offset) {
                positions.insert(ast_id, position);
                extra.push(var.clone());
            }
        }
    }

    let mut out = Vec::new();
    let candidates = index.visible(function.ast_id, offset).into_iter().filter(|var| !var.name.is_empty());
    for var in candidates.chain(extra) {
        let base = positions.get(&var.ast_id).copied();
        let width = var.slots();
        let Some(base) = base else {
            let declaration = frame.decl_pcs.get(&pc_here);
            let reason = if declaration.is_some_and(|declaration| declaration.ast_id == var.ast_id) {
                "this instruction allocates it; step once to see it"
            } else {
                "not allocated yet at this instruction"
            };
            out.push(unavailable(&var, reason));
            continue;
        };
        let Some(width) = width else {
            out.push(unavailable(&var, &format!("unknown stack width for {}", var.display_type())));
            continue;
        };
        if base < 0 || base.saturating_add(width as i64) > sp as i64 {
            // Two different situations look identical from the stack alone, and the
            // user needs to be told which one they are in.
            let pending = var.start <= offset && offset < var.end();
            out.push(unavailable(
                &var,
                if pending {
                    "this instruction allocates it; step once to see it"
                } else {
                    "out of scope: its stack slot has been popped"
                },
            ));
            continue;
        }
        let words: Vec<U256> = (0..width).map(|word| stack_word(stack, sp, base + word as i64)).collect();
        let mut value = read_local(&var, &words, read_memory);
        value.position = Some(base);
        if var.statement_start >= 0 && var.statement_start <= offset && offset < var.statement_end && value.reason.is_empty() {
            value.reason = "still inside its own initialiser".to_string();
        }
        out.push(value);
    }
    out
}

/// Place parameters below the frame base, from the top down.
///
/// Walking in reverse matters: a parameter of unknown width only invalidates the ones
/// *deeper* than it, so one exotic type does not blind the whole frame.
fn param_positions(params: &[LocalVar], entry_sp: Option<i64>) -> BTreeMap<i64, i64> {
    let mut positions = BTreeMap::new();
    let Some(mut cursor) = entry_sp else {
        return positions;
    };
    for var in params.iter().rev() {
        let Some(width) = var.slots() else {
            break;
        };
        cursor -= width as i64;
        positions.insert(var.ast_id, cursor);
    }
    positions
}

/// Bottom-based position -> the top-first stack word.
fn stack_word(stack: &[U256], sp: usize, position: i64) -> U256 {
    stack[sp - 1 - position as usize]
}

fn unavailable(var: &LocalVar, reason: &str) -> LocalValue {
    LocalValue {
        name: if var.name.is_empty() { format!("<{}>", var.kind) } else { var.name.clone() },
        type_label: var.display_type(),
        display: "<unavailable>".to_string(),
        available: false,
        reason: reason.to_string(),
        kind: var.kind.clone(),
        abi_type: String::new(),
        abi_value: None,
        words: Vec::new(),
        position: None,
        writable: false,
    }
}
