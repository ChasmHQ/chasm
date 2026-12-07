//! `chasm mcp`: the Model Context Protocol server over stdio, natively.
//!
//! Ported from `src/chasm_debugger/mcp_server/tools.py` and the parts of the Python MCP
//! SDK (2.2.0) and pydantic (2.13) the server shows a client: the JSON-RPC envelope, the
//! `initialize` handshake and gate, `tools/list`, and `tools/call` with pydantic's
//! argument coercion and its validation-error text. Each tool result is the driver's
//! dict pretty-printed as pydantic prints it, inside one text content block.
//!
//! The SDK answers requests concurrently; the native server answers them in arrival
//! order, which is what a client that waits for each response observes either way.

pub mod tools;

use std::io::{BufRead, Write};

use revm::primitives::U256;
use serde_json::{Map, Value};

use crate::driver::{DebugDriver, DriverError, DriverResult, StartOptions};
use crate::web::json::Json;

pub const INSTRUCTIONS: &str = "chasm: a gdb-style Solidity/EVM debugger running on REVM.\n\nWorkflow: chasm_start_session (a web3.py driver script or a .t.sol Foundry test)\nloads and compiles the target and stops at the first contract instruction.\nThen navigate (chasm_continue / chasm_step_opcodes / chasm_run_to), inspect with\nwindowed reads (chasm_read_memory, chasm_disassemble, chasm_read_source), evaluate\nSolidity against the paused frame (chasm_evaluate), and mutate live state\n(chasm_write_storage, chasm_set_stack_slot, chasm_set_gas).\n\nEvery navigation tool returns the same stop report (pc, opcode, gas, stack top,\nstack delta since the previous stop), so you always know where you are in one\ncall. Results that can exceed your context are windowed and carry\n`truncated: true` \u{2014} narrow the offset instead of asking for more.\n\nUnlike a human at a terminal you cannot scroll or watch panes: rely on\nchasm_diff_since_last_stop after each step to see what changed (stack pushes /\npops with values, changed memory ranges, gas spent).\n";

const HANDSHAKE_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const LATEST_VERSION: &str = "2025-11-25";
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// A tool argument's declared type, as the Python signature annotates it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Str,
    OptInt,
    OptStr,
    OptNumber,
    OptIntList,
    OptStrList,
}

pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    /// The JSON default, or `None` when the argument is required.
    pub default: Option<&'static str>,
}

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub params: &'static [Param],
}

/// A validated argument.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    None,
    Bool(bool),
    /// Python ints are unbounded; the tools only take ones that fit, and saturate past.
    Int(i128),
    Str(String),
    Number(f64),
    IntList(Vec<i128>),
    StrList(Vec<String>),
}

impl Arg {
    fn int(&self) -> Option<i128> {
        match self {
            Arg::Int(value) => Some(*value),
            _ => None,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Arg::Str(text) => Some(text),
            _ => None,
        }
    }
}

// -- pydantic's lax-mode coercion -------------------------------------------------

/// One `ValidationError` line pair.
struct Issue {
    location: String,
    message: &'static str,
    kind: &'static str,
    input: Value,
}

/// `str(int)` for a JSON integer, `repr(float)` for a JSON float.
fn python_number(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    let value = number.as_f64().unwrap_or(0.0);
    python_float_repr(value)
}

/// Python's `repr(float)`: shortest round-trip, `e+NN` past 1e16, `.0` on integral values.
fn python_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let shortest = format!("{value:e}");
    let (mantissa, exponent) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-5..16).contains(&exponent) {
        let plain = format!("{value}");
        if plain.contains('.') || plain.contains("inf") || plain.contains("NaN") { plain } else { format!("{plain}.0") }
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exponent.abs())
    }
}

/// pydantic's `input_value=` repr, truncated as pydantic truncates it.
fn input_repr(value: &Value) -> String {
    fn repr(value: &Value) -> String {
        match value {
            Value::Null => "None".to_string(),
            Value::Bool(true) => "True".to_string(),
            Value::Bool(false) => "False".to_string(),
            Value::Number(number) => python_number(number),
            Value::String(text) => crate::cheatcodes::util::str_repr(text),
            Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
            Value::Object(object) => format!("{{{}}}", object.iter().map(|(key, child)| format!("{}: {}", crate::cheatcodes::util::str_repr(key), repr(child))).collect::<Vec<_>>().join(", ")),
        }
    }
    let text = repr(value);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > 50 {
        let head: String = chars[..25].iter().collect();
        let tail: String = chars[chars.len() - 24..].iter().collect();
        format!("{head}...{tail}")
    } else {
        text
    }
}

