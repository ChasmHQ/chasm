//! Operand provenance: which entry slot, constant, calldata word or memory write
//! produced the value sitting in a stack slot right now.
//!
//! Ported from `src/chasm_debugger/session/provenance.py`. The question a JOP/gadget
//! investigation actually asks — "why did operand N of this CALL get this value" — is
//! answered with a recorder plus a backward slice:
//!
//!   * recording is opt-in (`provenance on`): every executed opcode appends its pc,
//!     mnemonic, gas and the stack before and after it. Pure appends of immutable
//!     records; off by default so normal debugging pays nothing.
//!   * `why N` walks those records newest→oldest from the queried slot: PUSH resolves
//!     to a constant, DUP/SWAP to the slot they copied, a consuming opcode rewires to
//!     the operands it popped, MLOAD chains to the last MSTORE of the same offset (or
//!     "memory at entry"), SLOAD likewise through SSTORE, CALLDATALOAD names its
//!     calldata window. Surviving positions at the frame's first record are the
//!     frame-entry slots.
//!
//! The slice is concrete (it follows recorded values), not a symbolic executor:
//! repeating values are tracked by position, and a hand mutation (`set $stack[i]`) is
//! not recorded, so ask `why` before mutating, or expect the mutated slot's origin to
//! be reported as unknown.

use revm::primitives::U256;
use serde_json::{Value, json};

/// Python defines this bound but the slice does not consult it; kept for the port.
pub const MAX_FRONTIER: usize = 64;
pub const MAX_ORIGINS: usize = 128;

/// One executed opcode, as the recorder stores it. `before`/`after` are bottom-up
/// (the top of the stack is the last element), like Python's tuples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRecord {
    pub step: u64,
    pub pc: usize,
    pub opcode: u8,
    pub mnemonic: String,
    pub depth: usize,
    pub gas_before: u64,
    pub gas_remaining: u64,
    pub mem_size: usize,
    pub before: Vec<U256>,
    pub after: Vec<U256>,
}

/// The per-session recorder; the slice reads it from the controller thread.
#[derive(Clone, Debug, Default)]
pub struct Provenance {
    pub enabled: bool,
    pub records: Vec<StepRecord>,
}

impl Provenance {
    pub fn new() -> Self {
        Self::default()
    }

    /// Python's `record`: a no-op unless recording is enabled.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        step: u64,
        pc: usize,
        opcode: u8,
        mnemonic: impl Into<String>,
        depth: usize,
        gas_before: u64,
        gas_remaining: u64,
        mem_size: usize,
        before: impl IntoIterator<Item = U256>,
        after: impl IntoIterator<Item = U256>,
    ) {
        if !self.enabled {
            return;
        }
        self.records.push(StepRecord {
            step,
            pc,
            opcode,
            mnemonic: mnemonic.into(),
            depth,
            gas_before,
            gas_remaining,
            mem_size,
            before: before.into_iter().collect(),
            after: after.into_iter().collect(),
        });
    }

    /// Drop records past a checkpoint's saved length (restore rolls time back).
    pub fn truncate(&mut self, length: usize) {
        self.records.truncate(length);
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    /// anvil/geth `debug_traceTransaction`-shaped rows, windowed.
    pub fn structlog(&self, offset: usize, limit: usize) -> Value {
        let rows: Vec<Value> = self
            .records
            .iter()
            .skip(offset)
            .take(limit)
            .map(|record| {
                json!({
                    "pc": format!("0x{:x}", record.pc),
                    "op": record.mnemonic,
                    "gas": format!("0x{:x}", record.gas_before),
                    "gasCost": format!("0x{:x}", record.gas_before.saturating_sub(record.gas_remaining)),
                    "depth": record.depth,
                    "stack": record.before.iter().map(|value| word(*value)).collect::<Vec<_>>(),
                    "memSize": record.mem_size,
                    "step": record.step,
                })
            })
            .collect();
        json!({
            "structLogs": rows,
            "total": self.records.len(),
            "offset": offset,
            "truncated": offset.saturating_add(limit) < self.records.len(),
        })
    }
}

// -- the backward slice -------------------------------------------------------

/// One pending position in a record's before-stack, with the chain that got there.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    via: Vec<(usize, String)>,
}

/// Insertion-ordered `dict[int, _Target]`: Python's frontier keeps the *first* chain
/// per position and iterates it in insertion order at the end, while the per-record
/// walk visits positions sorted. A `BTreeMap` alone would reorder the final origins.
#[derive(Clone, Debug, Default)]
struct Frontier {
    entries: Vec<(i64, Target)>,
}

