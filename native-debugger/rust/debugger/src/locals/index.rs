//! The static half of locals: what solc declared, and where each name is in scope.
//!
//! Ported from `src/chasm_debugger/locals/index.py`. solc's standard JSON has no location
//! info for locals, but the AST carries every `VariableDeclaration` (name, type, data
//! location, source range, enclosing scope id). This module turns that into a lookup the
//! running session can consult per instruction.
//!
//! The allocation site is the load-bearing detail: the instruction that allocates a local
//! is attributed to the `VariableDeclaration`'s own source range, distinct from the
//! enclosing statement's. [`declaration_pcs`] builds the pc -> declaration table the hook
//! uses to spot that instruction in one lookup.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use crate::mapping::{PcMap, parse_src};

pub const KIND_PARAM: &str = "param";
pub const KIND_RETURN: &str = "return";
pub const KIND_LOCAL: &str = "local";

const SCOPE_NODES: [&str; 6] = ["Block", "ForStatement", "UncheckedBlock", "FunctionDefinition", "ModifierDefinition", "TryCatchClause"];
const FUNCTION_NODES: [&str; 2] = ["FunctionDefinition", "ModifierDefinition"];

/// One `VariableDeclaration` from the AST, with its scope resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalVar {
    pub ast_id: i64,
    /// "" for an unnamed return parameter.
    pub name: String,
    pub type_string: String,
    /// default | memory | storage | calldata
    pub location: String,
    /// param | return | local
    pub kind: String,
    pub file_id: i64,
    pub start: i64,
    pub length: i64,
    pub scope_start: i64,
    pub scope_end: i64,
    /// Enclosing VariableDeclarationStatement, when there is one.
    pub statement_start: i64,
    pub statement_end: i64,
    pub function_id: i64,
    /// Declaration order within the function.
    pub index: usize,
}

impl LocalVar {
    pub fn end(&self) -> i64 {
        self.start + self.length
    }

    pub fn slots(&self) -> Option<usize> {
        super::layout::stack_slots(&self.type_string, &self.location)
    }

    pub fn display_type(&self) -> String {
        let base = super::layout::base_type(&self.type_string);
        if matches!(self.location.as_str(), "memory" | "storage" | "calldata") {
            format!("{base} {}", self.location)
        } else {
            base
        }
    }

    /// gdb's rule: declared before here, and here is still inside its scope.
    pub fn visible_at(&self, offset: i64) -> bool {
        if !(self.scope_start <= offset && offset < self.scope_end) {
            return false;
        }
        if self.kind == KIND_PARAM || self.kind == KIND_RETURN {
            return true;
        }
        offset >= self.start
    }
}

/// Every declaration belonging to one function or modifier.
#[derive(Clone, Debug, Default)]
pub struct FunctionLocals {
    pub function_id: i64,
    pub params: Vec<LocalVar>,
    pub returns: Vec<LocalVar>,
    pub body: Vec<LocalVar>,
}

impl FunctionLocals {
    /// Params, then returns, then locals: the order solc pushes them.
    pub fn all(&self) -> Vec<&LocalVar> {
        self.params.iter().chain(self.returns.iter()).chain(self.body.iter()).collect()
    }

    fn all_mut(&mut self) -> Vec<&mut LocalVar> {
        self.params.iter_mut().chain(self.returns.iter_mut()).chain(self.body.iter_mut()).collect()
    }
}

/// Every local declaration in the project, indexed three ways: by function (frame
/// layout), by exact source range (spot the allocating instruction in the source map),
/// and by source offset ("what is in scope here").
#[derive(Clone, Debug, Default)]
pub struct LocalsIndex {
    by_function: BTreeMap<i64, FunctionLocals>,
    by_range: HashMap<(i64, i64, i64), LocalVar>,
    modifier_ids: BTreeSet<i64>,
    scopes: HashMap<i64, (i64, i64, i64)>,
}

impl LocalsIndex {
    pub fn new(asts: &BTreeMap<String, Value>) -> Self {
        let mut index = Self::default();
        for ast in asts.values() {
            index.index_scopes(ast);
        }
        for ast in asts.values() {
            index.walk(ast, None, None);
        }
        index.finalise();
        index
    }

    /// Params, returns, then locals, each sorted by declaration start, with a stable
    /// index used for display order.
    fn finalise(&mut self) {
        for entry in self.by_function.values_mut() {
            entry.params.sort_by_key(|var| var.start);
            entry.returns.sort_by_key(|var| var.start);
            entry.body.sort_by_key(|var| var.start);
            for (position, var) in entry.all_mut().into_iter().enumerate() {
                var.index = position;
            }
        }
    }