fn input_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// pydantic's string-to-int: strip whitespace, optional sign, digits with single
/// underscores between them, optionally a `.` and zeros.
fn parse_int_text(text: &str) -> Option<i128> {
    let trimmed = text.trim_matches(|character: char| character.is_whitespace());
    let (sign, body) = match trimmed.as_bytes().first() {
        Some(b'-') => (-1, &trimmed[1..]),
        Some(b'+') => (1, &trimmed[1..]),
        _ => (1, trimmed),
    };
    let (whole, fraction) = match body.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (body, None),
    };
    if let Some(fraction) = fraction {
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte == b'0') {
            return None;
        }
    }
    if whole.is_empty() || whole.starts_with('_') || whole.ends_with('_') || whole.contains("__") || !whole.bytes().all(|byte| byte.is_ascii_digit() || byte == b'_') {
        return None;
    }
    let digits: String = whole.chars().filter(|character| *character != '_').collect();
    let value: i128 = digits.parse().unwrap_or(i128::MAX);
    Some(sign * value)
}

fn coerce_int(value: &Value, location: String, issues: &mut Vec<Issue>) -> Option<i128> {
    let issue = |message, kind| Issue { location: location.clone(), message, kind, input: value.clone() };
    match value {
        Value::Bool(flag) => Some(i128::from(*flag)),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                return Some(i128::from(value));
            }
            if let Some(value) = number.as_u64() {
                return Some(i128::from(value));
            }
            let float = number.as_f64().unwrap_or(0.0);
            if float.fract() != 0.0 {
                issues.push(issue("Input should be a valid integer, got a number with a fractional part", "int_from_float"));
                None
            } else if float.abs() >= 9.223372036854776e18 {
                issues.push(issue("Unable to parse input string as an integer, exceeded maximum size", "int_parsing_size"));
                None
            } else {
                Some(float as i128)
            }
        }
        Value::String(text) => match parse_int_text(text) {
            Some(value) => Some(value),
            None => {
                issues.push(issue("Input should be a valid integer, unable to parse string as an integer", "int_parsing"));
                None
            }
        },
        _ => {
            issues.push(issue("Input should be a valid integer", "int_type"));
            None
        }
    }
}

fn coerce_bool(value: &Value, location: String, issues: &mut Vec<Issue>) -> Option<bool> {
    let issue = |message, kind| Issue { location: location.clone(), message, kind, input: value.clone() };
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => {
            let float = number.as_f64().unwrap_or(f64::NAN);
            if number.is_f64() && float.fract() != 0.0 {
                issues.push(issue("Input should be a valid boolean", "bool_type"));
                None
            } else if float == 0.0 {
                Some(false)
            } else if float == 1.0 {
                Some(true)
            } else {
                issues.push(issue("Input should be a valid boolean, unable to interpret input", "bool_parsing"));
                None
            }
        }
        Value::String(text) => match text.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            _ => {
                issues.push(issue("Input should be a valid boolean, unable to interpret input", "bool_parsing"));
                None
            }
        },
        _ => {
            issues.push(issue("Input should be a valid boolean", "bool_type"));
            None
        }
    }
}

fn coerce_str(value: &Value, location: String, issues: &mut Vec<Issue>) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        _ => {
            issues.push(Issue { location, message: "Input should be a valid string", kind: "string_type", input: value.clone() });
            None
        }
    }
}

fn coerce_number(value: &Value, location: String, issues: &mut Vec<Issue>) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let cleaned: String = text.trim().chars().filter(|character| *character != '_').collect();
            match cleaned.to_lowercase().parse::<f64>() {
                Ok(value) => Some(value),
                Err(_) => {
                    issues.push(Issue { location, message: "Input should be a valid number, unable to parse string as a number", kind: "float_parsing", input: value.clone() });
                    None
                }
            }
        }
        _ => {
            issues.push(Issue { location, message: "Input should be a valid number", kind: "float_type", input: value.clone() });
            None
        }
    }
}

/// `FuncMetadata.pre_parse_json`: a string given to a non-`str` field is tried as JSON
/// first, and replaced when it parses to anything but a string or a number.
fn pre_parse(kind: Kind, value: &Value) -> Value {
    if kind == Kind::Str {
        return value.clone();
    }
    let Value::String(text) = value else { return value.clone() };
    match serde_json::from_str::<Value>(text) {
        Ok(parsed @ (Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_))) => parsed,
        _ => value.clone(),
    }
}

