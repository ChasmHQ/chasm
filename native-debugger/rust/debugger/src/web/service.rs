//! The worker's fixed operations over the shared driver: Python's `WebService`.
//!
//! Ported from `src/chasm_debugger/web/service.py` and `serve` in `web_service.py`.
//! Request validation runs before the driver is touched, exactly as Python orders it;
//! responses are [`Json`] in Python's key order. Foundry, offline capture, replay and
//! fork modes are routed to the native driver; supported chain and witness limits still
//! apply and must be checked independently for each mode.

use std::{io::{BufRead, Write}, sync::{Arc, atomic::{AtomicBool, Ordering}}};

use revm::primitives::U256;
use serde_json::{Map, Value};

use super::json::{Json, json_value};
use super::protocol::{MAX_MEMORY, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MAX_SAFE_INTEGER, PROTOCOL, WebError, boolean, choice, fields, hex_data, integer, text, word};
use crate::driver::{DebugDriver, DriverError, StartOptions};

const MODES: [&str; 4] = ["fork", "foundry", "offline", "replay"];
const MAX_LAUNCH_BREAKPOINTS: usize = 32;
/// Function names sent for completion.
const MAX_FUNCTIONS: usize = 1000;
const OUTPUT_LINES: usize = 200;
const OUTPUT_LINE: usize = 2048;
const STATE_CHEATS: [&str; 17] = [
    "warp", "roll", "fee", "chainId", "coinbase", "deal", "etch", "store", "load", "prank", "startPrank", "stopPrank", "label", "difficulty", "prevrandao", "setNonce", "getNonce",
];

/// The engine the worker reports in `hello`, as `_revm.revm_version()` does.
pub const ENGINE_VERSION: &str = "43.0.2";

pub struct WebService {
    pub driver: DebugDriver,
    active: bool,
    pub closed: bool,
    rpc_env: Option<String>,
    storage_slots: Vec<U256>,
    execution_outcome: bool,
    owned_bridge: Option<super::owned_rpc::RpcBridge>,
    owned_session: Option<Arc<AtomicBool>>,
}

impl Default for WebService {
    fn default() -> Self {
        Self::new()
    }
}

fn failed(error: DriverError) -> WebError {
    if error.message == crate::session::evm::FORK_SESSION_INVALID {
        WebError::new("session_invalid", crate::session::evm::FORK_SESSION_INVALID)
    } else {
        WebError::new("operation_failed", error.message)
    }
}

#[cfg(test)]
#[path = "p0_service_tests.rs"]
mod p0_service_tests;

