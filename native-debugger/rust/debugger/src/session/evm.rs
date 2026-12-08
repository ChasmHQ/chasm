//! The live session: drive the REVM engine, apply the stop policy, and expose the pause
//! the commands and frontends read.
//!
//! Ported from `RevmDebugSession._drive_transaction` and `_snapshot_from_raw` in
//! `src/chasm_debugger/session/revm.py`. The engine is the same `DebugEngine` the
//! Python binding wraps; the behaviour above it (when to surface a stop, frames, source
//! attribution, backtrace, locals) is what this module adds.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use chasm_revm_core::{
    AccountSpec, ChainConfig, DebugEngine, DebugEvent, Finished as CoreFinished, Snapshot as CoreSnapshot, StateCommand,
};
use revm::primitives::{Address, Bytes, U256};

use crate::artifact::Project;
use crate::breakpoints::{BP_OPCODE, BP_PC, BreakpointSet, WATCH_ACCESS, WATCH_READ, WATCH_WRITE, Watchpoint};
use crate::code::CodeIndex;
use crate::frames::{FunctionIndex, FunctionInfo};
use crate::locals::index::LocalsIndex;
use crate::locals::values::LocalValue;
use crate::mapping::LineIndex;
use crate::session::frames::{BacktraceRow, EvmFrameState, FrameInput, RawStep, advance_internal, breakpoint_hits, build_backtrace, is_dispatcher, reconcile_internal, sync_frames};
use crate::session::framelocals::read_frame_locals;
use crate::session::policy::{PolicySnapshot, StepMode, StopPolicy};
use crate::session::provenance::Provenance;

mod extra;
pub mod fork;
mod inspect;
pub use inspect::{DisassemblyRow, FindHit, FindResult, FrameInfo, LocalRow};

/// One pause, in the shape the command layer and frontends read.
#[derive(Clone, Debug)]
pub struct SnapshotView {
    pub step: u64,
    pub pc: usize,
    pub opcode: u8,
    pub mnemonic: String,
    pub depth: usize,
    pub gas_remaining: u64,
    pub gas_used: u64,
    pub gas_limit: u64,
    pub gas_refund: i64,

    pub address: Address,
    pub code_address: Address,
    pub sender: Address,
    pub origin: Address,
    pub value: U256,
    pub calldata: Vec<u8>,
    pub is_static: bool,

    /// Top of stack first, as the engine and the Python snapshot report it.
    pub stack: Vec<U256>,
    pub memory_size: usize,
    pub memory: Vec<u8>,

    pub contract_name: Option<String>,
    pub source_key: Option<String>,
    pub file_id: i64,
    pub line: usize,
    pub col: i64,
    pub end_line: usize,
    pub jump: String,
    pub function: Option<FunctionInfo>,

    pub backtrace: Vec<BacktraceRow>,
    pub locals: Vec<LocalValue>,
    pub stop_reason: String,
    pub hit_breakpoints: Vec<u64>,
    pub internal_len: usize,
    pub annotation: String,
}

impl SnapshotView {
    pub fn has_source(&self) -> bool {
        self.line > 0 && self.source_key.is_some()
    }
}

pub enum SessionEvent {
    Paused(Box<SnapshotView>),
    Finished(CoreFinished),
}

pub const FORK_SESSION_INVALID: &str = "fork execution failed; restart required (provider details redacted)";

/// What a host call (a CALL into the cheatcode or console address) answers with.
pub enum HostReply {
    Return(Vec<u8>),
    Revert(Vec<u8>),
}

/// The cheatcode seam: Python's `apply_cheat` lives behind this, so the session core
/// does not depend on the cheatcode table. Console and unknown addresses never reach it.
pub trait CheatHandler: Send {
    fn set_environment(&mut self, _environment: crate::cheatcodes::host::SessionEnvironment) {}
    /// Reconstruct the handler for a new test, or reject isolation if unsupported.
    fn fresh_for_test(&self) -> Result<Box<dyn CheatHandler>, String> {
        Err("cheat handler cannot be reconstructed for a fresh test".to_string())
    }
    fn apply(&mut self, engine: &DebugEngine, caller: Address, data: &[u8]) -> HostReply;
}

/// What drives a multi-transaction target: Python's `RevmTestsDriver` runs deploy,
/// `setUp` and each selected test inside one session run, so `continue` from one test's
/// last pause lands on the next test's breakpoint instead of "program finished".
pub trait TransactionDriver: Send {
    /// Called when a transaction finishes. Return `Ok(true)` after queueing the next
    /// transaction to keep the current resume going, `Ok(false)` when the target is done,
    /// or `Err` when the target itself failed (recorded as `exit_error`).
    fn on_finished(&mut self, session: &mut LiveSession, finished: &CoreFinished) -> Result<bool, String>;
}

/// Evaluates a breakpoint condition in the paused frame: the engine (paused), the frame,
/// its readable locals, and the condition text.
pub type ConditionHook = dyn FnMut(&DebugEngine, &EvmFrameState, &[LocalValue], &str) -> Result<bool, String> + Send;

/// forge-std's console.sol and `vm` addresses, as the engine routes them to the host.
pub use chasm_revm_core::{CHEATCODE_ADDRESS as VM_ADDRESS, CONSOLE_ADDRESS};

/// Python's `_error_payload`: `Error(string)` carrying `reason`.
pub fn error_payload(reason: &str) -> Vec<u8> {
    let mut out = vec![0x08, 0xc3, 0x79, 0xa0];
    let mut word = [0u8; 32];
    word[31] = 0x20;
    out.extend_from_slice(&word);
    let mut length = [0u8; 32];
    length[24..].copy_from_slice(&(reason.len() as u64).to_be_bytes());
    out.extend_from_slice(&length);
    out.extend_from_slice(reason.as_bytes());
    out.resize(out.len() + (32 - reason.len() % 32) % 32, 0);
    out
}

const MEMORY_WRITE_MNEMONICS: [&str; 7] = ["MSTORE", "MSTORE8", "CALLDATACOPY", "CODECOPY", "EXTCODECOPY", "RETURNDATACOPY", "MCOPY"];

