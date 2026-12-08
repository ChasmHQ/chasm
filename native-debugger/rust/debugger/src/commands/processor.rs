//! The gdb-compatible command layer.
//!
//! Ported from `src/chasm_debugger/commands/processor.py`. Design rule: if gdb has a verb
//! for it, we use gdb's verb and gdb's abbreviation. New verbs exist only for things gdb
//! has no concept of (`info storage`, `info gas`, `info logs`).
//!
//! `CommandProcessor` holds the session, the selected frame and the value history; the
//! verbs live in the group modules and are called with the processor passed in.
//!
//! Four capabilities the Python processor imports directly are seams here, because the
//! crates that own them are ported separately:
//!
//!   [`ExpressionEvaluator`]  `p`, `call`, `ptype`, `display`, `set var`, conditions
//!   [`CheatExecutor`]        `vm.<name>(...)`
//!   [`AssemblyRunner`]       inline Yul at the prompt
//!   [`RestartFactory`]       `reset` and `run`
//!
//! Output is Rich markup so both frontends render it identically.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use revm::primitives::U256;

use crate::artifact::Project;
use crate::decode::StorageDecoder;
use crate::mapping::LineIndex;
use crate::session::evm::{LiveSession, SessionEvent, SnapshotView};
use crate::session::policy::StepMode;

use super::parsing;
use super::render;
use super::result::{CmdError, CmdResult, CommandResult};

/// One value the evaluator produced, mirroring Python's `EvalResult`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalValue {
    None,
    Bool(bool),
    /// A signed value that fits `i128`.
    Int(i128),
    Word(U256),
    /// A negative int whose magnitude does not fit `i128`.
    Negative(U256),
    Bytes(Vec<u8>),
    Text(String),
    List(Vec<EvalValue>),
}

/// Python's `EvalResult`: expression, declared type, ABI type, value, display, raw bytes,
/// gas, timing, and the two flags the verbs branch on.
#[derive(Clone, Debug)]
pub struct EvalOutcome {
    pub expression: String,
    /// As declared, e.g. "string memory".
    pub type_name: String,
    /// As ABI-decoded, e.g. "string".
    pub abi_type: String,
    pub value: EvalValue,
    pub display: String,
    pub raw: Vec<u8>,
    pub gas_used: u64,
    pub compile_ms: f64,
    pub kept: bool,
    pub void: bool,
}

impl EvalValue {
    /// Python's `str(element)` inside a list.
    fn plain_text(&self) -> String {
        match self {
            EvalValue::None => "None".to_string(),
            EvalValue::Bool(value) => (if *value { "True" } else { "False" }).to_string(),
            EvalValue::Int(value) => value.to_string(),
            EvalValue::Word(value) => value.to_string(),
            EvalValue::Negative(magnitude) => format!("-{magnitude}"),
            EvalValue::Bytes(bytes) => crate::decode::python_bytes_repr(bytes),
            EvalValue::Text(text) => format!("'{text}'"),
            EvalValue::List(items) => format!("[{}]", items.iter().map(EvalValue::plain_text).collect::<Vec<_>>().join(", ")),
        }
    }
}

impl EvalOutcome {
    pub fn new(expression: impl Into<String>, type_name: impl Into<String>, abi_type: impl Into<String>, value: EvalValue, display: impl Into<String>) -> Self {
        Self {
            expression: expression.into(),
            type_name: type_name.into(),
            abi_type: abi_type.into(),
            value,
            display: display.into(),
            raw: Vec::new(),
            gas_used: 0,
            compile_ms: 0.0,
            kept: false,
            void: false,
        }
    }

    /// The value's Solidity text, for `$N` substitution.
    pub fn literal(&self) -> String {
        if self.abi_type == "address" {
            return format!("address({})", self.value_text());
        }
        match &self.value {
            EvalValue::Bool(value) => (if *value { "true" } else { "false" }).to_string(),
            EvalValue::Bytes(bytes) => format!("bytes32(0x{})", crate::artifact::hex_lower(bytes)),
            EvalValue::Int(value) => value.to_string(),
            EvalValue::Word(value) => value.to_string(),
            EvalValue::Negative(magnitude) => format!("-{magnitude}"),
            EvalValue::Text(text) => text.clone(),
            EvalValue::None => "None".to_string(),
            EvalValue::List(items) => format!("[{}]", items.iter().map(EvalValue::plain_text).collect::<Vec<_>>().join(", ")),
        }
    }

    fn value_text(&self) -> String {
        match &self.value {
            EvalValue::None => "None".to_string(),
            EvalValue::Bool(value) => (if *value { "True" } else { "False" }).to_string(),
            EvalValue::Int(value) => value.to_string(),
            EvalValue::Word(value) => value.to_string(),
            EvalValue::Negative(magnitude) => format!("-{magnitude}"),
            EvalValue::Bytes(bytes) => crate::decode::python_bytes_repr(bytes),
            EvalValue::Text(text) => text.clone(),
            EvalValue::List(items) => format!("[{}]", items.iter().map(EvalValue::plain_text).collect::<Vec<_>>().join(", ")),
        }
    }
}

/// Solidity expression evaluation at a breakpoint. Ported from `evaluate.Evaluator`.
pub trait ExpressionEvaluator: Send {
    fn evaluate(&mut self, session: &mut LiveSession, expression: &str, keep: bool, frame: Option<usize>, internal: Option<usize>) -> Result<EvalOutcome, String>;

