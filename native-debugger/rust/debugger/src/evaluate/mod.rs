//! The evaluator's pure pieces: source injection, value formatting and bindings.
//!
//! Ported from `src/chasm_debugger/evaluate/{injection,bindings}.py`. Compiling and
//! executing the injected function belongs to the session layer; everything here is text
//! and data, so it is compared directly against the Python reference.

pub mod bindings;
pub mod evaluator;
pub mod host;
pub mod injection;

use serde_json::Value;

/// A value an expression or local produced, in the shapes these helpers format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalValue {
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Int(i128),
    /// A uint that does not fit `i128`; Python ints are unbounded.
    Word(revm::primitives::U256),
    /// A negative int whose magnitude does not fit `i128`.
    Negative(revm::primitives::U256),
    List(Vec<EvalValue>),
}

impl EvalValue {
    /// JSON form used by the parity reference (`{"bool":...}`, `{"bytes":"hex"}`, ...).
    pub fn to_json(&self) -> Value {
        match self {
            EvalValue::Bool(value) => serde_json::json!({"bool": value}),
            EvalValue::Text(value) => serde_json::json!({"text": value}),
            EvalValue::Bytes(value) => serde_json::json!({"bytes": crate::artifact::hex_lower(value)}),
            EvalValue::Int(value) => serde_json::json!({"int": value.to_string()}),
            EvalValue::Word(value) => serde_json::json!({"word": value.to_string()}),
            EvalValue::Negative(value) => serde_json::json!({"negative": value.to_string()}),
            EvalValue::List(values) => serde_json::json!({"list": values.iter().map(EvalValue::to_json).collect::<Vec<_>>()}),
        }
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        if let Some(flag) = value.get("bool").and_then(Value::as_bool) {
            return Some(EvalValue::Bool(flag));
        }
        if let Some(text) = value.get("text").and_then(Value::as_str) {
            return Some(EvalValue::Text(text.to_string()));
        }
        if let Some(bytes) = value.get("bytes").and_then(Value::as_str) {
            return Some(EvalValue::Bytes((0..bytes.len()).step_by(2).map(|index| u8::from_str_radix(&bytes[index..index + 2], 16).ok()).collect::<Option<Vec<_>>>()?));
        }
        if let Some(number) = value.get("int") {
            if let Some(number) = number.as_i64() {
                return Some(EvalValue::Int(number as i128));
            }
            if let Some(number) = number.as_str().and_then(|text| text.parse::<i128>().ok()) {
                return Some(EvalValue::Int(number));
            }
        }
        if let Some(word) = value.get("word").and_then(Value::as_str) {
            return revm::primitives::U256::from_str_radix(word, 10).ok().map(EvalValue::Word);
        }
        if let Some(word) = value.get("negative").and_then(Value::as_str) {
            return revm::primitives::U256::from_str_radix(word, 10).ok().map(EvalValue::Negative);
        }
        if let Some(list) = value.get("list").and_then(Value::as_array) {
            return list.iter().map(EvalValue::from_json).collect::<Option<Vec<_>>>().map(EvalValue::List);
        }
        None
    }
}