/// `re.sub(r"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^\s\"'<>]+", "[endpoint redacted]", message)`.
fn redact_urls(message: &str) -> String {
    let chars: Vec<char> = message.chars().collect();
    let mut out = String::with_capacity(message.len());
    let mut index = 0;
    'scan: while index < chars.len() {
        let at_boundary = index == 0 || !is_word(chars[index - 1]);
        if at_boundary && chars[index].is_ascii_alphabetic() {
            let mut end = index + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '+' | '.' | '-')) {
                end += 1;
            }
            // The scheme is greedy but may give characters back for `://` to match.
            let mut scheme_end = end;
            while scheme_end > index {
                if chars.get(scheme_end..scheme_end + 3) == Some(&[':', '/', '/']) {
                    let mut tail = scheme_end + 3;
                    while tail < chars.len() && !chars[tail].is_whitespace() && !matches!(chars[tail], '"' | '\'' | '<' | '>') {
                        tail += 1;
                    }
                    if tail > scheme_end + 3 {
                        out.push_str("[endpoint redacted]");
                        index = tail;
                        continue 'scan;
                    }
                }
                scheme_end -= 1;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

impl WebService {
    pub fn new() -> Self {
        Self { driver: DebugDriver::new(), active: false, closed: false, rpc_env: None, storage_slots: vec![U256::ZERO], execution_outcome: false, owned_bridge: None, owned_session: None }
    }

    pub fn with_owned_bridge(bridge: super::owned_rpc::RpcBridge) -> Self {
        let mut service = Self::new();
        service.owned_bridge = Some(bridge);
        service
    }

    fn revoke_owned_session(&mut self) {
        if let Some(active) = self.owned_session.take() {
            if let Some(bridge) = &self.owned_bridge { bridge.revoke_session(&active); }
            else { active.store(false, Ordering::Release); }
        }
    }

    /// `message`: redact the RPC endpoint and any URL, bounded to 2048 characters.
    pub fn message(&self, message: &str) -> String {
        let mut message = message.to_string();
        if let Some(endpoint) = self.rpc_env.as_deref().and_then(|name| std::env::var(name).ok()).filter(|endpoint| !endpoint.is_empty()) {
            message = message.replace(&endpoint, "[RPC endpoint redacted]");
        }
        redact_urls(&message).chars().take(2048).collect()
    }

    pub fn dispatch(&mut self, request: &Value) -> Result<Json, WebError> {
        let Value::Object(request) = request else {
            return Err(WebError::new("invalid_request", "request must contain exactly id, method and params"));
        };
        if request.len() != 3 || !["id", "method", "params"].iter().all(|key| request.contains_key(*key)) {
            return Err(WebError::new("invalid_request", "request must contain exactly id, method and params"));
        }
        match &request["id"] {
            Value::String(id) if !id.is_empty() && id.chars().count() <= 256 => {}
            _ => return Err(WebError::new("invalid_request", "id must be a nonempty string of at most 256 characters")),
        }
        let (Value::String(method), Value::Object(params)) = (&request["method"], &request["params"]) else {
            return Err(WebError::new("invalid_request", "method must be a string and params an object"));
        };
        let known = ["hello", "start", "snapshot", "navigate", "breakpoint", "evaluate", "mutate", "command", "export_capture", "shutdown"];
        if !known.contains(&method.as_str()) {
            return Err(WebError::new("unknown_method", "unsupported web debugger method"));
        }
        if self.closed {
            return Err(WebError::new("operation_failed", "worker has shut down"));
        }
        if !["hello", "start", "shutdown"].contains(&method.as_str()) && !self.active {
            return Err(WebError::new("no_session", "start a debug session first"));
        }
        let result = match method.as_str() {
            "hello" => self.hello(params),
            "start" => self.start(params),
            "snapshot" => self.snapshot(params),
            "navigate" => self.navigate(params),
            "breakpoint" => self.breakpoint(params),
            "evaluate" => self.evaluate(params),
            "mutate" => self.mutate(params),
            "command" => self.command(params),
            "export_capture" => self.export_capture(params),
            _ => self.shutdown(params),
        };
        let result = result.map_err(|error| if error.code == "operation_failed" { WebError::new("operation_failed", self.message(&error.message)) } else { error })?;
        if method == "export_capture" { Ok(result) } else { json_value(&result) }
    }

    fn hello(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &["execution_schema"], &[])?;
        let mut capabilities = Json::obj([("modes", Json::from(MODES.to_vec())), ("pause", Json::Bool(false))]);
        if self.owned_bridge.is_some() {
            capabilities.set("owned_replay_rpc", Json::Bool(true));
            capabilities.set("foundry_build_identity", Json::from(crate::driver::FOUNDRY_BUILD_IDENTITY));
        }
        if let Some(schema) = params.get("execution_schema") {
            if schema.as_str() != Some(crate::driver::EXECUTION_OUTCOME_SCHEMA) {
                return Err(WebError::new("invalid_params", "unsupported execution outcome schema"));
            }
            self.execution_outcome = true;
            capabilities.set("execution_schema", Json::from(crate::driver::EXECUTION_OUTCOME_SCHEMA));
        }
        Ok(Json::obj([
            ("protocol", Json::from(PROTOCOL)),
            ("engine_version", Json::from(ENGINE_VERSION)),
            ("package_version", Json::from(env!("CARGO_PKG_VERSION"))),
            ("capabilities", capabilities),
        ]))
    }

    fn start(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        let mode = choice(params, "mode", &["offline", "replay", "fork", "foundry", "local"])?;
        let allowed: &[&str] = match mode.as_str() {
            "offline" => &["mode", "build_info_path", "capture_path"],
            "replay" => &["mode", "build_info_path", "capture_path", "tx_hash", "rpc_env", "rpc_capability"],
            "fork" => &["mode", "build_info_path", "block_number", "rpc_env", "to", "caller", "data", "value", "gas", "nonce", "gas_price"],
            "foundry" => &["mode", "target_path", "match", "pause_at_entry", "breakpoints", "foundry_build_identity", "expected_build_identity"],
            _ => &["mode"],
        };
        fields(params, allowed, &[])?;
        if mode == "local" {
            return Err(WebError::new("unsupported", "local mode is not implemented; strict chain-id checks remain enabled"));
        }
        for key in ["capture_path", "build_info_path", "target_path", "match"] {
            if params.contains_key(key) {
                text(params, key, 4096)?;
            }
        }
        if params.contains_key("rpc_env") {
            let name = text(params, "rpc_env", 8192)?;
            let shaped = name.len() <= 128 && name.chars().next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_') && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_');
            if !shaped {
                return Err(WebError::new("invalid_params", "rpc_env must name an environment variable, not an endpoint"));
            }
        }
        if let Some(hash) = params.get("tx_hash") {
            hex_data(hash, "tx_hash", Some(32), 65_536)?;
        }
        let owned = params.get("rpc_capability") == Some(&Value::Bool(true));
        if params.contains_key("rpc_capability") && !owned {
            return Err(WebError::new("invalid_params", "rpc_capability must be true"));
        }
        if owned && (mode != "replay" || self.owned_bridge.is_none() || !params.contains_key("tx_hash")
            || params.contains_key("rpc_env") || params.contains_key("capture_path")) {
            return Err(WebError::new("invalid_params", "owned replay requires a worker pipe, tx_hash and no endpoint or capture"));
        }
        if mode == "offline" || mode == "replay" {
            let offline = params.get("capture_path").and_then(Value::as_str).is_some_and(|path| !path.is_empty());
            if offline {
                if params.contains_key("tx_hash") || params.contains_key("rpc_env") {
                    return Err(WebError::new("invalid_params", "capture replay cannot include tx_hash or rpc_env"));
                }
            } else if mode == "offline" || !(params.contains_key("tx_hash") && (owned || params.contains_key("rpc_env"))) {
                return Err(WebError::new("invalid_params", "provide capture_path or both tx_hash and rpc_env"));
            }
        }
        if mode == "fork" {
            fields(params, allowed, &["mode", "block_number", "rpc_env", "to", "caller", "nonce", "gas_price"])?;
            integer(&params["block_number"], "block_number", MAX_SAFE_INTEGER, 0, false)?;
            integer(&params["nonce"], "nonce", MAX_SAFE_INTEGER, 0, false)?;
            for key in ["to", "caller"] {
                hex_data(&params[key], key, Some(20), 65_536)?;
            }
            hex_data(params.get("data").unwrap_or(&Value::String("0x".to_string())), "data", None, 65_536)?;
            word(params.get("value").unwrap_or(&Value::String("0".to_string())), "value")?;
            word(&params["gas_price"], "gas_price")?;
            integer(params.get("gas").unwrap_or(&Value::from(3_000_000)), "gas", MAX_SAFE_INTEGER, 1, false)?;
        }
        if mode == "foundry" && !text(params, "target_path", 4096)?.ends_with(".sol") {
            return Err(WebError::new("invalid_params", "Foundry target_path must be a Solidity file"));
        }
        if params.get("pause_at_entry").is_some_and(|value| !value.is_boolean()) {
            return Err(WebError::new("invalid_params", "pause_at_entry must be a boolean"));
        }
        let launch: Vec<String> = match params.get("breakpoints") {
            None => Vec::new(),
            Some(Value::Array(items))
                if items.len() <= MAX_LAUNCH_BREAKPOINTS
                    && items.iter().all(|item| {
                        item.as_str().is_some_and(|spec| !crate::commands::parsing::python_strip(spec).is_empty() && spec.chars().count() <= 512 && spec.chars().all(|character| character as u32 >= 32))
                    }) =>
            {
                items.iter().map(|item| item.as_str().unwrap_or_default().to_string()).collect()
            }
            Some(_) => {
                return Err(WebError::new("invalid_params", format!("breakpoints must be at most {MAX_LAUNCH_BREAKPOINTS} locations (File.sol:LINE, *PC or a function name)")));
            }
        };
        let identity_requested = params.get("foundry_build_identity").and_then(Value::as_str)
            == Some(crate::driver::FOUNDRY_BUILD_IDENTITY) && self.owned_bridge.is_some();
        if params.contains_key("foundry_build_identity") && !identity_requested {
            return Err(WebError::new("invalid_params", "unsupported Foundry build identity contract"));
        }
        let expected_identity = if let Some(value) = params.get("expected_build_identity") {
            Some(value.as_str().filter(|identity| identity_requested && identity.strip_prefix("sha256:")
                .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())))
                .ok_or_else(|| WebError::new("invalid_params", "invalid expected Foundry build identity"))?)
        } else {
            None
        };
        if mode == "foundry" && self.driver.has_active_session() {
            return Err(WebError::new("start_failed", crate::driver::FOUNDRY_ACTIVE_SESSION));
        }
        self.revoke_owned_session();
        self.active = false;
        self.rpc_env = params.get("rpc_env").and_then(Value::as_str).map(str::to_string);
        self.storage_slots = vec![U256::ZERO];
        let mut build_identity = None;
        let started = if owned {
            let (rpc, active) = self.owned_bridge.as_ref().expect("validated owned bridge").session();
            self.owned_session = Some(active);
            self.driver.start_owned_replay(
                params["tx_hash"].as_str().unwrap_or_default(),
                params.get("build_info_path").and_then(Value::as_str), rpc,
            ).map(|_| ())
        } else if mode == "foundry" {
            let options = StartOptions {
                match_function: params.get("match").and_then(Value::as_str).map(str::to_string),
                safe_foundry: true,
                pause_at_entry: params.get("pause_at_entry").and_then(Value::as_bool).unwrap_or(true),
                breakpoints: launch,
                ..StartOptions::default()
            };
            let target = params["target_path"].as_str().unwrap_or_default().to_string();
            self.driver.start_foundry_launch(&target, options, identity_requested.then_some(expected_identity))
                .map(|(_, identity)| { build_identity = identity; })
        } else if mode == "fork" {
            let text_of = |key: &str| params.get(key).and_then(Value::as_str).map(str::to_string);
            let value = word(params.get("value").unwrap_or(&Value::String("0".to_string())), "value")?;
            let gas_price = word(&params["gas_price"], "gas_price")?;
            let gas = params.get("gas").and_then(Value::as_u64).unwrap_or(3_000_000);
            self.driver
                .start_fork(
                    params["block_number"].as_u64().unwrap_or_default(),
                    &text_of("rpc_env").unwrap_or_default(),
                    &text_of("to").unwrap_or_default(),
                    &text_of("caller").unwrap_or_default(),
                    &text_of("data").unwrap_or_else(|| "0x".to_string()),
                    value,
                    U256::from(gas),
                    Some(gas_price),
                    params.get("nonce").and_then(Value::as_u64).map(U256::from),
                    text_of("build_info_path").as_deref(),
                )
                .map(|_| ())
        } else {
            let text_of = |key: &str| params.get(key).and_then(Value::as_str).map(str::to_string);
            self.driver
                .start_replay(text_of("tx_hash").as_deref(), text_of("rpc_env").as_deref(), text_of("build_info_path").as_deref(), text_of("capture_path").as_deref(), None)
                .map(|_| ())
        };
        match started.and_then(|_| {
            self.active = true;
            self.snapshot(&Map::new()).map_err(|error| DriverError::new(error.message))
        }) {
            Ok(mut snapshot) => {
                if let Some(identity) = build_identity {
                    snapshot.set("build_identity", Json::from(identity));
                    snapshot.set("automatic_breakpoints", Json::Arr(self.driver.automatic_foundry_breakpoints()
                        .iter().copied().map(Json::from).collect()));
                }
                Ok(snapshot)
            }
            Err(error) => {
                self.active = false;
                self.revoke_owned_session();
                self.driver.stop();
                Err(WebError::new("start_failed", self.message(&error.message)))
            }
        }
    }

    fn pane(&self, outcome: Result<Json, DriverError>) -> Json {
        match outcome.map_err(|error| error.message).and_then(|value| json_value(&value).map_err(|error| error.message)) {
            Ok(value) => value,
            Err(message) => Json::obj([("error", Json::obj([("code", Json::from("pane_unavailable")), ("message", Json::from(self.message(&message)))]))]),
        }
    }

    fn snapshot(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &["memoryOffset", "storageSlots", "sourceStart", "aroundPc"], &[])?;
        let offset = integer(params.get("memoryOffset").unwrap_or(&Value::String("0".to_string())), "memoryOffset", MAX_MEMORY as i64, 0, true)? as usize;
        let mut slots = self.storage_slots.clone();
        if let Some(raw) = params.get("storageSlots") {
            let Value::Array(items) = raw else {
                return Err(WebError::new("invalid_params", "storageSlots must contain at most 64 decimal strings"));
            };
            if items.len() > 64 {
                return Err(WebError::new("invalid_params", "storageSlots must contain at most 64 decimal strings"));
            }
            if items.iter().any(|item| !item.is_string()) {
                return Err(WebError::new("invalid_params", "storageSlots entries must be decimal strings"));
            }
            slots = items.iter().map(|item| slot_integer(item)).collect::<Result<_, _>>()?;
        }
        let around = match params.get("aroundPc") {
            Some(value) => Some(integer(value, "aroundPc", (1i64 << 32) - 1, 0, true)? as usize),
            None => None,
        };
        let source_line = match params.get("sourceStart") {
            Some(value) => Some(integer(value, "sourceStart", MAX_SAFE_INTEGER, 1, true)? as usize + 50),
            None => None,
        };
        let capabilities = self.driver.capabilities().map_err(failed)?;
        let reason = |fallback: &str| match capabilities.get("reason") {
            Some(Json::Str(text)) => text.clone(),
            _ => fallback.to_string(),
        };
        let source = if capabilities.get("source") == Some(&Json::Bool(true)) {
            let outcome = self.driver.read_source(None, source_line, 50);
            self.pane(outcome)
        } else {
            Json::obj([("available", Json::Bool(false)), ("reason", Json::from(reason("source unavailable at this pc")))])
        };
        let stack = self.driver.read_stack(0, 128);
        let stack = self.pane(stack);
        let memory = self.driver.read_memory(offset, 64);
        let memory = self.pane(memory);
        let storage = self.driver.read_storage(&slots, true, Some(64));
        let storage = self.pane(storage);
        let frames = self.driver.get_backtrace();
        let frames = self.pane(frames);
        let locals = if capabilities.get("locals") == Some(&Json::Bool(true)) {
            let outcome = self.driver.get_locals();
            self.pane(outcome)
        } else {
            Json::obj([("available", Json::Bool(false)), ("reason", Json::from(reason("locals unavailable")))])
        };
        let arguments = self.driver.get_arguments(Some(4096));
        let arguments = self.pane(arguments);
        let disassembly = self.driver.disassemble(around, 32, 64);
        let disassembly = self.pane(disassembly);
        let calldata = self.driver.read_calldata(0, 256);
        let calldata = self.pane(calldata);
        let gas = self.driver.get_gas_profile(20);
        let gas = self.pane(gas);
        let logs = self.driver.get_logs(Some(128), Some(4096));
        let logs = self.pane(logs);
        let diff = self.driver.diff_since_last_stop();
        let diff = self.pane(diff);
        let panes = Json::obj([
            ("stack", stack),
            ("memory", memory),
            ("storage", storage),
            ("frames", frames),
            ("locals", locals),
            ("arguments", arguments),
            ("disassembly", disassembly),
            ("source", source),
            ("calldata", calldata),
            ("gas", gas),
            ("logs", logs),
            ("diff", diff),
            ("output", self.output()),
        ]);
        let mut status = self.driver.status().map_err(failed)?;
        if self.execution_outcome {
            status.set("terminal_outcome", self.driver.terminal_outcome().map_err(failed)?.unwrap_or(Json::Null));
        }
        let fork = status.get("fork").cloned().unwrap_or(Json::Null);
        let breakpoints = self.driver.list_breakpoints(true).map_err(failed)?;
        let functions = Json::from(self.driver.breakpoint_functions(MAX_FUNCTIONS).unwrap_or_default());
        Ok(Json::obj([("status", status), ("capabilities", capabilities), ("panes", panes), ("breakpoints", breakpoints), ("functions", functions), ("fork", fork)]))
    }

    /// Compiler notices, launch breakpoints and how the run ended, bounded and redacted.
    fn output(&self) -> Json {
        let notices = &self.driver.notices;
        let lines: Vec<String> = notices[notices.len().saturating_sub(OUTPUT_LINES)..].iter().map(|line| self.message(line).chars().take(OUTPUT_LINE).collect()).collect();
        Json::obj([("lines", Json::from(lines)), ("truncated", Json::Bool(notices.len() > OUTPUT_LINES))])
    }

    fn navigate(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &["action", "count", "location"], &["action"])?;
        let action = choice(params, "action", &["continue", "step_opcode", "step_line", "next_line", "finish", "restart", "run_to"])?;
        let count = integer(params.get("count").unwrap_or(&Value::from(1)), "count", 1000, 1, false)?;
        if params.contains_key("count") && !["step_opcode", "step_line", "next_line"].contains(&action.as_str()) {
            return Err(WebError::new("invalid_params", "count applies only to step operations"));
        }
        if params.contains_key("location") && action != "run_to" {
            return Err(WebError::new("invalid_params", "location applies only to run_to"));
        }
        if (action == "step_line" || action == "next_line") && self.driver.capabilities().map_err(failed)?.get("source") != Some(&Json::Bool(true)) {
            return Err(WebError::new("unsupported", "source stepping is unavailable in raw bytecode"));
        }
        match action.as_str() {
            "continue" => self.driver.continue_execution(),
            "step_opcode" => self.driver.step_opcodes(count),
            "step_line" => self.driver.step_lines(count),
            "next_line" => self.driver.next_lines(count),
            "finish" => self.driver.finish_frame(),
            "restart" => {
                if self.driver.capabilities().map_err(failed)?.get("restart") != Some(&Json::Bool(true)) {
                    return Err(WebError::new("unsupported", "restart is not supported for this target"));
                }
                self.driver.restart(None)
            }
            _ => {
                let location = text(params, "location", 8192)?;
                self.driver.run_to(Some(&location), None)
            }
        }
        .map_err(failed)?;
        self.snapshot(&Map::new())
    }

    fn breakpoint(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        let action = choice(params, "action", &["add", "delete", "list", "opcode", "watch"])?;
        let allowed: &[&str] = match action.as_str() {
            "add" => &["action", "location", "condition"],
            "delete" => &["action", "id"],
            "list" => &["action"],
            "opcode" => &["action", "opcode", "condition"],
            _ => &["action", "expression"],
        };
        fields(params, allowed, &[])?;
        let condition = if params.contains_key("condition") { Some(text(params, "condition", 8192)?) } else { None };
        match action.as_str() {
            "add" => {
                let location = text(params, "location", 8192)?;
                self.driver.set_breakpoint(&location, condition, false).map_err(failed)?;
            }
            "delete" => {
                let id = integer(params.get("id").unwrap_or(&Value::Null), "id", MAX_SAFE_INTEGER, 1, true)?;
                self.driver.delete_breakpoint(id as u64).map_err(failed)?;
            }
            "opcode" => {
                let opcode = text(params, "opcode", 32)?;
                if !opcode.chars().all(|character| character.is_ascii_alphanumeric() || character == '_') {
                    return Err(WebError::new("invalid_params", "invalid opcode mnemonic"));
                }
                self.driver.set_opcode_breakpoint(&opcode, condition, false).map_err(failed)?;
            }
            "watch" => {
                let expression = text(params, "expression", 8192)?;
                self.driver.set_watchpoint(&expression, "write").map_err(failed)?;
            }
            _ => {}
        }
        let snapshot = self.snapshot(&Map::new())?;
        let breakpoints = self.driver.list_breakpoints(true).map_err(failed)?;
        Ok(Json::obj([("snapshot", snapshot), ("breakpoints", breakpoints)]))
    }

    fn evaluate(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &["expression", "keep"], &["expression"])?;
        let expression = text(params, "expression", 8192)?;
        let keep = boolean(params, "keep", false)?;
        if self.driver.capabilities().map_err(failed)?.get("solidity") != Some(&Json::Bool(true)) {
            return Err(WebError::new("unsupported", "Solidity evaluation requires matching build-info"));
        }
        let evaluation = self.driver.evaluate(&expression, keep).map_err(failed)?;
        Ok(Json::obj([("evaluation", evaluation), ("snapshot", self.snapshot(&Map::new())?)]))
    }

    fn mutate(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        let target = choice(params, "target", &["storage", "memory", "stack", "gas", "pc", "variable"])?;
        let extra = match target.as_str() {
            "storage" => Some("key"),
            "memory" => Some("offset"),
            "stack" => Some("index"),
            "variable" => Some("name"),
            _ => None,
        };
        let mut allowed = vec!["target", "value"];
        allowed.extend(extra);
        fields(params, &allowed, &["value"])?;
        let value_text = text(params, "value", 8192)?;
        let value = Value::String(value_text.clone());
        let result = match target.as_str() {
            "memory" => {
                let offset = integer(params.get("offset").unwrap_or(&Value::Null), "offset", MAX_MEMORY as i64, 0, true)? as usize;
                let data = hex_data(&value, "value", None, 4096)?;
                if offset + (data.len() - 2) / 2 > MAX_MEMORY {
                    return Err(WebError::new("invalid_params", "memory write exceeds maximum offset"));
                }
                self.driver.write_memory(offset, &data)
            }
            "variable" => {
                let name = text(params, "name", 128)?;
                let shaped = name.chars().next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || first == '$') && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '$');
                if !shaped {
                    return Err(WebError::new("invalid_params", "name must be a bare Solidity identifier"));
                }
                if self.driver.capabilities().map_err(failed)?.get("solidity") != Some(&Json::Bool(true)) {
                    return Err(WebError::new("unsupported", "variable mutation requires matching build-info"));
                }
                let value = word(&value, "value")?;
                self.driver.command(&format!("set var {name} = {value}"))
            }
            "storage" => {
                let slot = word(params.get("key").unwrap_or(&Value::Null), "key")?;
                let value = word(&value, "value")?;
                let result = self.driver.write_storage(slot, value);
                if result.is_ok() {
                    let mut slots = vec![slot];
                    for existing in &self.storage_slots {
                        if !slots.contains(existing) {
                            slots.push(*existing);
                        }
                    }
                    slots.truncate(64);
                    self.storage_slots = slots;
                }
                result
            }
            "stack" => {
                let index = integer(params.get("index").unwrap_or(&Value::Null), "index", 1023, 0, true)? as usize;
                let value = word(&value, "value")?;
                self.driver.set_stack_slot(index, value)
            }
            "gas" => {
                let gas = bounded_word(&value, (U256::from(1u8) << 64) - U256::from(1u8))?;
                self.driver.set_gas(gas.to::<u64>())
            }
            _ => {
                let pc = bounded_word(&value, (U256::from(1u8) << 32) - U256::from(1u8))?;
                self.driver.set_pc(pc.to::<usize>())
            }
        }
        .map_err(failed)?;
        Ok(Json::obj([("mutation", result), ("snapshot", self.snapshot(&Map::new())?)]))
    }

    fn command(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &["text"], &["text"])?;
        let raw = text(params, "text", 8192)?;
        let mut command = crate::commands::parsing::python_strip(&raw).to_string();
        if command.is_empty() {
            return Err(WebError::new("invalid_params", "text must contain a command"));
        }
        let cheat = cheat_name(&command);
        if let Some(name) = &cheat {
            if !STATE_CHEATS.contains(&name.as_str()) {
                return Err(WebError::new("unsupported", "only allowlisted state-only vm cheats are supported"));
            }
        } else {
            let head = crate::commands::parsing::split_verb(&command).0;
            if !(["asm", "assembly", "yul"].contains(&head) || crate::assembly::parser::has_builtin_head(&command)) {
                return Err(WebError::new("unsupported", "command accepts only Yul/asm and allowlisted vm cheats"));
            }
        }
        if cheat.is_none() && crate::assembly::parser::has_builtin_head(&command) {
            command = format!("asm {command}");
        }
        let result = self.driver.command(&command).map_err(failed)?;
        Ok(Json::obj([("command", result), ("snapshot", self.snapshot(&Map::new())?)]))
    }

    fn export_capture(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &[], &[])?;
        self.driver.export_capture().map_err(failed)
    }

    fn shutdown(&mut self, params: &Map<String, Value>) -> Result<Json, WebError> {
        fields(params, &[], &[])?;
        self.revoke_owned_session();
        self.driver.stop();
        self.active = false;
        self.closed = true;
        Ok(Json::obj([("shutdown", Json::Bool(true))]))
    }
}

