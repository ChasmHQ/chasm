//! The JSONL worker loop: one request per line, one response per line, stdout is the
//! protocol.
//!
//! Ported from `serve` in `src/chasm_debugger/web_service.py`. The dispatcher is a trait
//! so this module is gated without a chain: everything here is framing, request-id
//! recovery, JSON strictness (duplicate keys, no non-finite numbers) and error mapping.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Number, Value};

use super::protocol::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, NON_FINITE_MESSAGE, WebError, encode_response};

/// What a worker request means to the service behind it.
pub trait Dispatcher {
    fn dispatch(&mut self, request: Value) -> Result<Value, WebError>;
    /// `WebService.message`: redact and bound an error message.
    fn message(&self, error: &WebError) -> String {
        error.message.clone()
    }
    fn closed(&self) -> bool;
    fn stop(&mut self);
}

/// A JSON value that refuses duplicate object keys, as Python's `unique_object` does.
#[derive(Debug)]
pub enum StrictValue {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<StrictValue>),
    Object(BTreeMap<String, StrictValue>),
}

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;

        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictValue;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON value without duplicate object keys")
            }

            fn visit_unit<E>(self) -> Result<StrictValue, E> {
                Ok(StrictValue::Null)
            }

            fn visit_none<E>(self) -> Result<StrictValue, E> {
                Ok(StrictValue::Null)
            }

            fn visit_bool<E>(self, value: bool) -> Result<StrictValue, E> {
                Ok(StrictValue::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<StrictValue, E> {
                Ok(StrictValue::Number(Number::from(value)))
            }

            fn visit_u64<E>(self, value: u64) -> Result<StrictValue, E> {
                Ok(StrictValue::Number(Number::from(value)))
            }

            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<StrictValue, E> {
                Number::from_f64(value).map(StrictValue::Number).ok_or_else(|| serde::de::Error::custom(NON_FINITE_MESSAGE))
            }

            fn visit_str<E>(self, value: &str) -> Result<StrictValue, E> {
                Ok(StrictValue::String(value.to_string()))
            }

            fn visit_string<E>(self, value: String) -> Result<StrictValue, E> {
                Ok(StrictValue::String(value))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<StrictValue, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = sequence.next_element()? {
                    items.push(item);
                }
                Ok(StrictValue::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<StrictValue, A::Error> {
                let mut object: BTreeMap<String, StrictValue> = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if object.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate JSON object key"));
                    }
                    let value = map.next_value()?;
                    object.insert(key, value);
                }
                Ok(StrictValue::Object(object))
            }
        }

        deserializer.deserialize_any(StrictVisitor)
    }
}

impl StrictValue {
    pub fn into_json(self) -> Value {
        match self {
            StrictValue::Null => Value::Null,
            StrictValue::Bool(flag) => Value::Bool(flag),
            StrictValue::Number(number) => Value::Number(number),
            StrictValue::String(text) => Value::String(text),
            StrictValue::Array(items) => Value::Array(items.into_iter().map(StrictValue::into_json).collect()),
            StrictValue::Object(object) => Value::Object(object.into_iter().map(|(key, value)| (key, value.into_json())).collect()),
        }
    }
}

/// Parse one request line with Python's hooks: unique keys, no non-finite numbers.
pub fn parse_request(line: &str) -> Result<Value, WebError> {
    match serde_json::from_str::<StrictValue>(line) {
        Ok(value) => Ok(value.into_json()),
        Err(error) => Err(classify(error, line)),
    }
}

/// Python's `json.loads` raises `ValueError` for NaN/Infinity (via `parse_constant`) and
/// for a duplicate key (via `object_pairs_hook`); every other failure is plain invalid
/// JSON. serde reports the position, so the token at that position names the case.
fn classify(error: serde_json::Error, line: &str) -> WebError {
    let message = error.to_string();
    if message.contains("duplicate JSON object key") {
        return WebError::new("invalid_request", "duplicate JSON object key");
    }
    let offset = offset_of(line, error.line(), error.column());
    let rest = &line[offset.min(line.len())..];
    for token in ["NaN", "Infinity", "-Infinity"] {
        if rest.starts_with(token) {
            return WebError::new("invalid_request", NON_FINITE_MESSAGE);
        }
    }
    WebError::new("invalid_request", "invalid JSON request")
}

