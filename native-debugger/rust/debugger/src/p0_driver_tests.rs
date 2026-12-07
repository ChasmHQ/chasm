use std::{collections::BTreeMap, sync::atomic::AtomicBool};

use chasm_revm_core::{AccountSpec, Breakpoint, CommandValue, StateCommand, TransactionRequest};
use revm::primitives::{Address, Bytes, U256};
use serde_json::json;

use super::{DebugDriver, DriverError, FOUNDRY_ACTIVE_SESSION, FOUNDRY_WORKER_INVALID, StartOptions, ensure_clean_environment, foundry_launch_failed};
use crate::{artifact::Project, commands::processor::CommandProcessor, session::{evm::{LiveSession, SessionEvent}, policy::StepMode}, web::service::WebService};

fn paused_driver() -> (DebugDriver, Address) {
    let target = Address::with_last_byte(0x42);
    let caller = Address::with_last_byte(0x43);
    let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
    let mut session = LiveSession::new(project, vec![AccountSpec::new(target, vec![0x60, 0x01, 0x60, 0x00, 0x55, 0x00])], false);
    session.engine().set_breakpoints(vec![Breakpoint::at_any_address(0)]).unwrap();
    session.transact_as_is(TransactionRequest::call(caller, target, Bytes::new())).unwrap();
    assert!(matches!(session.run(StepMode::Stepi, 1, None).unwrap(), SessionEvent::Paused(_)));
    let mut driver = DebugDriver::new();
    driver.processor = Some(CommandProcessor::new(session));
    (driver, target)
}

fn assert_still_paused(driver: &DebugDriver, target: Address, pc: usize) {
    let session = &driver.processor.as_ref().unwrap().session;
    assert!(session.is_paused());
    assert_eq!(session.last_snapshot.as_ref().unwrap().pc, pc);
    assert_eq!(session.engine().state(StateCommand::ReadStorage { address: target, key: U256::ZERO }).unwrap(), CommandValue::Word(U256::ZERO));
}

#[test]
fn foundry_start_refuses_to_replace_a_paused_session() {
    let (mut driver, target) = paused_driver();
    let pc = driver.processor.as_ref().unwrap().session.last_snapshot.as_ref().unwrap().pc;
    let error = driver.start("unused.sol", StartOptions::default()).unwrap_err();
    assert_eq!(error.message, FOUNDRY_ACTIVE_SESSION);
    assert_still_paused(&driver, target, pc);

    let mut service = WebService::new();
    service.driver = driver;
    let error = service.dispatch(&json!({"id": "1", "method": "start", "params": {"mode": "foundry", "target_path": "unused.sol"}})).unwrap_err();
    assert_eq!(error.code, "start_failed");
    assert_eq!(error.message, FOUNDRY_ACTIVE_SESSION);
    assert_still_paused(&service.driver, target, pc);
}

#[test]
fn finished_report_separates_runner_and_evm_results() {
    let caller = Address::with_last_byte(0x43);
    let target = Address::with_last_byte(0x44);
    for (code, success, runner_error, kind, halt_reason) in [
        (vec![0x00], true, false, "success", None),
        (vec![0x60, 0x00, 0x60, 0x00, 0xfd], false, false, "revert", None),
        (vec![0x5b, 0x60, 0x00, 0x56], false, true, "halt", Some("out_of_gas")),
    ] {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut session = LiveSession::new(project, vec![AccountSpec::new(target, code)], false);
        let mut transaction = TransactionRequest::call(caller, target, Bytes::new());
        transaction.gas_limit = 50_000;
        session.transact_as_is(transaction).unwrap();
        let finished = (0..16).any(|_| matches!(session.run(StepMode::Run, 1, None).unwrap(), SessionEvent::Finished(_)));
        assert!(finished);
        if runner_error {
            session.exit_error = Some("runner failed".into());
        }
        let mut driver = DebugDriver::new();
        driver.processor = Some(CommandProcessor::new(session));
        let report: serde_json::Value = serde_json::from_str(&driver.report().dumps()).unwrap();
        assert_eq!(report["ok"], !runner_error);
        assert_eq!(report["success"], success);
        assert_eq!(report["execution"]["success"], success);
        assert!(report["execution"]["gas_used"].as_u64().unwrap() > 0);
        let detail: serde_json::Value = serde_json::from_str(&driver.terminal_outcome().unwrap().unwrap().dumps()).unwrap();
        assert_eq!(detail["schema"], "chasm-execution/1");
        assert_eq!(detail["kind"], kind);
        assert_eq!(detail["halt_reason"].as_str(), halt_reason);
        if halt_reason == Some("out_of_gas") { assert!(detail["out_of_gas"].is_string()); }
    }
}

#[test]
fn failed_launch_marks_only_started_candidates_as_tainted() {
    let tainted = AtomicBool::new(false);
    let error = foundry_launch_failed(&tainted, false, DriverError::new("compile failed"));
    assert_eq!(error.message, "compile failed");
    assert!(ensure_clean_environment(&tainted).is_ok());

    let error = foundry_launch_failed(&tainted, true, DriverError::new("startup failed"));
    assert_eq!(error.message, FOUNDRY_WORKER_INVALID);
    assert_eq!(ensure_clean_environment(&tainted).unwrap_err().message, FOUNDRY_WORKER_INVALID);
}
