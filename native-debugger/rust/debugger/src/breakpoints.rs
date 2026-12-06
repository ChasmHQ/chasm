//! Breakpoints and watchpoints.
//!
//! Ported from `src/chasm_debugger/breakpoints.py`. Numbering is shared across both,
//! exactly as gdb does it, so `delete 3` is unambiguous.
//!
//! Matching runs once per opcode, so it stays cheap: the set is bucketed by kind and
//! line breakpoints hold concrete program counters resolved when they are created. The
//! Python container takes a lock because its UI thread may mutate it while the VM thread
//! runs; here the session owns the set and mutations arrive as messages, so no lock.

use std::collections::{BTreeMap, BTreeSet};

use revm::primitives::U256;

pub const BP_LINE: &str = "line";
pub const BP_FUNCTION: &str = "function";
pub const BP_PC: &str = "pc";
pub const BP_OPCODE: &str = "opcode";

pub const WATCH_WRITE: &str = "w";
pub const WATCH_READ: &str = "r";
pub const WATCH_ACCESS: &str = "a";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakpoint {
    pub number: u64,
    pub kind: String,
    /// What the user typed, for `info breakpoints`.
    pub location: String,
    pub enabled: bool,
    pub temporary: bool,
    pub condition: Option<String>,
    pub ignore_count: u64,
    pub hit_count: u64,
    /// A line breakpoint can cover several pcs across contracts.
    pub file_id: i64,
    pub line: usize,
    pub pcs: BTreeSet<usize>,
    pub opcode: Option<String>,
    pub contract: Option<String>,
    /// Source line known, but no code loaded for it yet.
    pub pending: bool,
    /// Last failure from evaluating `condition`.
    pub condition_error: Option<String>,
}

impl Breakpoint {
    fn new(number: u64, kind: &str, location: String) -> Self {
        Self {
            number,
            kind: kind.to_string(),
            location,
            enabled: true,
            temporary: false,
            condition: None,
            ignore_count: 0,
            hit_count: 0,
            file_id: -1,
            line: 0,
            pcs: BTreeSet::new(),
            opcode: None,
            contract: None,
            pending: false,
            condition_error: None,
        }
    }