fn validate(tool: &Tool, arguments: &Map<String, Value>) -> Result<Vec<Arg>, String> {
    let mut issues = Vec::new();
    let mut values = Vec::with_capacity(tool.params.len());
    for param in tool.params {
        let location = param.name.to_string();
        let Some(raw) = arguments.get(param.name) else {
            match param.default {
                None => {
                    issues.push(Issue { location, message: "Field required", kind: "missing", input: Value::Object(arguments.clone()) });
                    values.push(Arg::None);
                }
                Some(default) => values.push(default_arg(param.kind, default)),
            }
            continue;
        };
        let value = pre_parse(param.kind, raw);
        let optional = matches!(param.kind, Kind::OptInt | Kind::OptStr | Kind::OptNumber | Kind::OptIntList | Kind::OptStrList);
        if optional && value.is_null() {
            values.push(Arg::None);
            continue;
        }
        let arg = match param.kind {
            Kind::Bool => coerce_bool(&value, location, &mut issues).map(Arg::Bool),
            Kind::Int | Kind::OptInt => coerce_int(&value, location, &mut issues).map(Arg::Int),
            Kind::Str | Kind::OptStr => coerce_str(&value, location, &mut issues).map(Arg::Str),
            Kind::OptNumber => coerce_number(&value, location, &mut issues).map(Arg::Number),
            Kind::OptIntList | Kind::OptStrList => match &value {
                Value::Array(items) => {
                    let before = issues.len();
                    if param.kind == Kind::OptIntList {
                        let parsed: Vec<Option<i128>> = items.iter().enumerate().map(|(index, item)| coerce_int(item, format!("{location}.{index}"), &mut issues)).collect();
                        (issues.len() == before).then(|| Arg::IntList(parsed.into_iter().flatten().collect()))
                    } else {
                        let parsed: Vec<Option<String>> = items.iter().enumerate().map(|(index, item)| coerce_str(item, format!("{location}.{index}"), &mut issues)).collect();
                        (issues.len() == before).then(|| Arg::StrList(parsed.into_iter().flatten().collect()))
                    }
                }
                _ => {
                    issues.push(Issue { location, message: "Input should be a valid list", kind: "list_type", input: value.clone() });
                    None
                }
            },
        };
        values.push(arg.unwrap_or(Arg::None));
    }
    if issues.is_empty() {
        return Ok(values);
    }
    let count = issues.len();
    let mut text = format!("{count} validation error{} for {}Arguments", if count == 1 { "" } else { "s" }, tool.name);
    for issue in issues {
        text.push_str(&format!(
            "\n{}\n  {} [type={}, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/2.13/v/{}",
            issue.location,
            issue.message,
            issue.kind,
            input_repr(&issue.input),
            input_type(&issue.input),
            issue.kind
        ));
    }
    Err(text)
}

fn default_arg(kind: Kind, default: &str) -> Arg {
    match (kind, default) {
        (_, "null") => Arg::None,
        (Kind::Bool, text) => Arg::Bool(text == "true"),
        (Kind::Int | Kind::OptInt, text) => Arg::Int(text.parse().unwrap_or(0)),
        (_, text) => Arg::Str(serde_json::from_str::<String>(text).unwrap_or_default()),
    }
}

// -- the tools ------------------------------------------------------------------

fn clamp_usize(value: i128) -> usize {
    value.clamp(0, usize::MAX as i128) as usize
}

fn word_arg(value: i128) -> U256 {
    if value >= 0 { U256::from(value as u128) } else { U256::ZERO.wrapping_sub(U256::from(value.unsigned_abs())) }
}

/// `int(value)` arguments the driver takes as non-negative: Python would raise at the
/// engine boundary for a negative one; the native driver reports the same refusal.
fn non_negative(value: i128, what: &str) -> Result<usize, DriverError> {
    usize::try_from(value).map_err(|_| DriverError::raised("OverflowError", format!("can't convert negative int to unsigned ({what}={value})")))
}

