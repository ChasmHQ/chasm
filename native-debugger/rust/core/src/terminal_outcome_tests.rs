use super::*;
use crate::AccountSpec;
use revm::context::result::{ExecutionResult, HaltReason, ResultGas};
use revm::primitives::Log;

fn run(engine: &DebugEngine, request: TransactionRequest) -> DebugEvent {
    engine.transact(request).unwrap();
    loop {
        match engine.wait(Duration::from_secs(2)).unwrap() {
            DebugEvent::Paused(_) => engine.resume().unwrap(),
            event => return event,
        }
    }
}

fn finished(engine: &DebugEngine, request: TransactionRequest) -> Finished {
    match run(engine, request) {
        DebugEvent::Finished(result) => result,
        other => panic!("expected finished, got {other:?}"),
    }
}

fn nonce(engine: &DebugEngine) -> u64 {
    match engine.state(StateCommand::ReadNonce(DEFAULT_CALLER)).unwrap() {
        CommandValue::Number(value) => value,
        other => panic!("expected nonce, got {other:?}"),
    }
}

fn storage(engine: &DebugEngine, address: Address) -> U256 {
    match engine.state(StateCommand::ReadStorage { address, key: U256::ZERO }).unwrap() {
        CommandValue::Word(value) => value,
        other => panic!("expected storage, got {other:?}"),
    }
}

#[test]
fn terminal_results_keep_state_and_gas_semantics() {
    // SSTORE(0, 1), LOG0, STOP.
    let code = vec![0x60, 1, 0x60, 0, 0x55, 0x60, 0, 0x60, 0, 0xa0, 0x00];
    let engine = DebugEngine::new(ChainConfig {
        accounts: vec![AccountSpec::new(DEFAULT_TARGET, code)],
        ..Default::default()
    });
    let mut request = TransactionRequest::call(DEFAULT_CALLER, DEFAULT_TARGET, Bytes::new());
    request.commit = false;
    let simulated = finished(&engine, request.clone());
    assert_eq!(simulated.outcome, TerminalOutcome::Success);
    assert!(simulated.success);
    assert!(simulated.gas_used > 21_000 && simulated.gas_used < request.gas_limit);
    assert_eq!(simulated.logs.len(), 1);
    assert_eq!(simulated.storage_at(DEFAULT_TARGET, U256::ZERO), U256::from(1));
    assert_eq!(nonce(&engine), 0);
    assert_eq!(storage(&engine, DEFAULT_TARGET), U256::ZERO);

    request.commit = true;
    let committed = finished(&engine, request);
    assert_eq!(committed.outcome, TerminalOutcome::Success);
    assert_eq!(committed.gas_used, simulated.gas_used);
    assert_eq!(committed.logs, simulated.logs);
    assert_eq!(nonce(&engine), 1);
    assert_eq!(storage(&engine, DEFAULT_TARGET), U256::from(1));
}

#[test]
fn empty_revert_and_invalid_halt_are_not_confused() {
    for (ending, expected) in [
        (vec![0x60, 0, 0x60, 0, 0xfd], TerminalOutcome::Revert),
        (vec![0xfe], TerminalOutcome::Halt(TerminalHaltReason::InvalidOpcode)),
    ] {
        // Both emit a log and write storage before the failing instruction.
        let mut code = vec![0x60, 1, 0x60, 0, 0x55, 0x60, 0, 0x60, 0, 0xa0];
        code.extend(ending);
        let engine = DebugEngine::new(ChainConfig {
            accounts: vec![AccountSpec::new(DEFAULT_TARGET, code)],
            ..Default::default()
        });
        let request = TransactionRequest::call(DEFAULT_CALLER, DEFAULT_TARGET, Bytes::new());
        let limit = request.gas_limit;
        let result = finished(&engine, request);
        assert_eq!(result.outcome, expected);
        assert!(!result.success);
        assert!(result.output.is_empty());
        assert!(result.logs.is_empty());
        assert_eq!(nonce(&engine), 1);
        assert_eq!(storage(&engine, DEFAULT_TARGET), U256::ZERO);
        if expected == TerminalOutcome::Revert {
            assert!(result.gas_used < limit);
        } else {
            assert_eq!(result.gas_used, limit);
        }
    }
}

