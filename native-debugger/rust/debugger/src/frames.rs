//! Frames, and the AST index that gives them names.
//!
//! Ported from `src/chasm_debugger/frames.py`. Two stacks are in play at once and
//! conflating them is the classic Solidity-debugger bug:
//!
//!   EVM frames       one per CALL/DELEGATECALL/STATICCALL/CREATE.
//!   internal frames  Solidity `internal`/`private` calls and modifiers. These compile
//!                    to JUMP, so the EVM depth never changes; the only signal is the
//!                    source map's `i`/`o` jump field.
//!
//! This module owns the AST-backed index. The live frame state machine belongs to the
//! session layer.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::mapping::Location;

const FUNCTION_NODES: [&str; 2] = ["FunctionDefinition", "ModifierDefinition"];

/// A named source range from the AST.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionInfo {
    pub name: String,
    /// function | constructor | fallback | receive | modifier
    pub kind: String,
    pub contract: String,
    pub file_id: i64,
    pub start: i64,
    pub length: i64,
    pub visibility: String,
    pub state_mutability: String,
    /// (type, name)
    pub parameters: Vec<(String, String)>,
    pub returns: Vec<(String, String)>,
    pub ast_id: i64,
}

impl FunctionInfo {
    pub fn end(&self) -> i64 {
        self.start + self.length
    }

    pub fn display_name(&self) -> String {
        match self.kind.as_str() {
            "constructor" => format!("{}.constructor", self.contract),
            "fallback" | "receive" => format!("{}.{}", self.contract, self.kind),
            _ => format!("{}.{}", self.contract, self.name),
        }
    }

    pub fn signature(&self) -> String {
        let args = self.parameters.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>().join(", ");
        format!("{}({args})", self.display_name())
    }
}

/// solc "start:length:file" -> ints.
use crate::mapping::parse_src;

fn param_list(node: Option<&Value>) -> Vec<(String, String)> {
    let Some(node) = node else { return Vec::new() };
    let Some(parameters) = node.get("parameters").and_then(Value::as_array) else { return Vec::new() };
    parameters
        .iter()
        .map(|parameter| {
            let kind = parameter.pointer("/typeDescriptions/typeString").and_then(Value::as_str).unwrap_or("").to_string();
            let name = parameter.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            (kind, name)
        })
        .collect()
}

fn text_field(node: &Value, key: &str) -> String {
    node.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn ast_id(node: &Value) -> i64 {
    match node.get("id") {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(-1),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(-1),
        _ => -1,
    }
}

/// Source offset -> enclosing function, built from solc's AST.
///
/// Ranges nest (a modifier body inside a function, a function inside a contract), so
/// lookup returns the *innermost* match.
#[derive(Clone, Debug, Default)]
pub struct FunctionIndex {
    functions: Vec<FunctionInfo>,
    contracts: BTreeMap<i64, Vec<(i64, i64, String)>>,
    by_name: HashMap<String, Vec<usize>>,
}

impl FunctionIndex {
    pub fn new(asts: &BTreeMap<String, Value>) -> Self {
        let mut functions = Vec::new();
        let mut contracts: BTreeMap<i64, Vec<(i64, i64, String)>> = BTreeMap::new();
        for ast in asts.values() {
            walk(ast, "", &mut functions, &mut contracts);
        }
        // Innermost-first: shorter ranges win ties.
        functions.sort_by_key(|function| (function.file_id, function.start, function.length));
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, function) in functions.iter().enumerate() {
            by_name.entry(function.name.clone()).or_default().push(index);
            by_name.entry(function.display_name()).or_default().push(index);
        }
        Self { functions, contracts, by_name }
    }

    pub fn functions(&self) -> &[FunctionInfo] {
        &self.functions
    }

    pub fn at_offset(&self, file_id: i64, offset: i64) -> Option<&FunctionInfo> {
        let mut best: Option<&FunctionInfo> = None;
        for function in &self.functions {
            if function.file_id != file_id {
                continue;
            }
            if function.start <= offset && offset < function.end() && best.is_none_or(|current| function.length < current.length) {
                best = Some(function);
            }
        }
        best
    }

    pub fn at_location(&self, location: Option<&Location>) -> Option<&FunctionInfo> {
        let location = location.filter(|location| !location.is_generated())?;
        self.at_offset(location.file_id, location.entry.start)
    }

    pub fn contract_at(&self, file_id: i64, offset: i64) -> &str {
        let mut best: Option<&(i64, i64, String)> = None;
        for range in self.contracts.get(&file_id).map(Vec::as_slice).unwrap_or(&[]) {
            if range.0 <= offset && offset < range.1 && best.is_none_or(|current| range.1 - range.0 < current.1 - current.0) {
                best = Some(range);
            }
        }
        best.map(|(_, _, name)| name.as_str()).unwrap_or("")
    }

    /// Whether a source range is exactly a contract declaration, not merely inside one.
    pub fn is_contract_declaration(&self, file_id: i64, start: i64, end: i64) -> bool {
        self.contracts.get(&file_id).is_some_and(|ranges| ranges.iter().any(|(range_start, range_end, _)| *range_start == start && *range_end == end))
    }

    /// Resolve `break funcName` or `break Contract.funcName`.
    pub fn find(&self, name: &str) -> Vec<&FunctionInfo> {
        self.by_name.get(name).map(|indices| indices.iter().map(|index| &self.functions[*index]).collect()).unwrap_or_default()
    }

    /// The AST function with this id, for frame bookkeeping.
    pub fn by_ast_id(&self, ast_id: i64) -> Option<&FunctionInfo> {
        self.functions.iter().find(|function| function.ast_id == ast_id)
    }
}

fn walk(node: &Value, contract: &str, functions: &mut Vec<FunctionInfo>, contracts: &mut BTreeMap<i64, Vec<(i64, i64, String)>>) {
    match node {
        Value::Array(items) => {
            for item in items {
                walk(item, contract, functions, contracts);
            }
            return;
        }
        Value::Object(object) => {
            let node_type = object.get("nodeType").and_then(Value::as_str).unwrap_or("");
            let mut contract = contract.to_string();
            if node_type == "ContractDefinition" {
                contract = object.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).unwrap_or(contract.as_str()).to_string();
                let (start, length, file_id) = parse_src(object.get("src").and_then(Value::as_str));
                contracts.entry(file_id).or_default().push((start, start + length, contract.clone()));
            } else if FUNCTION_NODES.contains(&node_type) {
                let (start, length, file_id) = parse_src(object.get("src").and_then(Value::as_str));
                let default_kind = if node_type == "ModifierDefinition" { "modifier" } else { "function" };
                let kind = object.get("kind").and_then(Value::as_str).unwrap_or(default_kind).to_string();
                let name = object.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).unwrap_or(&kind).to_string();
                functions.push(FunctionInfo {
                    name,
                    kind,
                    contract: contract.clone(),
                    file_id,
                    start,
                    length,
                    visibility: text_field(node, "visibility"),
                    state_mutability: text_field(node, "stateMutability"),
                    parameters: param_list(object.get("parameters")),
                    returns: param_list(object.get("returnParameters")),
                    ast_id: ast_id(node),
                });
            }
            for value in object.values() {
                if matches!(value, Value::Object(_) | Value::Array(_)) {
                    walk(value, &contract, functions, contracts);
                }
            }
        }
        _ => {}
    }
}