impl Frontier {
    fn insert(&mut self, position: i64, via: Vec<(usize, String)>) {
        if !self.entries.iter().any(|(existing, _)| *existing == position) {
            self.entries.push((position, Target { via }));
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn sorted(&self) -> Vec<(i64, &Target)> {
        let mut entries: Vec<(i64, &Target)> = self.entries.iter().map(|(position, target)| (*position, target)).collect();
        entries.sort_by_key(|(position, _)| *position);
        entries
    }

    fn iter(&self) -> impl Iterator<Item = (i64, &Target)> {
        self.entries.iter().map(|(position, target)| (*position, target))
    }
}

/// One named origin of a stack value, as `why` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Python's early "unknown" dict: `{"kind": "unknown", "detail": ...}` only. The
    /// command layer indexes `origin["via"]`, so this shape is a `KeyError` there.
    Unknown { detail: String },
    /// A traced origin: Python's `Origin.as_dict`.
    Known { kind: String, detail: String, value: Option<String>, via: Vec<(usize, String)> },
}

impl Origin {
    pub fn as_json(&self) -> Value {
        match self {
            Origin::Unknown { detail } => json!({"kind": "unknown", "detail": detail}),
            Origin::Known { kind, detail, value, via } => json!({
                "kind": kind,
                "detail": detail,
                "value": value,
                "via": via.iter().map(|(pc, op)| json!({"pc": pc, "op": op})).collect::<Vec<_>>(),
            }),
        }
    }
}

/// Python's `why_stack` dict: an `error` string, one of the bare early "unknown"
/// dicts, or the origins plus its counters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhyResult {
    Error(String),
    Unknown(String),
    Origins { origins: Vec<Origin>, records_examined: usize, truncated: bool },
}

impl WhyResult {
    pub fn as_json(&self) -> Value {
        match self {
            WhyResult::Error(error) => json!({"error": error}),
            WhyResult::Unknown(detail) => json!({
                "origins": [{"kind": "unknown", "detail": detail}],
            }),
            WhyResult::Origins { origins, records_examined, truncated } => json!({
                "origins": origins.iter().map(Origin::as_json).collect::<Vec<_>>(),
                "records_examined": records_examined,
                "truncated": truncated,
            }),
        }
    }
}

fn unknown(detail: &str) -> WhyResult {
    WhyResult::Unknown(detail.to_string())
}

/// A 32-byte word as 0x + 64 hex chars, as Python's `_word`.
fn word(value: U256) -> String {
    format!("0x{value:064x}")
}

/// Python's `_word(None)` is the literal text `None`; the command still prints it.
fn word_optional(value: Option<U256>) -> String {
    match value {
        Some(value) => word(value),
        None => "None".to_string(),
    }
}

/// Python's `f"0x{-1:064x}"`, only reachable when the offset operand is missing.
fn word_minus_one() -> String {
    format!("0x-{:063x}", 1u8)
}

/// `DUP(\d+)$`.
fn dup_index(mnemonic: &str) -> Option<i64> {
    let suffix = mnemonic.strip_prefix("DUP")?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    suffix.parse().ok()
}

/// `SWAP(\d+)$`.
fn swap_index(mnemonic: &str) -> Option<i64> {
    let suffix = mnemonic.strip_prefix("SWAP")?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    suffix.parse().ok()
}

/// (pops, pushes) per mnemonic — evm.codes semantics, as Python's `_ARITY`. DUP/SWAP
/// are handled structurally and PUSH\* resolve to constants, so they are absent.
fn arity(mnemonic: &str) -> Option<(i64, i64)> {
    Some(match mnemonic {
        "STOP" | "INVALID" => (0, 0),
        "ADD" | "SUB" | "MUL" | "DIV" | "SDIV" | "MOD" | "SMOD" | "EXP" | "SIGNEXTEND" | "LT" | "GT" | "SLT" | "SGT" | "EQ" | "AND" | "OR" | "XOR" | "BYTE" | "SHL" | "SHR" | "SAR" | "KECCAK256" | "SHA3" => (2, 1),
        "ADDMOD" | "MULMOD" => (3, 1),
        "NOT" | "BALANCE" | "EXTCODESIZE" | "EXTCODEHASH" | "BLOCKHASH" | "BLOBHASH" | "MLOAD" | "SLOAD" | "TLOAD" | "CALLDATALOAD" => (1, 1),
        "ADDRESS" | "ORIGIN" | "CALLER" | "CALLVALUE" | "CALLDATASIZE" | "CODESIZE" | "GASPRICE" | "COINBASE" | "TIMESTAMP" | "NUMBER" | "PREVRANDAO" | "DIFFICULTY" | "GASLIMIT" | "CHAINID" | "SELFBALANCE" | "BASEFEE" | "BLOBBASEFEE" | "PC" | "MSIZE" | "GAS" | "RETURNDATASIZE" | "PUSH0" => (0, 1),
        "POP" | "SELFDESTRUCT" => (1, 0),
        "MSTORE" | "MSTORE8" | "SSTORE" | "TSTORE" | "JUMP" | "RETURN" | "REVERT" => (2, 0),
        "JUMPI" | "CALLDATACOPY" | "CODECOPY" | "RETURNDATACOPY" | "MCOPY" => (3, 0),
        "EXTCODECOPY" => (4, 0),
        "CREATE" => (3, 1),
        "CALL" | "CALLCODE" => (7, 1),
        "DELEGATECALL" | "STATICCALL" => (6, 1),
        "LOG0" => (2, 0),
        "LOG1" => (3, 0),
        "LOG2" => (4, 0),
        "LOG3" => (5, 0),
        "LOG4" => (6, 0),
        _ => return None,
    })
}