    /// Backs `ptype`. Python's `Evaluator.type_of` falls out of the same inference, so
    /// the default reads it off a throwaway evaluation.
    fn type_of(&mut self, session: &mut LiveSession, expression: &str, frame: Option<usize>, internal: Option<usize>) -> Result<String, String> {
        self.evaluate(session, expression, false, frame, internal).map(|outcome| outcome.type_name)
    }
}

/// The real evaluator, wired to the session's paused engine.
///
/// Python's frontends install `Evaluator` through `session.set_eval_hook`; this adapter is
/// that wiring expressed as the trait the verbs call, so the TUI can switch it on with
/// `CommandProcessor::with_evaluator(Box::new(LiveEvaluator::new(session.project())))`.
pub struct LiveEvaluator {
    pub evaluator: crate::evaluate::evaluator::Evaluator,
}

impl LiveEvaluator {
    pub fn new(project: &Project) -> Self {
        Self { evaluator: crate::evaluate::evaluator::Evaluator::new(project.clone()) }
    }
}

impl ExpressionEvaluator for LiveEvaluator {
    fn evaluate(&mut self, session: &mut LiveSession, expression: &str, keep: bool, frame: Option<usize>, internal: Option<usize>) -> Result<EvalOutcome, String> {
        let result = crate::evaluate::host::evaluate_in_session(session, &mut self.evaluator, expression, keep, frame, internal)?;
        Ok(EvalOutcome {
            expression: result.expression,
            type_name: result.type_name,
            abi_type: result.abi_type,
            value: convert_eval_value(result.value),
            display: result.display,
            raw: result.raw,
            gas_used: result.gas_used,
            compile_ms: result.compile_ms,
            kept: result.kept,
            void: result.void,
        })
    }
}

fn convert_eval_value(value: Option<crate::evaluate::EvalValue>) -> EvalValue {
    match value {
        None => EvalValue::None,
        Some(crate::evaluate::EvalValue::Bool(flag)) => EvalValue::Bool(flag),
        Some(crate::evaluate::EvalValue::Text(text)) => EvalValue::Text(text),
        Some(crate::evaluate::EvalValue::Bytes(bytes)) => EvalValue::Bytes(bytes),
        Some(crate::evaluate::EvalValue::Int(number)) => EvalValue::Int(number),
        Some(crate::evaluate::EvalValue::Word(word)) => EvalValue::Word(word),
        Some(crate::evaluate::EvalValue::Negative(word)) => EvalValue::Negative(word),
        Some(crate::evaluate::EvalValue::List(items)) => {
            EvalValue::List(items.into_iter().map(|item| convert_eval_value(Some(item))).collect())
        }
    }
}

/// One argument on its way into a cheat call, mirroring Python's `CheatArg` split.
#[derive(Clone, Debug)]
pub enum CheatArgumentKind {
    /// The text read as a prompt literal.
    Literal,
    /// Solidity evaluated against the paused frame.
    Evaluated(EvalOutcome),
    /// Solidity solc rejected; the raw text still reaches a `string` parameter.
    Fallback { note: String },
}

#[derive(Clone, Debug)]
pub struct CheatArgument {
    pub text: String,
    pub kind: CheatArgumentKind,
}

/// The Foundry cheatcode engine behind `vm.<name>(...)`.
pub trait CheatExecutor: Send {
    /// Reset executor-local state before use in a new Foundry test.
    fn reset_for_test(&mut self) -> Result<(), String> {
        Err("cheat executor cannot be reset for a fresh test".to_string())
    }
    /// Python's `is_cheat_literal`.
    fn is_literal(&self, text: &str) -> bool;
    /// Python's `encode_cheat_call`: parse the literals, pick the overload, encode.
    fn encode_call(&mut self, name: &str, args: &[CheatArgument]) -> Result<Vec<u8>, String>;
    /// Python's `format_cheat_result`.
    fn format_result(&mut self, name: &str, output: &[u8]) -> String;
    /// Python's `session.inspect("cheat")`: run it against the paused state.
    fn apply(&mut self, session: &mut LiveSession, calldata: &[u8]) -> Result<Vec<u8>, String>;
}

/// One executed Yul statement, as `assembly.run` reports it.
#[derive(Clone, Debug)]
pub struct AsmRow {
    pub text: String,
    pub value: Option<U256>,
    pub gas: u64,
}

/// Inline assembly at the prompt.
pub trait AssemblyRunner: Send {
    /// Python's `has_builtin_head`.
    fn has_builtin_head(&self, line: &str) -> bool;
    /// Python's `lexes`.
    fn lexes(&self, source: &str) -> bool;
    /// Python's `assembly.run`: execute `;`-separated statements on the live frame.
    fn run(&mut self, session: &mut LiveSession, source: &str) -> Result<Vec<AsmRow>, String>;
}

/// `reset` / `run`: re-run the target script, with or without new arguments.
pub trait RestartFactory: Send {
    fn restart(&mut self, session: &mut LiveSession, argv: Option<Vec<String>>) -> Result<SessionEvent, String>;
}

/// The system clipboard, as `misc.cmd_copy` calls it.
pub trait Clipboard: Send {
    /// Put `text` on the clipboard and return the tool used, or the failure text.
    fn copy(&mut self, text: &str) -> Result<String, String>;
}