/// `integer(slot, "storageSlots", 2**256 - 1, strings=True)`.
fn slot_integer(value: &Value) -> Result<U256, WebError> {
    let invalid = || WebError::new("invalid_params", format!("storageSlots must be an integer between 0 and {}", U256::MAX));
    match value.as_str() {
        Some(text) if !text.is_empty() && text.len() <= 78 && text.bytes().all(|byte| byte.is_ascii_digit()) => U256::from_str_radix(text, 10).map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

/// `word(value, maximum=...)`.
fn bounded_word(value: &Value, maximum: U256) -> Result<U256, WebError> {
    let parsed = word(value, "value")?;
    if parsed > maximum {
        return Err(WebError::new("invalid_params", format!("value must be an integer between 0 and {maximum}")));
    }
    Ok(parsed)
}

/// `re.fullmatch(r"vm\.([A-Za-z][A-Za-z0-9_]*)\s*\((.*)\)", command, re.DOTALL)`.
fn cheat_name(command: &str) -> Option<String> {
    let rest = command.strip_prefix("vm.")?;
    let first = rest.chars().next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let end = rest.find(|character: char| !(character.is_ascii_alphanumeric() || character == '_')).unwrap_or(rest.len());
    let after = rest[end..].trim_start_matches(|character: char| character.is_whitespace());
    (after.starts_with('(') && after.ends_with(')')).then(|| rest[..end].to_string())
}

/// One request line to one response line, as `serve` writes it.
pub fn handle_line(line: &[u8], service: &mut WebService) -> String {
    let mut request_id = String::new();
    let response = match std::str::from_utf8(line).map_err(|_| WebError::new("invalid_request", "invalid JSON request")).and_then(super::jsonl::parse_request) {
        Err(error) => error_response("", error.code, &error.message),
        Ok(request) => {
            if let Some(Value::String(id)) = request.get("id") {
                if id.chars().count() <= 256 {
                    request_id = id.clone();
                }
            }
            match service.dispatch(&request) {
                Ok(result) => Json::obj([("id", Json::from(request_id.clone())), ("result", result)]),
                Err(error) => {
                    let message = if error.code == "operation_failed" { service.message(&error.message) } else { error.message.clone() };
                    error_response(&request_id, error.code, &message)
                }
            }
        }
    };
    let encoded = response.dumps();
    if encoded.len() + 1 > MAX_RESPONSE_BYTES {
        // Python's fallback uses `json.dumps` with its default separators.
        return error_response(&request_id, "response_too_large", "response exceeds maximum JSONL byte length").dumps_spaced();
    }
    encoded
}

fn error_response(request_id: &str, code: &str, message: &str) -> Json {
    Json::obj([("id", Json::from(request_id)), ("error", Json::obj([("code", Json::from(code)), ("message", Json::from(message))]))])
}

/// The same authenticated pipe carries one internal RPC exchange while a JSONL
/// request is dispatched. No callback is installed for the legacy stdio worker.
pub fn serve_owned(bridge: super::owned_rpc::RpcBridge) -> std::io::Result<()> {
    let mut service = WebService::with_owned_bridge(bridge.clone());
    let result = (|| {
        while !service.closed {
            let Some((line, oversized)) = bridge.read_request()? else { break };
            let request_id = if oversized { None } else {
                std::str::from_utf8(&line).ok()
                    .and_then(|text| super::jsonl::parse_request(text).ok())
                    .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_owned))
            };
            let request_guard = bridge.enter(request_id.as_deref());
            let response = if oversized {
                error_response("", "invalid_request", "request exceeds maximum JSONL byte length").dumps()
            } else {
                handle_line(&line, &mut service)
            };
            drop(request_guard);
            bridge.write_response(&response)?;
        }
        Ok(())
    })();
    service.revoke_owned_session();
    bridge.revoke();
    service.driver.stop();
    result
}

