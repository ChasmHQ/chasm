use std::collections::BTreeMap;

use chasm_debugger::{
    artifact::Project,
    commands::processor::{CommandEventRecord, CommandProcessor},
    console::ConsoleFrontend,
    session::{evm::{LiveSession, SessionEvent}, policy::StepMode},
    ui::{app::CommandExecutor, live::LiveExecutor},
};
use chasm_revm_core::{
    AccountSpec, Breakpoint, Finished, TerminalHaltReason, TerminalOutOfGasReason,
    TerminalOutcome, TransactionRequest,
};
use revm::primitives::{Address, Bytes};

const GAS_LIMIT: u64 = 50_000;

struct Case {
    code: Vec<u8>,
    outcome: TerminalOutcome,
    detail: Option<&'static str>,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            code: vec![0x60, 0, 0x60, 0, 0xfd],
            outcome: TerminalOutcome::Revert,
            detail: Some("EVM outcome: reverted"),
        },
        Case {
            code: vec![0xfe],
            outcome: TerminalOutcome::Halt(TerminalHaltReason::InvalidOpcode),
            detail: Some("EVM outcome: halted (invalid_opcode)"),
        },
        Case {
            code: vec![0x5b, 0x60, 0, 0x56],
            outcome: TerminalOutcome::Halt(TerminalHaltReason::OutOfGas(TerminalOutOfGasReason::Basic)),
            detail: Some("EVM outcome: out of gas (basic)"),
        },
        Case {
            // CALL must return zero from the reverting callee or INVALID is reached.
            code: vec![0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0, 0x60, 0x45, 0x5a, 0xf1, 0x15, 0x60, 0x13, 0x57, 0xfe, 0x5b, 0x00],
            outcome: TerminalOutcome::Success,
            detail: None,
        },
    ]
}

fn session(code: &[u8], pause_at_entry: bool) -> LiveSession {
    let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
    let target = Address::with_last_byte(0x44);
    let caller = Address::with_last_byte(0x43);
    let callee = Address::with_last_byte(0x45);
    let mut session = LiveSession::new(project, vec![
        AccountSpec::new(target, code.to_vec()),
        AccountSpec::new(callee, vec![0x60, 0, 0x60, 0, 0xfd]),
    ], false);
    if pause_at_entry {
        session.engine().set_breakpoints(vec![Breakpoint::at_any_address(0)]).unwrap();
    }
    let mut transaction = TransactionRequest::call(caller, target, Bytes::new());
    transaction.gas_limit = GAS_LIMIT;
    session.transact_as_is(transaction).unwrap();
    if pause_at_entry {
        assert!(matches!(session.run(StepMode::Stepi, 1, None).unwrap(), SessionEvent::Paused(_)));
    }
    session
}

fn check_finished(finished: &Finished, case: &Case) {
    assert_eq!(finished.outcome, case.outcome);
    assert_eq!(finished.success, case.outcome == TerminalOutcome::Success);
    assert!(finished.output.is_empty());
    assert!(finished.gas_used > 0);
    if matches!(case.outcome, TerminalOutcome::Halt(TerminalHaltReason::OutOfGas(_))) {
        assert_eq!(finished.gas_used, GAS_LIMIT);
    }
}

fn check_text(text: &str, case: &Case) {
    if let Some(detail) = case.detail {
        assert!(text.contains("transaction failed"), "{text}");
        assert!(text.contains(detail), "{text}");
    } else {
        assert!(text.contains("program finished"), "{text}");
        assert!(!text.contains("transaction failed"), "{text}");
        assert!(!text.contains("EVM outcome:"), "{text}");
    }
    assert!(!text.contains("program failed"), "{text}");
}

#[test]
fn console_continue_reports_real_terminal_outcomes() {
    for case in cases() {
        let mut console = ConsoleFrontend::new(CommandProcessor::new(session(&case.code, true)));
        let mut terminal_output = None;
        for _ in 0..32 {
            let result = console.commands.execute("continue");
            assert!(result.ok(), "{:?}", result.error);
            let finished = result.event.as_ref().and_then(|event| event.downcast_ref::<CommandEventRecord>())
                .is_some_and(|event| matches!(event, CommandEventRecord::Finished { ok: true, error: None }));
            let mut output = Vec::new();
            console.emit(&result, &mut output).unwrap();
            let text = String::from_utf8(output).unwrap();
            if finished {
                terminal_output = Some(text);
                break;
            }
            assert!(!text.contains("EVM outcome:"), "{text}");
        }
        check_text(&terminal_output.expect("console transaction did not finish"), &case);
        assert!(console.commands.run_finished());
        assert!(console.commands.session.exit_error.is_none());
        check_finished(console.commands.session.finished.as_ref().unwrap(), &case);
    }
}

#[test]
fn live_executor_continue_reports_real_terminal_outcomes() {
    for case in cases() {
        let mut executor = LiveExecutor::new(CommandProcessor::new(session(&case.code, true)));
        assert!(!executor.finished());
        let mut terminal_output = None;
        for _ in 0..32 {
            let result = executor.execute("continue");
            assert!(result.error.is_none(), "{:?}", result.error);
            let text = result.lines.join(" ");
            if executor.finished() {
                terminal_output = Some(text);
                break;
            }
            assert!(!text.contains("EVM outcome:"), "{text}");
        }
        check_text(&terminal_output.expect("live executor transaction did not finish"), &case);
        assert!(executor.exit_error().is_none());
        check_finished(executor.processor.session.finished.as_ref().unwrap(), &case);
    }
}

#[test]
fn console_first_stop_renders_real_terminal_failures() {
    for case in cases() {
        let mut session = session(&case.code, false);
        let event = (0..32).find_map(|_| match session.run(StepMode::Run, 1, None).unwrap() {
            SessionEvent::Paused(_) => None,
            finished @ SessionEvent::Finished(_) => Some(finished),
        }).expect("transaction did not finish");
        let SessionEvent::Finished(finished) = &event else { unreachable!() };
        check_finished(finished, &case);
        let console = ConsoleFrontend::new(CommandProcessor::new(session));
        let mut output = Vec::new();
        console.on_first_stop(Some(&event), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        if let Some(detail) = case.detail {
            assert!(text.contains("failed transaction"), "{text}");
            assert!(text.contains(detail), "{text}");
        } else {
            assert!(text.contains("finished without hitting the debugger"), "{text}");
            assert!(!text.contains("EVM outcome:"), "{text}");
        }
    }
}