/// The resume outcome travelling on `CommandResult.event`.
///
/// `Finished` is Python's script-level event (`ok`, `error`, `traceback`), not the EVM
/// outcome: the engine's `Finished` record stays on the session (`session.finished`), as
/// `transact` returns it in the reference. Runner failure is reported separately from a
/// successfully handled transaction that itself failed.
#[derive(Clone, Debug)]
pub enum CommandEventRecord {
    Paused(Box<SnapshotView>),
    Finished { ok: bool, error: Option<String> },
}

type Handler = fn(&mut CommandProcessor, &[String], &str) -> CmdResult;

fn verb_table() -> &'static Vec<(&'static str, Handler)> {
    static TABLE: OnceLock<Vec<(&'static str, Handler)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: Vec<(&'static str, Handler)> = Vec::new();
        for group in [
            super::execution::VERBS,
            super::breaking::VERBS,
            super::inspecting::VERBS,
            super::info::VERBS,
            super::symbols::VERBS,
            super::mutation::VERBS,
            super::misc::VERBS,
        ] {
            for (verb, handler) in group {
                table.push((verb, *handler));
            }
        }
        table
    })
}

fn handler_for(verb: &str) -> Option<Handler> {
    verb_table().iter().find(|(name, _)| *name == verb).map(|(_, handler)| *handler)
}

/// Every verb name, in registration order, for `did_you_mean`.
pub fn verb_names() -> Vec<&'static str> {
    verb_table().iter().map(|(name, _)| *name).collect()
}

/// Python's `build_line_indexes`, for the PcMap lookups a verb builds itself.
pub fn build_line_indexes(project: &Project) -> HashMap<i64, LineIndex> {
    project.sources.values().filter(|source| source.file_id >= 0).map(|source| (source.file_id, LineIndex::new(&source.text))).collect()
}

/// Parses and runs one command line against a live session.
pub struct CommandProcessor {
    pub session: LiveSession,
    pub evaluator: Option<Box<dyn ExpressionEvaluator>>,
    cheats: Option<Box<dyn CheatExecutor>>,
    cheat_test_generation: u64,
    cheat_session_identity: Option<Arc<()>>,
    pub assembly: Option<Box<dyn AssemblyRunner>>,
    pub restart: Option<Box<dyn RestartFactory>>,
    pub clipboard: Option<Box<dyn Clipboard>>,
    pub history: Vec<EvalOutcome>,
    pub displays: Vec<(u64, String)>,
    pub display_counter: u64,
    /// Indexes the backtrace as the user sees it; `selected_frame` is the EVM frame it
    /// lives in, which inspect commands target. Not the same number: several Solidity
    /// frames share one EVM frame.
    pub selected_row: usize,
    pub selected_frame: Option<usize>,
    /// Which internal (Solidity) frame inside that EVM frame is selected.
    pub selected_internal: Option<usize>,
    pub last_list_line: usize,
    decoders: HashMap<String, StorageDecoder>,
    /// What a bare `copy` picks up: the most recent command that produced output.
    pub last_output: Vec<String>,
    /// How many console.log lines have already been shown.
    console_seen: usize,
    /// The stop before the command currently running, for the sp `old->new` field.
    pub prev_snap: Option<SnapshotView>,
    /// `x` continuation state: the last format used, and the address just past the last
    /// examination.
    pub last_x_spec: Option<String>,
    pub last_x_next: usize,
}

impl CommandProcessor {
    pub fn new(session: LiveSession) -> Self {
        Self {
            session,
            evaluator: None,
            cheats: None,
            cheat_test_generation: 0,
            cheat_session_identity: None,
            assembly: None,
            restart: None,
            clipboard: None,
            history: Vec::new(),
            displays: Vec::new(),
            display_counter: 0,
            selected_row: 0,
            selected_frame: None,
            selected_internal: None,
            last_list_line: 0,
            decoders: HashMap::new(),
            last_output: Vec::new(),
            console_seen: 0,
            prev_snap: None,
            last_x_spec: None,
            last_x_next: 0,
        }
    }

    /// Replace or remove the cheat executor. Migrate direct `cheats` assignments to this method.
    /// A replacement resets before first use in a nonzero test generation; generation 0 retains legacy behavior.
    pub fn set_cheats(&mut self, cheats: Option<Box<dyn CheatExecutor>>) {
        self.cheats = cheats;
        self.cheat_test_generation = 0;
        self.cheat_session_identity = None;
    }

    // ==================================================================
    // dispatch
    // ==================================================================

    /// Run one prompt line. Never panics: a failure comes back as `result.error`.
    pub fn execute(&mut self, line: &str) -> CommandResult {
        let line = parsing::python_strip(line);
        if line.is_empty() {
            return CommandResult::new();
        }
        self.prev_snap = self.session.last_snapshot.clone();
        let result = match self.dispatch(line) {
            Ok(result) => result,
            Err(error) => error.into_result(),
        };
        if result.mutated {
            // The snapshot was copied at the pause, so a write is invisible until it is
            // re-read. Do that here, once, for every mutating command.
            self.session.mark_diverged();
            let _ = self.session.refresh_snapshot();
        }
        result
    }