/// `serve`: read lines, answer each, stop on EOF or shutdown, then stop the driver.
pub fn serve<R: BufRead, W: Write>(input: &mut R, output: &mut W) -> std::io::Result<()> {
    let mut service = WebService::new();
    let result = (|| {
        while !service.closed {
            let Some((line, oversized)) = super::jsonl::read_line(input, MAX_REQUEST_BYTES)? else { break };
            let response = if oversized {
                error_response("", "invalid_request", "request exceeds maximum JSONL byte length").dumps()
            } else {
                handle_line(&line, &mut service)
            };
            output.write_all(response.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        Ok(())
    })();
    service.driver.stop();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_replay_cannot_be_requested_on_legacy_stdio() {
        let mut service = WebService::new();
        let response = service.start(&serde_json::json!({
            "mode":"replay", "tx_hash":format!("0x{}", "11".repeat(32)), "rpc_capability":true
        }).as_object().unwrap().clone()).unwrap_err();
        assert_eq!(response.code, "invalid_params");
        assert!(response.message.contains("worker pipe"));
        let hello = service.hello(&Map::new()).unwrap();
        assert!(hello.get("capabilities").and_then(|capabilities| capabilities.get("owned_replay_rpc")).is_none());
    }

    #[test]
    fn redacts_urls_like_the_python_regex() {
        assert_eq!(redact_urls("failed at http://node:8545/key ok"), "failed at [endpoint redacted] ok");
        assert_eq!(redact_urls("x wss://a.b/c\"d"), "x [endpoint redacted]\"d");
        assert_eq!(redact_urls("_http://a"), "_http://a");
        assert_eq!(redact_urls("1http://a"), "1http://a");
        assert_eq!(redact_urls("no scheme here://"), "no scheme here://");
        assert_eq!(redact_urls("a-b+c.d://x y"), "[endpoint redacted] y");
        assert_eq!(redact_urls("é://z"), "é://z");
        assert_eq!(redact_urls("ab://"), "ab://");
    }

    #[test]
    fn cheat_names_follow_the_python_pattern() {
        assert_eq!(cheat_name("vm.warp(77)").as_deref(), Some("warp"));
        assert_eq!(cheat_name("vm.deal (a, 1)").as_deref(), Some("deal"));
        assert_eq!(cheat_name("vm.warp(77) + 1"), None);
        assert_eq!(cheat_name("vm._x()"), None);
    }
}
