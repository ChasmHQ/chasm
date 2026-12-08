//! A session on a pinned mainnet fork: `RevmDebugSession.from_fork_plan`, `fork_info`,
//! `transact_envelope` and the fork side of `restart`.
//!
//! The chain is the plan's strict fork engine; the target is the plan's driver
//! transaction, entered with a raw stop at its first opcode as Python enters it.

use super::LiveSession;
use crate::fork::plans::ForkPlan;
use crate::web::json::Json;

/// The pieces a fork session carries beyond a local one.
#[derive(Clone, Debug)]
pub struct ForkState {
    pub plan: ForkPlan,
    pub request: Json,
    pub report: Json,
    pub anchor: Json,
    pub baseline_report: Option<Json>,
    /// `experiment_result`: the target's finished event, or `None` until it ends.
    pub experiment_result: Option<Json>,
}

impl LiveSession {
    /// `from_fork_plan`: a session whose engine is the plan's fork chain.
    pub fn from_fork_plan(project: crate::artifact::Project, plan: ForkPlan, target: Option<Json>, baseline_report: Option<Json>) -> Result<Self, String> {
        let request = target.or_else(|| plan.target()).filter(|request| !matches!(request, Json::Obj(entries) if entries.is_empty()));
        let Some(request) = request else {
            return Err("fork sessions need a driver transaction with a target".to_string());
        };
        let mut session = LiveSession::new(project, Vec::new(), true);
        session.engine = plan.new_chain(None, false, true).map_err(|error| error.message())?;
        let report = plan.report();
        let anchor = report.get("anchor").cloned().unwrap_or_else(|| plan.identity());
        let baseline_report = baseline_report.or_else(|| plan.baseline_report.clone());
        session.fork_anchored = true;
        session.fork = Some(Box::new(ForkState { plan, request, report, anchor, baseline_report, experiment_result: None }));
        Ok(session)
    }

    pub fn fork_state(&self) -> Option<&ForkState> {
        self.fork.as_deref()
    }

    /// The fork driver: `transact_envelope(request, stop_at_entry=True)`.
    pub fn start_fork_target(&mut self) -> Result<(), String> {
        let request = self.fork.as_ref().map(|fork| fork.request.clone()).ok_or("not a fork session")?;
        self.policy.raw_entry_pending = true;
        self.policy.mode = crate::session::policy::StepMode::Stepi;
        self.policy.pending_count = 1;
        self.paused = false;
        self.armed = true;
        self.policy.armed = true;
        self.sync_engine_breakpoints()?;
        self.frames.clear();
        self.frame_codes.clear();
        self.last_raw = None;
        self.raw_snapshot = None;
        self.provenance.clear();
        self.provenance_last = None;
        // Python dumps the request with `json.dumps(request)` (default separators).
        self.engine.transact_json(&request.dumps_spaced()).map_err(|error| error.to_string())
    }

    /// Record the target's end, as the driver's assignment of `experiment_result`.
    pub(super) fn record_fork_finished(&mut self, finished: &chasm_revm_core::Finished) {
        if let Some(fork) = self.fork.as_mut() {
            fork.experiment_result = Some(crate::fork::execution::finished_event(finished));
        }
    }

    /// `fork_info`: anchor, plan report, baseline, divergence, mapping and the result.
    pub fn fork_info(&self) -> Option<Json> {
        let fork = self.fork.as_ref()?;
        let frame = self.frames.last();
        let artifact = frame.and_then(|frame| frame.artifact_name.as_deref()).and_then(|name| self.project.artifact(name));
        let is_create = frame.is_some_and(|frame| frame.is_create);
        let parity = match (artifact, frame) {
            (Some(artifact), Some(frame)) if !is_create => {
                let code = self.frame_codes.last().cloned().unwrap_or_default();
                let _ = frame;
                let verdict = crate::artifact::compare_runtime(artifact, &code);
                Json::obj([
                    ("exact_match", Json::Bool(verdict.exact_match)),
                    ("compiled_code_hash", Json::from(verdict.compiled_code_hash)),
                    ("reference_code_hash", Json::from(verdict.reference_code_hash)),
                    ("comparison", Json::from(verdict.comparison)),
                    ("match", Json::Bool(verdict.matched)),
                    ("difference", Json::from(verdict.difference)),
                    ("compiled_size", Json::from(verdict.compiled_size)),
                    ("reference_size", Json::from(verdict.reference_size)),
                    ("first_diff_offset", Json::from(verdict.first_diff_offset)),
                ])
            }
            _ => Json::Null,
        };
        let mapped = artifact.is_some();
        let via_ir = self.project.compiler_settings.get("viaIR").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let locals_supported = mapped && !(self.project.optimized || via_ir);
        Some(Json::obj([
            ("anchor", fork.anchor.clone()),
            ("report", fork.report.clone()),
            ("baseline", fork.baseline_report.clone().unwrap_or(Json::Null)),
            ("diverged", Json::Bool(self.diverged)),
            (
                "source",
                Json::obj([
                    ("mode", Json::from(if mapped { "mapped" } else { "raw" })),
                    ("contract", frame.map_or(Json::Null, |frame| Json::from(frame.artifact_name.clone()))),
                    ("parity", parity),
                    ("locals_supported", Json::Bool(locals_supported)),
                ]),
            ),
            ("experiment_result", fork.experiment_result.clone().unwrap_or(Json::Null)),
            ("attachment", Json::from("exclusive; terminal and MCP do not attach simultaneously")),
        ]))
    }

    /// The fork side of `restart`: a fresh chain from the plan, then the target again.
    pub fn restart_fork(&mut self, stop_at_start: bool) -> Result<(), String> {
        let fork = self.fork.as_ref().ok_or("not a fork session")?;
        let engine = fork.plan.new_chain(None, false, true).map_err(|error| error.message())?;
        // Stage the entry stop and request before discarding the old paused engine.
        engine.set_breakpoints(vec![chasm_revm_core::Breakpoint::at_any_address(0)]).map_err(|error| error.to_string())?;
        engine.transact_json(&fork.request.dumps_spaced()).map_err(|error| error.to_string())?;
        self.engine = engine;
        self.restart_state(stop_at_start);
        self.policy.raw_entry_pending = true;
        self.policy.mode = crate::session::policy::StepMode::Stepi;
        self.policy.pending_count = 1;
        self.deployed.clear();
        if let Some(fork) = self.fork.as_mut() {
            fork.experiment_result = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn non_fork_restart_does_not_stop_the_existing_engine() {
        let project = crate::artifact::Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut session = LiveSession::new(project, Vec::new(), false);
        assert_eq!(session.restart_fork(true).unwrap_err(), "not a fork session");
        session.engine().transact(chasm_revm_core::TransactionRequest::call(
            chasm_revm_core::DEFAULT_CALLER, chasm_revm_core::DEFAULT_TARGET, Vec::new(),
        )).unwrap();
        assert!(matches!(session.engine().wait(std::time::Duration::from_secs(5)).unwrap(), chasm_revm_core::DebugEvent::Finished(_)));
    }
}