/// Opcodes whose single pushed result carries a named external origin.
fn origin_kind(mnemonic: &str) -> Option<&'static str> {
    Some(match mnemonic {
        "CALLDATALOAD" => "calldata",
        "MLOAD" => "memory",
        "SLOAD" => "storage",
        "SHA3" | "KECCAK256" => "keccak",
        "CALL" | "CALLCODE" | "DELEGATECALL" | "STATICCALL" => "call-output",
        "CREATE" | "CREATE2" => "create",
        "CODECOPY" => "codecopy",
        "EXTCODECOPY" => "extcodecopy",
        "RETURNDATACOPY" => "returndatacopy",
        "CALLDATACOPY" => "calldatacopy",
        _ => return None,
    })
}

/// The contiguous newest run of records at one depth: this frame's execution.
fn frame_tail(records: &[StepRecord], depth: usize) -> Vec<&StepRecord> {
    let mut tail: Vec<&StepRecord> = Vec::new();
    for record in records.iter().rev() {
        if record.depth != depth {
            break;
        }
        tail.push(record);
    }
    tail.reverse();
    tail
}

/// The newest record < `before_index` writing `mnemonic` with `offset_value`.
///
/// MSTORE/SSTORE pop (offset, value): offset second-from-top, value top of the
/// record's before-stack. Returns `(record_index, offset_pos, value_pos)`.
fn last_store(tail: &[&StepRecord], before_index: usize, mnemonic: &str, offset_value: U256) -> Option<(usize, usize, usize)> {
    for index in (0..before_index).rev() {
        let record = tail[index];
        if record.mnemonic != mnemonic {
            continue;
        }
        let height = record.before.len();
        if height < 2 {
            continue;
        }
        let offset_pos = height - 2;
        if record.before[offset_pos] != offset_value {
            continue;
        }
        return Some((index, offset_pos, height - 1));
    }
    None
}