/// Python's `_memory_write_range`: the `[start, end)` an instruction writes.
fn memory_write_range(view: &SnapshotView) -> Option<(U256, U256)> {
    let stack = &view.stack;
    let (start, size) = match view.mnemonic.as_str() {
        "MSTORE" if !stack.is_empty() => (stack[0], U256::from(32u8)),
        "MSTORE8" if !stack.is_empty() => (stack[0], U256::from(1u8)),
        "EXTCODECOPY" if stack.len() >= 4 => (stack[1], stack[3]),
        "CALLDATACOPY" | "CODECOPY" | "RETURNDATACOPY" | "MCOPY" if stack.len() >= 3 => (stack[0], stack[2]),
        _ => return None,
    };
    Some((start, start.saturating_add(size)))
}

fn format_watch_value(value: Option<U256>) -> String {
    match value {
        None => "<unset>".to_string(),
        Some(value) => format!("0x{value:x}"),
    }
}

fn watch_address_matches(watchpoint: &Watchpoint, address: Address) -> bool {
    watchpoint.address.as_deref().is_none_or(|watched| watched == address.as_slice())
}

/// A live debugging session over one compiled project.
pub struct LiveSession {
    engine: DebugEngine,
    project: Project,
    functions: FunctionIndex,
    locals: LocalsIndex,
    code: CodeIndex,
    pub breakpoints: BreakpointSet,
    policy: StopPolicy,
    frames: Vec<EvmFrameState>,
    last_raw: Option<RawStep>,
    pub last_snapshot: Option<SnapshotView>,
    pub armed: bool,
    pub stop_on_revert: bool,
    pub finished: Option<CoreFinished>,
    pub last_revert: Option<String>,
    pub gas_by_line: BTreeMap<(i64, usize), u64>,
    pub gas_by_opcode: BTreeMap<String, u64>,
    /// First-seen order of the keys above: Python's dicts keep insertion order, and its
    /// stable sort by gas leaves ties in that order.
    pub gas_line_order: Vec<(i64, usize)>,
    pub gas_opcode_order: Vec<String>,
    /// The engine is paused and waiting for a resume command.
    paused: bool,
    /// Only the driver callback at a transaction boundary may replace a used test chain.
    driver_transition: bool,
    /// Set after the first transaction submission, including after a chain replacement.
    transaction_submitted: bool,
    /// Watchpoint number -> value before a pending write, as `_pending_watches`.
    pending_watches: BTreeMap<u64, Option<U256>>,
    /// The latest pause before the policy decided on it, as `_raw_snapshot`.
    raw_snapshot: Option<SnapshotView>,
    /// Code of each live frame, outermost first, for opcode/watch breakpoints.
    frame_codes: Vec<Vec<u8>>,
    cheats: Option<Box<dyn CheatHandler>>,
    cheat_environment: crate::cheatcodes::host::SessionEnvironment,
    test_generation: u64,
    identity: Arc<()>,
    condition_hook: Option<Box<ConditionHook>>,
    driver: Option<Box<dyn TransactionDriver>>,
    /// Python's `exit_error`: the target raised instead of finishing.
    pub exit_error: Option<String>,
    pub console_lines: Vec<String>,
    /// The engine's latest raw pause; the inspect API reads frames and memory from it.
    last_core: Option<CoreSnapshot>,
    /// Python's `diverged`: only meaningful on a fork.
    pub diverged: bool,
    pub fork_anchored: bool,
    /// Created address -> qualified artifact name, as `_deployed`.
    pub deployed: BTreeMap<Address, String>,
    /// Opt-in opcode recording behind `provenance`/`why`, as `session.provenance`.
    pub provenance: Provenance,
    /// The previous raw pause's opcode state, as `_last_raw` for `_record_provenance`.
    provenance_last: Option<PauseRecord>,
    /// Set for a session on a pinned mainnet fork (`from_fork_plan`).
    fork: Option<Box<fork::ForkState>>,
}

impl LiveSession {
    /// Build a session for `project` on a fresh chain seeded with `accounts`.
    pub fn new(project: Project, accounts: Vec<AccountSpec>, stop_at_start: bool) -> Self {
        let line_indexes: HashMap<i64, LineIndex> = project.sources.values().filter(|source| source.file_id >= 0).map(|source| (source.file_id, LineIndex::new(&source.text))).collect();
        let functions = FunctionIndex::new(&project.asts);
        let locals = LocalsIndex::new(&project.asts);
        let code = CodeIndex::new(project.clone(), line_indexes);
        let engine = DebugEngine::new(ChainConfig { accounts, breakpoints: Vec::new() });
        Self {
            engine,
            project,
            functions,
            locals,
            code,
            breakpoints: BreakpointSet::new(),
            policy: StopPolicy::new(stop_at_start),
            frames: Vec::new(),
            last_raw: None,
            last_snapshot: None,
            armed: false,
            stop_on_revert: true,
            finished: None,
            last_revert: None,
            gas_by_line: BTreeMap::new(),
            gas_by_opcode: BTreeMap::new(),
            gas_line_order: Vec::new(),
            gas_opcode_order: Vec::new(),
            paused: false,
            driver_transition: false,
            transaction_submitted: false,
            pending_watches: BTreeMap::new(),
            raw_snapshot: None,
            frame_codes: Vec::new(),
            cheats: None,
            cheat_environment: crate::cheatcodes::host::SessionEnvironment::default(),
            test_generation: 0,
            identity: Arc::new(()),
            condition_hook: None,
            driver: None,
            exit_error: None,
            console_lines: Vec::new(),
            last_core: None,
            diverged: false,
            fork_anchored: false,
            deployed: BTreeMap::new(),
            provenance: Provenance::new(),
            provenance_last: None,
            fork: None,
        }
    }

    /// Stop at the next transaction's first source line, as `stop_at_start` does for
    /// the first one.
    pub fn arm_opening_stop(&mut self) {
        self.policy.opening_stop_pending = true;
    }

