//! Session capabilities the command layer needs that `evm.rs` does not expose.
//!
//! Kept apart so the ported session core stays untouched by the command work: the
//! restart state reset (`reset`/`run` drive the new target through a
//! `RestartFactory`, which calls this to reproduce Python's `RevmDebugSession.restart`).

use crate::session::policy::StepMode;

use super::LiveSession;

impl LiveSession {
    fn require_test_reset_boundary(&self) -> Result<(), String> {
        if self.paused {
            return Err("cannot reset the chain while a transaction is paused".to_string());
        }
        if !self.transaction_submitted && !self.armed && self.finished.is_none() {
            return Ok(());
        }
        if self.driver_transition && self.finished.is_some() {
            return Ok(());
        }
        Err("cannot reset the chain outside a Foundry transaction boundary".to_string())
    }

    /// Reconstruct test-local state before starting a Foundry test.
    pub fn reset_test_chain(&mut self, accounts: Vec<chasm_revm_core::AccountSpec>) -> Result<(), String> {
        self.require_test_reset_boundary()?;
        let generation = self.test_generation.checked_add(1).ok_or_else(|| "test generation exhausted".to_string())?;
        let mut cheats = self.cheats.as_ref().map(|handler| handler.fresh_for_test()).transpose()?;
        let environment = crate::cheatcodes::host::SessionEnvironment::default();
        if let Some(handler) = cheats.as_mut() {
            handler.set_environment(environment.clone());
        }
        self.reset_chain(accounts)?;
        self.cheats = cheats;
        self.cheat_environment = environment;
        self.test_generation = generation;
        Ok(())
    }

    /// Replace an unused chain or advance at a successful Foundry transaction boundary.
    /// Breakpoints and hooks survive; callers needing fresh cheat state use `reset_test_chain`.
    /// A finished frontend run is not a safe reset boundary without worker ownership proof.
    pub fn reset_chain(&mut self, accounts: Vec<chasm_revm_core::AccountSpec>) -> Result<(), String> {
        self.require_test_reset_boundary()?;
        let timeout = std::time::Duration::from_secs(5);
        let stopped = if self.driver_transition {
            self.engine.shutdown_timeout(timeout)
        } else {
            self.engine.shutdown_unused_timeout(timeout)
        };
        stopped.map_err(|error| format!("cannot reset the chain: {error}"))?;
        self.engine = chasm_revm_core::DebugEngine::new(chasm_revm_core::ChainConfig { accounts, breakpoints: Vec::new() });
        self.diverged = false;
        self.policy.raw_entry_pending = false;
        self.deployed.clear();
        self.frames.clear();
        self.frame_codes.clear();
        self.last_raw = None;
        self.raw_snapshot = None;
        self.last_core = None;
        Ok(())
    }

    /// Python's `restart` state reset, everything except starting the new target.
    ///
    /// The engine and chain stay (Python only replaces the chain for a fork or a
    /// `fresh_chain` target); the pause, mode, gas profile, frames, deployment records,
    /// watchpoint cursor and provenance records are dropped exactly as the reference
    /// drops them. The `provenance` enabled flag survives, as Python's `clear` leaves it.
    ///
    /// Python also resets `estimations` and clears `experiment_result` here; both are
    /// fork-only pieces that are not ported into `LiveSession`.
    pub fn restart_state(&mut self, stop_at_start: bool) {
        self.paused = false;
        self.armed = true;
        self.policy.armed = true;
        self.finished = None;
        self.exit_error = None;
        self.last_snapshot = None;
        self.last_revert = None;
        self.gas_by_line.clear();
        self.gas_by_opcode.clear();
        self.gas_line_order.clear();
        self.gas_opcode_order.clear();
        self.provenance.clear();
        self.provenance_last = None;
        self.policy.mode = StepMode::Run;
        self.policy.mode_depth = 0;
        self.policy.mode_internal = 0;
        self.policy.mode_key = None;
        self.policy.mode_target_pc = None;
        self.policy.pending_count = 1;
        self.policy.opening_stop_pending = stop_at_start;
        self.policy.restart_opening = stop_at_start;
        self.policy.raw_entry_pending = false;
        self.diverged = false;
        self.pending_watches.clear();
        let numbers: Vec<u64> = self.breakpoints.watchpoints().keys().copied().collect();
        for number in numbers {
            if let Some(watchpoint) = self.breakpoints.watchpoint_mut(number) {
                watchpoint.initialised = false;
                watchpoint.old_value = None;
            }
        }
        self.frames.clear();
        self.frame_codes.clear();
        self.last_raw = None;
        self.raw_snapshot = None;
        self.last_core = None;
    }

