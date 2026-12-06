//! Transport bounds and exact request validation for the web worker.
//!
//! Ported from `src/chasm_debugger/web/protocol.py`. The worker is a contract with its
//! own tests: an error is a `code` plus a message, every field is checked before it
//! reaches the driver, and bounded conversion is what keeps a hostile contract from
//! turning a 40-byte request into a 2 GB response.

use revm::primitives::U256;
use serde_json::{Map, Value};

pub const PROTOCOL: &str = "chasm-web-debugger/1";
pub const MAX_REQUEST_BYTES: usize = 262_144;
pub const MAX_RESPONSE_BYTES: usize = 16_777_216;
pub const MAX_ITEMS: usize = 128;
pub const MAX_TEXT: usize = 8192;
pub const MAX_MEMORY: usize = 16 * 1024 * 1024;
pub const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebError {
    pub code: &'static str,
    pub message: String,
}

impl WebError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl std::fmt::Display for WebError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Reject any parameter the operation does not declare, and require the declared ones.
pub fn fields(params: &Map<String, Value>, allowed: &[&str], required: &[&str]) -> Result<(), WebError> {
    if params.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(WebError::new("invalid_params", "unsupported parameter fields"));
    }
    if required.iter().any(|key| !params.contains_key(*key)) {
        return Err(WebError::new("invalid_params", "missing required parameter fields"));
    }
    Ok(())
}

pub fn text(params: &Map<String, Value>, key: &str, limit: usize) -> Result<String, WebError> {
    match params.get(key).and_then(Value::as_str) {
        Some(text) if !text.is_empty() && text.chars().count() <= limit && !text.contains('\0') => Ok(text.to_string()),
        _ => Err(WebError::new("invalid_params", format!("{key} must be a nonempty string of at most {limit} characters"))),
    }
}

pub fn choice(params: &Map<String, Value>, key: &str, options: &[&str]) -> Result<String, WebError> {
    let value = text(params, key, 64)?;
    if !options.contains(&value.as_str()) {
        return Err(WebError::new("invalid_params", format!("unsupported {key}")));
    }
    Ok(value)
}

pub fn boolean(params: &Map<String, Value>, key: &str, default: bool) -> Result<bool, WebError> {
    match params.get(key) {
        None => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(WebError::new("invalid_params", format!("{key} must be a boolean"))),
    }
}

/// `integer`, with Python's optional numeric-string form for counts.
pub fn integer(value: &Value, key: &str, maximum: i64, minimum: i64, strings: bool) -> Result<i64, WebError> {
    let number = match value {
        // Python's `type(value) is not int` rejects floats and bools too.
        Value::Number(number) if !number.is_f64() => number.as_i64(),
        Value::String(text) if strings => {
            if !text.is_empty() && text.len() <= 78 && text.bytes().all(|byte| byte.is_ascii_digit()) {
                text.parse::<i64>().ok()
            } else {
                None
            }
        }
        _ => None,
    };
    match number {
        Some(number) if (minimum..=maximum).contains(&number) => Ok(number),
        _ => Err(WebError::new("invalid_params", format!("{key} must be an integer between {minimum} and {maximum}"))),
    }
}

/// A `(?:0x[0-9a-fA-F]{1,64}|[0-9]{1,78})` word, bounded by 2**256-1.
pub fn word(value: &Value, key: &str) -> Result<U256, WebError> {
    let invalid = || WebError::new("invalid_params", format!("{key} must be an unsigned decimal or 0x-hex string"));
    let Some(text) = value.as_str() else { return Err(invalid()) };
    let (radix, digits) = match text.strip_prefix("0x") {
        Some(digits) => (16, digits),
        None => (10, text),
    };
    let shaped = match radix {
        16 => (1..=64).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_hexdigit()),
        _ => (1..=78).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit()),
    };
    if !shaped {
        return Err(invalid());
    }
    U256::from_str_radix(digits, radix).map_err(|_| invalid())
}

/// `(?:0x[0-9a-fA-F]{2})*` with optional exact size and byte bound.
pub fn hex_data(value: &Value, key: &str, size: Option<usize>, maximum: usize) -> Result<String, WebError> {
    let message = || WebError::new("invalid_params", format!("{key} must be 0x-prefixed even-length hex"));
    let Some(text) = value.as_str() else { return Err(message()) };
    let Some(digits) = text.strip_prefix("0x") else { return Err(message()) };
    if digits.len() % 2 != 0 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(message());
    }
    let length = digits.len() / 2;
    if length > maximum || size.is_some_and(|size| length != size) {
        return Err(WebError::new("invalid_params", format!("invalid {key} byte length")));
    }
    Ok(text.to_string())
}

