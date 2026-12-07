//! Exercise real EVM outcomes through both public, in-process protocol handlers.
//! Default tests write disposable captures derived from the synthetic fixture.
//! The ignored generator writes fixtures only to an explicitly supplied empty directory.

use std::{fs, io::Write, path::PathBuf, sync::atomic::{AtomicU64, Ordering}};

use chasm_debugger::{
    fork::plans::ForkPlan,
    mcp::McpServer,
    web::{json::Json, service::WebService},
};
use serde_json::{json, Value};

const TARGET: &str = "0x2323232323232323232323232323232323232323";
static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

struct Capture(PathBuf);
impl Drop for Capture {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

fn native(value: &Value) -> Json { Json::parse(&value.to_string()).unwrap() }
fn value(json: &Json) -> Value { serde_json::from_str(&json.dumps()).unwrap() }

fn capture_bundle(code: &str, expected_status: u64) -> Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let bundled = root.join("examples/mainnet/synthetic-replay.json");
    let fixture = if bundled.is_file() { bundled } else { root.parent().unwrap().join("debugger/examples/mainnet/synthetic-replay.json") };
    let mut bundle: Value = serde_json::from_slice(&fs::read(fixture).unwrap()).unwrap();
    bundle["witness"]["accounts"][TARGET]["code"] = json!(code);

    // First execute the target to determine its real receipt, then make the synthetic
    // historical metadata consistent with that receipt. Prefix and witness stay intact.
    let mut plan = ForkPlan::new(&native(&bundle["plan"]), None, Some(native(&bundle["witness"])), None).unwrap();
    let first = plan.run_baseline(None, None, true, false).unwrap();
    let execution = value(&first.report)["execution"].clone();
    assert_eq!(execution["status"], expected_status);
    let gas = execution["gas_used"].as_u64().unwrap();
    let prefix_gas = bundle["plan"]["prefix"][0]["receipt"]["gas_used"].as_u64().unwrap();
    bundle["plan"]["target_record"]["receipt"]["status"] = json!(expected_status);
    bundle["plan"]["target_record"]["receipt"]["gas_used"] = json!(gas);
    bundle["plan"]["target_record"]["receipt"]["cumulative_gas_used"] = json!(prefix_gas + gas);
    bundle["plan"]["target_header"]["gas_used"] = json!(prefix_gas + gas);
    let mut plan = ForkPlan::new(&native(&bundle["plan"]), None, Some(native(&bundle["witness"])), None).unwrap();
    let baseline = plan.run_baseline(None, None, true, true).unwrap();
    bundle["baseline"] = value(&baseline.report);
    bundle
}

fn capture(code: &str, expected_status: u64) -> Capture {
    let bundle = capture_bundle(code, expected_status);
    let path = std::env::temp_dir().join(format!("chasm-p4-{}-{}.json", std::process::id(), NEXT_FILE.fetch_add(1, Ordering::Relaxed)));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
    file.write_all(bundle.to_string().as_bytes()).unwrap();
    Capture(path)
}

/// Opt in with a dedicated, existing, empty absolute directory. Generated files
/// are left there for the separate GUI test; no existing fixture is modified.
#[test]
#[ignore = "generates offline P4 fixtures in an explicitly supplied empty directory"]
fn generate_p4_gui_fixtures() {
    let directory = PathBuf::from(std::env::var_os("CHASM_P4_FIXTURE_DIR").expect("CHASM_P4_FIXTURE_DIR is required"));
    assert!(directory.is_absolute(), "fixture directory must be absolute");
    let directory = directory.canonicalize().expect("fixture directory must already exist");
    assert!(directory.is_dir(), "fixture path must be a directory");
    assert!(fs::read_dir(&directory).unwrap().next().is_none(), "fixture directory must be empty and dedicated to this test");

    let caught = format!("0x6000600060006000600073{}5af115602657fe5b00", "22".repeat(20));
    let cases = [
        ("revert.json", "0x60006000fd".to_string(), 0),
        ("out-of-gas.json", "0x5b600056".to_string(), 0),
        ("invalid.json", "0xfe".to_string(), 0),
        ("caught.json", caught, 1),
    ];
    let bundles: Vec<_> = cases.iter().map(|(name, code, status)| (*name, capture_bundle(code, *status))).collect();
    for (name, bundle) in bundles {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(directory.join(name)).unwrap();
        file.write_all(bundle.to_string().as_bytes()).unwrap();
    }
}

