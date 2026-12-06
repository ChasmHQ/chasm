//! The real implementations behind the command layer's seams.
//!
//! `CommandProcessor` reaches the evaluator, cheatcodes, assembly, restart and clipboard
//! through traits so the differential corpus can feed recorded stubs. This module is the
//! other half: the adapters a live console or TUI installs, each over the ported module.

use chasm_revm_core::DebugEngine;
use num_bigint::{BigInt, Sign};
use revm::primitives::Address;

use super::processor::{CheatArgument, CheatArgumentKind, CheatExecutor, Clipboard, RestartFactory};

use crate::cheatcodes::{ArgValue, CheatArg, CheatState, EngineHost, apply_cheat, cheat_name, encode_cheat_call, format_cheat_result, is_cheat_literal, parse_cheat_arg, sync_prank};
use crate::session::evm::{CheatHandler, HostReply, LiveSession, SessionEvent, error_payload};
use crate::session::policy::StepMode;

/// The system clipboard (`clipboard.rs`), as `cmd_copy` calls it.
pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn copy(&mut self, text: &str) -> Result<String, String> {
        crate::clipboard::copy(text).map(str::to_string).map_err(|error| error.0)
    }
}

/// The ported cheatcode table, applied to a paused session.
#[derive(Default)]
pub struct LiveCheats {
    state: CheatState,
}

impl LiveCheats {
    pub fn state(&self) -> &CheatState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut CheatState {
        &mut self.state
    }
}

impl CheatExecutor for LiveCheats {
    fn is_literal(&self, text: &str) -> bool {
        is_cheat_literal(text)
    }

    fn encode_call(&mut self, name: &str, args: &[CheatArgument]) -> Result<Vec<u8>, String> {
        let mut built = Vec::with_capacity(args.len());
        for argument in args {
            match &argument.kind {
                CheatArgumentKind::Literal => built.push(CheatArg::literal(parse_cheat_arg(&argument.text), argument.text.clone(), "")),
                // Solidity rejected the text; it still reaches a `string` parameter.
                CheatArgumentKind::Fallback { note } => built.push(CheatArg::literal(ArgValue::Text(argument.text.clone()), argument.text.clone(), note.clone())),
                CheatArgumentKind::Evaluated(outcome) => built.push(CheatArg::typed(cheat_value(&outcome.value), outcome.abi_type.clone(), argument.text.clone(), "")),
            }
        }
        encode_cheat_call(name, &built).map_err(|error| error.to_string())
    }

    fn format_result(&mut self, name: &str, output: &[u8]) -> String {
        format_cheat_result(name, output).unwrap_or_else(|error| format!("ok ({error})"))
    }

    fn apply(&mut self, session: &mut LiveSession, calldata: &[u8]) -> Result<Vec<u8>, String> {
        let engine = session.engine();
        let caller = session.frames().last().map(|frame| frame.address);
        let name = cheat_name(calldata);
        let mut host = EngineHost { engine };
        let output = apply_cheat(&mut self.state, &mut host, calldata, caller).map_err(|error| error.to_string())?;
        // Python re-syncs the prank after the call that set it.
        if matches!(name, Some("prank" | "startPrank" | "stopPrank")) {
            sync_prank(&self.state, engine).map_err(|error| error.to_string())?;
        }
        Ok(output)
    }
}

/// The evaluator's decoded value as the Python object `CheatArg.value` holds.
fn cheat_value(value: &super::processor::EvalValue) -> ArgValue {
    use super::processor::EvalValue;
    let word = |word: &revm::primitives::U256| num_bigint::BigUint::from_bytes_be(&word.to_be_bytes::<32>());
    match value {
        EvalValue::None => ArgValue::None,
        EvalValue::Bool(flag) => ArgValue::Bool(*flag),
        EvalValue::Int(number) => ArgValue::Int(BigInt::from(*number)),
        EvalValue::Word(value) => ArgValue::Int(BigInt::from_biguint(Sign::Plus, word(value))),
        EvalValue::Negative(magnitude) => ArgValue::Int(BigInt::from_biguint(Sign::Minus, word(magnitude))),
        EvalValue::Text(text) => ArgValue::Text(text.clone()),
        EvalValue::Bytes(bytes) => ArgValue::Bytes(bytes.clone()),
        EvalValue::List(items) => ArgValue::List(items.iter().map(cheat_value).collect()),
    }
}