    fn dispatch(&mut self, line: &str) -> CmdResult {
        if line.starts_with("vm.") && line.contains('(') && line.ends_with(')') {
            let result = self.cmd_cheat(line)?;
            return Ok(self.remember(result));
        }
        // Inline assembly: substitute first so `$storage[1]` is a number before the line
        // is judged as Yul; a line that still won't lex is Solidity that merely starts
        // with a builtin's name, and falls through to the verb table.
        let builtin_head = self.assembly.as_ref().is_some_and(|assembly| assembly.has_builtin_head(line));
        if builtin_head {
            let substituted = self.substitute(line)?;
            let lexes = self.assembly.as_ref().is_some_and(|assembly| assembly.lexes(&substituted));
            if lexes {
                let result = self.assemble(&substituted)?;
                return Ok(self.remember(result));
            }
        }
        let (verb_raw, rest_raw) = parsing::split_verb(line);
        let (verb, rest) = if verb_raw.contains('/') && !verb_raw.starts_with('/') {
            match verb_raw.split_once('/') {
                Some((head, spec)) => (head.to_string(), format!("/{spec} {rest_raw}").trim().to_string()),
                None => (verb_raw.to_string(), rest_raw.to_string()),
            }
        } else {
            (verb_raw.to_string(), rest_raw.to_string())
        };
        let Some(handler) = handler_for(&verb) else {
            let result = self.not_a_command(line, &verb)?;
            return Ok(self.remember(result));
        };
        let args = if rest.is_empty() {
            Vec::new()
        } else {
            parsing::shlex_split(&rest).unwrap_or_else(|_| rest.split_whitespace().map(str::to_string).collect())
        };
        let result = handler(self, &args, &rest)?;
        // `copy` is excluded from the "last output" memo, or a bare `copy` would re-copy
        // its own "copied N characters" message.
        if std::ptr::fn_addr_eq(handler, super::misc::cmd_copy as Handler) {
            return Ok(result);
        }
        Ok(self.remember(result))
    }

    fn remember(&mut self, result: CommandResult) -> CommandResult {
        if !result.lines.is_empty() {
            self.last_output = result.lines.clone();
        }
        result
    }

    /// gdb prints an expression's value when the verb is not a command; so do we.
    fn not_a_command(&mut self, line: &str, verb: &str) -> CmdResult {
        match super::inspecting::cmd_print(self, &[], line) {
            Ok(result) => Ok(result),
            Err(error @ (CmdError::Session(_) | CmdError::Eval(_))) => {
                if !parsing::looks_like_a_command(line) {
                    if parsing::call_shaped(line) && error.message().contains("Undeclared identifier") {
                        return Err(CmdError::Session(format!(
                            "{}; if you meant inline assembly, `help assembly` lists the Yul builtins",
                            error.message()
                        )));
                    }
                    return Err(error);
                }
                let suggestion = parsing::did_you_mean(verb, &verb_names());
                Ok(CommandResult {
                    error: Some(format!(
                        "undefined command: \"{}\".{} Try `help` for the command list, or `p <expr>` to evaluate Solidity.",
                        render::escape(verb),
                        suggestion
                    )),
                    ..CommandResult::new()
                })
            }
            Err(other) => Err(other),
        }
    }

    // ==================================================================
    // cheatcodes and assembly
    // ==================================================================

    /// Apply a Foundry cheatcode entered live: `vm.warp(12345)`, `vm.deal(a, 1 ether)`.
    pub fn cmd_cheat(&mut self, line: &str) -> CmdResult {
        let Some(body) = line.strip_prefix("vm.") else {
            return Ok(CommandResult { error: Some("usage: vm.<name>(arg, ...)".to_string()), ..CommandResult::new() });
        };
        let mut name_end = 0;
        for (index, ch) in body.char_indices() {
            if ch.is_alphanumeric() || ch == '_' {
                name_end = index + ch.len_utf8();
            } else {
                break;
            }
        }
        let name = &body[..name_end];
        let after = body[name_end..].trim_start();
        let Some(argstr) = after.strip_prefix('(') else {
            return Ok(CommandResult { error: Some("usage: vm.<name>(arg, ...)".to_string()), ..CommandResult::new() });
        };
        let Some(argstr) = argstr.strip_suffix(')') else {
            return Ok(CommandResult { error: Some("usage: vm.<name>(arg, ...)".to_string()), ..CommandResult::new() });
        };
        if name.is_empty() {
            return Ok(CommandResult { error: Some("usage: vm.<name>(arg, ...)".to_string()), ..CommandResult::new() });
        }
        if self.cheats.is_none() {
            return Ok(CommandResult { error: Some("cheatcodes are not available".to_string()), ..CommandResult::new() });
        }
        let generation = self.session.test_generation();
        let different_session = self.cheat_session_identity.as_ref()
            .is_some_and(|identity| !Arc::ptr_eq(identity, self.session.identity()));
        if self.cheat_test_generation != generation || different_session {
            if let Err(error) = self.cheats.as_mut().unwrap().reset_for_test() {
                return Ok(CommandResult { error: Some(error), ..CommandResult::new() });
            }
            self.cheat_test_generation = generation;
        }
        self.cheat_session_identity = Some(Arc::clone(self.session.identity()));
        let argstr = parsing::python_strip(argstr);
        let arg_texts = if argstr.is_empty() { Vec::new() } else { parsing::split_top_level(argstr) };
        let args: Vec<CheatArgument> = arg_texts.iter().map(|text| self.cheat_arg(text)).collect();
        let name = name.to_string();
        let calldata = match self.cheats.as_mut().unwrap().encode_call(&name, &args) {
            Ok(calldata) => calldata,
            Err(error) => return Ok(CommandResult { error: Some(error), ..CommandResult::new() }),
        };
        let output = match self.cheats.as_mut().unwrap().apply(&mut self.session, &calldata) {
            Ok(output) => output,
            Err(error) => return Ok(CommandResult { error: Some(error), ..CommandResult::new() }),
        };
        let formatted = self.cheats.as_mut().unwrap().format_result(&name, &output);
        let mut result = CommandResult { mutated: true, ..CommandResult::new() };
        result.add(format!("vm.{name} -> {formatted}"));
        Ok(result)
    }

