use std::{collections::BTreeMap, time::Duration};

use chasm_debugger::{
    artifact::Project,
    commands::{live_seams::StateRestart, processor::{CommandEventRecord, CommandProcessor, RestartFactory}},
    console::ConsoleFrontend,
    session::{evm::{LiveSession, SessionEvent}, policy::StepMode},
};
use chasm_revm_core::{AccountSpec, Breakpoint, ChainConfig, CommandValue, DebugEngine, DebugEvent, StateCommand, TransactionRequest};
use revm::primitives::{Address, Bytes, U256};

fn project() -> Project {
    Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new())
}

#[test]
fn local_restart_refusal_preserves_paused_transaction() {
    let target = Address::with_last_byte(0x42);
    let caller = Address::with_last_byte(0x43);
    let mut session = LiveSession::new(project(), vec![AccountSpec::new(target, vec![0x60, 0x01, 0x60, 0x00, 0x55, 0x00])], false);
    session.engine().set_breakpoints(vec![Breakpoint::at_any_address(0)]).unwrap();
    let transaction = TransactionRequest::call(caller, target, Bytes::new());
    session.transact_as_is(transaction.clone()).unwrap();
    assert!(matches!(session.run(StepMode::Stepi, 1, None).unwrap(), SessionEvent::Paused(_)));
    let before = session.last_snapshot.as_ref().unwrap().pc;

    let mut restart = StateRestart { last: Some(transaction), stop_at_start: true };
    assert!(restart.restart(&mut session, Some(vec!["argument".to_owned()])).is_err());
    assert!(matches!(restart.restart(&mut session, None), Err(error) if error.contains("fresh chain")));
    assert!(session.is_paused());
    assert_eq!(session.last_snapshot.as_ref().unwrap().pc, before);
    assert_eq!(session.engine().state(StateCommand::ReadStorage { address: target, key: U256::ZERO }).unwrap(), CommandValue::Word(U256::ZERO));
    assert!(matches!(session.run(StepMode::Run, 1, None).unwrap(), SessionEvent::Finished(_)));
    assert_eq!(session.engine().state(StateCommand::ReadStorage { address: target, key: U256::ZERO }).unwrap(), CommandValue::Word(U256::from(1u64)));
}

#[test]
fn rejected_transaction_preserves_paused_session() {
    let target = Address::with_last_byte(0x42);
    let caller = Address::with_last_byte(0x43);
    let mut session = LiveSession::new(project(), vec![AccountSpec::new(target, vec![0x60, 1, 0x60, 0, 0x55, 0])], false);
    session.engine().set_breakpoints(vec![Breakpoint::at_any_address(0)]).unwrap();
    let transaction = TransactionRequest::call(caller, target, Bytes::new());
    session.transact_as_is(transaction.clone()).unwrap();
    assert!(matches!(session.run(StepMode::Stepi, 1, None).unwrap(), SessionEvent::Paused(_)));
    let before = session.last_snapshot.as_ref().unwrap().pc;
    assert!(session.transact_as_is(transaction).is_err());
    assert!(session.is_paused());
    assert_eq!(session.last_snapshot.as_ref().unwrap().pc, before);
    assert_eq!(session.engine().state(StateCommand::ReadStorage { address: target, key: U256::ZERO }).unwrap(), CommandValue::Word(U256::ZERO));
    assert!(matches!(session.run(StepMode::Run, 1, None).unwrap(), SessionEvent::Finished(_)));
    assert_eq!(session.engine().state(StateCommand::ReadStorage { address: target, key: U256::ZERO }).unwrap(), CommandValue::Word(U256::from(1)));
}

#[test]
fn accepted_transaction_drops_previous_terminal_metadata() {
    let caller = Address::with_last_byte(0x43);
    let revert = Address::with_last_byte(0x44);
    let success = Address::with_last_byte(0x45);
    let mut session = LiveSession::new(project(), vec![
        AccountSpec::new(revert, vec![0x60, 0, 0x60, 0, 0xfd]),
        AccountSpec::new(success, vec![0x00]),
    ], false);
    session.transact_as_is(TransactionRequest::call(caller, revert, Bytes::new())).unwrap();
    let finished = (0..16).any(|_| matches!(session.run(StepMode::Run, 1, None).unwrap(), SessionEvent::Finished(_)));
    assert!(finished);
    assert!(!session.finished.as_ref().unwrap().success);
    assert!(session.last_revert.is_some());
    session.exit_error = Some("previous run failed".into());
    session.transact_as_is(TransactionRequest::call(caller, success, Bytes::new())).unwrap();
    assert!(session.finished.is_none());
    assert!(session.last_revert.is_none());
    assert!(session.exit_error.is_none());
    assert!(session.last_snapshot.is_none());
    assert!(matches!(session.run(StepMode::Run, 1, None).unwrap(), SessionEvent::Finished(result) if result.success));
}

