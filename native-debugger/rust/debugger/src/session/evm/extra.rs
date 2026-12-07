//! Session capabilities the command layer needs that `evm.rs` does not expose.
//!
//! Kept apart so the ported session core stays untouched by the command work: the
//! restart state reset (`reset`/`run` drive the new target through a
//! `RestartFactory`, which calls this to reproduce Python's `RevmDebugSession.restart`).

use crate::session::policy::StepMode;

use super::LiveSession;

impl LiveSession {
    /// Reconstruct test-local state before starting a Foundry test.
    pub fn reset_test_chain(&mut self, accounts: Vec<chasm_revm_core::AccountSpec>) -> Result<(), String> {
        if self.paused {
            return Err("cannot reset the chain while a transaction is paused".to_string());
        }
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

    /// Python's `reset_chain`: a fresh chain under the same session, so each Foundry test
    /// deploys on clean state at the same addresses. Only valid when no transaction is
    /// parked (between tests, inside `TransactionDriver::on_finished`). Breakpoints, the
    /// cheat and condition hooks, the driver and the provenance flag are kept. Unlike
    /// Python's reset, the cheat handler is not recreated here; the caller must replace it
    /// to obtain fresh cheat state.
    pub fn reset_chain(&mut self, accounts: Vec<chasm_revm_core::AccountSpec>) -> Result<(), String> {
        if self.paused {
            return Err("cannot reset the chain while a transaction is paused".to_string());
        }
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
}