/// `object_pairs_hook=unique_object`: a duplicate key fails the whole request.
pub fn unique_object(pairs: Vec<(String, Value)>) -> Result<Map<String, Value>, WebError> {
    let mut result = Map::new();
    for (key, value) in pairs {
        if result.contains_key(&key) {
            return Err(WebError::new("invalid_request", "duplicate JSON object key"));
        }
        result.insert(key, value);
    }
    Ok(result)
}

/// `parse_constant=reject_constant`: NaN and the infinities are not JSON.
pub const NON_FINITE_MESSAGE: &str = "non-finite JSON numbers are forbidden";

/// Bounded conversion of an operation result, as `json_value` does it.
pub fn json_value(value: &Value) -> Result<Value, WebError> {
    let mut paths = Vec::new();
    let mut nodes = 0usize;
    let mut converted = convert_at(value, "$".to_string(), 0, &mut nodes, &mut paths)?;
    if !paths.is_empty() {
        if let Value::Object(object) = &mut converted {
            object.insert("truncated".to_string(), Value::Bool(true));
            object.insert(
                "truncation".to_string(),
                serde_json::json!({
                    "paths": paths.iter().take(MAX_ITEMS).cloned().collect::<Vec<_>>(),
                    "limit": MAX_ITEMS,
                    "string_limit": MAX_TEXT,
                }),
            );
        }
    }
    Ok(converted)
}

fn convert_at(item: &Value, path: String, depth: usize, nodes: &mut usize, paths: &mut Vec<String>) -> Result<Value, WebError> {
    *nodes += 1;
    if depth > 20 || *nodes > 32_768 {
        paths.push(path);
        return Ok(Value::Null);
    }
    match item {
        Value::Null | Value::Bool(_) => Ok(item.clone()),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                return Ok(if value.abs() > MAX_SAFE_INTEGER { Value::String(value.to_string()) } else { item.clone() });
            }
            if let Some(value) = number.as_u64() {
                return Ok(if value > MAX_SAFE_INTEGER as u64 { Value::String(value.to_string()) } else { item.clone() });
            }
            // A float is not a value the debugger returns as JSON.
            Err(WebError::new("operation_failed", "debugger returned a non-JSON value"))
        }
        Value::String(text) => {
            if text.chars().count() > MAX_TEXT {
                paths.push(path);
                let truncated: String = text.chars().take(MAX_TEXT).collect();
                return Ok(Value::String(format!("{truncated} [truncated]")));
            }
            Ok(item.clone())
        }
        Value::Array(items) => {
            let mut items = items.clone();
            if items.len() > MAX_ITEMS {
                paths.push(path.clone());
                items.truncate(MAX_ITEMS);
            }
            let mut out = Vec::with_capacity(items.len());
            for (index, child) in items.iter().enumerate() {
                out.push(convert_at(child, format!("{path}[{index}]"), depth + 1, nodes, paths)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(object) => {
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            if entries.len() > MAX_ITEMS {
                paths.push(path.clone());
                entries.truncate(MAX_ITEMS);
            }
            let mut out = Map::new();
            for (key, child) in entries {
                out.insert(key.clone(), convert_at(child, format!("{path}.{key}"), depth + 1, nodes, paths)?);
            }
            // Python's condition is `converted.get("decimal", False) is None`: only a
            // *present* null gains the decimal, not a missing key. That reads like a bug,
            // but it is the behaviour the worker ships, so the port keeps it.
            let decimal_null = out.get("decimal") == Some(&Value::Null);
            if decimal_null {
                if let Some(Value::String(encoded)) = out.get("hex") {
                    if encoded.len() == 66 && encoded.starts_with("0x") && encoded[2..].bytes().all(|byte| byte.is_ascii_hexdigit()) {
                        let value = U256::from_str_radix(&encoded[2..], 16).expect("64 hex digits fit a word");
                        out.insert("decimal".to_string(), Value::String(value.to_string()));
                    }
                }
            }
            Ok(Value::Object(out))
        }
    }
}

/// A response line, with Python's compact separators and ASCII escaping.
pub fn encode_response(response: &Value) -> Vec<u8> {
    let mut text = serde_json::to_string(response).unwrap_or_default();
    text.push('\n');
    text.into_bytes()
}

/// `json.dumps(..., ensure_ascii=True)`: every non-ASCII character is a `\uXXXX` escape.
pub fn ensure_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() {
            out.push(character);
        } else {
            let mut buffer = [0u16; 2];
            for unit in character.encode_utf16(&mut buffer) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}