#[test]
fn reverted_and_out_of_gas_transactions_finish_and_consume_nonce() {
    let caller = Address::with_last_byte(0x43);
    let revert = Address::with_last_byte(0x44);
    let loop_address = Address::with_last_byte(0x45);
    let engine = DebugEngine::new(ChainConfig {
        accounts: vec![
            AccountSpec::new(revert, vec![0x60, 0x01, 0x60, 0x00, 0x55, 0x60, 0x00, 0x60, 0x00, 0xfd]),
            AccountSpec::new(loop_address, vec![0x5b, 0x60, 0x00, 0x56]),
        ],
        breakpoints: vec![],
    });
    for (index, target) in [revert, loop_address].into_iter().enumerate() {
        let mut transaction = TransactionRequest::call(caller, target, Bytes::new());
        transaction.gas_limit = 50_000;
        engine.transact(transaction).unwrap();
        loop {
            match engine.wait(Duration::from_secs(5)).unwrap() {
                DebugEvent::Paused(_) => engine.resume().unwrap(),
                DebugEvent::Finished(finished) => {
                    assert!(!finished.success);
                    assert!(finished.gas_used > 0);
                    if target == loop_address {
                        assert_eq!(finished.gas_used, 50_000);
                    }
                    break;
                }
                other => panic!("expected execution failure in a finished event, got {other:?}"),
            }
        }
        assert_eq!(engine.state(StateCommand::ReadNonce(caller)).unwrap(), CommandValue::Number(index as u64 + 1));
    }
    assert_eq!(engine.state(StateCommand::ReadStorage { address: revert, key: U256::ZERO }).unwrap(), CommandValue::Word(U256::ZERO));
}

#[test]
fn finished_rendering_distinguishes_runner_and_transaction_outcomes() {
    let caller = Address::with_last_byte(0x43);
    let target = Address::with_last_byte(0x44);
    for (code, expected_success, runner_error) in [
        (vec![0x00], true, false),
        (vec![0x60, 0x00, 0x60, 0x00, 0xfd], false, false),
        (vec![0x5b, 0x60, 0x00, 0x56], false, true),
    ] {
        let mut session = LiveSession::new(project(), vec![AccountSpec::new(target, code)], false);
        let mut transaction = TransactionRequest::call(caller, target, Bytes::new());
        transaction.gas_limit = 50_000;
        session.transact_as_is(transaction).unwrap();
        let event = (0..16).find_map(|_| match session.run(StepMode::Run, 1, None).unwrap() {
            SessionEvent::Paused(_) => None,
            finished @ SessionEvent::Finished(_) => Some(finished),
        }).expect("transaction did not finish");
        assert!(matches!(&event, SessionEvent::Finished(finished) if finished.success == expected_success));
        if runner_error {
            session.exit_error = Some("runner failed".to_string());
        }
        let mut processor = CommandProcessor::new(session);
        let result = processor.render_event(event);
        assert!(result.ok(), "transport command should remain successful");
        let event = result.event.as_ref().unwrap().downcast_ref::<CommandEventRecord>().unwrap();
        assert!(matches!(event, CommandEventRecord::Finished { ok, error } if *ok == !runner_error && error.is_some() == runner_error));
        let text = result.lines.join(" ");
        if runner_error {
            assert!(text.contains("program failed"));
        } else if expected_success {
            assert!(text.contains("program finished"));
        } else {
            assert!(text.contains("transaction failed"));
        }
        let frontend = ConsoleFrontend::new(processor);
        let mut output = Vec::new();
        frontend.emit(&result, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        if expected_success {
            assert!(!output.contains("EVM outcome:"));
        } else if runner_error {
            assert!(output.contains("EVM outcome: out of gas"));
        } else {
            assert!(output.contains("EVM outcome: reverted"));
        }
    }
}