    /// Pass one: every scope-owning node's source range, keyed by its AST id.
    fn index_scopes(&mut self, node: &Value) {
        match node {
            Value::Array(items) => {
                for item in items {
                    self.index_scopes(item);
                }
            }
            Value::Object(object) => {
                let node_type = object.get("nodeType").and_then(Value::as_str).unwrap_or("");
                if SCOPE_NODES.contains(&node_type) || node_type == "ContractDefinition" {
                    let id = object.get("id").and_then(Value::as_i64).unwrap_or(-1);
                    let (start, length, file_id) = parse_src(object.get("src").and_then(Value::as_str));
                    self.scopes.insert(id, (file_id, start, start + length));
                }
                for value in object.values() {
                    if matches!(value, Value::Object(_) | Value::Array(_)) {
                        self.index_scopes(value);
                    }
                }
            }
            _ => {}
        }
    }

    fn walk(&mut self, node: &Value, function: Option<&Value>, statement: Option<&Value>) {
        let Value::Object(object) = node else {
            if let Value::Array(items) = node {
                for item in items {
                    self.walk(item, function, statement);
                }
            }
            return;
        };
        let node_type = object.get("nodeType").and_then(Value::as_str).unwrap_or("");
        let mut function = function;
        let mut statement = statement;
        if FUNCTION_NODES.contains(&node_type) {
            function = Some(node);
            let id = object.get("id").and_then(Value::as_i64).unwrap_or(-1);
            self.by_function.entry(id).or_insert_with(|| FunctionLocals { function_id: id, ..Default::default() });
            if node_type == "ModifierDefinition" {
                self.modifier_ids.insert(id);
            }
        } else if node_type == "VariableDeclarationStatement" {
            statement = Some(node);
        } else if let Some(function) = function.filter(|_| node_type == "VariableDeclaration") {
            let state_variable = object.get("stateVariable").and_then(Value::as_bool).unwrap_or(false);
            if !state_variable {
                self.add_local(node, function, statement);
            }
        }
        for value in object.values() {
            if matches!(value, Value::Object(_) | Value::Array(_)) {
                self.walk(value, function, statement);
            }
        }
    }

    fn add_local(&mut self, node: &Value, function: &Value, statement: Option<&Value>) {
        let object = node.as_object().expect("VariableDeclaration is an object");
        let function_id = function.get("id").and_then(Value::as_i64).unwrap_or(-1);
        let entry = self.by_function.entry(function_id).or_insert_with(|| FunctionLocals { function_id, ..Default::default() });
        let ast_id = object.get("id").and_then(Value::as_i64).unwrap_or(-1);
        if entry.all().iter().any(|var| var.ast_id == ast_id) {
            return;
        }

        let (start, length, file_id) = parse_src(object.get("src").and_then(Value::as_str));
        let scope_id = object.get("scope").and_then(Value::as_i64).unwrap_or(-1);
        let Some(scope) = self.scopes.get(&scope_id).copied() else {
            // A declaration we cannot place has no trustworthy visibility rule, so it is
            // dropped rather than shown with a scope that might be wrong.
            return;
        };
        if scope.0 != file_id {
            return;
        }

        let mut kind = KIND_LOCAL;
        let parameters = parameter_ids(function.get("parameters"));
        let returns = parameter_ids(function.get("returnParameters"));
        if parameters.contains(&ast_id) {
            kind = KIND_PARAM;
        } else if returns.contains(&ast_id) {
            kind = KIND_RETURN;
        }

        let (mut statement_start, mut statement_end) = (-1i64, -1i64);
        if let Some(statement) = statement.filter(|_| kind == KIND_LOCAL) {
            let (start, length, _) = parse_src(statement.get("src").and_then(Value::as_str));
            statement_start = start;
            statement_end = start + length;
        }

        let var = LocalVar {
            ast_id,
            name: object.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            type_string: node.pointer("/typeDescriptions/typeString").and_then(Value::as_str).unwrap_or("").to_string(),
            location: object.get("storageLocation").and_then(Value::as_str).unwrap_or("default").to_string(),
            kind: kind.to_string(),
            file_id,
            start,
            length,
            scope_start: scope.1,
            scope_end: scope.2,
            statement_start,
            statement_end,
            function_id,
            index: entry.all().len(),
        };
        // Parameters share their range with nothing; a body declaration is what the
        // allocating instruction points at.
        self.by_range.insert((file_id, start, length), var.clone());
        let entry = self.by_function.get_mut(&function_id).expect("entry exists");
        match kind {
            KIND_PARAM => entry.params.push(var),
            KIND_RETURN => entry.returns.push(var),
            _ => entry.body.push(var),
        }
    }