fn web(service: &mut WebService, method: &str, params: Value) -> Value {
    value(&service.dispatch(&json!({"id":"p4", "method":method, "params":params})).unwrap())
}

fn mcp(server: &mut McpServer, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params}).to_string();
    value(&server.handle(&request).unwrap())
}

fn tool(server: &mut McpServer, name: &str, args: Value) -> Value {
    let response = mcp(server, "tools/call", json!({"name":name, "arguments":args}));
    assert_eq!(response["result"]["isError"], false, "{response}");
    serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn check_outcome(outcome: &Value, kind: &str, halt: Option<&str>, oog: Option<&str>) {
    assert_eq!(outcome["schema"], "chasm-execution/1");
    assert_eq!(outcome["kind"], kind);
    assert_eq!(outcome["halt_reason"], json!(halt));
    assert_eq!(outcome["out_of_gas"], json!(oog));
}

#[test]
fn synthetic_failures_and_caught_revert_reach_worker_and_mcp() {
    // CALL the prefix contract (0x22...), which reverts. Continue only if CALL
    // returned zero; otherwise INVALID makes an incorrectly caught call fail.
    let caught = format!("0x6000600060006000600073{}5af115602657fe5b00", "22".repeat(20));
    for (code, status, kind, halt, oog) in [
        ("0x60006000fd".to_string(), 0, "revert", None, None),
        ("0xfe".to_string(), 0, "halt", Some("invalid_opcode"), None),
        ("0x5b600056".to_string(), 0, "halt", Some("out_of_gas"), Some("basic")),
        (caught, 1, "success", None, None),
    ] {
        let capture = capture(&code, status);
        let path = capture.0.to_str().unwrap();
        for negotiated in [false, true] {
            let mut worker = WebService::new();
            let params = if negotiated { json!({"execution_schema":"chasm-execution/1"}) } else { json!({}) };
            web(&mut worker, "hello", params);
            let start = web(&mut worker, "start", json!({"mode":"offline", "capture_path":path}));
            if negotiated { assert!(start["status"]["terminal_outcome"].is_null()); }
            let terminal = (0..32).find_map(|_| {
                let result = web(&mut worker, "navigate", json!({"action":"continue"}));
                (result["status"]["finished"] == true).then_some(result)
            }).expect("worker did not finish");
            assert_eq!(terminal["status"]["execution"]["success"], status == 1);
            assert_eq!(terminal["status"]["execution"]["output"], "0x");
            let snapshot = web(&mut worker, "snapshot", json!({}));
            if negotiated {
                check_outcome(&terminal["status"]["terminal_outcome"], kind, halt, oog);
                assert_eq!(snapshot["status"]["terminal_outcome"], terminal["status"]["terminal_outcome"]);
            } else {
                assert!(terminal["status"].get("terminal_outcome").is_none());
                assert!(snapshot["status"].get("terminal_outcome").is_none());
            }

            let mut server = McpServer::new();
            let capabilities = if negotiated { json!({"experimental":{"chasm_execution_outcome":"chasm-execution/1"}}) } else { json!({}) };
            let init = mcp(&mut server, "initialize", json!({"protocolVersion":"2025-06-18", "capabilities":capabilities, "clientInfo":{"name":"p4", "version":"1"}}));
            assert!(init.get("result").is_some());
            let start = tool(&mut server, "chasm_start_replay", json!({"offline":path}));
            assert_eq!(start["stopped"], true);
            let terminal = (0..32).find_map(|_| {
                let result = tool(&mut server, "chasm_continue", json!({}));
                (result["finished"] == true).then_some(result)
            }).expect("MCP did not finish");
            assert_eq!(terminal["execution"]["success"], status == 1);
            assert_eq!(terminal["execution"]["output"], "0x");
            let status = tool(&mut server, "chasm_get_status", json!({}));
            if negotiated {
                check_outcome(&terminal["terminal_outcome"], kind, halt, oog);
                assert_eq!(status["terminal_outcome"], terminal["terminal_outcome"]);
            } else {
                assert!(terminal.get("terminal_outcome").is_none());
                assert!(status.get("terminal_outcome").is_none());
            }
        }
    }
}