fn offset_of(line: &str, line_number: usize, column: usize) -> usize {
    let mut offset = 0;
    for _ in 1..line_number {
        match line[offset..].find('\n') {
            Some(index) => offset += index + 1,
            None => return line.len(),
        }
    }
    offset + column.saturating_sub(1).min(line.len().saturating_sub(offset))
}

/// One response line for one request line.
pub fn handle_line<D: Dispatcher>(line: &[u8], service: &mut D) -> Vec<u8> {
    let mut request_id = String::new();
    let response = match std::str::from_utf8(line) {
        Err(_) => error_response("", "invalid_request", "invalid JSON request".to_string()),
        Ok(text) => match parse_request(text) {
            // A request that failed to parse has no id to answer with: Python leaves the
            // id empty rather than guessing at a half-parsed object.
            Err(error) => error_response("", error.code, service.message(&error)),
            Ok(request) => {
                request_id = readable_id(&request);
                match service.dispatch(request) {
                    Ok(result) => serde_json::json!({"id": request_id, "result": result}),
                    Err(error) => error_response(&request_id, error.code, service.message(&error)),
                }
            }
        },
    };
    let encoded = encode_response(&response);
    if encoded.len() > MAX_RESPONSE_BYTES {
        return encode_response(&error_response(&request_id, "response_too_large", "response exceeds maximum JSONL byte length".to_string()));
    }
    encoded
}

fn readable_id(request: &Value) -> String {
    match request.get("id") {
        Some(Value::String(id)) if !id.is_empty() && id.chars().count() <= 256 => id.clone(),
        _ => String::new(),
    }
}

fn error_response(request_id: &str, code: &str, message: String) -> Value {
    serde_json::json!({"id": request_id, "error": {"code": code, "message": message}})
}

/// One parsed request line, in the shape `handle_line` wants, for tests and embedders.
pub fn response_lines<D: Dispatcher>(input: &[u8], service: &mut D) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for line in split_lines(input) {
        out.push(handle_line(line, service));
    }
    out
}

fn split_lines(input: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in input.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(&input[start..index]);
            start = index + 1;
        }
    }
    if start < input.len() {
        lines.push(&input[start..]);
    }
    lines
}

/// `serve`: read lines, answer each, stop on EOF or shutdown.
pub fn serve<R: BufRead, W: Write, D: Dispatcher>(input: &mut R, output: &mut W, service: &mut D) -> std::io::Result<()> {
    loop {
        if service.closed() {
            break;
        }
        let Some((line, oversized)) = read_line(input, MAX_REQUEST_BYTES)? else { break };
        let response = if oversized {
            encode_response(&error_response("", "invalid_request", "request exceeds maximum JSONL byte length".to_string()))
        } else {
            handle_line(&line, service)
        };
        output.write_all(&response)?;
        output.flush()?;
    }
    service.stop();
    Ok(())
}

/// Read one line up to `limit` bytes. `oversized` means it did not fit and was drained
/// to its newline, as Python drains it.
pub fn read_line<R: BufRead>(input: &mut R, limit: usize) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            // EOF: no further request, even if a partial line was read.
            return Ok((!line.is_empty()).then_some((line, oversized)));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if line.len() + take > limit {
            let room = limit.saturating_sub(line.len());
            line.extend_from_slice(&available[..room]);
            input.consume(room);
            oversized = true;
            // Drain to the newline so the next request starts cleanly.
            loop {
                let available = input.fill_buf()?;
                if available.is_empty() {
                    return Ok(Some((line, oversized)));
                }
                match available.iter().position(|byte| *byte == b'\n') {
                    Some(index) => {
                        input.consume(index + 1);
                        return Ok(Some((line, oversized)));
                    }
                    None => {
                        let length = available.len();
                        input.consume(length);
                    }
                }
            }
        }
        line.extend_from_slice(&available[..take]);
        input.consume(take);
        if newline.is_some() {
            line.pop();
            return Ok(Some((line, oversized)));
        }
    }
}

/// Group request fields as Python's dict does, for the validators.
pub fn params(request: &Value) -> Result<BTreeMap<String, Value>, WebError> {
    match request.get("params") {
        Some(Value::Object(object)) => Ok(object.iter().map(|(key, value)| (key.clone(), value.clone())).collect()),
        _ => Err(WebError::new("invalid_request", "method must be a string and params an object")),
    }
}
