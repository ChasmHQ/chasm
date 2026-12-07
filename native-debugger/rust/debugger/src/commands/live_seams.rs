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
    environment: crate::cheatcodes::host::SessionEnvironment,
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
    fn reset_for_test(&mut self) -> Result<(), String> {
        self.state = CheatState::new();
        Ok(())
    }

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
        let mut host = EngineHost { engine, environment: session.cheat_environment() };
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
    fn fresh_for_test(&self) -> Result<Box<dyn CheatHandler>, String> {
        Ok(Box::new(Self::default()))
    }

    fn set_environment(&mut self, environment: crate::cheatcodes::host::SessionEnvironment) {
        self.cheats.environment = environment;
    }

    fn apply(&mut self, engine: &DebugEngine, caller: Address, data: &[u8]) -> HostReply {
        let name = cheat_name(data);
        let mut host = EngineHost { engine, environment: &self.cheats.environment };
        match apply_cheat(&mut self.cheats.state, &mut host, data, Some(caller)) {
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

/// A frontend without a fresh-chain factory cannot safely restart a local target.
pub struct StateRestart {
    pub last: Option<chasm_revm_core::TransactionRequest>,
    pub stop_at_start: bool,
}

impl RestartFactory for StateRestart {
    fn restart(&mut self, _session: &mut LiveSession, argv: Option<Vec<String>>) -> Result<SessionEvent, String> {
        if argv.is_some() {
            return Err("this frontend has no script runner; restart with arguments is unsupported".to_string());
        }
        if self.last.is_none() {
            return Err("no target transaction to replay".to_string());
        }
        Err("local restart is unsupported: a fresh chain cannot be reconstructed".to_string())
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

/// Install the live adapters. A frontend that can reconstruct its target may supply
/// its own `RestartFactory`.
pub fn install(processor: &mut super::processor::CommandProcessor) {
    processor.evaluator = Some(Box::new(super::processor::LiveEvaluator::new(processor.session.project())));
    processor.set_cheats(Some(Box::new(LiveCheats::default())));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::Project;
    use crate::commands::processor::CommandProcessor;
    use std::collections::BTreeMap;

    struct CustomExecutor;

    impl CheatExecutor for CustomExecutor {
        fn is_literal(&self, _: &str) -> bool { false }
        fn encode_call(&mut self, _: &str, _: &[CheatArgument]) -> Result<Vec<u8>, String> { panic!("must not encode") }
        fn format_result(&mut self, _: &str, _: &[u8]) -> String { panic!("must not format") }
        fn apply(&mut self, _: &mut LiveSession, _: &[u8]) -> Result<Vec<u8>, String> { panic!("must not apply") }
    }

    #[test]
    fn local_restart_refuses_without_changing_test_generation_or_breakpoints() {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut session = LiveSession::new(project, Vec::new(), false);
        session.reset_test_chain(Vec::new()).unwrap();
        let generation = session.test_generation();
        let breakpoint = session.break_at_pc(7, false, None);
        let transaction = chasm_revm_core::TransactionRequest::call(Address::ZERO, Address::ZERO, Vec::new());
        let mut restart = StateRestart { last: Some(transaction), stop_at_start: true };

        for _ in 0..2 {
            assert!(matches!(restart.restart(&mut session, None), Err(error) if error == "local restart is unsupported: a fresh chain cannot be reconstructed"));
            assert_eq!(session.test_generation(), generation);
            assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
            assert!(!session.is_paused());
        }
        assert!(matches!(restart.restart(&mut session, Some(Vec::new())), Err(error) if error == "this frontend has no script runner; restart with arguments is unsupported"));
        assert_eq!(session.test_generation(), generation);
        assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
    }

    #[test]
    fn live_executor_resets_test_local_state() {
        let mut cheats = LiveCheats::default();
        cheats.state_mut().labels.insert(Address::ZERO, "synthetic".to_string());
        cheats.state_mut().reseed(42u32.into());
        cheats.reset_for_test().unwrap();
        assert!(cheats.state().labels.is_empty());
        assert_eq!(cheats.state().seed, CheatState::new().seed);
    }

    #[test]
    fn custom_replacement_is_blocked_in_same_test_generation() {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut processor = CommandProcessor::new(LiveSession::new(project, Vec::new(), false));
        processor.session.reset_test_chain(Vec::new()).unwrap();
        processor.set_cheats(Some(Box::new(LiveCheats::default())));
        let first = processor.execute("vm.foo()");
        assert_ne!(first.error.as_deref(), Some("cheat executor cannot be reset for a fresh test"));

        processor.set_cheats(Some(Box::new(CustomExecutor)));
        for _ in 0..2 {
            let result = processor.execute("vm.foo()");
            assert_eq!(result.error.as_deref(), Some("cheat executor cannot be reset for a fresh test"));
        }
    }

    #[test]
    fn custom_executor_is_blocked_after_test_boundary() {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let session = LiveSession::new(project, Vec::new(), false);
        let mut processor = CommandProcessor::new(session);
        processor.set_cheats(Some(Box::new(CustomExecutor)));
        processor.session.reset_test_chain(Vec::new()).unwrap();
        let result = processor.execute("vm.foo()");
        assert_eq!(result.error.as_deref(), Some("cheat executor cannot be reset for a fresh test"));
    }
}