    pub fn for_function(&self, function_id: i64) -> Option<&FunctionLocals> {
        self.by_function.get(&function_id)
    }

    pub fn at_range(&self, file_id: i64, start: i64, length: i64) -> Option<&LocalVar> {
        self.by_range.get(&(file_id, start, length))
    }

    /// A modifier's body is inlined into the function it decorates, so its locals live in
    /// the same EVM frame/stack but belong to the ModifierDefinition, not the function's
    /// own layout.
    pub fn owned_by_modifier(&self, var: &LocalVar) -> bool {
        self.modifier_ids.contains(&var.function_id)
    }

    pub fn by_ast_id(&self, ast_id: i64) -> Option<&LocalVar> {
        self.by_function.values().flat_map(FunctionLocals::all).find(|var| var.ast_id == ast_id)
    }

    /// In-scope declarations at `offset`, innermost shadowing outermost.
    pub fn visible(&self, function_id: i64, offset: i64) -> Vec<LocalVar> {
        let Some(entry) = self.by_function.get(&function_id) else { return Vec::new() };
        let mut chosen: BTreeMap<&str, &LocalVar> = BTreeMap::new();
        let mut unnamed: Vec<&LocalVar> = Vec::new();
        for var in entry.all() {
            if !var.visible_at(offset) {
                continue;
            }
            if var.name.is_empty() {
                unnamed.push(var);
                continue;
            }
            // A tighter scope shadows a wider one, which is what Solidity does and what
            // the eval injector must reproduce or it will read the wrong variable.
            let previous = chosen.get(var.name.as_str());
            if previous.is_none_or(|previous| (var.scope_end - var.scope_start) <= (previous.scope_end - previous.scope_start)) {
                chosen.insert(var.name.as_str(), var);
            }
        }
        let mut out: Vec<LocalVar> = chosen.values().copied().chain(unnamed).cloned().collect();
        out.sort_by_key(|var| var.index);
        out
    }
}

fn parameter_ids(node: Option<&Value>) -> Vec<i64> {
    node.and_then(|node| node.get("parameters"))
        .and_then(Value::as_array)
        .map(|parameters| parameters.iter().map(|parameter| parameter.get("id").and_then(Value::as_i64).unwrap_or(-2)).collect())
        .unwrap_or_default()
}

/// pc -> the declaration that instruction allocates. Built once per code object so the
/// hook does a cheap map lookup per opcode.
///
/// Parameters are excluded: they are pushed by the caller, so their slots come from the
/// frame base instead, and solc's ABI decoder sometimes attributes an instruction to a
/// parameter's range, which would record a position belonging to no frame.
pub fn declaration_pcs(pc_map: &PcMap, index: &LocalsIndex) -> BTreeMap<usize, LocalVar> {
    let mut out = BTreeMap::new();
    for pc in pc_map.pcs() {
        let Some(entry) = pc_map.entry_at(*pc) else { continue };
        if entry.is_generated() {
            continue;
        }
        let Some(var) = index.at_range(entry.file_id, entry.start, entry.length) else { continue };
        if var.kind == KIND_LOCAL || var.kind == KIND_RETURN {
            out.entry(*pc).or_insert_with(|| var.clone());
        }
    }
    out
}

/// Identifiers an expression mentions, ignoring member accesses like `a.b`.
pub fn referenced_names(expression: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let characters: Vec<char> = expression.chars().collect();
    let mut index = 0;
    while index < characters.len() {
        let start = characters[index];
        if !(start.is_ascii_alphabetic() || start == '_' || start == '$') {
            index += 1;
            continue;
        }
        // A preceding word character, dot or dollar means this is a continuation or a
        // member name, not a fresh identifier.
        let previous = index.checked_sub(1).map(|position| characters[position]);
        if previous.is_some_and(|previous| is_word(previous) || previous == '.' || previous == '$') {
            index += 1;
            continue;
        }
        let mut end = index;
        while end < characters.len() && (is_word(characters[end]) || characters[end] == '$') {
            end += 1;
        }
        names.insert(characters[index..end].iter().collect());
        index = end;
    }
    names
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}
