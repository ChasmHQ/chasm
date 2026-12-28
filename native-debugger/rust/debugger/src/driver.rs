//! One live debug target driven from tool calls: Python's `DebugDriver`.
//!
//! Ported from `src/chasm_debugger/mcp_server/driver.py` and the value helpers in
//! `mcp_server/serialize.py`. The web worker and the MCP server both sit on it. Every
//! result is a [`Json`] built in Python's dict order, so the wire bytes match.
//!
//! Foundry, offline capture, fork and replay targets use the native session and
//! capture/witness layer. A web3.py driver still needs the Python interpreter; native
//! support for each mode is subject to its chain and witness limitations.

use std::sync::atomic::{AtomicBool, Ordering};

use chasm_revm_core::{TerminalHaltReason, TerminalOutcome};
use revm::primitives::U256;

use crate::artifact::{Project, hex_lower};
use crate::commands::processor::{CommandProcessor, EvalValue};
use crate::commands::values::{memory_region, plain};
use crate::foundry::TestTarget;
use crate::session::evm::{LiveSession, SessionEvent, SnapshotView};
use crate::session::policy::StepMode;
use crate::web::json::Json;

pub const WORD: usize = 32;
pub const MAX_MEMORY_WORDS: usize = 64;
pub const MAX_DISASM_ROWS: usize = 128;
pub const MAX_SOURCE_LINES: usize = 101;
pub const MAX_FIND_HITS: usize = 200;
pub const MAX_MEMORY_SCAN: usize = 65536;
pub const EXECUTION_OUTCOME_SCHEMA: &str = chasm_revm_core::EXECUTION_OUTCOME_SCHEMA;

pub(crate) fn terminal_outcome_text(outcome: TerminalOutcome) -> Option<String> {
    match outcome {
        TerminalOutcome::Success => None,
        TerminalOutcome::Revert => Some("EVM outcome: reverted".into()),
        TerminalOutcome::Halt(TerminalHaltReason::OutOfGas(kind)) => Some(format!("EVM outcome: out of gas ({})", kind.code())),
        TerminalOutcome::Halt(reason) => Some(format!("EVM outcome: halted ({})", reason.code())),
    }
}

pub(crate) const FOUNDRY_ACTIVE_SESSION: &str = "stop the active session before starting a Foundry target";
const FOUNDRY_WORKER_INVALID: &str = "Foundry launch may have changed the process environment; start a fresh worker process";
static FOUNDRY_ENV_TAINTED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
#[path = "p0_driver_tests.rs"]
mod p0_driver_tests;

fn ensure_clean_environment(tainted: &AtomicBool) -> Result<(), DriverError> {
    if tainted.load(Ordering::Acquire) {
        Err(DriverError::new(FOUNDRY_WORKER_INVALID))
    } else {
        Ok(())
    }
}

fn foundry_launch_failed(tainted: &AtomicBool, processor_created: bool, error: DriverError) -> DriverError {
    if processor_created {
        tainted.store(true, Ordering::Release);
        DriverError::new(FOUNDRY_WORKER_INVALID)
    } else {
        error
    }
}

/// A tool-level failure with an actionable message.
///
/// `class` is the Python exception the reference raises at the same point. The worker
/// reports only the message (`str(exc)`); the MCP server prefixes anything that is not
/// a `DriverError` with its class name, as Python's `_call` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverError {
    pub class: &'static str,
    pub message: String,
}

impl DriverError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { class: "DriverError", message: message.into() }
    }

    pub fn raised(class: &'static str, message: impl Into<String>) -> Self {
        Self { class, message: message.into() }
    }

    /// A `SessionError` out of the session layer.
    pub fn session(message: String) -> Self {
        Self::raised("SessionError", message)
    }

    /// The class a command-layer error carries in Python.
    pub fn from_cmd(error: crate::commands::result::CmdError) -> Self {
        use crate::commands::result::CmdError;
        match error {
            CmdError::Session(message) => Self::raised("SessionError", message),
            CmdError::Eval(message) => Self::raised("EvalError", message),
            CmdError::Asm(message) => Self::raised("AsmError", message),
            CmdError::ValueError(message) => Self::raised("ValueError", message),
            CmdError::Fatal(message) => Self::raised("RuntimeError", message),
        }
    }

    /// `{"error": ...}` as the MCP tool wrapper words it.
    pub fn for_tool(&self) -> String {
        if self.class == "DriverError" { self.message.clone() } else { format!("{}: {}", self.class, self.message) }
    }
}

impl std::fmt::Display for DriverError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Errors from the session's own methods are Python's `SessionError`.
impl From<String> for DriverError {
    fn from(message: String) -> Self {
        DriverError::session(message)
    }
}

pub type DriverResult = Result<Json, DriverError>;

/// What the last navigation ended on: a pause, or the run's end.
enum Stop {
    Paused,
    Finished,
}

/// Launch options for a Foundry test, as `DebugDriver.start` takes them.
#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    pub solc: Option<String>,
    pub match_function: Option<String>,
    pub match_contract: Option<String>,
    pub safe_foundry: bool,
    pub pause_at_entry: bool,
    pub breakpoints: Vec<String>,
    pub provenance: bool,
}

pub(crate) const FOUNDRY_BUILD_IDENTITY: &str = "chasm-foundry-build/1";

