use super::*;
use chasm_revm_core::{Finished, TerminalOutOfGasReason};

#[test]
fn terminal_outcome_is_opt_in_and_preserves_legacy_event() {
    let finished = Finished {
        outcome: TerminalOutcome::Halt(TerminalHaltReason::OutOfGas(TerminalOutOfGasReason::Basic)),
        success: false,
        gas_used: 50_000,
        output: Bytes::new(),
        created_address: None,
        storage: vec![],
        logs: vec![],
    };
    let legacy = event_json(DebugEvent::Finished(finished.clone()), false);
    assert!(legacy.get("terminal_outcome").is_none());
    assert_eq!(legacy["success"], false);
    assert_eq!(legacy["gas_used"], 50_000);
    let modern = event_json(DebugEvent::Finished(finished), true);
    assert_eq!(modern["terminal_outcome"], json!({
        "schema":"chasm-execution/1", "kind":"halt",
        "halt_reason":"out_of_gas", "out_of_gas":"basic"
    }));
    let mut stripped = modern;
    stripped.as_object_mut().unwrap().remove("terminal_outcome");
    assert_eq!(stripped, legacy);
}

#[test]
fn hello_rejects_unknown_schema_and_keeps_legacy_shape() {
    let mut server = ProtocolServer::new();
    let legacy = server.handle(json!({"jsonrpc":"2.0", "id":1, "method":"hello", "params":{}}));
    assert!(legacy["result"].get("execution_schema").is_none());
    let unsupported = server.handle(json!({"jsonrpc":"2.0", "id":2, "method":"hello", "params":{"execution_schema":"unknown"}}));
    assert_eq!(unsupported["error"]["code"], INVALID_PARAMS);
    assert!(!server.execution_outcome);
    let accepted = server.handle(json!({"jsonrpc":"2.0", "id":3, "method":"hello", "params":{"execution_schema":"chasm-execution/1"}}));
    assert_eq!(accepted["result"]["execution_schema"], "chasm-execution/1");
    assert!(server.execution_outcome);
}