/// Trace one current stack slot back to its origins.
///
/// `stack_bottom_up` has the top value last; `index_from_top` is the gdb convention
/// (`$stack[0]` = top).
pub fn why_stack(records: &[StepRecord], depth: usize, stack_bottom_up: &[U256], index_from_top: i64) -> WhyResult {
    if records.is_empty() {
        return unknown("recording is off");
    }
    let sp = stack_bottom_up.len();
    if index_from_top < 0 || index_from_top as u64 >= sp as u64 {
        return WhyResult::Error(format!("stack index {index_from_top} out of range (sp={sp})"));
    }

    let tail = frame_tail(records, depth);
    if tail.is_empty() {
        return unknown("no records at this depth");
    }

    let latest = tail[tail.len() - 1];
    let start_position = latest.after.len() as i64 - 1 - index_from_top;
    let mut frontier = Frontier::default();
    frontier.insert(start_position, vec![(latest.pc, latest.mnemonic.clone())]);
    let mut origins: Vec<Origin> = Vec::new();
    let mut entry_stack: Vec<U256> = Vec::new();

    for record_index in (0..tail.len()).rev() {
        let record = tail[record_index];
        let before = &record.before;
        let after = &record.after;
        let height_before = before.len();
        let height_after = after.len();
        let dup = dup_index(&record.mnemonic);
        let swap = swap_index(&record.mnemonic);
        let (pops, pushed_base) = if dup.is_none() && swap.is_none() {
            // Unknown mnemonic: approximate with the height delta. Right for
            // net-consumers, wrong for balanced unknowns — the table covers every
            // opcode that can appear in real bytecode.
            let pops = arity(&record.mnemonic).map(|(pops, _)| pops).unwrap_or(if height_before > height_after { (height_before - height_after) as i64 } else { 0 });
            (pops, height_before as i64 - pops)
        } else {
            (0, height_before as i64)
        };

        let mut next_frontier = Frontier::default();
        for (position, target) in frontier.sorted() {
            if let Some(k) = dup {
                if height_after == height_before + 1 {
                    let source = height_before as i64 - k;
                    carry(&mut next_frontier, if position == height_before as i64 { source } else { position }, target, Some(record));
                    continue;
                }
            }
            if let Some(k) = swap {
                if height_after == height_before {
                    let top = height_before as i64 - 1;
                    let other = top - k;
                    if position == top {
                        carry(&mut next_frontier, other, target, Some(record));
                    } else if position == other {
                        carry(&mut next_frontier, top, target, Some(record));
                    } else {
                        carry(&mut next_frontier, position, target, None);
                    }
                    continue;
                }
            }
            if position < pushed_base {
                carry(&mut next_frontier, position, target, None);
                continue;
            }

            let mut via = Vec::with_capacity(target.via.len() + 1);
            via.push((record.pc, record.mnemonic.clone()));
            via.extend(target.via.iter().cloned());
            let value = if position >= 0 && (position as usize) < height_after { Some(after[position as usize]) } else { None };
            let kind = origin_kind(&record.mnemonic);

            if record.mnemonic.starts_with("PUSH") {
                let shown = word_optional(value);
                origins.push(Origin::Known { kind: "constant".to_string(), detail: shown.clone(), value: Some(shown), via });
                continue;
            }

            if let Some(kind) = kind.filter(|kind| *kind == "memory" || *kind == "storage") {
                let offset_pos = height_before as i64 - pops;
                let offset_value = if offset_pos >= 0 && (offset_pos as usize) < height_before { Some(before[offset_pos as usize]) } else { None };
                let shown = match offset_value {
                    Some(value) => word(value),
                    None => word_minus_one(),
                };
                let detail = format!("{kind}[{shown}]");
                let store = offset_value.and_then(|offset| last_store(&tail, record_index, if kind == "storage" { "SSTORE" } else { "MSTORE" }, offset));
                match store {
                    None => origins.push(Origin::Known { kind: format!("{kind}-entry"), detail, value: Some(word_optional(value)), via: via.clone() }),
                    Some((store_index, _offset_pos, value_pos)) => {
                        let stored = tail[store_index];
                        origins.push(Origin::Known {
                            kind: kind.to_string(),
                            detail: format!("{detail}, written by {} at pc 0x{:04x}", stored.mnemonic, stored.pc),
                            value: Some(word_optional(value)),
                            via: via.clone(),
                        });
                        // Chain through the storing record's value operand.
                        carry(&mut next_frontier, value_pos as i64, &Target { via: via.clone() }, None);
                    }
                }
                if offset_pos >= 0 && (offset_pos as usize) < height_before {
                    carry(&mut next_frontier, offset_pos, &Target { via: via.clone() }, None);
                }
                continue;
            }

            if let Some(kind) = kind {
                let mut detail = format!("{} result", record.mnemonic);
                if kind == "calldata" {
                    let offset_pos = height_before as i64 - pops;
                    if offset_pos >= 0 && (offset_pos as usize) < height_before {
                        detail = format!("calldata[{}..+0x20]", word(before[offset_pos as usize]));
                    }
                }
                origins.push(Origin::Known { kind: kind.to_string(), detail, value: Some(word_optional(value)), via: via.clone() });
            }

            let mut consumed_pos = pushed_base;
            while consumed_pos < height_before as i64 {
                carry(&mut next_frontier, consumed_pos, &Target { via: via.clone() }, None);
                consumed_pos += 1;
            }
        }

        frontier = next_frontier;
        if record_index == 0 {
            entry_stack = before.clone();
        }
        if frontier.is_empty() || origins.len() >= MAX_ORIGINS {
            break;
        }
    }

    for (position, target) in frontier.iter() {
        let from_top = if entry_stack.is_empty() { position } else { entry_stack.len() as i64 - 1 - position };
        let value = if !entry_stack.is_empty() && position >= 0 && (position as usize) < entry_stack.len() {
            Some(word(entry_stack[position as usize]))
        } else {
            None
        };
        origins.push(Origin::Known {
            kind: "entry-slot".to_string(),
            detail: format!("frame-entry stack, {from_top} from top (absolute position {position})"),
            value,
            via: target.via.clone(),
        });
    }

    let truncated = origins.len() > MAX_ORIGINS;
    origins.truncate(MAX_ORIGINS);
    WhyResult::Origins { origins, records_examined: tail.len(), truncated }
}