fn call_tool(driver: &mut DebugDriver, name: &str, args: &[Arg]) -> DriverResult {
    let int = |index: usize| args[index].int().unwrap_or(0);
    let text = |index: usize| args[index].text().map(str::to_string);
    match name {
        "chasm_start_session" => {
            let options = StartOptions {
                solc: text(3),
                match_function: text(5),
                match_contract: text(6),
                safe_foundry: false,
                pause_at_entry: true,
                breakpoints: Vec::new(),
                provenance: matches!(args[9], Arg::Bool(true)),
            };
            let target = text(0).unwrap_or_default();
            let mut report = driver.start(&target, options)?;
            if let Some(reference) = text(8).filter(|reference| !reference.is_empty()) {
                let verdict = driver.check_parity(&reference, None)?;
                if verdict.get("match") != Some(&Json::Bool(true)) {
                    let field = |key: &str| match verdict.get(key) {
                        Some(Json::Int(digits)) => digits.parse::<u64>().unwrap_or(0),
                        _ => 0,
                    };
                    let contract = match verdict.get("contract") {
                        Some(Json::Str(name)) => name.clone(),
                        _ => String::new(),
                    };
                    driver.stop();
                    return Err(DriverError::new(format!(
                        "bytecode parity failed for {contract}: first divergence at 0x{:04x} (compiled {}B, reference {}B); rebuild with the deployed solc version and flags \u{2014} every pc past the divergence describes a different program",
                        field("first_diff_offset"),
                        field("compiled_size"),
                        field("reference_size"),
                    )));
                }
                report.set("parity", verdict);
            }
            Ok(report)
        }
        "chasm_start_replay" => driver.start_replay(text(0).as_deref(), text(1).as_deref(), text(2).as_deref(), text(3).as_deref(), text(4).as_deref()),
        "chasm_start_fork" => {
            let optional_word = |index: usize| match &args[index] {
                Arg::Int(value) if *value >= 0 => Some(word_arg(*value)),
                Arg::Int(value) => Some(word_arg(*value)),
                _ => None,
            };
            // `_fork_transaction` refuses negative quantities with its own text.
            for index in [5, 6, 7, 8] {
                if let Arg::Int(value) = &args[index] {
                    if *value < 0 {
                        return Err(DriverError::new("driver quantities must be non-negative and gas must be positive"));
                    }
                }
            }
            if int(6) <= 0 {
                return Err(DriverError::new("driver quantities must be non-negative and gas must be positive"));
            }
            driver.start_fork(
                u64::try_from(int(0)).map_err(|_| DriverError::raised("ForkError", "invalid block_number: expected unsigned integer"))?,
                &text(1).unwrap_or_default(),
                &text(2).unwrap_or_default(),
                &text(3).unwrap_or_default(),
                &text(4).unwrap_or_default(),
                word_arg(int(5)),
                word_arg(int(6)),
                optional_word(7),
                optional_word(8),
                text(9).as_deref(),
            )
        }
        "chasm_fork_info" => driver.fork_info(),
        "chasm_stop_session" => Ok(driver.stop()),
        "chasm_restart_session" => match &args[0] {
            Arg::StrList(items) => driver.restart(Some(items)),
            _ => driver.restart(None),
        },
        "chasm_continue" => driver.continue_execution(),
        "chasm_step_opcodes" => driver.step_opcodes(int(0).clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        "chasm_step_lines" => driver.step_lines(int(0).clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        "chasm_next_lines" => driver.next_lines(int(0).clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        "chasm_finish_frame" => driver.finish_frame(),
        "chasm_run_to" => {
            let pc = match &args[1] {
                Arg::Int(value) => Some(non_negative(*value, "pc")?),
                _ => None,
            };
            driver.run_to(text(0).as_deref(), pc)
        }
        "chasm_get_status" => driver.status(),
        "chasm_diff_since_last_stop" => driver.diff_since_last_stop(),
        "chasm_read_memory" => driver.read_memory(clamp_usize(int(0)), clamp_usize(int(1))),
        "chasm_read_stack" => driver.read_stack(clamp_usize(int(0)), clamp_usize(int(1))),
        "chasm_read_storage" => {
            let slots: Vec<U256> = match &args[0] {
                Arg::IntList(items) => items.iter().map(|slot| word_arg(*slot)).collect(),
                _ => Vec::new(),
            };
            driver.read_storage(&slots, matches!(args[1], Arg::Bool(true)), None)
        }
        "chasm_read_calldata" => driver.read_calldata(clamp_usize(int(0)), clamp_usize(int(1))),
        "chasm_get_backtrace" => driver.get_backtrace(),
        "chasm_get_locals" => driver.get_locals(),
        "chasm_get_arguments" => driver.get_arguments(None),
        "chasm_disassemble" => {
            let around = match &args[0] {
                Arg::Int(value) => Some(non_negative(*value, "around_pc")?),
                _ => None,
            };
            driver.disassemble(around, clamp_usize(int(1)), clamp_usize(int(2)))
        }
        "chasm_read_source" => {
            let around = match &args[1] {
                Arg::Int(value) if *value > 0 => Some(*value as usize),
                _ => None,
            };
            driver.read_source(text(0).as_deref(), around, clamp_usize(int(2)))
        }
        "chasm_get_gas_profile" => driver.get_gas_profile(clamp_usize(int(0))),
        "chasm_get_logs" => driver.get_logs(None, None),
        "chasm_list_contracts" => driver.list_contracts(),
        "chasm_list_functions" => driver.list_functions(text(0).as_deref()),
        "chasm_find_bytes" => driver.find_bytes(&text(0).unwrap_or_default(), &text(1).unwrap_or_default(), int(2).clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        "chasm_set_breakpoint" => driver.set_breakpoint(&text(0).unwrap_or_default(), text(1), matches!(args[2], Arg::Bool(true))),
        "chasm_set_opcode_breakpoint" => driver.set_opcode_breakpoint(&text(0).unwrap_or_default(), text(1), matches!(args[2], Arg::Bool(true))),
        "chasm_list_breakpoints" => driver.list_breakpoints(false),
        "chasm_delete_breakpoint" => match u64::try_from(int(0)) {
            Ok(id) => driver.delete_breakpoint(id),
            Err(_) => Err(DriverError::new(format!("no breakpoint {}", int(0)))),
        },
        "chasm_set_watchpoint" => driver.set_watchpoint(&text(0).unwrap_or_default(), &text(1).unwrap_or_default()),
        "chasm_evaluate" => driver.evaluate(&text(0).unwrap_or_default(), matches!(args[1], Arg::Bool(true))),
        "chasm_set_gas" => driver.set_gas(u64::try_from(int(0)).map_err(|_| DriverError::raised("OverflowError", "gas must be a non-negative 64-bit value"))?),
        "chasm_set_stack_slot" => driver.set_stack_slot(non_negative(int(0), "index")?, word_arg(int(1))),
        "chasm_write_memory" => driver.write_memory(non_negative(int(0), "offset")?, &text(1).unwrap_or_default()),
        "chasm_write_storage" => driver.write_storage(word_arg(int(0)), word_arg(int(1))),
        "chasm_set_pc" => driver.set_pc(non_negative(int(0), "pc")?),
        "chasm_command" => driver.command(&text(0).unwrap_or_default()),
        "chasm_set_provenance" => driver.set_provenance(matches!(args[0], Arg::Bool(true))),
        "chasm_why_stack" => driver.why_stack(int(0).clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        "chasm_export_trace" => driver.export_trace(text(0).as_deref(), int(1).clamp(i64::MIN as i128, i64::MAX as i128) as i64, int(2).clamp(i64::MIN as i128, i64::MAX as i128) as i64),
        "chasm_check_parity" => driver.check_parity(&text(0).unwrap_or_default(), text(1).as_deref()),
        _ => Err(DriverError::new(format!("Unknown tool: {name}"))),
    }
}

// -- the protocol -----------------------------------------------------------------

pub struct McpServer {
    driver: DebugDriver,
    initialized: bool,
    execution_outcome: bool,
}

impl Default for McpServer {
    fn default() -> Self {
        Self::new()
    }
}

fn tool_listing() -> Json {
    let tools = tools::TOOLS
        .iter()
        .map(|tool| {
            let mut properties = Vec::new();
            for param in tool.params {
                let title: String = param.name.split('_').map(|word| {
                    let mut characters = word.chars();
                    characters.next().map(|first| first.to_uppercase().collect::<String>() + characters.as_str()).unwrap_or_default()
                }).collect::<Vec<_>>().join(" ");
                let scalar = |kind: &str| Json::obj([("type", Json::from(kind))]);
                let any_of = |inner: Json| Json::obj([("anyOf", Json::Arr(vec![inner, scalar("null")]))]);
                let mut schema = match param.kind {
                    Kind::Bool => Json::Obj(vec![]),
                    Kind::Int => Json::Obj(vec![]),
                    Kind::Str => Json::Obj(vec![]),
                    Kind::OptInt => any_of(scalar("integer")),
                    Kind::OptStr => any_of(scalar("string")),
                    Kind::OptNumber => any_of(scalar("number")),
                    Kind::OptIntList => any_of(Json::obj([("items", scalar("integer")), ("type", Json::from("array"))])),
                    Kind::OptStrList => any_of(Json::obj([("items", scalar("string")), ("type", Json::from("array"))])),
                };
                if let Some(default) = param.default {
                    schema.set("default", Json::from(&serde_json::from_str::<Value>(default).unwrap_or(Value::Null)));
                }
                schema.set("title", Json::from(title));
                match param.kind {
                    Kind::Bool => schema.set("type", Json::from("boolean")),
                    Kind::Int => schema.set("type", Json::from("integer")),
                    Kind::Str => schema.set("type", Json::from("string")),
                    _ => {}
                }
                properties.push((param.name.to_string(), schema));
            }
            let required: Vec<Json> = tool.params.iter().filter(|param| param.default.is_none()).map(|param| Json::from(param.name)).collect();
            let mut schema = Json::obj([("properties", Json::Obj(properties))]);
            if !required.is_empty() {
                schema.set("required", Json::Arr(required));
            }
            schema.set("type", Json::from("object"));
            schema.set("title", Json::from(format!("{}Arguments", tool.name)));
            Json::obj([("description", Json::from(tool.description)), ("inputSchema", schema), ("name", Json::from(tool.name))])
        })
        .collect();
    Json::obj([("tools", Json::Arr(tools))])
}

fn text_result(text: String, is_error: bool) -> Json {
    Json::obj([("content", Json::Arr(vec![Json::obj([("text", Json::from(text)), ("type", Json::from("text"))])])), ("isError", Json::Bool(is_error))])
}

impl McpServer {
    pub fn new() -> Self {
        Self { driver: DebugDriver::new(), initialized: false, execution_outcome: false }
    }

    /// One inbound JSON-RPC message to at most one response line.
    pub fn handle(&mut self, line: &str) -> Option<Json> {
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(line) else { return None };
        if message.get("jsonrpc") != Some(&Value::String("2.0".to_string())) {
            return None;
        }
        let method = message.get("method").and_then(Value::as_str)?.to_string();
        let params = message.get("params");
        if params.is_some_and(|params| !params.is_object() && !params.is_null()) {
            return None;
        }
        let id = match message.get("id") {
            None => {
                if method == "notifications/initialized" {
                    self.initialized = true;
                }
                return None;
            }
            Some(id @ (Value::String(_) | Value::Number(_))) if !id.as_f64().is_some_and(|value| value.fract() != 0.0) => Json::from(id),
            Some(_) => return None,
        };
        let empty = Map::new();
        let params = params.and_then(Value::as_object).unwrap_or(&empty);
        let outcome = self.request(&method, params);
        Some(match outcome {
            Ok(result) => Json::obj([("jsonrpc", Json::from("2.0")), ("id", id), ("result", result)]),
            Err((code, message, data)) => {
                // `ErrorData` is dumped with `exclude_unset`: no data, no key.
                let mut error = Json::obj([("code", Json::from(code)), ("message", Json::from(message))]);
                if data != Json::Null {
                    error.set("data", data);
                }
                Json::obj([("jsonrpc", Json::from("2.0")), ("id", id), ("error", error)])
            }
        })
    }

    fn request(&mut self, method: &str, params: &Map<String, Value>) -> Result<Json, (i64, String, Json)> {
        let invalid = || (INVALID_PARAMS, "Invalid request parameters".to_string(), Json::from(""));
        match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str);
                let shaped = version.is_some() && params.get("capabilities").is_some_and(Value::is_object) && params.get("clientInfo").is_some_and(|info| info.get("name").is_some_and(Value::is_string) && info.get("version").is_some_and(Value::is_string));
                if !shaped {
                    return Err(invalid());
                }
                let requested = version.unwrap_or_default();
                let negotiated = if HANDSHAKE_VERSIONS.contains(&requested) { requested } else { LATEST_VERSION };
                self.execution_outcome = params.get("capabilities")
                    .and_then(|caps| caps.get("experimental"))
                    .and_then(|caps| caps.get("chasm_execution_outcome"))
                    .and_then(Value::as_str) == Some(crate::driver::EXECUTION_OUTCOME_SCHEMA);
                let mut experimental = Json::Obj(vec![]);
                if self.execution_outcome {
                    experimental.set("chasm_execution_outcome", Json::from(crate::driver::EXECUTION_OUTCOME_SCHEMA));
                }
                self.initialized = true;
                return Ok(Json::obj([
                    (
                        "capabilities",
                        Json::obj([
                            ("experimental", experimental),
                            ("prompts", Json::obj([("listChanged", Json::Bool(false))])),
                            ("resources", Json::obj([("listChanged", Json::Bool(false)), ("subscribe", Json::Bool(false))])),
                            ("tools", Json::obj([("listChanged", Json::Bool(false))])),
                        ]),
                    ),
                    ("instructions", Json::from(INSTRUCTIONS)),
                    ("protocolVersion", Json::from(negotiated)),
                    ("serverInfo", Json::obj([("name", Json::from("chasm")), ("version", Json::from(""))])),
                ]));
            }
            "ping" => return Ok(Json::Obj(vec![])),
            "tools/list" | "tools/call" | "resources/list" | "resources/templates/list" | "resources/read" | "prompts/list" | "prompts/get" => {}
            _ => return Err((METHOD_NOT_FOUND, "Method not found".to_string(), Json::from(method))),
        }
        if !self.initialized {
            return Err(invalid());
        }
        match method {
            "tools/list" => Ok(tool_listing()),
            "resources/list" => Ok(Json::obj([("resources", Json::Arr(vec![]))])),
            "resources/templates/list" => Ok(Json::obj([("resourceTemplates", Json::Arr(vec![]))])),
            "prompts/list" => Ok(Json::obj([("prompts", Json::Arr(vec![]))])),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).ok_or_else(invalid)?;
                Err((INVALID_PARAMS, format!("Unknown resource: {uri}"), Json::obj([("uri", Json::from(uri))])))
            }
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(invalid)?;
                Err((0, format!("Unknown prompt: {name}"), Json::Null))
            }
            _ => {
                let name = params.get("name").and_then(Value::as_str).ok_or_else(invalid)?;
                let arguments = match params.get("arguments") {
                    None | Some(Value::Null) => Map::new(),
                    Some(Value::Object(object)) => object.clone(),
                    Some(_) => return Err(invalid()),
                };
                Ok(self.call(name, &arguments))
            }
        }
    }

    fn call(&mut self, name: &str, arguments: &Map<String, Value>) -> Json {
        let Some(tool) = tools::TOOLS.iter().find(|tool| tool.name == name) else {
            return text_result(format!("Unknown tool: {name}"), true);
        };
        let args = match validate(tool, arguments) {
            Ok(args) => args,
            Err(message) => return text_result(format!("Error executing tool {name}: {message}"), true),
        };
        let result = match call_tool(&mut self.driver, name, &args) {
            Ok(mut value) => {
                if self.execution_outcome && value.get("finished") == Some(&Json::Bool(true)) {
                    match self.driver.terminal_outcome() {
                        Ok(outcome) => value.set("terminal_outcome", outcome.unwrap_or(Json::Null)),
                        Err(error) => return text_result(error.for_tool(), true),
                    }
                }
                value
            }
            Err(error) => Json::obj([("error", Json::from(error.for_tool()))]),
        };
        text_result(result.pydantic_pretty(), false)
    }
}

