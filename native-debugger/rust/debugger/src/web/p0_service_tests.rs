use super::{DriverError, WebService, failed};
use serde_json::json;
use crate::session::evm::FORK_SESSION_INVALID;

#[test]
fn invalid_fork_session_is_a_fatal_wire_error() {
    let error = failed(DriverError::new(FORK_SESSION_INVALID));
    assert_eq!(error.code, "session_invalid");
    assert_eq!(error.message, FORK_SESSION_INVALID);
}

#[test]
fn other_failures_keep_the_existing_wire_code() {
    for message in ["fork execution failed", "fork execution failed; restart required", "invalid breakpoint"] {
        let error = failed(DriverError::new(message));
        assert_eq!(error.code, "operation_failed");
        assert_eq!(error.message, message);
    }
}

#[test]
fn failed_replacement_clears_web_session_instead_of_exposing_stale_snapshot() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let bundled = root.join("examples/mainnet/synthetic-replay.json");
    let capture = if bundled.is_file() {
        bundled
    } else {
        root.parent().unwrap().join("debugger/examples/mainnet/synthetic-replay.json")
    };
    assert!(capture.is_file(), "synthetic replay fixture is missing");
    let missing = root.join("__chasm_p0_missing_capture_safety__.json");
    assert!(!missing.exists(), "missing-capture test path already exists");

    let mut service = WebService::new();
    let start = |id: &str, path: &std::path::Path| json!({
        "id": id, "method": "start", "params": {"mode": "offline", "capture_path": path.to_str().unwrap()}
    });
    service.dispatch(&start("initial", &capture)).unwrap();
    assert!(service.active);
    assert!(service.driver.has_active_session());
    let error = service.dispatch(&start("replacement", &missing)).unwrap_err();
    assert_eq!(error.code, "start_failed");
    assert!(!service.active);
    assert!(!service.driver.has_active_session());
    let error = service.dispatch(&json!({"id":"snapshot", "method":"snapshot", "params":{}})).unwrap_err();
    assert_eq!(error.code, "no_session");
}

#[test]
fn terminal_outcome_requires_explicit_worker_negotiation() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let bundled = root.join("examples/mainnet/synthetic-replay.json");
    let capture = if bundled.is_file() { bundled } else { root.parent().unwrap().join("debugger/examples/mainnet/synthetic-replay.json") };
    assert!(capture.is_file());
    let request = |id: &str, method: &str, params: serde_json::Value| json!({"id":id, "method":method, "params":params});
    let decode = |value: super::Json| serde_json::from_str::<serde_json::Value>(&value.dumps()).unwrap();

    let mut legacy_service = WebService::new();
    let legacy = decode(legacy_service.dispatch(&request("legacy", "hello", json!({}))).unwrap());
    assert!(legacy["capabilities"].get("execution_schema").is_none());
    let paused = decode(legacy_service.dispatch(&request("legacy-start", "start", json!({"mode":"offline", "capture_path":capture.to_str().unwrap()}))).unwrap());
    assert!(paused["status"].get("terminal_outcome").is_none());
    let mut legacy_terminal = None;
    for index in 0..16 {
        let result = decode(legacy_service.dispatch(&request(&format!("legacy-continue-{index}"), "navigate", json!({"action":"continue"}))).unwrap());
        if result["status"]["finished"] == true { legacy_terminal = Some(result); break; }
    }
    let legacy_terminal = legacy_terminal.expect("synthetic replay did not finish");
    assert!(legacy_terminal["status"].get("terminal_outcome").is_none());
    let snapshot = decode(legacy_service.dispatch(&request("legacy-snapshot", "snapshot", json!({}))).unwrap());
    assert!(snapshot["status"].get("terminal_outcome").is_none());

    let mut service = WebService::new();
    let error = service.dispatch(&request("bad", "hello", json!({"execution_schema":"unsupported"}))).unwrap_err();
    assert_eq!(error.code, "invalid_params");
    assert!(!service.execution_outcome);
    let hello = decode(service.dispatch(&request("hello", "hello", json!({"execution_schema":"chasm-execution/1"}))).unwrap());
    assert_eq!(hello["capabilities"]["execution_schema"], "chasm-execution/1");
    let paused = decode(service.dispatch(&request("start", "start", json!({"mode":"offline", "capture_path":capture.to_str().unwrap()}))).unwrap());
    assert!(paused["status"]["terminal_outcome"].is_null());
    let mut terminal = None;
    for index in 0..16 {
        let result = decode(service.dispatch(&request(&format!("continue-{index}"), "navigate", json!({"action":"continue"}))).unwrap());
        if result["status"]["finished"] == true { terminal = Some(result); break; }
    }
    let terminal = terminal.expect("synthetic replay did not finish");
    assert_eq!(terminal["status"]["terminal_outcome"]["schema"], "chasm-execution/1");
    assert_eq!(terminal["status"]["terminal_outcome"]["kind"], "success");
    assert!(terminal["status"]["terminal_outcome"]["halt_reason"].is_null());
    let snapshot = decode(service.dispatch(&request("snapshot", "snapshot", json!({}))).unwrap());
    assert_eq!(snapshot["status"]["terminal_outcome"], terminal["status"]["terminal_outcome"]);
}