    fn cheat_arg(&mut self, text: &str) -> CheatArgument {
        let text = parsing::python_strip(text);
        let literal = self.cheats.as_ref().is_some_and(|cheats| cheats.is_literal(text));
        if literal {
            return CheatArgument { text: text.to_string(), kind: CheatArgumentKind::Literal };
        }
        match self.evaluate(text, false) {
            Ok(outcome) => CheatArgument { text: text.to_string(), kind: CheatArgumentKind::Evaluated(outcome) },
            Err(error) => CheatArgument { text: text.to_string(), kind: CheatArgumentKind::Fallback { note: parsing::first_line(&error.text()) } },
        }
    }

    /// Execute `;`-separated Yul statements on the live frame and report each one.
    pub fn assemble(&mut self, source: &str) -> CmdResult {
        let Some(assembly) = self.assembly.as_mut() else {
            return Err(CmdError::Session("no assembler installed".to_string()));
        };
        let rows = assembly.run(&mut self.session, source).map_err(CmdError::Asm)?;
        let mut result = CommandResult { mutated: true, ..CommandResult::new() };
        for row in rows {
            let cost = format!("  [dim](gas {})[/dim]", super::values::grouped(row.gas));
            let text = render::escape(&row.text);
            let Some(value) = row.value else {
                result.add(format!("[yellow]{text}[/yellow] -> [green]ok[/green]{cost}"));
                continue;
            };
            // Results join the value history, so `mload(0x40)` can be reused as `$1`.
            let mut outcome = EvalOutcome::new(row.text.clone(), "uint256", "uint256", EvalValue::Word(value), render::word(value));
            outcome.gas_used = row.gas;
            self.history.push(outcome);
            result.add(format!("[yellow]{text}[/yellow] -> [bold]${}[/bold] = {}{cost}", self.history.len(), render::word(value)));
        }
        Ok(result)
    }

    /// Append any console.log output produced since the last resume.
    fn emit_console(&mut self, result: &mut CommandResult) {
        let lines = &self.session.console_lines;
        let start = self.console_seen.min(lines.len());
        for line in &lines[start..] {
            result.add(format!("[dim][console][/dim] {}", render::escape(line)));
        }
        self.console_seen = lines.len();
    }

    // ==================================================================
    // helpers
    // ==================================================================

    pub fn snapshot(&self) -> Option<&SnapshotView> {
        self.session.last_snapshot.as_ref()
    }

    /// Python's `session.finished`: the run the debugger was driving is over.
    ///
    /// The Rust session keeps the engine's latest `Finished` even while a later
    /// transaction is paused, so the pause state is what distinguishes "the run ended"
    /// from "a previous transaction ended"; Python's runner flag says exactly that.
    pub fn run_finished(&self) -> bool {
        self.session.finished.is_some() && !self.session.is_paused()
    }

    pub fn require_stop(&self) -> Result<SnapshotView, CmdError> {
        match self.snapshot() {
            Some(snapshot) if !self.run_finished() => Ok(snapshot.clone()),
            _ => Err(CmdError::Session("the program is not running".to_string())),
        }
    }

    pub fn decoder(&mut self, contract: Option<&str>) -> Option<StorageDecoder> {
        let contract = contract.filter(|contract| !contract.is_empty())?;
        if let Some(cached) = self.decoders.get(contract) {
            return Some(cached.clone());
        }
        let layout = self.session.project().artifact(contract).map(|artifact| artifact.storage_layout.clone());
        let decoder = StorageDecoder::new(layout.as_ref());
        self.decoders.insert(contract.to_string(), decoder.clone());
        Some(decoder)
    }

    pub fn source_lines(&self, source_key: Option<&str>) -> Vec<String> {
        let Some(key) = source_key.filter(|key| !key.is_empty()) else { return Vec::new() };
        match self.session.project().sources.get(key) {
            Some(source) => source.text.split('\n').map(str::to_string).collect(),
            None => Vec::new(),
        }
    }

    pub fn resume(&mut self, mode: StepMode, count: i64, target_pc: Option<usize>) -> CmdResult {
        if self.run_finished() {
            return Err(CmdError::Session("the program has finished".to_string()));
        }
        self.selected_frame = None;
        self.selected_row = 0;
        let event = self.session.run(mode, count.max(1), target_pc).map_err(CmdError::Session)?;
        Ok(self.render_event(event))
    }

    /// The standard rendering of a resume's outcome, shared by resume/reset/run.
    pub fn render_event(&mut self, event: SessionEvent) -> CommandResult {
        let record = match &event {
            SessionEvent::Paused(view) => CommandEventRecord::Paused(view.clone()),
            SessionEvent::Finished(_) => CommandEventRecord::Finished {
                ok: self.session.exit_error.is_none(),
                error: self.session.exit_error.clone(),
            },
        };
        let mut result = CommandResult { resumed: true, event: Some(Box::new(record)), ..CommandResult::new() };
        self.emit_console(&mut result);
        match event {
            SessionEvent::Finished(finished) => {
                if let Some(error) = &self.session.exit_error {
                    result.add(format!("[red]program failed:[/red] {}", render::escape(error)));
                } else if finished.success {
                    result.add("[green]program finished[/green]");
                } else {
                    result.add("[yellow]program finished; transaction failed[/yellow]");
                }
            }
            SessionEvent::Paused(view) => {
                for line in self.describe_stop(&view) {
                    result.add(line);
                }
                for line in self.render_displays() {
                    result.add(line);
                }
            }
        }
        result
    }