    /// Python's `detach`: let a paused program run to completion, ignoring the pauses.
    pub fn detach(&mut self) {
        while self.paused {
            if self.run(StepMode::Run, 1, None).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::Project;
    use crate::session::evm::{CheatHandler, HostReply};
    use chasm_revm_core::DebugEngine;
    use revm::primitives::Address;
    use std::collections::BTreeMap;

    struct CustomHandler;

    impl CheatHandler for CustomHandler {
        fn apply(&mut self, _: &DebugEngine, _: Address, _: &[u8]) -> HostReply {
            HostReply::Return(Vec::new())
        }
    }

    fn session() -> LiveSession {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        LiveSession::new(project, Vec::new(), false)
    }

    #[test]
    fn custom_handler_fails_closed_without_resetting_chain() {
        let mut session = session();
        session.set_cheats(Box::new(CustomHandler));
        session.break_at_pc(7, false, None);
        assert!(session.reset_test_chain(Vec::new()).is_err());
        assert_eq!(session.test_generation(), 0);
        assert_eq!(session.breakpoints.breakpoints().len(), 1);
    }

    #[test]
    fn standard_handler_is_reconstructed_without_losing_breakpoints() {
        let mut session = session();
        session.set_cheats(Box::new(crate::cheatcodes::host::EngineCheats::new()));
        session.break_at_pc(7, false, None);
        session.reset_test_chain(Vec::new()).unwrap();
        session.reset_test_chain(Vec::new()).unwrap();
        assert_eq!(session.test_generation(), 2);
        assert_eq!(session.breakpoints.breakpoints().len(), 1);
    }

    #[test]
    fn direct_host_call_cannot_bypass_the_unused_chain_boundary() {
        use chasm_revm_core::{AccountSpec, CHEATCODE_ADDRESS, DEFAULT_CALLER, DEFAULT_TARGET, DebugEvent, TransactionRequest};
        use revm::primitives::Bytes;

        let mut code = vec![0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0, 0x73];
        code.extend_from_slice(CHEATCODE_ADDRESS.as_slice());
        code.extend_from_slice(&[0x5a, 0xf1, 0x00]);
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut session = LiveSession::new(project, vec![AccountSpec::new(DEFAULT_TARGET, Bytes::from(code))], false);
        session.engine().transact(TransactionRequest::call(DEFAULT_CALLER, DEFAULT_TARGET, Bytes::new())).unwrap();
        assert!(matches!(session.engine().wait(std::time::Duration::from_secs(5)).unwrap(), DebugEvent::HostCall(_)));

        assert_eq!(session.reset_test_chain(Vec::new()).unwrap_err(),
            "cannot reset the chain: engine has already admitted a command or stopped");
        assert_eq!(session.test_generation(), 0);
        session.engine().respond_host(Bytes::new(), false).unwrap();
        assert!(matches!(session.engine().wait(std::time::Duration::from_secs(5)).unwrap(), DebugEvent::Finished(_)));
    }

    #[test]
    fn running_and_finished_transactions_cannot_replace_the_chain() {
        let mut session = session();
        session.reset_chain(crate::runner::tests_driver::chain_accounts()).unwrap();
        let breakpoint = session.break_at_pc(7, false, None);
        let transaction = chasm_revm_core::TransactionRequest::call(chasm_revm_core::DEFAULT_CALLER, Address::ZERO, Vec::new());
        session.transact_as_is(transaction).unwrap();
        for _ in 0..2 {
            assert_eq!(session.reset_test_chain(Vec::new()).unwrap_err(), "cannot reset the chain outside a Foundry transaction boundary");
            assert_eq!(session.reset_chain(Vec::new()).unwrap_err(), "cannot reset the chain outside a Foundry transaction boundary");
            assert_eq!(session.test_generation(), 0);
            assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
        }
        assert!(matches!(session.run(StepMode::Run, 1, None).unwrap(), crate::session::evm::SessionEvent::Finished(_)));
        assert!(session.finished.is_some());
        assert_eq!(session.reset_test_chain(Vec::new()).unwrap_err(), "cannot reset the chain outside a Foundry transaction boundary");
        assert_eq!(session.reset_chain(Vec::new()).unwrap_err(), "cannot reset the chain outside a Foundry transaction boundary");
        assert_eq!(session.test_generation(), 0);
        assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
    }
}