/// Serve until EOF, one response line per request, written as the SDK writes them.
pub fn serve<R: BufRead, W: Write>(input: &mut R, output: &mut W) -> std::io::Result<()> {
    let mut server = McpServer::new();
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        if let Some(response) = server.handle(line.trim_end_matches(['\n', '\r'])) {
            output.write_all(response.pydantic().as_bytes())?;
            output.write_all(crate::rich::line_ending().as_bytes())?;
            output.flush()?;
        }
    }
    server.driver.stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_outcome_is_negotiated_without_changing_legacy_handshake() {
        let initialize = |capabilities: Value| serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2025-06-18", "capabilities":capabilities,
                "clientInfo":{"name":"fixture", "version":"1"}}
        }).to_string();
        let decode = |value: Json| serde_json::from_str::<Value>(&value.dumps()).unwrap();
        let mut legacy = McpServer::new();
        let response = decode(legacy.handle(&initialize(serde_json::json!({}))).unwrap());
        assert_eq!(response["result"]["capabilities"]["experimental"], serde_json::json!({}));
        assert!(!legacy.execution_outcome);
        let mut modern = McpServer::new();
        let response = decode(modern.handle(&initialize(serde_json::json!({"experimental":{"chasm_execution_outcome":"chasm-execution/1"}}))).unwrap());
        assert_eq!(response["result"]["capabilities"]["experimental"]["chasm_execution_outcome"], "chasm-execution/1");
        assert!(modern.execution_outcome);
        for offered in [serde_json::json!(null), serde_json::json!(true), serde_json::json!("unsupported")] {
            let mut server = McpServer::new();
            let response = decode(server.handle(&initialize(serde_json::json!({"experimental":{"chasm_execution_outcome":offered}}))).unwrap());
            assert_eq!(response["result"]["capabilities"]["experimental"], serde_json::json!({}));
            assert!(!server.execution_outcome);
        }
        let response = decode(modern.handle(&initialize(serde_json::json!({}))).unwrap());
        assert_eq!(response["result"]["capabilities"]["experimental"], serde_json::json!({}));
        assert!(!modern.execution_outcome);
    }

    #[test]
    fn negotiated_mcp_reports_terminal_outcome_but_legacy_does_not() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let bundled = root.join("examples/mainnet/synthetic-replay.json");
        let capture = if bundled.is_file() { bundled } else { root.parent().unwrap().join("debugger/examples/mainnet/synthetic-replay.json") };
        assert!(capture.is_file());
        let invoke = |server: &mut McpServer, id: u64, method: &str, params: Value| -> Value {
            let message = serde_json::json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}).to_string();
            serde_json::from_str(&server.handle(&message).expect("MCP response").dumps()).unwrap()
        };
        let tool = |server: &mut McpServer, id: u64, name: &str, arguments: Value| -> Value {
            let response = invoke(server, id, "tools/call", serde_json::json!({"name":name, "arguments":arguments}));
            assert_eq!(response["result"]["isError"], false);
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        for enabled in [false, true] {
            let mut server = McpServer::new();
            let capabilities = if enabled { serde_json::json!({"experimental":{"chasm_execution_outcome":"chasm-execution/1"}}) } else { serde_json::json!({}) };
            let init = invoke(&mut server, 1, "initialize", serde_json::json!({"protocolVersion":"2025-06-18", "capabilities":capabilities, "clientInfo":{"name":"fixture", "version":"1"}}));
            assert!(init.get("result").is_some());
            let start = tool(&mut server, 2, "chasm_start_replay", serde_json::json!({"offline":capture.to_str().unwrap()}));
            assert_eq!(start["stopped"], true);
            let mut terminal = None;
            for id in 3..19 {
                let value = tool(&mut server, id, "chasm_continue", serde_json::json!({}));
                if value["finished"] == true { terminal = Some(value); break; }
            }
            let terminal = terminal.expect("synthetic replay did not finish");
            if enabled {
                assert_eq!(terminal["terminal_outcome"]["schema"], "chasm-execution/1");
                assert_eq!(terminal["terminal_outcome"]["kind"], "success");
            } else {
                assert!(terminal.get("terminal_outcome").is_none());
            }
        }
    }

    #[test]
    fn floats_repr_like_python() {
        for (value, expected) in [(1.5, "1.5"), (1e19, "1e+19"), (-1e19, "-1e+19"), (9.2e18, "9.2e+18"), (1e15, "1000000000000000.0"), (5.0, "5.0"), (0.1, "0.1"), (1e-7, "1e-07")] {
            assert_eq!(python_float_repr(value), expected);
        }
    }

    #[test]
    fn integer_strings_follow_pydantic() {
        for (text, expected) in [("5", Some(5)), (" 5 ", Some(5)), ("5.0", Some(5)), ("5.00", Some(5)), ("-5.0", Some(-5)), ("+3", Some(3)), ("1_000", Some(1000)), (" 5_0 ", Some(50)), ("0005", Some(5)), ("  -0 ", Some(0))] {
            assert_eq!(parse_int_text(text), expected, "{text:?}");
        }
        for text in ["5.5", "5.", ".5", "-", "", "_5", "5__0", "5_", "1e3", "0x1", "true", "\u{663}", "\u{ff11}"] {
            assert_eq!(parse_int_text(text), None, "{text:?}");
        }
    }

    #[test]
    fn validation_errors_read_like_pydantic() {
        let tool = tools::TOOLS.iter().find(|tool| tool.name == "chasm_step_opcodes").unwrap();
        let arguments: Map<String, Value> = serde_json::from_str(r#"{"count": "x"}"#).unwrap();
        assert_eq!(
            validate(tool, &arguments).unwrap_err(),
            "1 validation error for chasm_step_opcodesArguments\ncount\n  Input should be a valid integer, unable to parse string as an integer [type=int_parsing, input_value='x', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.13/v/int_parsing"
        );
        let long: Map<String, Value> = serde_json::from_str(&format!(r#"{{"count": "{}"}}"#, "a".repeat(80))).unwrap();
        assert!(validate(tool, &long).unwrap_err().contains("input_value='aaaaaaaaaaaaaaaaaaaaaaaa...aaaaaaaaaaaaaaaaaaaaaaa'"));
        let list: Map<String, Value> = serde_json::from_str(r#"{"count": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23]}"#).unwrap();
        assert!(validate(tool, &list).unwrap_err().contains("input_value=[1, 2, 3, 4, 5, 6, 7, 8, ... 18, 19, 20, 21, 22, 23], input_type=list"));
    }
}