#[test]
fn out_of_gas_and_validation_error_are_distinct() {
    let engine = DebugEngine::new(ChainConfig {
        accounts: vec![AccountSpec::new(DEFAULT_TARGET, vec![0x60, 1, 0x60, 0, 0x55, 0])],
        ..Default::default()
    });
    let mut request = TransactionRequest::call(DEFAULT_CALLER, DEFAULT_TARGET, Bytes::new());
    request.gas_limit = 22_000;
    let result = finished(&engine, request.clone());
    assert!(matches!(result.outcome, TerminalOutcome::Halt(TerminalHaltReason::OutOfGas(_))));
    assert!(!result.success);
    assert_eq!(result.gas_used, request.gas_limit);
    assert_eq!(nonce(&engine), 1);
    assert_eq!(storage(&engine, DEFAULT_TARGET), U256::ZERO);

    request.gas_limit = 1;
    assert!(matches!(run(&engine, request), DebugEvent::Failed(_)));
    assert_eq!(nonce(&engine), 1);
}

#[test]
fn caught_child_revert_does_not_change_terminal_success() {
    let child = address!("3000000000000000000000000000000000000003");
    let mut code = vec![0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0, 0x73];
    code.extend_from_slice(child.as_slice());
    code.extend_from_slice(&[0x61, 0xff, 0xff, 0xf1, 0x50, 0x00]);
    let engine = DebugEngine::new(ChainConfig {
        accounts: vec![
            AccountSpec::new(DEFAULT_TARGET, code),
            AccountSpec::new(child, vec![0x60, 0, 0x60, 0, 0xfd]),
        ],
        ..Default::default()
    });
    let result = finished(&engine, TransactionRequest::call(DEFAULT_CALLER, DEFAULT_TARGET, Bytes::new()));
    assert_eq!(result.outcome, TerminalOutcome::Success);
    assert!(result.success);
    assert_eq!(nonce(&engine), 1);
}

#[test]
fn failure_logs_are_copied_from_revm_not_reinterpreted_as_receipt_logs() {
    let log = Log::new(DEFAULT_TARGET, vec![], Bytes::from(vec![42])).unwrap();
    let gas = ResultGas::new_with_state_gas(50, 10, 0, 0);
    let results = [
        ExecutionResult::Revert { gas, logs: vec![log.clone()], output: Bytes::new() },
        ExecutionResult::Halt { reason: HaltReason::PrecompileErrorWithContext("private context".into()), gas, logs: vec![log] },
    ];
    for result in results {
        let finished = finished_event(&result, &Default::default());
        assert!(!finished.success);
        assert_eq!(finished.gas_used, result.tx_gas_used());
        assert_eq!(finished.logs.len(), 1);
        assert_eq!(finished.logs[0].data, Bytes::from(vec![42]));
    }
    let halt = ExecutionResult::Halt { reason: HaltReason::InvalidJump, gas, logs: vec![] };
    assert_eq!(terminal_outcome(&halt), TerminalOutcome::Halt(TerminalHaltReason::InvalidJump));
}

#[test]
fn halt_reasons_are_stable_and_do_not_expose_context() {
    use revm::context::result::OutOfGasError;
    let gas = ResultGas::new_with_state_gas(50, 10, 0, 0);
    for (reason, expected) in [
        (OutOfGasError::Basic, TerminalOutOfGasReason::Basic),
        (OutOfGasError::MemoryLimit, TerminalOutOfGasReason::MemoryLimit),
        (OutOfGasError::Memory, TerminalOutOfGasReason::MemoryExpansion),
        (OutOfGasError::Precompile, TerminalOutOfGasReason::Precompile),
        (OutOfGasError::InvalidOperand, TerminalOutOfGasReason::InvalidOperand),
        (OutOfGasError::ReentrancySentry, TerminalOutOfGasReason::ReentrancySentry),
    ] {
        let result = ExecutionResult::Halt { reason: HaltReason::OutOfGas(reason), gas, logs: vec![] };
        assert_eq!(terminal_outcome(&result), TerminalOutcome::Halt(TerminalHaltReason::OutOfGas(expected)));
        assert!(!expected.code().is_empty());
    }
    for (reason, expected) in [
        (HaltReason::InvalidJump, TerminalHaltReason::InvalidJump),
        (HaltReason::StackUnderflow, TerminalHaltReason::StackUnderflow),
        (HaltReason::PrecompileErrorWithContext("ignored detail".into()), TerminalHaltReason::PrecompileError),
    ] {
        let result = ExecutionResult::Halt { reason, gas, logs: vec![] };
        assert_eq!(terminal_outcome(&result), TerminalOutcome::Halt(expected));
        assert!(!expected.code().contains("detail"));
    }
}