    /// Python's `sorted(gas_by_line.items(), key=lambda kv: -kv[1])`: highest first, ties
    /// in first-seen order.
    pub fn gas_lines_ranked(&self) -> Vec<((i64, usize), u64)> {
        let mut rows: Vec<((i64, usize), u64)> = self.gas_line_order.iter().map(|key| (*key, self.gas_by_line[key])).collect();
        rows.sort_by(|left, right| right.1.cmp(&left.1));
        rows
    }

    /// Python's `sorted(gas_by_opcode.items(), key=lambda kv: -kv[1])`.
    pub fn gas_opcodes_ranked(&self) -> Vec<(String, u64)> {
        let mut rows: Vec<(String, u64)> = self.gas_opcode_order.iter().map(|key| (key.clone(), self.gas_by_opcode[key])).collect();
        rows.sort_by(|left, right| right.1.cmp(&left.1));
        rows
    }

    /// Install the driver that queues the target's next transaction.
    pub fn set_driver(&mut self, driver: Box<dyn TransactionDriver>) {
        self.driver = Some(driver);
    }

    /// Install the cheatcode table behind `VM_ADDRESS`.
    pub fn set_cheats(&mut self, mut cheats: Box<dyn CheatHandler>) {
        cheats.set_environment(self.cheat_environment.clone());
        self.cheats = Some(cheats);
    }

    pub fn cheat_environment(&self) -> &crate::cheatcodes::host::SessionEnvironment {
        &self.cheat_environment
    }

    pub fn test_generation(&self) -> u64 {
        self.test_generation
    }

