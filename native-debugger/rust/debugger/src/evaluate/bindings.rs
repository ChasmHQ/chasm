//! Getting a frame's locals (and `msg.data`/`msg.sig`) into the injected function.
//!
//! Ported from `src/chasm_debugger/evaluate/bindings.py`. Locals ride in as *parameters*,
//! with their values in the call's calldata, so compiled code depends only on names and
//! types and `display amount - fee` costs one compile per session instead of one per step.
//! `msg.data`/`msg.sig` ride in the same way: the injected function is reached by a real
//! call, so read directly they would report that call's calldata.

use crate::evaluate::EvalValue;
use crate::locals::index::referenced_names;

pub const EVAL_FUNCTION: &str = "__chasm_eval";

/// msg field -> (parameter name, declared type, abi type). `bytes calldata` rather than
/// `bytes memory` so `msg.data[4:]` still slices.
pub fn msg_field(field: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match field {
        "data" => Some(("__chasm_msg_data", "bytes calldata", "bytes")),
        "sig" => Some(("__chasm_msg_sig", "bytes4", "bytes4")),
        _ => None,
    }
}

/// One local variable, ready to be passed into the injected eval function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub name: String,
    /// As written in the parameter list, e.g. "string memory".
    pub declared_type: String,
    /// As abi-encoded, e.g. "string".
    pub abi_type: String,
    pub value: EvalValue,
}

impl Binding {
    pub fn parameter(&self) -> String {
        format!("{} {}", self.declared_type, self.name)
    }
}

/// A parameter list needs a data location on every reference type.
pub fn declared_parameter_type(abi_type: &str) -> String {
    if abi_type == "string" || abi_type == "bytes" || abi_type.ends_with(']') || abi_type.starts_with('(') {
        format!("{abi_type} memory")
    } else {
        abi_type.to_string()
    }
}

/// What the caller knows about a frame local, mirroring the fields the Python uses.
#[derive(Clone, Debug)]
pub struct AvailableLocal {
    pub name: String,
    pub bindable: bool,
    pub abi_type: String,
    pub abi_value: EvalValue,
    /// Why it cannot be used, for [`unbindable_reference`].
    pub reason: String,
}

/// Pick the locals an expression actually mentions. Only referenced locals are injected,
/// so a frame full of unmaterialisable locals does not stop `p totalDeposits` from
/// working.
pub fn bindings_for(expression: &str, locals_available: &[AvailableLocal]) -> Vec<Binding> {
    let wanted = referenced_names(expression);
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for local in locals_available {
        if !wanted.contains(&local.name) || seen.contains(&local.name) {
            continue;
        }
        if !local.bindable {
            continue;
        }
        seen.insert(local.name.clone());
        out.push(Binding {
            name: local.name.clone(),
            declared_type: declared_parameter_type(&local.abi_type),
            abi_type: local.abi_type.clone(),
            value: local.abi_value.clone(),
        });
    }
    out
}

/// Point `msg.data`/`msg.sig` at the paused frame instead of the injected call.
///
/// Returns the expression to compile and the fields it used, in the order they appear
/// (the order `msg_bindings` must encode them in). String literals are left alone, so
/// `bytes("msg.data")` still says what it says.
pub fn rewrite_msg(expression: &str) -> (String, Vec<String>) {
    let characters: Vec<char> = expression.chars().collect();
    let mut used: Vec<String> = Vec::new();
    let mut out = String::with_capacity(expression.len());
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character == '"' || character == '\'' {
            if let Some(end) = string_literal_end(&characters, index) {
                out.extend(&characters[index..end]);
                index = end;
                continue;
            }
            out.push(character);
            index += 1;
            continue;
        }
        if starts_msg_field(&characters, index) {
            let (field, end) = match_msg_field(&characters, index).expect("starts_msg_field");
            if !used.iter().any(|seen| seen == field) {
                used.push(field.to_string());
            }
            out.push_str(msg_field(field).expect("known msg field").0);
            index = end;
            continue;
        }
        out.push(character);
        index += 1;
    }
    (out, used)
}

/// The frame's real calldata, ready to pass into the injected function.
pub fn msg_bindings(calldata: &[u8], fields: &[String]) -> Vec<Binding> {
    let mut sig = calldata.get(..4).unwrap_or(calldata).to_vec();
    sig.resize(4, 0);
    fields
        .iter()
        .filter_map(|field| {
            let (name, declared_type, abi_type) = msg_field(field)?;
            let value = if field == "data" { calldata.to_vec() } else { sig.clone() };
            Some(Binding { name: name.to_string(), declared_type: declared_type.to_string(), abi_type: abi_type.to_string(), value: EvalValue::Bytes(value) })
        })
        .collect()
}

/// The error for an expression that names a local we cannot pass in. Without this the
/// name would quietly resolve to a same-named state variable or to nothing.
pub fn unbindable_reference(expression: &str, locals_available: &[AvailableLocal]) -> Option<String> {
    let wanted = referenced_names(expression);
    for local in locals_available {
        if wanted.contains(&local.name) && !local.bindable {
            let detail = if local.reason.is_empty() { "not readable here" } else { &local.reason };
            return Some(format!("local `{}` cannot be used in an expression: {detail}", local.name));
        }
    }
    None
}

/// End index (exclusive) of a quoted literal starting at `start`, honouring backslash
/// escapes. Unterminated literals are not literals; callers treat them as code.
fn string_literal_end(characters: &[char], start: usize) -> Option<usize> {
    let quote = characters[start];
    let mut index = start + 1;
    while index < characters.len() {
        match characters[index] {
            '\\' => index += 2,
            character if character == quote => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Whether `msg` starts at `index` as a whole word followed by optional spaces, a dot,
/// optional spaces, and `data`/`sig` as a whole word.
fn starts_msg_field(characters: &[char], index: usize) -> bool {
    match_msg_field(characters, index).is_some()
}

fn match_msg_field(characters: &[char], index: usize) -> Option<(&'static str, usize)> {
    if index > 0 && is_word(characters[index - 1]) {
        return None;
    }
    let word: String = characters.get(index..index + 3)?.iter().collect();
    if word != "msg" {
        return None;
    }
    let mut cursor = index + 3;
    while characters.get(cursor).is_some_and(|character| character.is_whitespace()) {
        cursor += 1;
    }
    if characters.get(cursor) != Some(&'.') {
        return None;
    }
    cursor += 1;
    while characters.get(cursor).is_some_and(|character| character.is_whitespace()) {
        cursor += 1;
    }
    for field in ["data", "sig"] {
        let Some(candidate_slice) = characters.get(cursor..cursor + field.len()) else { continue };
        let candidate: String = candidate_slice.iter().collect();
        if candidate != field {
            continue;
        }
        let after = cursor + field.len();
        if characters.get(after).is_some_and(|character| is_word(*character)) {
            return None;
        }
        return Some((field, after));
    }
    None
}