    // -- stop rendering -----------------------------------------------------

    /// The two-or-three lines gdb prints when it stops.
    pub fn describe_stop(&self, snap: &SnapshotView) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        match snap.stop_reason.as_str() {
            "breakpoint" if !snap.hit_breakpoints.is_empty() => {
                let numbers = snap.hit_breakpoints.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
                out.push(format!("[bold red]Breakpoint {numbers}[/bold red], {}", self.where_(snap)));
            }
            "watchpoint" => {
                let numbers = if snap.hit_breakpoints.is_empty() {
                    "?".to_string()
                } else {
                    snap.hit_breakpoints.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
                };
                let detail = if snap.annotation.is_empty() { String::new() } else { format!(" {}", render::escape(&snap.annotation)) };
                out.push(format!("[bold yellow]Watchpoint {numbers}[/bold yellow]{detail}"));
                out.push(format!("  {}", self.where_(snap)));
            }
            "error" => {
                out.push(format!("[bold red]Stopped on error:[/bold red] {}", snap.annotation));
                out.push(format!("  {}", self.where_(snap)));
            }
            _ => out.push(self.where_(snap)),
        }
        if snap.has_source() {
            let lines = self.source_lines(snap.source_key.as_deref());
            if snap.line > 0 && snap.line <= lines.len() {
                out.push(format!("[dim]{:>4}[/dim]  {}", snap.line, render::escape(&lines[snap.line - 1])));
            }
        }
        out.push(self.machine_line(snap));
        out
    }

    /// The one-line machine echo every stop ends with, gdb's `0xADDR in ...`.
    fn machine_line(&self, snap: &SnapshotView) -> String {
        let sp = snap.stack.len();
        let sp_field = match &self.prev_snap {
            Some(previous) if previous.depth == snap.depth && previous.stack.len() != sp => format!("{}->{sp}", previous.stack.len()),
            _ => sp.to_string(),
        };
        let nosrc = if snap.has_source() { "" } else { "  (no source)" };
        format!(
            "[dim]pc 0x{:04x}  {:<7} sp {}  gas {}  step {}{nosrc}[/dim]",
            snap.pc, snap.mnemonic, sp_field, super::values::grouped(snap.gas_remaining), snap.step
        )
    }

    fn where_(&self, snap: &SnapshotView) -> String {
        let function = match &snap.function {
            Some(function) => function.signature(),
            None => snap.contract_name.clone().unwrap_or_else(|| "?".to_string()),
        };
        if snap.has_source() {
            format!(
                "[bold cyan]{function}[/bold cyan] at [green]{}:{}[/green]",
                snap.source_key.clone().unwrap_or_default(),
                snap.line
            )
        } else {
            format!("[bold cyan]{function}[/bold cyan] at [green]pc 0x{:04x}[/green]", snap.pc)
        }
    }

    pub fn render_displays(&mut self) -> Vec<String> {
        let displays = self.displays.clone();
        let mut out = Vec::new();
        for (number, expression) in displays {
            match self.evaluate(&expression, false) {
                Ok(result) => out.push(format!(
                    "[dim]{number}:[/dim] {} = [bold]{}[/bold]",
                    render::escape(&expression),
                    render::escape(&result.display)
                )),
                Err(error) => out.push(format!("[dim]{number}:[/dim] {} = [red]<{}>[/red]", render::escape(&expression), error.text())),
            }
        }
        out
    }

    // -- expression evaluation ---------------------------------------------

    /// Resolve gdb convenience variables into Solidity literals.
    pub fn substitute(&mut self, expression: &str) -> Result<String, CmdError> {
        let snap = self.require_stop()?;
        let matches = parsing::convenience_matches(expression);
        let mut out = String::with_capacity(expression.len());
        let mut last = 0;
        for found in matches {
            out.push_str(&expression[last..found.start]);
            let replacement = match found.kind {
                parsing::ConvenienceKind::Pc => snap.pc.to_string(),
                parsing::ConvenienceKind::Gas => snap.gas_remaining.to_string(),
                parsing::ConvenienceKind::GasUsed => snap.gas_used.to_string(),
                parsing::ConvenienceKind::Depth => snap.depth.to_string(),
                parsing::ConvenienceKind::Step => snap.step.to_string(),
                parsing::ConvenienceKind::Sp => snap.stack.len().to_string(),
                parsing::ConvenienceKind::Stack => {
                    let index: usize = found.stack.as_deref().and_then(|text| text.parse().ok()).unwrap_or(0);
                    if index >= snap.stack.len() {
                        return Err(CmdError::Eval(format!("stack has only {} items", snap.stack.len())));
                    }
                    snap.stack[index].to_string()
                }
                parsing::ConvenienceKind::Mem => {
                    let offset = found
                        .mem
                        .as_deref()
                        .and_then(parsing::unsigned_literal)
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or(usize::MAX);
                    let data = self.read_memory(offset, 32)?;
                    U256::from_be_slice(&data).to_string()
                }
                parsing::ConvenienceKind::Storage => {
                    let slot = found.storage.as_deref().and_then(parsing::unsigned_literal).unwrap_or(U256::ZERO);
                    self.read_storage(slot)?.to_string()
                }
                parsing::ConvenienceKind::History => {
                    let index: usize = found.history.as_deref().and_then(|text| text.parse().ok()).unwrap_or(0);
                    if index < 1 || index > self.history.len() {
                        return Err(CmdError::Eval(format!("no value history entry ${index}")));
                    }
                    self.history[index - 1].literal()
                }
            };
            out.push_str(&replacement);
            last = found.end;
        }
        out.push_str(&expression[last..]);
        Ok(out)
    }

    pub fn evaluate(&mut self, expression: &str, keep: bool) -> Result<EvalOutcome, CmdError> {
        let substituted = self.substitute(expression)?;
        let frame = self.selected_frame;
        let internal = self.selected_internal;
        let Some(evaluator) = self.evaluator.as_mut() else {
            return Err(CmdError::Session("no evaluator installed".to_string()));
        };
        evaluator.evaluate(&mut self.session, &substituted, keep, frame, internal).map_err(CmdError::Session)
    }

    pub fn type_of(&mut self, expression: &str) -> Result<String, CmdError> {
        let substituted = self.substitute(expression)?;
        let frame = self.selected_frame;
        let internal = self.selected_internal;
        let Some(evaluator) = self.evaluator.as_mut() else {
            return Err(CmdError::Session("no evaluator installed".to_string()));
        };
        evaluator.type_of(&mut self.session, &substituted, frame, internal).map_err(CmdError::Session)
    }

    pub fn read_locals(&self) -> Result<Vec<crate::session::evm::LocalRow>, CmdError> {
        self.session.locals(self.selected_internal, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn is_local(&self, name: &str) -> bool {
        self.read_locals().is_ok_and(|rows| rows.iter().any(|row| row.name == name))
    }

    pub fn parse_location(&self, spec: &str, snap: Option<&SnapshotView>) -> Result<(String, usize), CmdError> {
        if let Some((source_key, line_text)) = spec.rsplit_once(':') {
            return Ok((source_key.to_string(), strict_int(line_text)?));
        }
        if !spec.is_empty() && spec.chars().all(|character| character.is_ascii_digit()) {
            let key = snap
                .and_then(|snapshot| snapshot.source_key.clone())
                .or_else(|| self.session.project().sources.keys().next().cloned());
            if let Some(key) = key {
                return Ok((key, strict_int(spec)?));
            }
        }
        Err(CmdError::Session(format!("cannot parse location {}", parsing::python_repr(spec))))
    }

    // -- typed inspect wrappers -------------------------------------------

    pub fn inspect_frame_info(&self) -> Result<crate::session::evm::FrameInfo, CmdError> {
        self.session.frame_info(self.selected_frame).map_err(CmdError::Session)
    }

    pub fn inspect_disassembly(&mut self, before: usize, after: usize) -> Result<Vec<crate::session::evm::DisassemblyRow>, CmdError> {
        self.session.disassembly(before, after, None, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn read_memory(&self, offset: usize, size: usize) -> Result<Vec<u8>, CmdError> {
        self.session.read_memory(offset, size, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn read_code(&self, address: revm::primitives::Address) -> Result<Vec<u8>, CmdError> {
        self.session.read_code(address, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn logs(&self) -> Result<Vec<(revm::primitives::Address, Vec<U256>, Vec<u8>)>, CmdError> {
        self.session.logs(self.selected_frame).map_err(CmdError::Session)
    }

    pub fn read_storage(&self, slot: U256) -> Result<U256, CmdError> {
        self.session.read_storage_at(slot, None, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn is_warm(&self, slot: U256) -> Result<bool, CmdError> {
        self.session.is_warm(slot, None, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn find_needle(&mut self, needle: &str) -> Result<crate::session::evm::FindResult, CmdError> {
        self.session.find_needle(needle, None, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn write_storage(&mut self, slot: U256, value: U256) -> Result<U256, CmdError> {
        self.session.write_storage_at(slot, value, None, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn write_local(&mut self, name: &str, value: U256) -> Result<(String, String), CmdError> {
        self.session
            .write_local(name, value, self.selected_internal, self.selected_frame)
            .map_err(CmdError::Session)
    }

    pub fn write_stack(&mut self, index: usize, value: U256) -> Result<U256, CmdError> {
        self.session.write_stack(index, value, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn write_memory(&mut self, offset: usize, data: Vec<u8>) -> Result<usize, CmdError> {
        self.session.write_memory_at(offset, data, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn set_gas(&mut self, value: u64) -> Result<u64, CmdError> {
        self.session.set_gas_at(value, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn set_pc(&mut self, value: usize) -> Result<usize, CmdError> {
        self.session.set_pc_at(value, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn reseat(&mut self, entry_sp: Option<i64>, push: bool) -> Result<(String, i64, usize), CmdError> {
        self.session.reseat_frame(entry_sp, push, self.selected_frame).map_err(CmdError::Session)
    }

    pub fn bind(&mut self, name: &str, stack_index: i64) -> Result<(String, i64, String, bool), CmdError> {
        self.session
            .bind_local(name, stack_index, self.selected_internal.map(|index| index as i64), self.selected_frame)
            .map_err(CmdError::Session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    struct CountingExecutor(Arc<AtomicUsize>);

    impl CheatExecutor for CountingExecutor {
        fn reset_for_test(&mut self) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn is_literal(&self, _: &str) -> bool { true }
        fn encode_call(&mut self, _: &str, _: &[CheatArgument]) -> Result<Vec<u8>, String> { Ok(Vec::new()) }
        fn format_result(&mut self, _: &str, _: &[u8]) -> String { "ok".to_string() }
        fn apply(&mut self, _: &mut LiveSession, _: &[u8]) -> Result<Vec<u8>, String> { Ok(Vec::new()) }
    }

    struct NonResettableExecutor(Arc<AtomicUsize>);

    impl CheatExecutor for NonResettableExecutor {
        fn is_literal(&self, _: &str) -> bool { true }
        fn encode_call(&mut self, _: &str, _: &[CheatArgument]) -> Result<Vec<u8>, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
        fn format_result(&mut self, _: &str, _: &[u8]) -> String { "ok".to_string() }
        fn apply(&mut self, _: &mut LiveSession, _: &[u8]) -> Result<Vec<u8>, String> { Ok(Vec::new()) }
    }

    struct ResetOnceExecutor {
        resets: usize,
        calls: Arc<AtomicUsize>,
    }

    impl CheatExecutor for ResetOnceExecutor {
        fn reset_for_test(&mut self) -> Result<(), String> {
            self.resets += 1;
            if self.resets == 1 { Ok(()) } else { Err("reset refused".to_string()) }
        }
        fn is_literal(&self, _: &str) -> bool { true }
        fn encode_call(&mut self, _: &str, _: &[CheatArgument]) -> Result<Vec<u8>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
        fn format_result(&mut self, _: &str, _: &[u8]) -> String { "ok".to_string() }
        fn apply(&mut self, _: &mut LiveSession, _: &[u8]) -> Result<Vec<u8>, String> { Ok(Vec::new()) }
    }

    fn session() -> LiveSession {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        LiveSession::new(project, Vec::new(), false)
    }

    #[test]
    fn same_generation_session_replacement_resets_executor() {
        let mut first = session();
        let mut second = session();
        first.reset_test_chain(Vec::new()).unwrap();
        second.reset_test_chain(Vec::new()).unwrap();
        assert_eq!(first.test_generation(), second.test_generation());
        let resets = Arc::new(AtomicUsize::new(0));
        let mut processor = CommandProcessor::new(first);
        processor.set_cheats(Some(Box::new(CountingExecutor(resets.clone()))));
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(resets.load(Ordering::SeqCst), 1);
        processor.session = second;
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(resets.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn same_generation_replacement_fails_closed_if_custom_reset_fails() {
        let mut first = session();
        let mut second = session();
        first.reset_test_chain(Vec::new()).unwrap();
        second.reset_test_chain(Vec::new()).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut processor = CommandProcessor::new(first);
        processor.set_cheats(Some(Box::new(ResetOnceExecutor { resets: 0, calls: calls.clone() })));
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        processor.session = second;
        for _ in 0..2 {
            assert_eq!(processor.cmd_cheat("vm.foo()").unwrap().error.as_deref(), Some("reset refused"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn generation_zero_session_replacement_resets_executor_once() {
        let resets = Arc::new(AtomicUsize::new(0));
        let mut processor = CommandProcessor::new(session());
        processor.set_cheats(Some(Box::new(CountingExecutor(resets.clone()))));
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(resets.load(Ordering::SeqCst), 0);
        processor.session = session();
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(resets.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn non_resettable_executor_fails_closed_after_session_replacement() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut processor = CommandProcessor::new(session());
        processor.set_cheats(Some(Box::new(NonResettableExecutor(calls.clone()))));
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        processor.session = session();
        for _ in 0..2 {
            assert_eq!(processor.cmd_cheat("vm.foo()").unwrap().error.as_deref(), Some("cheat executor cannot be reset for a fresh test"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        processor.session.reset_test_chain(Vec::new()).unwrap();
        for _ in 0..2 {
            assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_some());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn replacement_resets_once_per_executor_in_active_generation() {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut processor = CommandProcessor::new(LiveSession::new(project, Vec::new(), false));
        let first = Arc::new(AtomicUsize::new(0));
        processor.set_cheats(Some(Box::new(CountingExecutor(first.clone()))));
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(first.load(Ordering::SeqCst), 0);

        processor.session.reset_test_chain(Vec::new()).unwrap();
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(first.load(Ordering::SeqCst), 1);
        let replacement = Arc::new(AtomicUsize::new(0));
        processor.set_cheats(Some(Box::new(CountingExecutor(replacement.clone()))));
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert!(processor.cmd_cheat("vm.foo()").unwrap().error.is_none());
        assert_eq!(replacement.load(Ordering::SeqCst), 1);
    }
}

/// Python's `int(text)` for a source line: a bare `ValueError` on failure.
fn strict_int(text: &str) -> Result<usize, CmdError> {
    let trimmed = parsing::python_strip(text);
    let invalid = || CmdError::ValueError(format!("invalid literal for int() with base 10: {}", parsing::python_repr(text)));
    match trimmed.parse::<i128>() {
        Ok(value) => usize::try_from(value).map_err(|_| invalid()),
        Err(_) => Err(invalid()),
    }
}