fn foundry_build_identity(project: &Project, selected: &[TestTarget], evm_version: Option<&str>) -> Result<String, DriverError> {
    use sha2::{Digest, Sha256};

    struct Hasher(Sha256);
    impl std::io::Write for Hasher {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    fn hash<T: serde::Serialize>(out: &mut Hasher, value: T) -> Result<(), DriverError> {
        serde_json::to_writer(out, &value).map_err(|_| DriverError::new("Could not identify the compiled Foundry build."))
    }

    let mut out = Hasher(Sha256::new());
    hash(&mut out, (FOUNDRY_BUILD_IDENTITY, &project.solc_version, project.optimized, evm_version,
        &project.remappings, &project.compiler_settings))?;
    for (key, source) in &project.sources {
        hash(&mut out, ("source", key, &source.key, &source.abs_path, source.file_id, &source.text))?;
    }
    for (key, artifact) in &project.artifacts {
        hash(&mut out, ("artifact", key, &artifact.name, &artifact.source_key, &artifact.abi,
            &artifact.bytecode, &artifact.deployed_bytecode, &artifact.source_map, &artifact.deployed_source_map,
            &artifact.storage_layout, &artifact.method_identifiers, &artifact.immutable_references, artifact.source_range))?;
    }
    hash(&mut out, ("asts", &project.asts))?;
    for target in selected {
        hash(&mut out, ("target", &target.contract, &target.function, target.has_setup))?;
    }
    Ok(format!("sha256:{}", hex_lower(&out.0.finalize())))
}

pub struct DebugDriver {
    processor: Option<CommandProcessor>,
    target_path: Option<String>,
    target_kind: Option<String>,
    foundry_entry_breakpoints: Vec<u64>,
    prev_snapshot: Option<SnapshotView>,
    pub notices: Vec<String>,
    /// `_fork_plan` / `_fork_baseline`: what `export_capture` bundles.
    fork_plan: Option<crate::fork::ForkPlan>,
    fork_baseline: Option<crate::fork::BaselineResult>,
}

impl Default for DebugDriver {
    fn default() -> Self {
        Self::new()
    }
}

// -- value helpers (`serialize.py`) -------------------------------------------

/// A 32-byte word as 0x + 64 hex digits.
pub fn hex_word(value: U256) -> String {
    format!("0x{value:064x}")
}

pub fn hex_short(raw: &[u8]) -> String {
    format!("0x{}", hex_lower(&raw[..raw.len().min(20)]))
}

/// `stack_entry`: index 0 is the top. `decimal` is null at or past 2**64.
pub fn stack_entry(index: usize, value: U256) -> Json {
    let decimal = if value < (U256::from(1u8) << 64) { Json::word(value) } else { Json::Null };
    Json::obj([("index", Json::from(index)), ("hex", Json::from(format!("0x{value:x}"))), ("decimal", decimal)])
}

pub fn memory_window(data: &[u8], offset: usize, memory_size: usize) -> Json {
    let mut items = Vec::new();
    for (index, chunk) in data.chunks(WORD).enumerate() {
        let word_offset = offset + index * WORD;
        let mut word = [0u8; 32];
        word[..chunk.len()].copy_from_slice(chunk);
        let mut item = Json::obj([("offset", Json::from(word_offset)), ("hex", Json::from(format!("0x{}", hex_lower(&word))))]);
        let region = memory_region(word_offset);
        if !region.is_empty() {
            item.set("region", Json::from(region));
        }
        if word_offset >= memory_size {
            item.set("beyond", Json::Bool(true));
        }
        items.push(item);
    }
    Json::Arr(items)
}

/// `snapshot_report`: the uniform "where am I" every navigation returns.
pub fn snapshot_report(snap: &SnapshotView) -> Json {
    let mut location = Json::obj([("contract", Json::from(snap.contract_name.clone()))]);
    if let Some(function) = &snap.function {
        location.set("function", Json::from(function.signature()));
    }
    if snap.has_source() {
        location.set("file", Json::from(snap.source_key.clone()));
        location.set("line", Json::from(snap.line));
    }
    Json::obj([
        ("stopped", Json::Bool(true)),
        ("stop_reason", Json::from(snap.stop_reason.clone())),
        ("hit_breakpoints", Json::Arr(snap.hit_breakpoints.iter().map(|number| Json::from(*number)).collect())),
        ("pc", Json::from(snap.pc)),
        ("opcode", Json::from(format!("0x{:02x}", snap.opcode))),
        ("mnemonic", Json::from(snap.mnemonic.clone())),
        (
            "gas",
            Json::obj([
                ("remaining", Json::from(snap.gas_remaining)),
                ("used", Json::from(snap.gas_used)),
                ("limit", Json::from(snap.gas_limit)),
                ("refund", Json::from(snap.gas_refund)),
            ]),
        ),
        ("sp", Json::from(snap.stack.len())),
        ("depth", Json::from(snap.depth)),
        ("address", Json::from(hex_short(snap.address.as_slice()))),
        ("code_address", Json::from(hex_short(snap.code_address.as_slice()))),
        ("is_static", Json::Bool(snap.is_static)),
        ("step", Json::from(snap.step)),
        ("memory_size", Json::from(snap.memory_size)),
        ("calldata_size", Json::from(snap.calldata.len())),
        ("location", location),
        ("annotation", if snap.annotation.is_empty() { Json::Null } else { Json::from(snap.annotation.clone()) }),
        ("stack_top", Json::Arr(snap.stack.iter().take(5).enumerate().map(|(index, value)| stack_entry(index, *value)).collect())),
    ])
}

pub fn backtrace_rows(snap: &SnapshotView) -> Json {
    Json::Arr(
        snap.backtrace
            .iter()
            .map(|row| {
                Json::obj([
                    ("index", Json::from(row.index)),
                    ("name", Json::from(row.name.clone())),
                    ("kind", Json::from(row.kind.clone())),
                    ("file", Json::from(row.source_key.clone())),
                    ("line", if row.line == 0 { Json::Null } else { Json::from(row.line) }),
                    ("pc", Json::from(row.pc)),
                    ("detail", if row.detail.is_empty() { Json::Null } else { Json::from(row.detail.clone()) }),
                ])
            })
            .collect(),
    )
}

/// `int(text, 0)` with Python's `ValueError` text, for `*PC` locations.
fn int_base0(text: &str) -> Result<usize, DriverError> {
    crate::commands::parsing::python_int(text).ok().and_then(|value| usize::try_from(value).ok()).ok_or_else(|| {
        DriverError::raised("ValueError", format!("invalid literal for int() with base 0: {}", crate::commands::parsing::python_repr(text)))
    })
}

/// `int(text)` for a line number.
fn int_base10(text: &str) -> Result<usize, DriverError> {
    let stripped = crate::commands::parsing::python_strip(text).replace('_', "");
    stripped
        .parse::<usize>()
        .map_err(|_| DriverError::raised("ValueError", format!("invalid literal for int() with base 10: {}", crate::commands::parsing::python_repr(text))))
}

impl DebugDriver {
    pub fn new() -> Self {
        Self { processor: None, target_path: None, target_kind: None, foundry_entry_breakpoints: Vec::new(), prev_snapshot: None, notices: Vec::new(), fork_plan: None, fork_baseline: None }
    }

    fn notice(&mut self, message: impl Into<String>) {
        self.notices.push(message.into());
    }

    fn require(&mut self) -> Result<&mut CommandProcessor, DriverError> {
        ensure_clean_environment(&FOUNDRY_ENV_TAINTED)?;
        self.processor.as_mut().ok_or_else(|| {
            DriverError::new("no active debug session; call chasm_start_session first (script_path for a web3.py driver or a .t.sol Foundry test)".to_string())
        })
    }

    /// Python's `session.finished`: the driven run is over.
    fn finished(processor: &CommandProcessor) -> bool {
        processor.run_finished()
    }

    fn require_snapshot(&mut self) -> Result<SnapshotView, DriverError> {
        let processor = self.require()?;
        match processor.session.last_snapshot.clone() {
            Some(snapshot) if !Self::finished(processor) => Ok(snapshot),
            _ => Err(DriverError::new("not stopped; nothing to inspect".to_string())),
        }
    }

    // -- lifecycle -------------------------------------------------------------

    pub(crate) fn has_active_session(&self) -> bool {
        self.processor.is_some()
    }

    pub(crate) fn automatic_foundry_breakpoints(&self) -> &[u64] {
        &self.foundry_entry_breakpoints
    }

    /// Compile and start a Foundry test when no session is active.
    pub fn start(&mut self, target: &str, options: StartOptions) -> DriverResult {
        self.start_foundry_launch(target, options, None).map(|(report, _)| report)
    }

    pub(crate) fn start_foundry_launch(&mut self, target: &str, options: StartOptions, identity: Option<Option<&str>>) -> Result<(Json, Option<String>), DriverError> {
        ensure_clean_environment(&FOUNDRY_ENV_TAINTED)?;
        if self.has_active_session() {
            return Err(DriverError::new(FOUNDRY_ACTIVE_SESSION));
        }
        if !std::path::Path::new(target).is_file() {
            return Err(DriverError::new(format!("no such file: {target}")));
        }
        if !target.ends_with(".sol") {
            return Err(DriverError::new("a .py web3 driver needs the Python package (chasm-debugger); the native build debugs Foundry tests".to_string()));
        }
        let mut replacement = Self::new();
        replacement.target_path = Some(target.to_string());
        replacement.target_kind = Some("foundry".to_string());
        let report = match replacement.start_foundry(target, &options, identity) {
            Ok(report) => report,
            Err(error) => return Err(foundry_launch_failed(&FOUNDRY_ENV_TAINTED, replacement.processor.is_some(), error)),
        };
        let mut previous = std::mem::replace(self, replacement);
        previous.stop();
        Ok(report)
    }

    fn start_foundry(&mut self, target: &str, options: &StartOptions, expected: Option<Option<&str>>) -> Result<(Json, Option<String>), DriverError> {
        let mut sol = target.to_string();
        if options.safe_foundry && cfg!(windows) && sol.starts_with(r"\\?\") {
            // Solidity source keys introduce forward slashes, which verbatim roots reject.
            let normalized = if sol.get(4..8).is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"UNC\")) {
                format!(r"\\{}", &sol[8..])
            } else if sol.len() > 6 && sol.get(5..7) == Some(r":\") {
                sol[4..].to_string()
            } else {
                return Err(DriverError::new("unsupported Windows device path for a Foundry target".to_string()));
            };
            let same = std::fs::canonicalize(&sol).ok().zip(std::fs::canonicalize(&normalized).ok()).is_some_and(|(left, right)| left == right);
            if !same {
                return Err(DriverError::new("normalized Foundry path does not identify the approved target".to_string()));
            }
            sol = normalized;
        }
        let path = std::path::Path::new(&sol);
        let root = crate::foundry::find_foundry_root(path);
        if options.safe_foundry && root.is_none() {
            return Err(DriverError::new("web Foundry mode requires an existing foundry.toml".to_string()));
        }
        let mut solc = options.solc.clone();
        let compile_root = if options.safe_foundry {
            let root = root.expect("checked above");
            solc = solc.or_else(|| crate::foundry::read_foundry_config(&root).solc_version);
            if solc.as_deref().is_none_or(|version| crate::compile::solc::find(version).is_none()) {
                return Err(DriverError::new("web Foundry mode requires a pinned, installed native solc".to_string()));
            }
            root
        } else {
            crate::foundry::prepare_project(path).root
        };
        let target_file = crate::foundry::absolute(path);
        // The safe (web worker) path never writes the project; the MCP path caches as
        // `compile_test` does.
        let mode = if options.safe_foundry { crate::foundry::CacheMode::OFF } else { crate::foundry::CacheMode::ON };
        let mut notices = Vec::new();
        let compiled = crate::foundry::compile_foundry_project(&compile_root, Some(&target_file), None, solc.as_deref(), false, mode, &mut |message: &str| notices.push(message.to_string()));
        for message in notices {
            self.notice(message);
        }
        let project = compiled.map_err(|error| DriverError::new(format!("compile failed: {}", error.message)))?;
        let config = crate::foundry::read_foundry_config(&compile_root);
        let targets = crate::foundry::discover_tests(&project, &config.libs);
        if targets.is_empty() {
            return Err(DriverError::new("no test functions found (no-argument test*/invariant*)".to_string()));
        }
        let selected = crate::foundry::select_tests(&targets, options.match_function.as_deref(), options.match_contract.as_deref());
        if selected.is_empty() {
            let available = targets.iter().map(|target| format!("{}.{}", target.contract, target.function)).collect::<Vec<_>>().join(", ");
            return Err(DriverError::new(format!(
                "no test matched match={} contract={}; available: {available}",
                crate::runner::python_repr_option(options.match_function.as_deref()),
                crate::runner::python_repr_option(options.match_contract.as_deref()),
            )));
        }
        let identity = if let Some(expected) = expected {
            let observed = foundry_build_identity(&project, &selected, config.evm_version.as_deref())?;
            if expected.is_some_and(|expected| expected != observed) {
                return Err(DriverError::new("The Foundry build changed; restart was refused before deploy or setUp."));
            }
            Some(observed)
        } else {
            None
        };
        self.notice(format!("debugging {}", selected.iter().map(|target| format!("{}.{}", target.contract, target.function)).collect::<Vec<_>>().join(", ")));
        let stop_functions: Vec<String> = selected.iter().map(|target| format!("{}.{}", target.contract, target.function)).collect();
        self.wire(project, selected, &stop_functions, &options.breakpoints, options.pause_at_entry, options.provenance)
            .map(|report| (report, identity))
    }

    fn wire(&mut self, project: Project, selected: Vec<TestTarget>, stop_functions: &[String], breakpoints: &[String], pause_at_entry: bool, provenance: bool) -> DriverResult {
        let mut session = LiveSession::new(project.clone(), crate::runner::tests_driver::chain_accounts(), true);
        crate::runner::install_condition_hook(&mut session);
        let mut first: Option<(String, String)> = None;
        for name in stop_functions {
            if session.break_at_function(name, false, None).is_err() {
                continue;
            }
            if first.is_none() {
                let (contract, function) = name.split_once('.').unwrap_or((name.as_str(), ""));
                first = Some((contract.to_string(), function.to_string()));
            }
        }
        let entry_points: Vec<u64> = session.breakpoints.breakpoints().keys().copied().collect();
        if provenance {
            session.provenance.enabled = true;
        }
        session.set_cheats(Box::new(crate::commands::live_seams::SessionCheats::default()));
        let mut processor = CommandProcessor::new(session);
        crate::commands::live_seams::install(&mut processor);
        self.processor = Some(processor);
        self.prev_snapshot = None;
        // Launch breakpoints, set before the first step. One that does not resolve is
        // reported, not fatal: the rest still apply.
        for spec in breakpoints {
            match self.set_breakpoint(spec, None, false) {
                Ok(row) => {
                    let id = row.get("id").cloned().unwrap_or(Json::Null);
                    let description = match row.get("description") {
                        Some(Json::Str(text)) => text.clone(),
                        _ => String::new(),
                    };
                    let id = match id {
                        Json::Int(digits) => digits,
                        _ => String::new(),
                    };
                    self.notice(format!("breakpoint {id}: {description}"));
                }
                Err(error) => self.notice(format!("breakpoint {} not set: {error}", crate::cheatcodes::util::str_repr(spec))),
            }
        }
        let processor = self.processor.as_mut().expect("wired above");
        let session = &mut processor.session;
        let mut driver = crate::runner::tests_driver::TestsDriver::new(project, selected);
        driver.start(session).map_err(DriverError::session)?;
        session.set_driver(Box::new(driver));
        let mut stop = match session.run(StepMode::Run, 1, None) {
            Ok(SessionEvent::Paused(_)) => Stop::Paused,
            Ok(SessionEvent::Finished(_)) => Stop::Finished,
            Err(_) => return Err(DriverError::new("timed out waiting for the target to reach contract code".to_string())),
        };
        // Skip constructor stops before the selected test body.
        if let Some((contract, function)) = &first {
            for _ in 0..64 {
                let at_test = session.last_snapshot.as_ref().and_then(|snapshot| snapshot.function.as_ref()).is_some_and(|info| &info.name == function && &info.contract == contract);
                if at_test || matches!(stop, Stop::Finished) {
                    break;
                }
                match session.run(StepMode::Run, 1, None) {
                    Ok(SessionEvent::Paused(_)) => stop = Stop::Paused,
                    Ok(SessionEvent::Finished(_)) => stop = Stop::Finished,
                    Err(_) => break,
                }
            }
        }
        if matches!(stop, Stop::Finished) {
            if let Some(error) = session.exit_error.clone() {
                return Err(DriverError::new(error));
            }
        }
        if !pause_at_entry && matches!(stop, Stop::Paused) {
            // The entry stops only found the test body; run on from there.
            for number in &entry_points {
                session.breakpoints.remove(*number);
            }
            match session.run(StepMode::Run, 1, None) {
                Ok(SessionEvent::Paused(_)) => stop = Stop::Paused,
                Ok(SessionEvent::Finished(_)) => stop = Stop::Finished,
                Err(_) => {}
            }
        }
        self.foundry_entry_breakpoints = entry_points.into_iter()
            .filter(|id| session.breakpoints.breakpoints().contains_key(id)).collect();
        if matches!(stop, Stop::Finished) {
            let exit_error = session.exit_error.clone();
            let mut message = "the test ran to the end without stopping".to_string();
            if !breakpoints.is_empty() {
                message.push_str("; no breakpoint was reached");
            }
            match exit_error {
                None => message.push_str(" and passed"),
                Some(error) => message.push_str(&format!(" and failed: {error}")),
            }
            self.notice(message);
        }
        Ok(self.report())
    }

    pub fn stop(&mut self) -> Json {
        let processor = self.processor.take();
        self.target_path = None;
        self.target_kind = None;
        self.prev_snapshot = None;
        self.fork_plan = None;
        self.fork_baseline = None;
        match processor {
            None => Json::obj([("stopped_session", Json::Bool(false))]),
            Some(mut processor) => {
                processor.session.detach();
                Json::obj([("stopped_session", Json::Bool(true))])
            }
        }
    }

    pub fn status(&mut self) -> DriverResult {
        self.require()?;
        Ok(self.report())
    }

    /// Structured terminal outcome, separate from the runner's completion status.
    pub fn terminal_outcome(&mut self) -> Result<Option<Json>, DriverError> {
        let processor = self.require()?;
        if !Self::finished(processor) {
            return Ok(None);
        }
        Ok(processor.session.finished.as_ref().map(|finished| {
            let (halt, out_of_gas) = match finished.outcome {
                TerminalOutcome::Halt(reason) => (
                    Some(reason.code()),
                    match reason { TerminalHaltReason::OutOfGas(kind) => Some(kind.code()), _ => None },
                ),
                _ => (None, None),
            };
            Json::obj([
                ("schema", Json::from(EXECUTION_OUTCOME_SCHEMA)),
                ("kind", Json::from(finished.outcome.kind())),
                ("halt_reason", Json::from(halt)),
                ("out_of_gas", Json::from(out_of_gas)),
            ])
        }))
    }

    pub fn capabilities(&mut self) -> DriverResult {
        let kind = self.target_kind.clone();
        let processor = self.require()?;
        let snap = processor.session.last_snapshot.clone();
        let project = processor.session.project();
        let mapped = snap.as_ref().and_then(|snapshot| snapshot.contract_name.as_deref()).is_some_and(|name| !name.is_empty() && project.artifact(name).is_some());
        let source = snap.as_ref().is_some_and(SnapshotView::has_source);
        let via_ir = project.compiler_settings.get("viaIR").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let locals = mapped && !(project.optimized || via_ir);
        let finished = Self::finished(processor);
        let mut result = Json::obj([
            ("source", Json::Bool(source)),
            ("solidity", Json::Bool(mapped)),
            ("locals", Json::Bool(locals)),
            ("mutate", Json::Bool(snap.is_some() && !finished)),
            ("restart", Json::Bool(matches!(kind.as_deref(), Some("replay" | "fork")))),
        ]);
        if !mapped {
            result.set("reason", Json::from("raw bytecode; matching build-info is required for Solidity evaluation"));
        } else if !locals {
            result.set("reason", Json::from("optimized/viaIR local reconstruction is unsupported"));
        } else if !source {
            result.set("reason", Json::from("no source mapping at the current pc"));
        }
        Ok(result)
    }

    pub fn export_capture(&mut self) -> DriverResult {
        self.require()?;
        let (Some(plan), Some(baseline)) = (self.fork_plan.as_ref(), self.fork_baseline.as_ref()) else {
            return Err(DriverError::new("capture export requires a replay baseline".to_string()));
        };
        let engine = self.processor.as_ref().expect("required above").session.engine();
        let exported = crate::fork::execution::export_witness(engine).map_err(|error| DriverError::raised("ForkError", error.0))?;
        let witness = merge(&baseline.witness, &exported);
        crate::fork::capture::capture_bundle(plan, baseline, Some(&witness)).map_err(|error| DriverError::raised("ForkError", error.0))
    }

    /// `start_replay`: a mined transaction or an offline capture.
    pub fn start_replay(&mut self, tx_hash: Option<&str>, rpc_env: Option<&str>, contracts: Option<&str>, offline: Option<&str>, capture: Option<&str>) -> DriverResult {
        ensure_clean_environment(&FOUNDRY_ENV_TAINTED)?;
        self.start_mainnet("replay", tx_hash, rpc_env, None, contracts, offline, capture, None, None)
    }

    pub fn start_owned_replay(&mut self, tx_hash: &str, contracts: Option<&str>, rpc: chasm_revm_core::ForkRpcCapability) -> DriverResult {
        ensure_clean_environment(&FOUNDRY_ENV_TAINTED)?;
        self.start_mainnet("replay", Some(tx_hash), None, None, contracts, None, None, None, Some(rpc))
    }

    /// `start_fork`: a driver transaction on a pinned fork of `block_number`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_fork(
        &mut self,
        block_number: u64,
        rpc_env: &str,
        to: &str,
        caller: &str,
        data: &str,
        value: U256,
        gas: U256,
        gas_price: Option<U256>,
        nonce: Option<U256>,
        contracts: Option<&str>,
    ) -> DriverResult {
        ensure_clean_environment(&FOUNDRY_ENV_TAINTED)?;
        let target = crate::runner::fork_transaction(Some(to), Some(caller), data, value, gas, gas_price, nonce).map_err(DriverError::new)?;
        self.start_mainnet("fork", None, Some(rpc_env), Some(block_number), contracts, None, None, Some(target), None)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_mainnet(
        &mut self,
        kind: &str,
        tx_hash: Option<&str>,
        rpc_env: Option<&str>,
        block: Option<u64>,
        contracts: Option<&str>,
        offline: Option<&str>,
        capture: Option<&str>,
        target: Option<Json>,
        owned_rpc: Option<chasm_revm_core::ForkRpcCapability>,
    ) -> DriverResult {
        let outcome = (|| -> Result<Json, String> {
            let project = crate::runner::mainnet_project(contracts)?;
            let (plan, baseline) = if let Some(rpc) = owned_rpc {
                if kind != "replay" || rpc_env.is_some() || offline.is_some() || capture.is_some() {
                    return Err("owned replay cannot include an endpoint or capture".into());
                }
                let mut plan = crate::fork::plans::prepare_replay_with_rpc(rpc, tx_hash.ok_or("missing transaction hash")?).map_err(|error| error.0)?;
                let baseline = plan.run_baseline(None, None, false, true).map_err(|error| error.message())?;
                (plan, Some(baseline))
            } else {
                crate::runner::prepare_mainnet(kind, rpc_env, tx_hash, block, offline, capture)?
            };
            let baseline_report = baseline.as_ref().map(|baseline| baseline.report.clone());
            let mut session = LiveSession::from_fork_plan(project, plan.clone(), target, baseline_report)?;
            crate::runner::install_condition_hook(&mut session);
            session.set_cheats(Box::new(crate::commands::live_seams::SessionCheats::default()));
            session.start_fork_target()?;
            session.run(StepMode::Stepi, 1, None)?;
            let mut processor = CommandProcessor::new(session);
            crate::commands::live_seams::install(&mut processor);
            processor.restart = Some(Box::new(crate::commands::live_seams::ForkRestart));
            self.stop();
            self.notices.clear();
            self.target_kind = Some(kind.to_string());
            self.target_path = if kind == "replay" { tx_hash.map(str::to_string) } else { Some(format!("block {}", block.unwrap_or_default())) };
            self.processor = Some(processor);
            self.prev_snapshot = None;
            self.fork_plan = Some(plan);
            self.fork_baseline = baseline;
            Ok(self.report())
        })();
        match outcome {
            Ok(report) => Ok(report),
            Err(message) => {
                let endpoint = rpc_env.and_then(|name| std::env::var(name).ok()).filter(|endpoint| !endpoint.is_empty());
                let message = match endpoint {
                    Some(endpoint) => message.replace(&endpoint, "[RPC endpoint redacted]"),
                    None => message,
                };
                Err(DriverError::new(message))
            }
        }
    }

    fn report(&mut self) -> Json {
        let mut report = Json::obj([("target", Json::from(self.target_path.clone())), ("kind", Json::from(self.target_kind.clone()))]);
        if !self.notices.is_empty() {
            let tail = self.notices[self.notices.len().saturating_sub(8)..].to_vec();
            report.set("notices", Json::from(tail));
        }
        let Some(processor) = self.processor.as_ref() else { return report };
        if let Some(fork) = processor.session.fork_state() {
            report.set("fork", processor.session.fork_info().unwrap_or(Json::Null));
            report.set("baseline", fork.baseline_report.clone().unwrap_or(Json::Null));
            report.set("diverged", Json::Bool(processor.session.diverged));
        }
        if Self::finished(processor) {
            let session = &processor.session;
            let exit_error = session.exit_error.clone();
            report.set("stopped", Json::Bool(false));
            report.set("finished", Json::Bool(true));
            report.set("ok", Json::Bool(exit_error.is_none()));
            report.set("exit_error", Json::from(exit_error));
            // The engine's finished record carries no Python traceback.
            report.set("exit_traceback", Json::Null);
            report.set("last_revert", Json::from(session.last_revert.clone()));
            let finished = session.finished.as_ref();
            if session.fork_state().is_none() {
                if let Some(finished) = finished {
                    report.set("success", Json::Bool(finished.success));
                }
            }
            let outcome = session.fork_state().and_then(|fork| fork.experiment_result.clone())
                .or_else(|| finished.map(crate::fork::execution::finished_event));
            let execution = outcome.as_ref().map(|outcome| {
                Json::obj(["success", "gas_used", "output", "error"].map(|key| (key, outcome.get(key).cloned().unwrap_or(Json::Null))))
            });
            report.set("execution", execution.unwrap_or(Json::Null));
            return report;
        }
        let Some(snap) = processor.session.last_snapshot.clone() else {
            report.set("stopped", Json::Bool(false));
            report.set("finished", Json::Bool(true));
            report.set("ok", Json::Bool(false));
            report.set("exit_error", Json::from("no snapshot for this stop"));
            return report;
        };
        if let Json::Obj(entries) = snapshot_report(&snap) {
            for (key, value) in entries {
                report.set(&key, value);
            }
        }
        report.set("stack_delta", stack_delta(self.prev_snapshot.as_ref(), &snap));
        report
    }

    // -- navigation ------------------------------------------------------------

    fn navigate(&mut self, mode: StepMode, count: i64, target_pc: Option<usize>) -> DriverResult {
        let processor = self.require()?;
        let prev = processor.session.last_snapshot.clone();
        let result = processor.resume(mode, count, target_pc).unwrap_or_else(crate::commands::result::CmdError::into_result);
        if let Some(error) = result.error {
            return Err(DriverError::new(error));
        }
        self.prev_snapshot = prev;
        Ok(self.report())
    }

    pub fn continue_execution(&mut self) -> DriverResult {
        self.navigate(StepMode::Run, 1, None)
    }

    pub fn step_opcodes(&mut self, count: i64) -> DriverResult {
        self.navigate(StepMode::Stepi, count.clamp(1, 1000), None)
    }

    pub fn step_lines(&mut self, count: i64) -> DriverResult {
        self.navigate(StepMode::Step, count.max(1), None)
    }

    pub fn next_lines(&mut self, count: i64) -> DriverResult {
        self.navigate(StepMode::Next, count.max(1), None)
    }

    pub fn finish_frame(&mut self) -> DriverResult {
        self.navigate(StepMode::Finish, 1, None)
    }

    pub fn run_to(&mut self, location: Option<&str>, pc: Option<usize>) -> DriverResult {
        let processor = self.require()?;
        let target_pc = if let Some(pc) = pc {
            pc
        } else if let Some(location) = location.filter(|location| !location.is_empty()) {
            if let Some(rest) = location.strip_prefix('*') {
                int_base0(rest)?
            } else {
                let snap = processor.require_stop().map_err(DriverError::from_cmd)?;
                let (source_key, line) = processor.parse_location(location, Some(&snap)).map_err(DriverError::from_cmd)?;
                let file_id = processor.session.file_id_for(&source_key).ok_or_else(|| DriverError::new(format!("no source file matching {}", crate::cheatcodes::util::str_repr(&source_key))))?;
                let (_snapped, pcs) = processor.session.resolve_line(file_id, line);
                *pcs.iter().min().ok_or_else(|| DriverError::new(format!("no code at {source_key}:{line}")))?
            }
        } else {
            return Err(DriverError::new("run_to needs a pc or a location like 'Bank.sol:46'".to_string()));
        };
        self.navigate(StepMode::Until, 1, Some(target_pc))
    }

    // -- inspection ------------------------------------------------------------

    pub fn read_memory(&mut self, offset: usize, words: usize) -> DriverResult {
        let snap = self.require_snapshot()?;
        let processor = self.require()?;
        let words = words.clamp(1, MAX_MEMORY_WORDS);
        let data = processor.session.read_memory(offset, words * WORD, None)?;
        Ok(Json::obj([
            ("offset", Json::from(offset)),
            ("words", Json::from(words)),
            ("memory_size", Json::from(snap.memory_size)),
            ("items", memory_window(&data, offset, snap.memory_size)),
            ("truncated", Json::Bool(offset + words * WORD < snap.memory_size)),
        ]))
    }

    pub fn read_stack(&mut self, offset: usize, limit: usize) -> DriverResult {
        let snap = self.require_snapshot()?;
        let limit = limit.clamp(1, 128);
        let items = snap.stack.iter().enumerate().skip(offset).take(limit).map(|(index, value)| stack_entry(index, *value)).collect();
        Ok(Json::obj([
            ("offset", Json::from(offset)),
            ("total", Json::from(snap.stack.len())),
            ("items", Json::Arr(items)),
            ("truncated", Json::Bool(offset + limit < snap.stack.len())),
        ]))
    }

    pub fn read_calldata(&mut self, offset: usize, size: usize) -> DriverResult {
        let snap = self.require_snapshot()?;
        let processor = self.require()?;
        let size = size.clamp(1, 4096);
        let start = offset.min(snap.calldata.len());
        let data = &snap.calldata[start..(offset.saturating_add(size)).min(snap.calldata.len())];
        let mut result = Json::obj([
            ("offset", Json::from(offset)),
            ("size", Json::from(data.len())),
            ("total", Json::from(snap.calldata.len())),
            ("hex", Json::from(format!("0x{}", hex_lower(data)))),
            ("truncated", Json::Bool(offset + size < snap.calldata.len())),
        ]);
        if offset == 0 && snap.calldata.len() >= 4 {
            let selector = hex_lower(&snap.calldata[..4]);
            result.set("selector", Json::from(format!("0x{selector}")));
            // Python walks `project.artifacts` in insertion order; solc's order is sorted.
            for artifact in processor.session.project().artifacts.values() {
                if let Some((signature, _)) = artifact.method_identifiers.iter().find(|(_, encoded)| **encoded == selector) {
                    result.set("signature", Json::from(signature.clone()));
                    break;
                }
            }
        }
        Ok(result)
    }

    pub fn read_storage(&mut self, slots: &[U256], decode: bool, limit: Option<usize>) -> DriverResult {
        let snap = self.require_snapshot()?;
        let processor = self.require()?;
        let mut items = Vec::new();
        let mut known: Vec<U256> = Vec::new();
        let decoder = if decode { processor.decoder(snap.contract_name.as_deref()) } else { None };
        let decoder = decoder.filter(|decoder| !decoder.variables().is_empty());
        if let Some(decoder) = &decoder {
            let mut reads = 0usize;
            let session = &processor.session;
            let mut reader = |slot: U256| -> Result<U256, String> {
                reads += 1;
                if limit.is_some() && reads > 1024 {
                    return Err("storage decode read budget exceeded; request raw slots".to_string());
                }
                session.read_storage_at(slot, None, None)
            };
            let variables = decoder.variables();
            let variables = match limit {
                Some(limit) => &variables[..variables.len().min(limit.max(1))],
                None => variables,
            };
            for variable in variables {
                let display = match decoder.read_variable(&mut reader, variable) {
                    Ok(value) => value.display,
                    Err(error) => format!("<error: {error}>"),
                };
                known.push(variable.slot);
                items.push(Json::obj([
                    ("slot", Json::word(variable.slot)),
                    ("offset", Json::from(variable.offset)),
                    ("name", Json::from(variable.name.clone())),
                    ("type", Json::from(variable.type_label.clone())),
                    ("value", Json::from(display)),
                ]));
            }
        }
        for slot in slots {
            if known.contains(slot) {
                continue;
            }
            let raw = processor.session.read_storage_at(*slot, None, None)?;
            items.push(Json::obj([("slot", Json::word(*slot)), ("hex", Json::from(hex_word(raw)))]));
        }
        let mut result = Json::obj([("address", Json::from(hex_short(snap.address.as_slice()))), ("items", Json::Arr(items))]);
        if let Some(limit) = limit {
            result.set("truncated", Json::Bool(decoder.as_ref().is_some_and(|decoder| decoder.variables().len() > limit)));
        }
        Ok(result)
    }

    pub fn get_backtrace(&mut self) -> DriverResult {
        let snap = self.require_snapshot()?;
        Ok(Json::obj([("frames", backtrace_rows(&snap))]))
    }

    pub fn get_locals(&mut self) -> DriverResult {
        let processor = self.require()?;
        let rows = processor.read_locals().map_err(DriverError::from_cmd)?;
        Ok(Json::obj([(
            "locals",
            Json::Arr(
                rows.into_iter()
                    .map(|row| {
                        Json::obj([
                            ("name", Json::from(row.name)),
                            ("type", Json::from(row.type_label)),
                            ("value", Json::from(row.value)),
                            ("available", Json::Bool(row.available)),
                            ("reason", Json::from(row.reason)),
                            ("kind", Json::from(row.kind)),
                            ("position", Json::from(row.position)),
                            ("writable", Json::Bool(row.writable)),
                        ])
                    })
                    .collect(),
            ),
        )]))
    }

    pub fn get_arguments(&mut self, max_calldata: Option<usize>) -> DriverResult {
        let snap = self.require_snapshot()?;
        let processor = self.require()?;
        let info = processor.session.frame_info(None)?;
        let calldata = info.calldata;
        if let Some(limit) = max_calldata {
            if calldata.len() > limit {
                return Ok(Json::obj([
                    ("decoded", Json::Bool(false)),
                    ("calldata_hex", Json::from(format!("0x{}", hex_lower(&calldata[..limit])))),
                    ("total", Json::from(calldata.len())),
                    ("truncated", Json::Bool(true)),
                ]));
            }
        }
        let artifact = snap.contract_name.as_deref().and_then(|name| processor.session.project().artifact(name));
        let decoded = artifact.and_then(|artifact| crate::decode::decode_calldata(&artifact.abi, &calldata));
        let Some((signature, args)) = decoded else {
            return Ok(Json::obj([("decoded", Json::Bool(false)), ("calldata_hex", Json::from(format!("0x{}", hex_lower(&calldata))))]));
        };
        Ok(Json::obj([
            ("decoded", Json::Bool(true)),
            ("signature", Json::from(signature)),
            (
                "args",
                Json::Arr(
                    args.into_iter()
                        .map(|(kind, name, value)| Json::obj([("name", Json::from(name)), ("type", Json::from(kind)), ("value", Json::from(value.shown()))]))
                        .collect(),
                ),
            ),
        ]))
    }

    pub fn disassemble(&mut self, around_pc: Option<usize>, before: usize, after: usize) -> DriverResult {
        self.require_snapshot()?;
        let processor = self.require()?;
        let rows = processor.session.disassembly(before.clamp(1, MAX_DISASM_ROWS), after.clamp(1, MAX_DISASM_ROWS), around_pc, None)?;
        Ok(Json::obj([
            (
                "rows",
                Json::Arr(
                    rows.into_iter()
                        .map(|row| {
                            Json::obj([
                                ("pc", Json::from(row.pc)),
                                ("text", Json::from(row.text)),
                                ("current", Json::Bool(row.current)),
                                ("line", Json::from(row.line)),
                                ("jumpdest", Json::Bool(row.jumpdest)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("note", Json::from("row.current marks the execution pc")),
        ]))
    }

    pub fn read_source(&mut self, file: Option<&str>, around_line: Option<usize>, context: usize) -> DriverResult {
        let processor = self.require()?;
        let snap = processor.session.last_snapshot.clone();
        let source_key = file.map(str::to_string).or_else(|| snap.as_ref().and_then(|snapshot| snapshot.source_key.clone()));
        let Some(source_key) = source_key else {
            return Err(DriverError::new("source unavailable for the current raw-bytecode frame".to_string()));
        };
        let lines = processor.source_lines(Some(&source_key));
        if lines.is_empty() {
            return Err(DriverError::new(format!("no source for {source_key}")));
        }
        let centre = around_line.filter(|line| *line > 0).unwrap_or_else(|| snap.as_ref().map(|snapshot| snapshot.line).filter(|line| *line > 0).unwrap_or(1));
        let context = context.clamp(1, MAX_SOURCE_LINES / 2);
        let start = centre.saturating_sub(context).max(1);
        let end = lines.len().min(centre + context);
        let items = (start..=end)
            .map(|number| {
                let current = snap.as_ref().is_some_and(|snapshot| snapshot.source_key.as_deref() == Some(source_key.as_str()) && number == snapshot.line);
                Json::obj([("line", Json::from(number)), ("text", Json::from(lines[number - 1].clone())), ("current", Json::Bool(current))])
            })
            .collect();
        Ok(Json::obj([
            ("file", Json::from(source_key)),
            ("total_lines", Json::from(lines.len())),
            ("items", Json::Arr(items)),
            ("truncated", Json::Bool(start > 1 || end < lines.len())),
        ]))
    }

    pub fn get_gas_profile(&mut self, limit: usize) -> DriverResult {
        let processor = self.require()?;
        let session = &processor.session;
        let by_opcode = session.gas_opcodes_ranked().into_iter().take(limit).map(|(name, gas)| (name, Json::from(gas))).collect();
        let mut lines = Vec::new();
        for ((file_id, line), gas) in session.gas_lines_ranked().into_iter().take(limit) {
            let source = session.project().source_by_id(file_id);
            let name = source.map(|source| source.key.clone()).unwrap_or_else(|| format!("file {file_id}"));
            // Python's `split("\n")[line - 1]`: line 0 wraps to the last line.
            let text = source
                .and_then(|source| {
                    let rows: Vec<&str> = source.text.split('\n').collect();
                    let index = if line == 0 { rows.len().checked_sub(1) } else { Some(line - 1) };
                    index.and_then(|index| rows.get(index)).map(|row| crate::commands::parsing::python_strip(row).to_string())
                })
                .unwrap_or_default();
            lines.push(Json::obj([("file", Json::from(name)), ("line", Json::from(line)), ("gas", Json::from(gas)), ("text", Json::from(text))]));
        }
        Ok(Json::obj([("by_opcode", Json::Obj(by_opcode)), ("by_source_line", Json::Arr(lines))]))
    }

    pub fn get_logs(&mut self, limit: Option<usize>, data_limit: Option<usize>) -> DriverResult {
        self.require_snapshot()?;
        let processor = self.require()?;
        let raw = processor.session.logs(None)?;
        let project = processor.session.project();
        let event_name = |topics: &[U256]| -> Json {
            let Some(first) = topics.first() else { return Json::Null };
            for artifact in project.artifacts.values() {
                for entry in &artifact.abi {
                    if entry.get("type").and_then(serde_json::Value::as_str) != Some("event") {
                        continue;
                    }
                    let Some(name) = entry.get("name").and_then(serde_json::Value::as_str) else { continue };
                    let inputs = entry.get("inputs").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                    let types: Vec<String> = inputs.iter().filter_map(crate::decode::canonical_type).collect();
                    let hash = revm::primitives::keccak256(format!("{name}({})", types.join(",")).as_bytes());
                    if U256::from_be_bytes(hash.0) == *first {
                        return Json::from(name);
                    }
                }
            }
            Json::Null
        };
        let shown = match limit {
            Some(limit) => &raw[..raw.len().min(limit)],
            None => &raw[..],
        };
        let items = shown
            .iter()
            .map(|(address, topics, data)| {
                let kept = data_limit.map_or(&data[..], |limit| &data[..data.len().min(limit)]);
                let mut item = Json::obj([
                    ("address", Json::from(hex_short(address.as_slice()))),
                    ("topics", Json::Arr(topics.iter().map(|topic| Json::from(format!("0x{topic:064x}"))).collect())),
                    ("data", Json::from(format!("0x{}", hex_lower(kept)))),
                    ("event", event_name(topics)),
                ]);
                if data_limit.is_some_and(|limit| data.len() > limit) {
                    item.set("truncated", Json::Bool(true));
                    item.set("data_size", Json::from(data.len()));
                }
                item
            })
            .collect();
        let mut result = Json::obj([("logs", Json::Arr(items))]);
        if let Some(limit) = limit {
            result.set("total", Json::from(raw.len()));
            result.set("truncated", Json::Bool(raw.len() > limit));
        }
        Ok(result)
    }

    // -- breakpoints, mutation, evaluation ---------------------------------------

    fn breakpoint_row(processor: &CommandProcessor, number: u64) -> Json {
        let set = &processor.session.breakpoints;
        if let Some(breakpoint) = set.breakpoints().get(&number) {
            return Json::obj([
                ("id", Json::from(number)),
                ("description", Json::from(breakpoint.describe())),
                ("temporary", Json::Bool(breakpoint.temporary)),
                ("condition", Json::from(breakpoint.condition.clone())),
            ]);
        }
        let watchpoint = &set.watchpoints()[&number];
        Json::obj([("id", Json::from(number)), ("description", Json::from(watchpoint.describe())), ("temporary", Json::Bool(false)), ("condition", Json::Null)])
    }

    pub fn set_breakpoint(&mut self, location: &str, condition: Option<String>, temporary: bool) -> DriverResult {
        let processor = self.require()?;
        let spec = crate::commands::parsing::python_strip(location);
        let number = if let Some(rest) = spec.strip_prefix('*') {
            processor.session.break_at_pc(int_base0(rest)?, temporary, condition)
        } else if let Some((source_key, line_text)) = spec.rsplit_once(':') {
            let file_id = processor.session.file_id_for(source_key).ok_or_else(|| DriverError::new(format!("no source file matching {}", crate::cheatcodes::util::str_repr(source_key))))?;
            let (snapped, _) = processor.session.resolve_line(file_id, int_base10(line_text)?);
            processor.session.break_at_line(source_key, snapped, temporary, condition)?.0
        } else if !spec.is_empty() && spec.replace(['.', '_'], "").chars().all(char::is_alphanumeric) && !spec.replace(['.', '_'], "").is_empty() {
            processor.session.break_at_function(spec, temporary, condition)?.0
        } else {
            return Err(DriverError::new("location must be '*0xPC', 'File.sol:LINE', or a function name; opcodes go through chasm_set_opcode_breakpoint".to_string()));
        };
        Ok(Self::breakpoint_row(processor, number))
    }

    pub fn set_opcode_breakpoint(&mut self, mnemonic: &str, condition: Option<String>, temporary: bool) -> DriverResult {
        let processor = self.require()?;
        let number = processor.session.break_at_opcode(&mnemonic.to_uppercase(), temporary, condition);
        Ok(Self::breakpoint_row(processor, number))
    }

    pub fn list_breakpoints(&mut self, structured: bool) -> DriverResult {
        let processor = self.require()?;
        let set = &processor.session.breakpoints;
        if !structured {
            return Ok(Json::obj([("breakpoints", Json::from(set.listing()))]));
        }
        let mut numbers: Vec<(u64, bool)> = set.breakpoints().values().map(|breakpoint| (breakpoint.number, breakpoint.enabled)).collect();
        numbers.extend(set.watchpoints().values().map(|watchpoint| (watchpoint.number, watchpoint.enabled)));
        numbers.sort_by_key(|(number, _)| *number);
        let rows = numbers
            .into_iter()
            .map(|(number, enabled)| {
                let mut row = Self::breakpoint_row(processor, number);
                row.set("enabled", Json::Bool(enabled));
                row
            })
            .collect();
        Ok(Json::obj([("breakpoints", Json::Arr(rows))]))
    }

    pub fn delete_breakpoint(&mut self, id: u64) -> DriverResult {
        let processor = self.require()?;
        if !processor.session.breakpoints.remove(id) {
            return Err(DriverError::new(format!("no breakpoint {id}")));
        }
        Ok(Json::obj([("deleted", Json::from(id))]))
    }

    pub fn set_watchpoint(&mut self, expression: &str, mode: &str) -> DriverResult {
        let processor = self.require()?;
        let verb = match mode {
            "write" => "watch",
            "read" => "rwatch",
            "access" => "awatch",
            _ => return Err(DriverError::new("mode must be write, read or access".to_string())),
        };
        let result = processor.execute(&format!("{verb} {expression}"));
        if let Some(error) = result.error {
            return Err(DriverError::new(error));
        }
        Ok(Json::obj([("ok", Json::Bool(true)), ("lines", Json::from(result.lines.iter().map(|line| plain(line)).collect::<Vec<_>>()))]))
    }

    pub fn evaluate(&mut self, expression: &str, keep: bool) -> DriverResult {
        let processor = self.require()?;
        let result = processor.evaluate(expression, keep).map_err(DriverError::from_cmd)?;
        if keep {
            processor.session.mark_diverged();
            processor.session.refresh_snapshot()?;
        }
        let mut out = Json::obj([
            ("expression", Json::from(result.expression.clone())),
            ("type", Json::from(result.type_name.clone())),
            ("display", Json::from(result.display.clone())),
            ("kept", Json::Bool(result.kept)),
            ("gas_used", Json::from(result.gas_used)),
        ]);
        // Python: `isinstance(res.value, int)`, which a bool also passes.
        let word = match &result.value {
            EvalValue::Word(word) => Some(*word),
            EvalValue::Int(number) if *number >= 0 => Some(U256::from(*number as u128)),
            EvalValue::Int(number) => Some(U256::ZERO.wrapping_sub(U256::from(number.unsigned_abs()))),
            EvalValue::Negative(magnitude) => Some(U256::ZERO.wrapping_sub(*magnitude)),
            EvalValue::Bool(flag) => Some(U256::from(*flag as u8)),
            _ => None,
        };
        if let Some(word) = word {
            out.set("hex", Json::from(hex_word(word)));
        }
        Ok(out)
    }

    pub fn set_gas(&mut self, value: u64) -> DriverResult {
        let processor = self.require()?;
        let result = processor.session.set_gas_at(value, None)?;
        processor.session.refresh_snapshot()?;
        Ok(Json::obj([
            ("gas_remaining", Json::from(result)),
            ("note", Json::from("if stopped on an out-of-gas error, continue now retries the failed instruction with this gas")),
        ]))
    }

    pub fn set_stack_slot(&mut self, index: usize, value: U256) -> DriverResult {
        let processor = self.require()?;
        let result = processor.session.write_stack(index, value, None)?;
        processor.session.refresh_snapshot()?;
        Ok(Json::obj([("index", Json::from(index)), ("value", Json::from(hex_word(result)))]))
    }

    pub fn write_memory(&mut self, offset: usize, hex_data: &str) -> DriverResult {
        let processor = self.require()?;
        let cleaned = hex_data.to_lowercase();
        let cleaned = cleaned.strip_prefix("0x").unwrap_or(&cleaned);
        let data = crate::artifact::hex_decode(cleaned).ok().filter(|data| !data.is_empty()).ok_or_else(|| DriverError::new(format!("not hex data: {}", crate::cheatcodes::util::str_repr(hex_data))))?;
        let size = data.len();
        processor.session.write_memory_at(offset, data, None)?;
        processor.session.refresh_snapshot()?;
        Ok(Json::obj([("offset", Json::from(offset)), ("size", Json::from(size))]))
    }

    pub fn write_storage(&mut self, slot: U256, value: U256) -> DriverResult {
        let processor = self.require()?;
        let result = processor.session.write_storage_at(slot, value, None, None)?;
        processor.session.refresh_snapshot()?;
        Ok(Json::obj([("slot", Json::word(slot)), ("value", Json::from(hex_word(result)))]))
    }

    pub fn set_pc(&mut self, pc: usize) -> DriverResult {
        let processor = self.require()?;
        let result = processor.session.set_pc_at(pc, None).map_err(|error| DriverError::new(format!("{error} (only JUMPDEST targets are reachable)")))?;
        processor.session.refresh_snapshot()?;
        Ok(Json::obj([("pc", Json::from(result))]))
    }

    /// Raw passthrough to the gdb verb surface, markup stripped.
    pub fn command(&mut self, line: &str) -> DriverResult {
        let processor = self.require()?;
        let result = processor.execute(line);
        Ok(Json::obj([
            ("ok", Json::Bool(result.error.is_none())),
            ("lines", Json::from(result.lines.iter().map(|line| plain(line).trim_end_matches(crate::commands::parsing::is_python_space).to_string()).collect::<Vec<_>>())),
            ("error", Json::from(result.error)),
            ("notice", Json::from(result.notice)),
        ]))
    }

    // -- lifecycle extras, symbols, provenance, parity, search -------------------

    pub fn fork_info(&mut self) -> DriverResult {
        let processor = self.require()?;
        processor.session.fork_info().ok_or_else(|| DriverError::new("the active session is not a fork or replay"))
    }

    /// `restart`: a fork re-runs its target on a fresh chain; a Foundry session has no
    /// restart factory, so it fails as Python's does.
    pub fn restart(&mut self, args: Option<&[String]>) -> DriverResult {
        self.require()?;
        let mut argv = None;
        if let Some(args) = args.filter(|args| !args.is_empty()) {
            let joined = args.join(" ");
            argv = Some(crate::commands::parsing::expand_file_args(args, &joined, |path| std::fs::read_to_string(path)).map_err(DriverError::new)?);
        }
        let processor = self.processor.as_mut().expect("required above");
        if processor.session.fork_state().is_none() {
            // `except SessionError as exc: raise DriverError(str(exc))`: no class prefix.
            return Err(DriverError::new("no restart target; the session was not started by `chasm run`"));
        }
        if argv.is_some() {
            return Err(DriverError::new("fork/replay restart does not accept script arguments"));
        }
        processor.session.restart_fork(true).map_err(DriverError::new)?;
        self.prev_snapshot = None;
        processor.session.run(StepMode::Stepi, 1, None).map_err(DriverError::new)?;
        Ok(self.report())
    }

    pub fn list_contracts(&mut self) -> DriverResult {
        let processor = self.require()?;
        let rows = processor
            .session
            .project()
            .artifacts
            .iter()
            .map(|(qualified, artifact)| {
                Json::obj([("name", Json::from(artifact.name.clone())), ("qualified", Json::from(qualified.clone())), ("runtime_size", Json::from(artifact.deployed_bytecode.len()))])
            })
            .collect();
        Ok(Json::obj([("contracts", Json::Arr(rows))]))
    }

    pub fn list_functions(&mut self, contract: Option<&str>) -> DriverResult {
        let processor = self.require()?;
        let name = contract.map(str::to_string).or_else(|| processor.session.last_snapshot.as_ref().and_then(|snapshot| snapshot.contract_name.clone())).filter(|name| !name.is_empty());
        let artifact = name.as_deref().and_then(|name| processor.session.project().artifact(name));
        let Some(artifact) = artifact else {
            return Err(DriverError::new(format!("no artifact named {}", crate::runner::python_repr_option(name.as_deref()))));
        };
        let functions = artifact
            .method_identifiers
            .iter()
            .map(|(signature, selector)| Json::obj([("signature", Json::from(signature.clone())), ("selector", Json::from(format!("0x{selector}")))]))
            .collect();
        Ok(Json::obj([("contract", Json::from(artifact.name.clone())), ("functions", Json::Arr(functions))]))
    }

    /// `Contract.function` names that `set_breakpoint` accepts, for completion.
    /// Interfaces have no code to stop in and overloads share one name, so
    /// neither is listed. Dependencies come last, and the list is bounded.
    pub fn breakpoint_functions(&mut self, limit: usize) -> Result<Vec<String>, DriverError> {
        let processor = self.require()?;
        let session = &processor.session;
        let project = session.project();
        let mut found: std::collections::BTreeMap<String, (bool, usize)> = std::collections::BTreeMap::new();
        for function in session.functions().functions() {
            let Some(source) = project.source_by_id(function.file_id) else { continue };
            let body = usize::try_from(function.start).ok().zip(usize::try_from(function.end()).ok()).and_then(|(start, end)| source.text.as_bytes().get(start..end));
            if function.kind == "modifier" || !body.is_some_and(|body| body.ends_with(b"}")) {
                continue;
            }
            let library = source.key.split(['/', '\\']).any(|part| part == "lib" || part == "node_modules");
            found.entry(function.display_name()).or_insert((library, 0)).1 += 1;
        }
        let mut names: Vec<(bool, String)> = found.into_iter().filter(|(_, (_, count))| *count == 1).map(|(name, (library, _))| (library, name)).collect();
        names.sort();
        names.truncate(limit);
        Ok(names.into_iter().map(|(_, name)| name).collect())
    }

    pub fn set_provenance(&mut self, enabled: bool) -> DriverResult {
        let processor = self.require()?;
        processor.session.provenance.enabled = enabled;
        Ok(Json::obj([
            ("enabled", Json::Bool(enabled)),
            ("records", Json::from(processor.session.provenance.records.len())),
            ("note", Json::from("why_stack and export_trace read this recording")),
        ]))
    }

    pub fn why_stack(&mut self, index_from_top: i64) -> DriverResult {
        let processor = self.require()?;
        let provenance_on = processor.session.provenance.enabled || !processor.session.provenance.records.is_empty();
        let snap = self.require_snapshot()?;
        if !provenance_on {
            return Err(DriverError::new("provenance recording is off; call chasm_set_provenance(True) (or start the session with provenance=true) and navigate"));
        }
        let processor = self.require()?;
        let bottom_up: Vec<U256> = snap.stack.iter().rev().copied().collect();
        let result = crate::session::provenance::why_stack(&processor.session.provenance.records, snap.depth, &bottom_up, index_from_top);
        let mut out = why_json(&result);
        out.set("stack_index", Json::from(index_from_top));
        Ok(out)
    }

    pub fn export_trace(&mut self, path: Option<&str>, offset: i64, limit: i64) -> DriverResult {
        let processor = self.require()?;
        let provenance = &processor.session.provenance;
        if provenance.records.is_empty() {
            return Err(DriverError::new("nothing recorded; enable provenance first and navigate"));
        }
        if let Some(path) = path.filter(|path| !path.is_empty()) {
            let full = provenance.structlog(0, provenance.records.len());
            let written = full["structLogs"].as_array().map_or(0, Vec::len);
            std::fs::write(path, structlog_json(&full).dumps_spaced()).map_err(|error| DriverError::raised("OSError", error.to_string()))?;
            return Ok(Json::obj([("path", Json::from(path)), ("total", Json::from(provenance.records.len())), ("written", Json::from(written))]));
        }
        Ok(structlog_json(&provenance.structlog(offset.max(0) as usize, limit.clamp(1, 2000) as usize)))
    }

    pub fn check_parity(&mut self, reference_hex: &str, contract: Option<&str>) -> DriverResult {
        let snap = self.require_snapshot()?;
        let processor = self.require()?;
        let lowered = reference_hex.to_lowercase();
        let cleaned = lowered.strip_prefix("0x").unwrap_or(&lowered);
        if cleaned.is_empty() || cleaned.len() % 2 != 0 || !cleaned.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let head: String = reference_hex.chars().take(24).collect();
            return Err(DriverError::new(format!("not a hex runtime: {}", crate::cheatcodes::util::str_repr(&head))));
        }
        let reference = crate::artifact::hex_decode(cleaned).unwrap_or_default();
        let name = contract.map(str::to_string).or_else(|| snap.contract_name.clone()).filter(|name| !name.is_empty());
        let artifact = name.as_deref().and_then(|name| processor.session.project().artifact(name)).filter(|artifact| !artifact.deployed_bytecode.is_empty());
        let Some(artifact) = artifact else {
            return Err(DriverError::new(format!("no compiled artifact for {}", crate::runner::python_repr_option(name.as_deref()))));
        };
        let verdict = crate::artifact::compare_runtime(artifact, &reference);
        Ok(Json::obj([
            ("exact_match", Json::Bool(verdict.exact_match)),
            ("compiled_code_hash", Json::from(verdict.compiled_code_hash)),
            ("reference_code_hash", Json::from(verdict.reference_code_hash)),
            ("comparison", Json::from(verdict.comparison)),
            ("match", Json::Bool(verdict.matched)),
            ("difference", Json::from(verdict.difference)),
            ("compiled_size", Json::from(verdict.compiled_size)),
            ("reference_size", Json::from(verdict.reference_size)),
            ("first_diff_offset", Json::from(verdict.first_diff_offset)),
            ("contract", Json::from(artifact.name.clone())),
        ]))
    }

    pub fn find_bytes(&mut self, pattern: &str, scope: &str, limit: i64) -> DriverResult {
        let snap = self.require_snapshot()?;
        let processor = self.require()?;
        let lowered = pattern.to_lowercase();
        let cleaned = lowered.strip_prefix("0x").unwrap_or(&lowered).to_string();
        if cleaned.is_empty() || cleaned.len() % 2 != 0 || !cleaned.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(DriverError::new(format!("not a hex pattern: {}", crate::cheatcodes::util::str_repr(pattern))));
        }
        let needle = crate::artifact::hex_decode(&cleaned).unwrap_or_default();
        let limit = limit.clamp(1, MAX_FIND_HITS as i64) as usize;
        if scope == "code" {
            let found = processor.session.find_needle(&cleaned, Some(limit), None)?;
            let hits: Vec<Json> = found
                .hits
                .iter()
                .take(limit)
                .map(|hit| {
                    Json::obj([
                        ("pc", Json::from(hit.pc)),
                        ("instruction_aligned", Json::Bool(hit.instruction_aligned)),
                        ("jumpdest", Json::Bool(hit.jumpdest)),
                        ("nearest_jumpdest", Json::from(hit.nearest_jumpdest)),
                        ("text", Json::from(hit.text.clone())),
                        ("line", Json::from(hit.line)),
                    ])
                })
                .collect();
            return Ok(Json::obj([
                ("scope", Json::from(scope)),
                ("pattern", Json::from(cleaned)),
                ("code_size", Json::from(found.code_size)),
                ("total", Json::from(found.total)),
                ("hits", Json::Arr(hits)),
                ("truncated", Json::Bool(found.total > found.hits.len())),
            ]));
        }
        let data = match scope {
            "calldata" => snap.calldata.clone(),
            "memory" => processor.session.read_memory(0, snap.memory_size.min(MAX_MEMORY_SCAN), None)?,
            _ => return Err(DriverError::new(format!("scope must be code, memory or calldata, not {}", crate::cheatcodes::util::str_repr(scope)))),
        };
        let (positions, total) = find_all(&data, &needle);
        let hits: Vec<Json> = positions.iter().take(limit).map(|offset| Json::obj([("offset", Json::from(*offset))])).collect();
        let shown = hits.len();
        Ok(Json::obj([
            ("scope", Json::from(scope)),
            ("pattern", Json::from(cleaned)),
            ("scanned", Json::from(data.len())),
            ("total", Json::from(total)),
            ("hits", Json::Arr(hits)),
            ("truncated", Json::Bool(total > shown)),
        ]))
    }

    /// What the last navigation changed.
    pub fn diff_since_last_stop(&mut self) -> DriverResult {
        let snap = self.require_snapshot()?;
        let Some(prev) = self.prev_snapshot.clone() else {
            return Ok(Json::obj([("available", Json::Bool(false)), ("reason", Json::from("no previous stop recorded in this session"))]));
        };
        let mut out = Json::obj([("available", Json::Bool(true))]);
        out.set("stack", stack_delta(Some(&prev), &snap));
        out.set("gas_used", Json::from(prev.gas_remaining as i128 - snap.gas_remaining as i128));
        out.set("pc", Json::obj([("from", Json::from(prev.pc)), ("to", Json::from(snap.pc))]));
        out.set("depth", Json::obj([("from", Json::from(prev.depth)), ("to", Json::from(snap.depth))]));
        out.set("memory_size", Json::obj([("from", Json::from(prev.memory_size)), ("to", Json::from(snap.memory_size))]));
        let (old, new) = (&prev.memory, &snap.memory);
        let shared = old.len().min(new.len());
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut run_start = None;
        for index in 0..shared {
            let changed = old[index] != new[index];
            match (changed, run_start) {
                (true, None) => run_start = Some(index),
                (false, Some(start)) => {
                    ranges.push((start, index));
                    run_start = None;
                    if ranges.len() >= 16 {
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(start) = run_start {
            if ranges.len() < 16 {
                ranges.push((start, shared));
            }
        }
        out.set(
            "memory_changed",
            Json::Arr(
                ranges
                    .into_iter()
                    .map(|(start, end)| {
                        Json::obj([
                            ("offset", Json::from(start)),
                            ("length", Json::from(end - start)),
                            ("new_hex", Json::from(format!("0x{}", hex_lower(&new[start..end.min(start + 32)])))),
                        ])
                    })
                    .collect(),
            ),
        );
        out.set("memory_note", Json::from(format!("compared the first {shared} bytes captured at each stop (snapshots carry a bounded memory window)")));
        Ok(out)
    }
}

/// `_stack_delta`: what was pushed or popped between two stops at the same depth.
fn stack_delta(prev: Option<&SnapshotView>, snap: &SnapshotView) -> Json {
    let Some(prev) = prev.filter(|prev| prev.depth == snap.depth) else {
        return Json::obj([("available", Json::Bool(false))]);
    };
    let (old_sp, new_sp) = (prev.stack.len(), snap.stack.len());
    let mut delta = Json::obj([("available", Json::Bool(true)), ("from", Json::from(old_sp)), ("to", Json::from(new_sp))]);
    // Python slices the snapshot's stack, which is top first, so `pushed` names the
    // entries past the old depth counted from the top. The port keeps that reading.
    let entries = |values: &[U256], from: usize| -> Json {
        Json::Arr(values[from..].iter().rev().enumerate().map(|(index, value)| Json::obj([("index", Json::from(index)), ("hex", Json::from(hex_word(*value)))])).collect())
    };
    if new_sp > old_sp {
        delta.set("pushed", entries(&snap.stack, old_sp));
    } else if new_sp < old_sp {
        delta.set("popped", entries(&prev.stack, new_sp));
    }
    delta
}

/// `Provenance.structlog`'s dict in Python's key order (`serde_json` sorts keys).
fn structlog_json(window: &serde_json::Value) -> Json {
    let rows = window["structLogs"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    Json::obj(["pc", "op", "gas", "gasCost", "depth", "stack", "memSize", "step"].map(|key| (key, Json::from(&row[key]))))
                })
                .collect()
        })
        .unwrap_or_default();
    Json::obj([
        ("structLogs", Json::Arr(rows)),
        ("total", Json::from(&window["total"])),
        ("offset", Json::from(&window["offset"])),
        ("truncated", Json::from(&window["truncated"])),
    ])
}

/// `why_stack`'s dict in Python's key order (`Origin.as_dict`, then the counters).
fn why_json(result: &crate::session::provenance::WhyResult) -> Json {
    use crate::session::provenance::{Origin, WhyResult};
    let origin = |origin: &Origin| match origin {
        Origin::Unknown { detail } => Json::obj([("kind", Json::from("unknown")), ("detail", Json::from(detail.clone()))]),
        Origin::Known { kind, detail, value, via } => Json::obj([
            ("kind", Json::from(kind.clone())),
            ("detail", Json::from(detail.clone())),
            ("value", Json::from(value.clone())),
            ("via", Json::Arr(via.iter().map(|(pc, op)| Json::obj([("pc", Json::from(*pc)), ("op", Json::from(op.clone()))])).collect())),
        ]),
    };
    match result {
        WhyResult::Error(error) => Json::obj([("error", Json::from(error.clone()))]),
        WhyResult::Unknown(detail) => Json::obj([("origins", Json::Arr(vec![origin(&Origin::Unknown { detail: detail.clone() })]))]),
        WhyResult::Origins { origins, records_examined, truncated } => Json::obj([
            ("origins", Json::Arr(origins.iter().map(origin).collect())),
            ("records_examined", Json::from(*records_examined)),
            ("truncated", Json::Bool(*truncated)),
        ]),
    }
}

/// `bytes.find` walked from each hit plus one (overlapping), and `bytes.count`
/// (non-overlapping), as `find_bytes` reports them.
fn find_all(data: &[u8], needle: &[u8]) -> (Vec<usize>, usize) {
    let positions: Vec<usize> = data.windows(needle.len()).enumerate().filter(|(_, window)| *window == needle).map(|(index, _)| index).collect();
    let mut total = 0;
    let mut next = 0;
    for &position in &positions {
        if position >= next {
            total += 1;
            next = position + needle.len();
        }
    }
    (positions, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foundry_build_identity_tracks_source_settings_and_targets() {
        let mut project = Project::new(Default::default(), Default::default(), Default::default(), "0.8.28".into());
        let key = "Fixture.sol".to_owned();
        project.sources.insert(key.clone(), crate::artifact::SourceFile {
            key: key.clone(), abs_path: key.clone(), text: "contract Fixture {}".into(), file_id: 0,
        });
        let targets = [TestTarget { contract: "Fixture".into(), function: "testOne".into(), has_setup: false }];
        let original = foundry_build_identity(&project, &targets, Some("cancun")).unwrap();
        assert_eq!(original, foundry_build_identity(&project.clone(), &targets, Some("cancun")).unwrap());
        assert_ne!(original, foundry_build_identity(&project, &targets, Some("shanghai")).unwrap());
        assert_ne!(original, foundry_build_identity(&project, &[], Some("cancun")).unwrap());
        project.sources.get_mut(&key).unwrap().text.push('\n');
        assert_ne!(original, foundry_build_identity(&project, &targets, Some("cancun")).unwrap());
    }

    #[test]
    #[ignore = "requires a locally installed solc 0.8.28"]
    fn foundry_start_checks_compiled_identity_before_wiring() {
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("chasm-identity-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let project = Scratch(path);
        let config = project.0.join("foundry.toml");
        std::fs::write(config, "[profile.default]\nsolc = \"0.8.28\"\nevm_version = \"cancun\"\n").unwrap();
        let dir = project.0.join("test");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("Fixture.t.sol");
        let source = "pragma solidity 0.8.28;\ncontract Fixture {\nuint value;\nfunction setUp() public { value = 7; }\nfunction testInert() public { require(value == 7); value += 1; }\n}\n";
        std::fs::write(&file, source).unwrap();
        let options = StartOptions {
            safe_foundry: true, pause_at_entry: true, match_function: Some("testInert".into()),
            breakpoints: vec!["*0x0".into()], ..Default::default()
        };
        let mut first = DebugDriver::new();
        let (_, identity) = first.start_foundry(file.to_str().unwrap(), &options, Some(None)).unwrap();
        first.stop();
        let mut changed = DebugDriver::new();
        std::fs::write(&file, source.replace("value += 1", "value += 2")).unwrap();
        let error = changed.start_foundry(file.to_str().unwrap(), &options, Some(identity.as_deref())).unwrap_err();
        assert!(error.message.contains("refused before deploy or setUp"));
        assert!(!changed.has_active_session());
    }

    /// Pinned from Python: `b"aaaa".count(b"aa") == 2`, while `find` hits 0, 1 and 2.
    #[test]
    fn find_walks_overlaps_and_count_does_not() {
        assert_eq!(find_all(b"aaaa", b"aa"), (vec![0, 1, 2], 2));
        assert_eq!(find_all(b"abab", b"ab"), (vec![0, 2], 2));
        assert_eq!(find_all(b"ab", b"abc"), (vec![], 0));
    }
}

/// `export_capture`'s `merge`: the baseline witness overlaid with what this session read.
fn merge(base: &Json, extra: &Json) -> Json {
    let mut combined = base.clone();
    if let Json::Obj(entries) = extra {
        for (key, value) in entries {
            let merged = match (combined.get(key), value) {
                (Some(previous @ Json::Obj(_)), Json::Obj(_)) => merge(previous, value),
                _ => value.clone(),
            };
            combined.set(key, merged);
        }
    }
    combined
}