    pub fn describe(&self) -> String {
        let mut bits = vec![format!("{:<3} {:<8} {}", self.number, self.kind, self.location)];
        if !self.enabled {
            bits.push("(disabled)".into());
        }
        if self.temporary {
            bits.push("(temporary)".into());
        }
        if let Some(condition) = &self.condition {
            bits.push(format!("if {condition}"));
        }
        if self.ignore_count != 0 {
            bits.push(format!("ignore {}", self.ignore_count));
        }
        if self.hit_count != 0 {
            bits.push(format!("hits {}", self.hit_count));
        }
        if self.pending {
            bits.push("<pending>".into());
        }
        if let Some(error) = &self.condition_error {
            bits.push(format!("[condition failed: {error}]"));
        }
        bits.join(" ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watchpoint {
    pub number: u64,
    /// storage | memory
    pub kind: String,
    pub expression: String,
    pub mode: String,
    pub enabled: bool,
    pub hit_count: u64,
    pub address: Option<Vec<u8>>,
    pub slot: Option<U256>,
    pub offset: Option<u64>,
    pub size: u64,
    pub old_value: Option<U256>,
    pub initialised: bool,
}

impl Watchpoint {
    pub fn describe(&self) -> String {
        let scope = if self.kind == "storage" { "storage" } else { "memory" };
        let label = match self.mode.as_str() {
            WATCH_READ => "rwatch",
            WATCH_ACCESS => "awatch",
            _ => "watch",
        };
        let state = if self.enabled { "" } else { " (disabled)" };
        let hits = if self.hit_count != 0 { format!(" hits {}", self.hit_count) } else { String::new() };
        format!("{:<3} {:<8} {scope} {}{state}{hits}", self.number, label, self.expression)
    }
}

#[derive(Clone, Debug, Default)]
pub struct BreakpointSet {
    counter: u64,
    breakpoints: BTreeMap<u64, Breakpoint>,
    watchpoints: BTreeMap<u64, Watchpoint>,
}

impl BreakpointSet {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_number(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    pub fn add_line(
        &mut self,
        location: impl Into<String>,
        file_id: i64,
        line: usize,
        pcs: impl IntoIterator<Item = usize>,
        temporary: bool,
        condition: Option<String>,
        contract: Option<String>,
    ) -> u64 {
        let number = self.next_number();
        let mut breakpoint = Breakpoint::new(number, BP_LINE, location.into());
        breakpoint.temporary = temporary;
        breakpoint.condition = condition;
        breakpoint.file_id = file_id;
        breakpoint.line = line;
        breakpoint.pcs = pcs.into_iter().collect();
        breakpoint.contract = contract;
        breakpoint.pending = breakpoint.pcs.is_empty();
        self.breakpoints.insert(number, breakpoint);
        number
    }

    pub fn add_pc(&mut self, pc: usize, temporary: bool, condition: Option<String>) -> u64 {
        let number = self.next_number();
        let mut breakpoint = Breakpoint::new(number, BP_PC, format!("*0x{pc:x}"));
        breakpoint.temporary = temporary;
        breakpoint.condition = condition;
        breakpoint.pcs.insert(pc);
        self.breakpoints.insert(number, breakpoint);
        number
    }

    pub fn add_opcode(&mut self, mnemonic: &str, temporary: bool, condition: Option<String>) -> u64 {
        let number = self.next_number();
        let mut breakpoint = Breakpoint::new(number, BP_OPCODE, mnemonic.to_string());
        breakpoint.temporary = temporary;
        breakpoint.condition = condition;
        breakpoint.opcode = Some(mnemonic.to_uppercase());
        self.breakpoints.insert(number, breakpoint);
        number
    }

    pub fn add_function(
        &mut self,
        location: impl Into<String>,
        file_id: i64,
        line: usize,
        pcs: impl IntoIterator<Item = usize>,
        temporary: bool,
        condition: Option<String>,
        contract: Option<String>,
    ) -> u64 {
        let number = self.next_number();
        let mut breakpoint = Breakpoint::new(number, BP_FUNCTION, location.into());
        breakpoint.temporary = temporary;
        breakpoint.condition = condition;
        breakpoint.file_id = file_id;
        breakpoint.line = line;
        breakpoint.pcs = pcs.into_iter().collect();
        breakpoint.contract = contract;
        breakpoint.pending = breakpoint.pcs.is_empty();
        self.breakpoints.insert(number, breakpoint);
        number
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_watch(
        &mut self,
        expression: impl Into<String>,
        kind: &str,
        mode: &str,
        address: Option<Vec<u8>>,
        slot: Option<U256>,
        offset: Option<u64>,
        size: u64,
    ) -> u64 {
        let number = self.next_number();
        let watchpoint = Watchpoint {
            number,
            kind: kind.to_string(),
            expression: expression.into(),
            mode: mode.to_string(),
            enabled: true,
            hit_count: 0,
            address,
            slot,
            offset,
            size,
            old_value: None,
            initialised: false,
        };
        self.watchpoints.insert(number, watchpoint);
        number
    }

    pub fn remove(&mut self, number: u64) -> bool {
        self.breakpoints.remove(&number).is_some() || self.watchpoints.remove(&number).is_some()
    }

    pub fn clear(&mut self) {
        self.breakpoints.clear();
        self.watchpoints.clear();
    }

    pub fn set_enabled(&mut self, number: Option<u64>, enabled: bool) -> usize {
        let mut changed = 0;
        if let Some(number) = number {
            if let Some(breakpoint) = self.breakpoints.get_mut(&number) {
                breakpoint.enabled = enabled;
                changed += 1;
            }
            if let Some(watchpoint) = self.watchpoints.get_mut(&number) {
                watchpoint.enabled = enabled;
                changed += 1;
            }
            return changed;
        }
        for breakpoint in self.breakpoints.values_mut() {
            breakpoint.enabled = enabled;
            changed += 1;
        }
        for watchpoint in self.watchpoints.values_mut() {
            watchpoint.enabled = enabled;
            changed += 1;
        }
        changed
    }

    pub fn listing(&self) -> Vec<String> {
        let mut rows: Vec<String> = self.breakpoints.values().map(Breakpoint::describe).collect();
        rows.extend(self.watchpoints.values().map(Watchpoint::describe));
        rows
    }

    pub fn is_empty(&self) -> bool {
        self.breakpoints.is_empty() && self.watchpoints.is_empty()
    }

    pub fn has_watchpoints(&self) -> bool {
        self.watchpoints.values().any(|watchpoint| watchpoint.enabled)
    }

    /// Breakpoints whose *static* location matches. Conditions are evaluated later.
    pub fn matching(&self, pc: usize, mnemonic: &str, _file_id: i64, _line: usize, contract_name: Option<&str>) -> Vec<u64> {
        let mut hits = Vec::new();
        for breakpoint in self.breakpoints.values() {
            if !breakpoint.enabled {
                continue;
            }
            if breakpoint.kind == BP_OPCODE {
                if breakpoint.opcode.as_deref() == Some(mnemonic) {
                    hits.push(breakpoint.number);
                }
            } else if breakpoint.kind == BP_PC {
                if breakpoint.pcs.contains(&pc) {
                    hits.push(breakpoint.number);
                }
            } else {
                // Contract-scoped breakpoints fire only in that contract. With no
                // recognised contract (e.g. creation code) they must not fire, or a
                // coincidental pc match in another same-file contract triggers them.
                if let Some(contract) = &breakpoint.contract {
                    if Some(contract.as_str()) != contract_name {
                        continue;
                    }
                }
                if breakpoint.pcs.contains(&pc) {
                    hits.push(breakpoint.number);
                }
            }
        }
        hits
    }

    /// Attach pcs to breakpoints set before the relevant contract was loaded.
    pub fn resolve_pending(&mut self, file_id: i64, line: usize, pcs: &[usize]) -> Vec<u64> {
        let mut resolved = Vec::new();
        for breakpoint in self.breakpoints.values_mut() {
            if breakpoint.pending && breakpoint.file_id == file_id && breakpoint.line == line {
                breakpoint.pcs.extend(pcs.iter().copied());
                breakpoint.pending = breakpoint.pcs.is_empty();
                resolved.push(breakpoint.number);
            }
        }
        resolved
    }

    pub fn active_watchpoints(&self) -> Vec<&Watchpoint> {
        self.watchpoints.values().filter(|watchpoint| watchpoint.enabled).collect()
    }

    pub fn breakpoints(&self) -> &BTreeMap<u64, Breakpoint> {
        &self.breakpoints
    }

    pub fn watchpoints(&self) -> &BTreeMap<u64, Watchpoint> {
        &self.watchpoints
    }

    pub fn breakpoint_mut(&mut self, number: u64) -> Option<&mut Breakpoint> {
        self.breakpoints.get_mut(&number)
    }

    pub fn watchpoint_mut(&mut self, number: u64) -> Option<&mut Watchpoint> {
        self.watchpoints.get_mut(&number)
    }
}