/// A `LiveSession` host whose cheat calls go through one long-lived `LiveCheats`.
#[derive(Default)]
pub struct SessionCheats {
    pub cheats: LiveCheats,
}

impl CheatHandler for SessionCheats {
    fn apply(&mut self, engine: &DebugEngine, caller: Address, data: &[u8]) -> HostReply {
        let name = cheat_name(data);
        let mut host = EngineHost { engine };
        match apply_cheat(&mut self.cheats.state_mut(), &mut host, data, Some(caller)) {
            Ok(output) => {
                if matches!(name, Some("prank" | "startPrank" | "stopPrank")) {
                    if let Err(error) = sync_prank(self.cheats.state(), engine) {
                        return HostReply::Revert(error_payload(&error.to_string()));
                    }
                }
                HostReply::Return(output)
            }
            Err(error) => HostReply::Revert(error_payload(&error.to_string())),
        }
    }
}

/// `reset` / `run` in a frontend that owns no script runner: the session state is reset
/// exactly as Python resets it and the last transaction is replayed. A target that needs a
/// fresh interpreter (a `.py` driver) is the CLI runner's job and is refused with that
/// wording rather than silently doing nothing.
pub struct StateRestart {
    pub last: Option<chasm_revm_core::TransactionRequest>,
    pub stop_at_start: bool,
}

impl RestartFactory for StateRestart {
    fn restart(&mut self, session: &mut LiveSession, argv: Option<Vec<String>>) -> Result<SessionEvent, String> {
        // The engine refuses a new transaction while one is parked; Python swaps the
        // chain instead, and a frontend with no script target can only let the current
        // transaction commit before replaying.
        session.detach();
        session.restart_state(self.stop_at_start);
        let Some(mut transaction) = self.last.clone() else {
            return Err("no target transaction to replay".to_string());
        };
        if let Some(argv) = argv {
            // Python's `run <args>` replaces the script's arguments; without an
            // interpreter the only honest answer is that this frontend cannot.
            let _ = argv;
            return Err("this frontend has no script runner; `reset` replays the last transaction".to_string());
        }
        transaction.commit = true;
        session.transact(transaction)?;
        session.run(StepMode::Run, 1, None)
    }
}

/// The fork/replay restart: a fresh chain from the plan, the target again
/// (`RevmDebugSession.restart` with a `fork_anchor`).
pub struct ForkRestart;

impl RestartFactory for ForkRestart {
    fn restart(&mut self, session: &mut LiveSession, argv: Option<Vec<String>>) -> Result<SessionEvent, String> {
        if argv.is_some_and(|argv| !argv.is_empty()) {
            return Err("fork/replay restart does not accept script arguments".to_string());
        }
        session.restart_fork(true)?;
        session.run(StepMode::Stepi, 1, None)
    }
}

/// Install the live adapters on a processor: the real evaluator, the cheat table, inline
/// assembly, the system clipboard and a state-replaying restart. A frontend that owns a
/// script target still supplies its own `RestartFactory`.
pub fn install(processor: &mut super::processor::CommandProcessor) {
    processor.evaluator = Some(Box::new(super::processor::LiveEvaluator::new(processor.session.project())));
    processor.cheats = Some(Box::new(LiveCheats::default()));
    processor.assembly = Some(Box::new(crate::assembly::YulRunner::new()));
    processor.clipboard = Some(Box::new(SystemClipboard));
    let stop_at_start = true;
    processor.restart = Some(Box::new(StateRestart { last: None, stop_at_start }));
}

/// Remember the transaction a frontend last ran, so `reset` has something to replay.
pub fn record_target(processor: &mut super::processor::CommandProcessor, transaction: chasm_revm_core::TransactionRequest) {
    let restart = StateRestart { last: Some(transaction), stop_at_start: true };
    processor.restart = Some(Box::new(restart));
}