fn carry(frontier: &mut Frontier, position: i64, target: &Target, record: Option<&StepRecord>) {
    if position < 0 {
        return;
    }
    let via = match record {
        Some(record) => {
            let mut via = Vec::with_capacity(target.via.len() + 1);
            via.push((record.pc, record.mnemonic.clone()));
            via.extend(target.via.iter().cloned());
            via
        }
        None => target.via.clone(),
    };
    // Positions already pending keep their first chain; the merge is lossy on
    // purpose — one representative path per slot keeps the answer bounded.
    frontier.insert(position, via);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(step: u64, pc: usize, mnemonic: &str, before: &[u64], after: &[u64]) -> StepRecord {
        StepRecord {
            step,
            pc,
            opcode: 0,
            mnemonic: mnemonic.to_string(),
            depth: 0,
            gas_before: 100,
            gas_remaining: 90,
            mem_size: 0,
            before: before.iter().map(|value| U256::from(*value)).collect(),
            after: after.iter().map(|value| U256::from(*value)).collect(),
        }
    }

    #[test]
    fn push_constant_traces_back_through_dup_and_swap() {
        let records = vec![
            record(0, 0x00, "PUSH1", &[], &[2]),
            record(1, 0x02, "PUSH1", &[2], &[2, 3]),
            record(2, 0x04, "DUP2", &[2, 3], &[2, 3, 2]),
            record(3, 0x05, "SWAP1", &[2, 3, 2], &[2, 2, 3]),
            record(4, 0x06, "ADD", &[2, 2, 3], &[2, 5]),
        ];
        let stack = [U256::from(2u8), U256::from(5u8)];
        let WhyResult::Origins { origins, records_examined, truncated } = why_stack(&records, 0, &stack, 0) else {
            panic!("expected origins");
        };
        assert_eq!(origins.len(), 2);
        let Origin::Known { kind, value, via, .. } = &origins[0] else { panic!("expected a known origin") };
        assert_eq!(kind, "constant");
        assert_eq!(value.as_deref(), Some("0x0000000000000000000000000000000000000000000000000000000000000003"));
        // The latest record is seeded into the chain and re-added by the slice, as in
        // Python: the repeated ADD hop is load-bearing parity.
        assert_eq!(via.iter().map(|(pc, _)| *pc).collect::<Vec<_>>(), vec![0x02, 0x04, 0x05, 0x06, 0x06]);
        let Origin::Known { value, .. } = &origins[1] else { panic!("expected a known origin") };
        assert_eq!(value.as_deref(), Some("0x0000000000000000000000000000000000000000000000000000000000000002"));
        assert_eq!(records_examined, 5);
        assert!(!truncated);
    }

    #[test]
    fn empty_recording_and_unknown_depth_are_reported() {
        let empty = why_stack(&[], 0, &[U256::from(1u8)], 0);
        assert_eq!(empty.as_json(), json!({"origins": [{"kind": "unknown", "detail": "recording is off"}]}));

        let records = vec![record(0, 0, "PUSH1", &[], &[1])];
        let missing = why_stack(&records, 2, &[U256::from(1u8)], 0);
        assert_eq!(missing.as_json(), json!({"origins": [{"kind": "unknown", "detail": "no records at this depth"}]}));
        let out_of_range = why_stack(&records, 0, &[U256::from(1u8)], 3);
        assert_eq!(out_of_range, WhyResult::Error("stack index 3 out of range (sp=1)".to_string()));
    }

    #[test]
    fn recorder_respects_enabled_and_truncate() {
        let mut provenance = Provenance::new();
        provenance.record(0, 0, 0, "PUSH1", 0, 1, 1, 0, [], [U256::from(1u8)]);
        assert!(provenance.records.is_empty());
        provenance.enabled = true;
        provenance.record(0, 0, 0, "PUSH1", 0, 1, 1, 0, [], [U256::from(1u8)]);
        provenance.record(1, 1, 0, "PUSH1", 0, 1, 1, 0, [U256::from(1u8)], [U256::from(1u8), U256::from(2u8)]);
        assert_eq!(provenance.records.len(), 2);
        provenance.truncate(1);
        assert_eq!(provenance.records.len(), 1);
        provenance.clear();
        assert!(provenance.records.is_empty());
        assert!(provenance.enabled);
    }
}