    pub(crate) fn identity(&self) -> &Arc<()> {
        &self.identity
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn functions(&self) -> &FunctionIndex {
        &self.functions
    }

    pub fn locals_index(&self) -> &LocalsIndex {
        &self.locals
    }

    pub fn code_index(&mut self) -> &mut CodeIndex {
        &mut self.code
    }

    pub fn frames(&self) -> &[EvmFrameState] {
        &self.frames
    }

    pub fn engine(&self) -> &DebugEngine {
        &self.engine
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Run a transaction on the engine. Breakpoints for the opening stop are installed
    /// first, because the engine starts executing as soon as the transaction is queued.
    pub fn transact(&mut self, transaction: chasm_revm_core::TransactionRequest) -> Result<(), String> {
        self.sync_engine_breakpoints()?;
        self.transact_as_is(transaction)
    }

    /// Python's `deploy`: the transaction runs on whatever breakpoints the engine already
    /// has, which right after `reset_chain` is none, so a test's deployment never pauses.
    pub fn transact_as_is(&mut self, transaction: chasm_revm_core::TransactionRequest) -> Result<(), String> {
        // A rejected submission must not invalidate the current paused session.
        self.engine.transact(transaction).map_err(|error| error.to_string())?;
        self.transaction_submitted = true;
        self.policy.raw_entry_pending = false;
        self.paused = false;
        self.armed = true;
        self.policy.armed = true;
        self.finished = None;
        self.exit_error = None;
        self.last_revert = None;
        self.last_snapshot = None;
        self.last_core = None;
        // REVM starts a fresh call stack for every transaction; a prior call's internal
        // frames must not be reused for this transaction's pc (`_drive_transaction`).
        self.frames.clear();
        self.frame_codes.clear();
        self.last_raw = None;
        self.raw_snapshot = None;
        // Python's `_drive_transaction` clears the recording at every transaction
        // start; the `provenance` flag itself survives.
        self.provenance.clear();
        self.provenance_last = None;
        Ok(())
    }

    pub fn file_id_for(&self, source_key: &str) -> Option<i64> {
        self.code.file_id_for(source_key)
    }

    pub fn resolve_line(&self, file_id: i64, line: usize) -> (usize, Vec<usize>) {
        self.code.resolve_line(file_id, line)
    }

    /// Python's `break_at_line`: snap to the nearest executable line, then break there.
    pub fn break_at_line(&mut self, source_key: &str, line: usize, temporary: bool, condition: Option<String>) -> Result<(u64, usize), String> {
        let file_id = self.file_id_for(source_key).ok_or_else(|| format!("no source file matching '{source_key}'"))?;
        let (snapped, pcs) = self.resolve_line(file_id, line);
        let number = self.breakpoints.add_line(format!("{source_key}:{snapped}"), file_id, snapped, pcs, temporary, condition, None);
        Ok((number, snapped))
    }

    /// Python's `break_at_function`: the first executable line of the body.
    pub fn break_at_function(&mut self, name: &str, temporary: bool, condition: Option<String>) -> Result<(u64, usize), String> {
        let matches: Vec<FunctionInfo> = self.functions.find(name).into_iter().cloned().collect();
        if matches.is_empty() {
            return Err(format!("no function named '{name}'"));
        }
        if matches.len() > 1 {
            let names: std::collections::BTreeSet<String> = matches.iter().map(FunctionInfo::display_name).collect();
            return Err(format!("'{name}' is ambiguous; try one of: {}", names.into_iter().collect::<Vec<_>>().join(", ")));
        }
        let function = &matches[0];
        let line = self.project.source_by_id(function.file_id).map(|source| LineIndex::new(&source.text).line_col(function.start).0).unwrap_or(0);
        let (mut body_line, mut pcs) = self.resolve_line(function.file_id, line + 1);
        if pcs.is_empty() {
            (body_line, pcs) = self.resolve_line(function.file_id, line);
        }
        let number = self.breakpoints.add_function(function.display_name(), function.file_id, body_line, pcs, temporary, condition, Some(function.contract.clone()));
        Ok((number, body_line))
    }

    pub fn break_at_opcode(&mut self, mnemonic: &str, temporary: bool, condition: Option<String>) -> u64 {
        self.breakpoints.add_opcode(mnemonic, temporary, condition)
    }

    pub fn break_at_pc(&mut self, pc: usize, temporary: bool, condition: Option<String>) -> u64 {
        self.breakpoints.add_pc(pc, temporary, condition)
    }

    pub fn watch_storage(&mut self, expression: &str, slot: U256, address: Option<Address>, mode: &str) -> u64 {
        self.breakpoints.add_watch(expression, "storage", mode, address.map(|address| address.to_vec()), Some(slot), None, 32)
    }

    pub fn watch_memory(&mut self, expression: &str, offset: u64, size: u64) -> u64 {
        self.breakpoints.add_watch(expression, "memory", WATCH_WRITE, None, None, Some(offset), size)
    }

    /// Python's `set_eval_hook` for breakpoint conditions: `(session view, condition)`
    /// -> whether it holds, or the error text recorded as `condition_error`.
    pub fn set_condition_hook(&mut self, hook: Box<ConditionHook>) {
        self.condition_hook = Some(hook);
    }

    /// Remember a successful create's artifact, as Python's `transact` does.
    pub fn record_deployment(&mut self, init_code: &[u8], created: Address) {
        if let Some(name) = self.code.artifact_for(init_code, true).map(|artifact| artifact.qualified_name()) {
            self.deployed.insert(created, name);
        }
    }

    /// The engine-level breakpoints Python's `_sync_breakpoints` installs: opening
    /// stops land on every source-mapped pc, then declaration pcs and internal-call
    /// jump pcs keep their breakpoint reason while stepping, plus the user's own
    /// pc/opcode breakpoints.
    fn sync_engine_breakpoints(&mut self) -> Result<(), String> {
        let mut points: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        let mut watched: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
        for watchpoint in self.breakpoints.active_watchpoints() {
            if watchpoint.kind == "storage" {
                if watchpoint.mode == WATCH_READ || watchpoint.mode == WATCH_ACCESS {
                    watched.insert("SLOAD");
                }
                if watchpoint.mode == WATCH_WRITE || watchpoint.mode == WATCH_ACCESS {
                    watched.insert("SSTORE");
                }
            } else if watchpoint.kind == "memory" {
                watched.extend(MEMORY_WRITE_MNEMONICS);
            }
        }
        // Discover raw callees before resuming past their first opcode.
        if self.policy.raw_entry_pending || self.fork.is_some() {
            points.insert(0);
        }
        let breakpoints: Vec<crate::breakpoints::Breakpoint> = self.breakpoints.breakpoints().values().filter(|breakpoint| breakpoint.enabled).cloned().collect();
        for breakpoint in &breakpoints {
            if breakpoint.kind == BP_PC && breakpoint.contract.is_none() {
                points.extend(breakpoint.pcs.iter().copied());
            }
        }
        let opcode_breaks: Vec<&str> = breakpoints.iter().filter(|breakpoint| breakpoint.kind == BP_OPCODE).filter_map(|breakpoint| breakpoint.opcode.as_deref()).collect();
        for code in self.frame_codes.clone() {
            let disassembly = self.code.disassembly_shared(&code).clone();
            for instruction in disassembly.instructions() {
                let mnemonic = instruction.mnemonic.as_str();
                if watched.contains(mnemonic) || opcode_breaks.contains(&mnemonic) {
                    points.insert(instruction.pc);
                }
            }
        }
        let opening = self.policy.opening_stop_pending && (self.breakpoints.breakpoints().is_empty() || self.policy.restart_opening);
        let artifacts: Vec<(String, Vec<u8>, Vec<u8>, String, String)> = self
            .project
            .artifacts
            .values()
            .map(|artifact| (artifact.name.clone(), artifact.deployed_bytecode.clone(), artifact.bytecode.clone(), artifact.deployed_source_map.clone(), artifact.source_map.clone()))
            .collect();
        for (name, deployed, bytecode, deployed_source_map, source_map) in artifacts {
            for (code, map_text, is_create) in [(deployed, deployed_source_map, false), (bytecode, source_map, true)] {
                if code.is_empty() {
                    continue;
                }
                let map = self.code.pcmap_from_map(&code, Some(&map_text), is_create);
                let disassembly = self.code.disassembly_shared(&code).clone();
                let declarations = self.code.declarations_shared(&code, map.as_deref(), is_create, &self.locals);
                points.extend(declarations.keys().copied());
                if let Some(map) = &map {
                    points.extend(map.pcs().iter().copied().filter(|pc| map.at(*pc).is_some_and(|location| matches!(location.jump(), "i" | "o"))));
                    if opening {
                        points.extend(map.pcs().iter().copied().filter(|pc| map.at(*pc).is_some_and(|location| !location.is_generated())));
                    }
                }
                points.extend(disassembly.instructions().iter().filter(|instruction| watched.contains(instruction.mnemonic.as_str())).map(|instruction| instruction.pc));
                for breakpoint in &breakpoints {
                    if breakpoint.contract.as_ref().is_some_and(|contract| *contract != name) {
                        continue;
                    }
                    let pcs: Vec<usize> = if breakpoint.kind == BP_OPCODE {
                        disassembly.instructions().iter().filter(|instruction| breakpoint.opcode.as_deref() == Some(instruction.mnemonic.as_str())).map(|instruction| instruction.pc).collect()
                    } else {
                        breakpoint.pcs.iter().copied().collect()
                    };
                    for pc in pcs {
                        if breakpoint.kind != BP_PC && breakpoint.kind != BP_OPCODE {
                            let on_line = map.as_ref().and_then(|map| map.at(pc)).is_some_and(|location| (location.file_id, location.line) == (breakpoint.file_id, breakpoint.line));
                            if !on_line {
                                continue;
                            }
                        }
                        points.insert(pc);
                    }
                }
            }
        }
        let points = points.into_iter().map(chasm_revm_core::Breakpoint::at_any_address).collect();
        self.engine.set_breakpoints(points).map(|_| ()).map_err(|error| error.to_string())
    }

    /// Continue in `mode` until a pause should be shown, or the transaction ends.
    pub fn run(&mut self, mode: StepMode, count: i64, target_pc: Option<usize>) -> Result<SessionEvent, String> {
        if self.fork.is_some() && self.exit_error.is_some() {
            return Err(FORK_SESSION_INVALID.to_string());
        }
        let result = self.run_inner(mode, count, target_pc);
        if result.is_err() && self.fork.is_some() {
            let error = FORK_SESSION_INVALID.to_string();
            self.exit_error = Some(error.clone());
            self.last_snapshot = None;
            self.last_raw = None;
            self.raw_snapshot = None;
            self.last_core = None;
            self.frames.clear();
            self.frame_codes.clear();
            self.armed = false;
            self.policy.armed = false;
            return Err(error);
        }
        result
    }

    fn run_inner(&mut self, mode: StepMode, count: i64, target_pc: Option<usize>) -> Result<SessionEvent, String> {
        match &self.last_snapshot {
            Some(last) => self.policy.set_mode(mode, last.depth, last.internal_len, last.has_source(), last.file_id, last.line, target_pc, count),
            None => {
                self.policy.mode = mode;
                self.policy.mode_depth = 0;
                self.policy.mode_internal = 0;
                self.policy.mode_key = None;
                self.policy.mode_target_pc = target_pc;
                self.policy.pending_count = count;
            }
        }
        // A pause from a previous call is still waiting for its resume command. The
        // opening stop's whole-source breakpoint set is retired once it has fired;
        // stepping drives every later pause.
        if self.paused {
            self.sync_engine_breakpoints()?;
            self.continue_raw()?;
        }
        loop {
            match self.engine.wait(Duration::from_secs(30)).map_err(|error| error.to_string())? {
                DebugEvent::Paused(raw) => {
                    self.paused = true;
                    // Python records the opcode that produced this pause from the
                    // previous raw event; snapshot building must not overwrite it.
                    let previous = self.provenance_last.take();
                    let reason = pause_reason(&raw);
                    let (mut view, mut hits, dispatcher) = self.build_view(&raw, reason, String::new(), None);
                    self.record_provenance(previous.as_ref(), &raw);
                    self.provenance_last = Some(PauseRecord::from_raw(&raw));
                    self.raw_snapshot = Some(view.clone());
                    if let Some(watched) = self.watchpoint_stop(&view, &hits)? {
                        hits = watched.hit_breakpoints.clone();
                        view = watched;
                    }
                    let policy_snapshot = PolicySnapshot {
                        stop_reason: view.stop_reason.clone(),
                        has_source: view.has_source(),
                        file_id: view.file_id,
                        line: view.line,
                        depth: view.depth,
                        pc: view.pc,
                        mnemonic: view.mnemonic.clone(),
                    };
                    // Python decides on the engine's reason (`raw["reason"]`), not the snapshot's.
                    let surface = self.policy.should_surface(reason, &policy_snapshot, &hits, !self.breakpoints.is_empty(), dispatcher, view.internal_len);
                    self.last_raw = Some(raw_step(&raw));
                    if surface {
                        let mut view = view;
                        // A step that ends a `finish` reports why it stopped.
                        if view.stop_reason == "step" && self.policy.mode == StepMode::Finish {
                            view.stop_reason = "finish".to_string();
                        }
                        self.policy.opening_stop_pending = false;
                        self.policy.restart_opening = false;
                        self.last_snapshot = Some(view.clone());
                        return Ok(SessionEvent::Paused(Box::new(view)));
                    }
                    self.continue_raw()?;
                }
                DebugEvent::HostCall(call) => {
                    let (output, revert) = if call.address == CONSOLE_ADDRESS {
                        if let Some(line) = crate::console_log::decode_console_log(&call.data) {
                            self.console_lines.push(line);
                        }
                        (Vec::new(), false)
                    } else if call.address != VM_ADDRESS {
                        (error_payload("unknown host address"), true)
                    } else {
                        match self.cheats.as_mut() {
                            Some(cheats) => match cheats.apply(&self.engine, call.caller, &call.data) {
                                HostReply::Return(output) => (output, false),
                                HostReply::Revert(output) => (output, true),
                            },
                            None => (error_payload("cheatcodes are not available"), true),
                        }
                    };
                    self.engine.respond_host(Bytes::from(output), revert).map_err(|error| error.to_string())?;
                }
                DebugEvent::Finished(finished) => {
                    self.paused = false;
                    self.record_fork_finished(&finished);
                    self.pending_watches.clear();
                    self.finished = Some(finished.clone());
                    // A driven target queues its next transaction in the same resume.
                    if let Some(mut driver) = self.driver.take() {
                        self.driver_transition = finished.success;
                        let outcome = driver.on_finished(self, &finished);
                        self.driver_transition = false;
                        self.driver = Some(driver);
                        match outcome {
                            Ok(true) => continue,
                            Ok(false) => {}
                            Err(error) => self.exit_error = Some(error),
                        }
                    }
                    self.armed = false;
                    self.policy.armed = false;
                    return Ok(SessionEvent::Finished(finished));
                }
                DebugEvent::Failed(error) => return Err(error),
            }
        }
    }

    /// Python's `_continue_raw`: a pending write watch steps one instruction so the old
    /// and new values can be compared; recording provenance also steps, so every opcode
    /// is seen; RUN resumes on engine breakpoints; anything else steps one instruction.
    fn continue_raw(&mut self) -> Result<(), String> {
        let result = if self.prepare_write_watch()? || self.provenance.enabled {
            self.engine.step(1)
        } else if self.policy.mode == StepMode::Run {
            self.sync_engine_breakpoints()?;
            self.engine.resume()
        } else {
            self.engine.step(1)
        };
        self.paused = false;
        result.map_err(|error| error.to_string())
    }

    fn read_watch_value(&mut self, watchpoint: &Watchpoint, view: &SnapshotView) -> Result<Option<U256>, String> {
        if watchpoint.kind == "storage" {
            if let Some(slot) = watchpoint.slot {
                let address = watchpoint.address.as_deref().map(Address::from_slice).unwrap_or(view.address);
                return self.storage_at(address, slot).map(Some);
            }
        }
        if watchpoint.kind == "memory" {
            if let Some(offset) = watchpoint.offset {
                let size = watchpoint.size as usize;
                let start = (offset as usize).min(view.memory.len());
                let end = (offset as usize).saturating_add(size).min(view.memory.len());
                let mut data = view.memory[start..end].to_vec();
                data.resize(size, 0);
                return Ok(Some(U256::from_be_slice(&data)));
            }
        }
        Ok(None)
    }

    /// Python's `_prepare_write_watch`: before an SSTORE or memory write a watchpoint
    /// covers, remember the old value so the next pause can compare.
    fn prepare_write_watch(&mut self) -> Result<bool, String> {
        let Some(view) = self.raw_snapshot.clone() else { return Ok(false) };
        if self.last_raw.is_none() || !self.pending_watches.is_empty() {
            return Ok(false);
        }
        let mut candidates: Vec<Watchpoint> = Vec::new();
        if view.mnemonic == "SSTORE" && !view.stack.is_empty() {
            let slot = view.stack[0];
            candidates = self
                .breakpoints
                .active_watchpoints()
                .into_iter()
                .filter(|watchpoint| watchpoint.kind == "storage" && (watchpoint.mode == WATCH_WRITE || watchpoint.mode == WATCH_ACCESS) && watchpoint.slot == Some(slot) && watch_address_matches(watchpoint, view.address))
                .cloned()
                .collect();
        } else if MEMORY_WRITE_MNEMONICS.contains(&view.mnemonic.as_str()) {
            if let Some((start, end)) = memory_write_range(&view) {
                candidates = self
                    .breakpoints
                    .active_watchpoints()
                    .into_iter()
                    .filter(|watchpoint| {
                        watchpoint.kind == "memory"
                            && watchpoint.offset.is_some_and(|offset| start < U256::from(offset) + U256::from(watchpoint.size) && U256::from(offset) < end)
                    })
                    .cloned()
                    .collect();
            }
        }
        for watchpoint in candidates {
            let value = self.read_watch_value(&watchpoint, &view)?;
            self.pending_watches.insert(watchpoint.number, value);
        }
        Ok(!self.pending_watches.is_empty())
    }

    /// Python's `_watchpoint_stop`: a pending write compares old with new; an SLOAD on
    /// a read/access watch stops before the load.
    fn watchpoint_stop(&mut self, view: &SnapshotView, hits: &[u64]) -> Result<Option<SnapshotView>, String> {
        if !self.pending_watches.is_empty() {
            let pending = std::mem::take(&mut self.pending_watches);
            let mut triggered = Vec::new();
            let mut annotations = Vec::new();
            for (number, old) in pending {
                let Some(watchpoint) = self.breakpoints.watchpoints().get(&number).filter(|watchpoint| watchpoint.enabled).cloned() else { continue };
                let current = self.read_watch_value(&watchpoint, view)?;
                let Some(watchpoint) = self.breakpoints.watchpoint_mut(number) else { continue };
                watchpoint.old_value = current;
                watchpoint.initialised = true;
                if current == old {
                    continue;
                }
                watchpoint.hit_count += 1;
                triggered.push(number);
                annotations.push(format!("{}: {} -> {}", watchpoint.expression, format_watch_value(old), format_watch_value(current)));
            }
            if !triggered.is_empty() {
                return Ok(Some(watch_view(view, triggered, annotations)));
            }
        }
        if !hits.is_empty() || view.mnemonic != "SLOAD" || view.stack.is_empty() {
            return Ok(None);
        }
        let slot = view.stack[0];
        let watching: Vec<(u64, String)> = self
            .breakpoints
            .active_watchpoints()
            .into_iter()
            .filter(|watchpoint| watchpoint.kind == "storage" && (watchpoint.mode == WATCH_READ || watchpoint.mode == WATCH_ACCESS))
            .filter(|watchpoint| watchpoint.slot == Some(slot) && watch_address_matches(watchpoint, view.address))
            .map(|watchpoint| (watchpoint.number, watchpoint.expression.clone()))
            .collect();
        let mut triggered = Vec::new();
        let mut annotations = Vec::new();
        for (number, expression) in watching {
            let current = self.storage_at(view.address, slot)?;
            if let Some(watchpoint) = self.breakpoints.watchpoint_mut(number) {
                watchpoint.hit_count += 1;
            }
            triggered.push(number);
            annotations.push(format!("{expression}: read 0x{current:x}"));
        }
        if triggered.is_empty() {
            return Ok(None);
        }
        Ok(Some(watch_view(view, triggered, annotations)))
    }

    /// Storage of any account, read through the engine's state command.
    pub fn storage_at(&mut self, address: Address, key: U256) -> Result<U256, String> {
        match self.engine.state(StateCommand::ReadStorage { address, key }).map_err(|error| error.to_string())? {
            chasm_revm_core::CommandValue::Word(value) => Ok(value),
            other => Err(format!("unexpected storage reply: {other:?}")),
        }
    }

    /// Build the pause view, applying frame transitions and breakpoint matching.
    fn build_view(&mut self, raw: &CoreSnapshot, stop_reason: &str, annotation: String, known_hits: Option<Vec<u64>>) -> (SnapshotView, Vec<u64>, bool) {
        let raw_step = raw_step(raw);
        self.last_core = Some(raw.clone());
        self.record_gas(raw);
        advance_internal(&mut self.frames, self.last_raw.as_ref(), &raw_step, &self.functions, &self.locals);
        let contexts: Vec<FrameInput> = raw
            .frames
            .iter()
            .map(|frame| FrameInput {
                depth: frame.depth,
                kind: frame_kind(frame.kind).to_string(),
                address: frame.address,
                code_address: frame.code_address,
                caller: frame.caller,
                value: frame.value,
                calldata: frame.calldata.to_vec(),
                is_static: frame.is_static,
                pc: frame.pc,
                code: frame.code.to_vec(),
            })
            .collect();
        self.frames = sync_frames(std::mem::take(&mut self.frames), &contexts, raw.stack.len(), &mut self.code, &self.locals, &self.functions);
        self.frame_codes = contexts.into_iter().map(|context| context.code).collect();
        let Some(last) = self.frames.last_mut() else {
            return (empty_view(raw, stop_reason), Vec::new(), false);
        };
        reconcile_internal(last, raw.pc, &self.functions);
        let frame = last.clone();
        let location = frame.location(raw.pc).cloned();
        let memory = raw.memory.to_vec();
        let reader = |offset: usize, size: usize| -> Vec<u8> {
            let end = offset.saturating_add(size).min(memory.len());
            if offset >= memory.len() { Vec::new() } else { memory[offset..end].to_vec() }
        };
        let locals = read_frame_locals(&self.locals, &frame.frame_view(), &raw.stack, raw.pc + 1, &reader, None, None);
        let (engine, frame_ref, locals_ref) = (&self.engine, &frame, &locals);
        let mut condition = self.condition_hook.as_mut().map(|hook| move |text: &str| hook(engine, frame_ref, locals_ref, text));
        let hits = if let Some(known) = known_hits { known } else { breakpoint_hits(
            &mut self.breakpoints,
            raw.pc,
            &raw.mnemonic,
            location.as_ref().map(|location| location.file_id).unwrap_or(-1),
            location.as_ref().map(|location| location.line).unwrap_or(0),
            frame.artifact_name.as_deref(),
            condition.as_mut().map(|hook| hook as &mut dyn FnMut(&str) -> Result<bool, String>),
        ) };
        drop(condition);
        let source_key = location.as_ref().filter(|location| !location.is_generated()).and_then(|location| self.project.source_by_id(location.file_id)).map(|source| source.key.clone());
        let function = location.as_ref().and_then(|location| self.functions.at_location(Some(location))).cloned();
        let backtrace = build_backtrace(&self.frames, &self.functions);
        let view = SnapshotView {
            step: raw.step,
            pc: raw.pc,
            opcode: raw.opcode,
            mnemonic: raw.mnemonic.clone(),
            depth: raw.depth,
            gas_remaining: raw.gas_remaining,
            gas_used: raw.gas_used,
            gas_limit: raw.gas_limit,
            gas_refund: raw.gas_refund,
            address: raw.address,
            code_address: raw.code_address,
            sender: raw.caller,
            origin: raw.origin,
            value: raw.value,
            calldata: raw.calldata.to_vec(),
            is_static: raw.is_static,
            stack: raw.stack.clone(),
            memory_size: raw.memory_size,
            memory,
            contract_name: frame.artifact_name.clone(),
            source_key,
            file_id: location.as_ref().map(|location| location.file_id).unwrap_or(-1),
            line: location.as_ref().filter(|location| !location.is_generated()).map(|location| location.line).unwrap_or(0),
            col: location.as_ref().filter(|location| !location.is_generated()).map(|location| location.col).unwrap_or(0),
            end_line: location.as_ref().filter(|location| !location.is_generated()).map(|location| location.end_line).unwrap_or(0),
            jump: location.as_ref().map(|location| location.jump().to_string()).unwrap_or_else(|| "-".to_string()),
            function,
            backtrace,
            locals,
            // Python reports a failing instruction as "error" whatever the caller passed.
            stop_reason: if matches!(raw.reason, chasm_revm_core::PauseReason::OutOfGas | chasm_revm_core::PauseReason::Revert) {
                "error".to_string()
            } else {
                stop_reason.to_string()
            },
            hit_breakpoints: hits.clone(),
            internal_len: frame.internal.len(),
            annotation: if !annotation.is_empty() {
                annotation
            } else {
                match raw.reason {
                    chasm_revm_core::PauseReason::OutOfGas => "OutOfGas: out of gas; `set $gas = N` then `c` retries this instruction".to_string(),
                    chasm_revm_core::PauseReason::Revert => {
                        let offset = raw.stack.first().and_then(|word| usize::try_from(*word).ok()).unwrap_or(0);
                        let size = raw.stack.get(1).and_then(|word| usize::try_from(*word).ok()).unwrap_or(0);
                        let end = offset.saturating_add(size).min(raw.memory.len());
                        let output = if offset < raw.memory.len() { &raw.memory[offset..end] } else { &[][..] };
                        let abi = self.project.artifacts.values().find(|artifact| Some(&artifact.name) == frame.artifact_name.as_ref()).map(|artifact| artifact.abi.as_slice());
                        let decoded = crate::decode::decode_revert(output, abi);
                        self.last_revert = Some(decoded.clone());
                        decoded
                    }
                    _ => String::new(),
                }
            },
        };
        let dispatcher = is_dispatcher(&self.functions, location.as_ref());
        (view, hits, dispatcher)
    }

    /// Accumulate per-opcode and per-line gas, as Python's `_record_gas`.
    fn record_gas(&mut self, raw: &CoreSnapshot) {
        let Some(previous) = &self.last_raw else { return };
        if previous.depth != raw.depth || previous.address != raw.address {
            return;
        }
        // Python measures against the last raw pause, not the last snapshot: a
        // resnapshot after a gas write counts the change again, and the port keeps that.
        let spent = raw.gas_used as i128 - previous.gas_used as i128;
        if spent <= 0 {
            return;
        }
        let spent = spent as u64;
        let mnemonic = previous.mnemonic.clone();
        if !self.gas_by_opcode.contains_key(&mnemonic) {
            self.gas_opcode_order.push(mnemonic.clone());
        }
        *self.gas_by_opcode.entry(mnemonic).or_insert(0) += spent;
        if let Some(frame) = self.frames.last() {
            if let Some(location) = frame.location(previous.pc) {
                if !location.is_generated() {
                    let key = (location.file_id, location.line);
                    if !self.gas_by_line.contains_key(&key) {
                        self.gas_line_order.push(key);
                    }
                    *self.gas_by_line.entry(key).or_insert(0) += spent;
                }
            }
        }
    }

    /// Python's `_record_provenance`: append the previous raw pause's opcode, with the
    /// stack before it and the stack after it, when the two pauses are in one frame.
    fn record_provenance(&mut self, previous: Option<&PauseRecord>, raw: &CoreSnapshot) {
        if !self.provenance.enabled {
            return;
        }
        let Some(previous) = previous else { return };
        if previous.depth != raw.depth || previous.step >= raw.step {
            return;
        }
        self.provenance.record(
            previous.step,
            previous.pc,
            previous.opcode,
            previous.mnemonic.clone(),
            previous.depth,
            previous.gas_remaining,
            raw.gas_remaining,
            previous.memory_size,
            previous.stack.iter().rev().copied(),
            raw.stack.iter().rev().copied(),
        );
    }

    /// Take a fresh engine snapshot in the same view shape.
    /// Python's `resnapshot`/`refresh_snapshot`: re-read the paused engine after a
    /// mutation, keeping the last stop's reason, hits and annotation.
    pub fn snapshot(&mut self) -> Result<SnapshotView, String> {
        let raw = self.engine.snapshot().map_err(|error| error.to_string())?;
        let (reason, hits, annotation) = match &self.last_snapshot {
            Some(last) => (last.stop_reason.clone(), last.hit_breakpoints.clone(), last.annotation.clone()),
            None => (pause_reason(&raw).to_string(), Vec::new(), String::new()),
        };
        let (mut view, _, _) = self.build_view(&raw, &reason, annotation, Some(hits));
        // Python passes the reason explicitly, so a failing instruction keeps it too.
        view.stop_reason = reason;
        self.last_snapshot = Some(view.clone());
        Ok(view)
    }

    pub fn state(&mut self, command: StateCommand) -> Result<chasm_revm_core::CommandValue, String> {
        self.engine.state(command).map_err(|error| error.to_string())
    }

    pub fn set_stack(&mut self, index: usize, value: U256) -> Result<U256, String> {
        self.engine.set_stack(index, value).map_err(|error| error.to_string())
    }

    pub fn set_gas(&mut self, value: u64) -> Result<u64, String> {
        self.engine.set_gas(value).map_err(|error| error.to_string())
    }

    pub fn set_pc(&mut self, value: usize) -> Result<usize, String> {
        self.engine.set_pc(value).map_err(|error| error.to_string())
    }

    pub fn write_memory(&mut self, offset: usize, data: Vec<u8>) -> Result<usize, String> {
        self.engine.write_memory(offset, Bytes::from(data)).map_err(|error| error.to_string())
    }

    pub fn read_storage(&mut self, key: U256) -> Result<U256, String> {
        self.engine.read_storage(key).map_err(|error| error.to_string())
    }

    pub fn write_storage(&mut self, key: U256, value: U256) -> Result<U256, String> {
        self.engine.write_storage(key, value).map_err(|error| error.to_string())
    }
}

fn watch_view(view: &SnapshotView, triggered: Vec<u64>, annotations: Vec<String>) -> SnapshotView {
    let mut stopped = view.clone();
    stopped.stop_reason = "watchpoint".to_string();
    stopped.hit_breakpoints = triggered;
    stopped.annotation = annotations.join("; ");
    stopped
}

/// The raw-pause fields `_record_provenance` reads from Python's `_last_raw`; the
/// session keeps the full record only for the span of one pause.
struct PauseRecord {
    step: u64,
    pc: usize,
    opcode: u8,
    mnemonic: String,
    depth: usize,
    gas_remaining: u64,
    memory_size: usize,
    stack: Vec<U256>,
}

impl PauseRecord {
    fn from_raw(raw: &CoreSnapshot) -> Self {
        Self {
            step: raw.step,
            pc: raw.pc,
            opcode: raw.opcode,
            mnemonic: raw.mnemonic.clone(),
            depth: raw.depth,
            gas_remaining: raw.gas_remaining,
            memory_size: raw.memory_size,
            stack: raw.stack.clone(),
        }
    }
}

fn raw_step(raw: &CoreSnapshot) -> RawStep {
    RawStep { pc: raw.pc, depth: raw.depth, address: raw.address, mnemonic: raw.mnemonic.clone(), stack_len: raw.stack.len(), gas_used: raw.gas_used }
}

fn pause_reason(raw: &CoreSnapshot) -> &'static str {
    match raw.reason {
        chasm_revm_core::PauseReason::Step => "step",
        chasm_revm_core::PauseReason::Breakpoint => "breakpoint",
        chasm_revm_core::PauseReason::OutOfGas => "out_of_gas",
        chasm_revm_core::PauseReason::Revert => "revert",
    }
}

fn frame_kind(kind: chasm_revm_core::FrameKind) -> &'static str {
    match kind {
        chasm_revm_core::FrameKind::Call => "call",
        chasm_revm_core::FrameKind::CallCode => "callcode",
        chasm_revm_core::FrameKind::DelegateCall => "delegatecall",
        chasm_revm_core::FrameKind::StaticCall => "staticcall",
        chasm_revm_core::FrameKind::Create => "create",
        chasm_revm_core::FrameKind::Create2 => "create2",
    }
}

fn empty_view(raw: &CoreSnapshot, stop_reason: &str) -> SnapshotView {
    SnapshotView {
        step: raw.step,
        pc: raw.pc,
        opcode: raw.opcode,
        mnemonic: raw.mnemonic.clone(),
        depth: raw.depth,
        gas_remaining: raw.gas_remaining,
        gas_used: raw.gas_used,
        gas_limit: raw.gas_limit,
        gas_refund: raw.gas_refund,
        address: raw.address,
        code_address: raw.code_address,
        sender: raw.caller,
        origin: raw.origin,
        value: raw.value,
        calldata: raw.calldata.to_vec(),
        is_static: raw.is_static,
        stack: raw.stack.clone(),
        memory_size: raw.memory_size,
        memory: raw.memory.to_vec(),
        contract_name: None,
        source_key: None,
        file_id: -1,
        line: 0,
        col: 0,
        end_line: 0,
        jump: "-".to_string(),
        function: None,
        backtrace: Vec::new(),
        locals: Vec::new(),
        stop_reason: stop_reason.to_string(),
        hit_breakpoints: Vec::new(),
        internal_len: 0,
        annotation: String::new(),
    }
}
