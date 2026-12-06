//! Import embedded standard-JSON build input/output without invoking solc.
//!
//! Ported from `src/chasm_debugger/compile/importer.py` and the shared
//! `_build_project`/`_contract_ranges` in `compile/build.py` and `compile/solc.py`.
//! Source keys are display identifiers, never filesystem reads.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::artifact::{Artifact, Project, SourceFile};

/// solc rejected the input, or the build-info is malformed. Carries diagnostics.
#[derive(Debug, Clone)]
pub struct CompileError {
    pub message: String,
    pub diagnostics: Vec<Value>,
}

impl CompileError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), diagnostics: Vec::new() }
    }
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn is_address(text: &str) -> bool {
    let digits = text.strip_prefix("0x").unwrap_or(text);
    digits.len() == 40 && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn linked_object(entry: &Value, libraries: &Value) -> Result<String, CompileError> {
    let Some(object) = entry.get("object").map(|object| object.as_str()) else {
        return Ok(String::new());
    };
    let mut object = object.ok_or_else(|| CompileError::new("build-info bytecode object must be a string"))?.to_string();
    if let Some(references) = entry.get("linkReferences").and_then(Value::as_object) {
        for (source, names) in references {
            for (name, positions) in names.as_object().into_iter().flatten() {
                let address = libraries.get(source).and_then(|names| names.get(name)).and_then(Value::as_str);
                for reference in positions.as_array().into_iter().flatten() {
                    let start = reference.get("start").and_then(Value::as_i64);
                    let length = reference.get("length").and_then(Value::as_i64);
                    let (Some(start), Some(length)) = (start, length) else {
                        return Err(CompileError::new("invalid build-info library reference"));
                    };
                    if start < 0 || length != 20 || ((start + length) * 2) as usize > object.len() {
                        return Err(CompileError::new("invalid build-info library reference"));
                    }
                    let (from, to) = (start as usize * 2, (start + length) as usize * 2);
                    if !object[from..to].contains('_') {
                        continue;
                    }
                    let Some(address) = address.filter(|address| is_address(address)) else {
                        return Err(CompileError::new(format!("missing library address for {source}:{name}")));
                    };
                    let digits = address.strip_prefix("0x").unwrap_or(address);
                    object = format!("{}{}{}", &object[..from], digits, &object[to..]);
                }
            }
        }
    }
    if object.len() % 2 != 0 || !object.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CompileError::new("build-info contains invalid or unlinked bytecode"));
    }
    Ok(object)
}

/// Bytecode as bytes, or empty for an object solc left unlinked.
fn object_bytes(object: &str) -> Vec<u8> {
    if object.contains('_') {
        return Vec::new();
    }
    (0..object.len()).step_by(2).filter_map(|index| u8::from_str_radix(&object[index..index + 2], 16).ok()).collect()
}

/// Contract name -> (start, end) byte offsets, from a source unit's AST.
fn contract_ranges(ast: &Value) -> BTreeMap<String, (i64, i64)> {
    let mut ranges = BTreeMap::new();
    fn walk(node: &Value, ranges: &mut BTreeMap<String, (i64, i64)>) {
        match node {
            Value::Array(items) => items.iter().for_each(|item| walk(item, ranges)),
            Value::Object(object) => {
                let node_type = object.get("nodeType").and_then(Value::as_str).unwrap_or("");
                if node_type == "ContractDefinition" || node_type == "LibraryDefinition" {
                    let src = object.get("src").and_then(Value::as_str).unwrap_or("0:0:0");
                    let mut parts = src.split(':');
                    let start: i64 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
                    let length: i64 = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
                    let name = object.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    ranges.insert(name, (start, start + length));
                }
                for value in object.values() {
                    if matches!(value, Value::Object(_) | Value::Array(_)) {
                        walk(value, ranges);
                    }
                }
            }
            _ => {}
        }
    }
    walk(ast, &mut ranges);
    ranges
}

/// Assemble a Project from solc standard-JSON output, as Python's `_build_project`.
pub fn build_project(output: &Value, mut sources: BTreeMap<String, SourceFile>, solc_version: &str, optimized: bool, remappings: Vec<String>) -> Project {
    let mut asts = BTreeMap::new();
    for (key, entry) in output.get("sources").and_then(Value::as_object).into_iter().flatten() {
        let file_id = entry.get("id").and_then(Value::as_i64).unwrap_or(-1);
        if let Some(source) = sources.get_mut(key) {
            source.file_id = file_id;
        }
        if let Some(ast) = entry.get("ast") {
            asts.insert(key.clone(), ast.clone());
        }
    }
    let ranges: BTreeMap<String, BTreeMap<String, (i64, i64)>> = asts.iter().map(|(key, ast)| (key.clone(), contract_ranges(ast))).collect();
    let mut artifacts = BTreeMap::new();
    for (source_key, contracts) in output.get("contracts").and_then(Value::as_object).into_iter().flatten() {
        for (name, data) in contracts.as_object().into_iter().flatten() {
            let evm = data.get("evm").cloned().unwrap_or(Value::Null);
            let text = |path: &str| evm.pointer(path).and_then(Value::as_str).unwrap_or("").to_string();
            let artifact = Artifact {
                name: name.clone(),
                source_key: source_key.clone(),
                abi: data.get("abi").and_then(Value::as_array).cloned().unwrap_or_default(),
                bytecode: object_bytes(&text("/bytecode/object")),
                deployed_bytecode: object_bytes(&text("/deployedBytecode/object")),
                source_map: text("/bytecode/sourceMap"),
                deployed_source_map: text("/deployedBytecode/sourceMap"),
                storage_layout: data.get("storageLayout").cloned().filter(|value| !value.is_null()).unwrap_or_else(|| Value::Object(Default::default())),
                method_identifiers: evm
                    .get("methodIdentifiers")
                    .and_then(Value::as_object)
                    .map(|methods| methods.iter().filter_map(|(signature, selector)| Some((signature.clone(), selector.as_str()?.to_string()))).collect())
                    .unwrap_or_default(),
                immutable_references: evm
                    .pointer("/deployedBytecode/immutableReferences")
                    .and_then(Value::as_object)
                    .map(|references| references.iter().map(|(key, refs)| (key.clone(), refs.as_array().cloned().unwrap_or_default())).collect())
                    .unwrap_or_default(),
                source_range: ranges.get(source_key).and_then(|ranges| ranges.get(name)).copied().unwrap_or((-1, -1)),
            };
            artifacts.insert(artifact.qualified_name(), artifact);
        }
    }
    let mut project = Project::new(sources, artifacts, asts, solc_version.to_string());
    project.optimized = optimized;
    project.remappings = remappings;
    project
}

fn parse_version(document: &Value) -> Option<String> {
    let version = document.get("solcVersion").or_else(|| document.get("solcLongVersion"))?.as_str()?;
    let core = version.split('+').next()?;
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())) {
        Some(core.to_string())
    } else {
        None
    }
}

/// Build a Project from a build-info document, as `project_from_build_info`.
pub fn project_from_build_info(document: &Value, base: &str) -> Result<Project, CompileError> {
    if !document.is_object() {
        return Err(CompileError::new("build-info must be a JSON object"));
    }
    let version = parse_version(document).ok_or_else(|| CompileError::new("build-info must include a solcVersion"))?;
    let (Some(input), Some(output)) = (document.get("input").filter(|value| value.is_object()), document.get("output").filter(|value| value.is_object())) else {
        return Err(CompileError::new("expected build-info with embedded input and output"));
    };
    if input.get("language").and_then(Value::as_str) != Some("Solidity") {
        return Err(CompileError::new("only Solidity build-info is supported"));
    }
    let errors: Vec<Value> = output.get("errors").and_then(Value::as_array).into_iter().flatten().filter(|entry| entry.get("severity").and_then(Value::as_str) == Some("error")).cloned().collect();
    if !errors.is_empty() {
        return Err(CompileError { message: "build-info contains compiler errors".into(), diagnostics: errors });
    }
    let settings = input.get("settings").cloned().unwrap_or_else(|| Value::Object(Default::default()));
    if !settings.is_object() {
        return Err(CompileError::new("build-info settings must be an object"));
    }
    let entries = input.get("sources").and_then(Value::as_object).filter(|entries| !entries.is_empty()).ok_or_else(|| CompileError::new("build-info must embed its source contents"))?;
    let mut sources = BTreeMap::new();
    for (key, entry) in entries {
        let content = entry.get("content").and_then(Value::as_str).ok_or_else(|| CompileError::new(format!("build-info source lacks embedded content: {key}")))?;
        let abs_path = std::path::Path::new(base).join(key).to_string_lossy().into_owned();
        sources.insert(key.clone(), SourceFile { key: key.clone(), abs_path, text: content.to_string(), file_id: -1 });
    }
    let libraries = settings.get("libraries").cloned().unwrap_or(Value::Null);
    let mut built = output.clone();
    if let Some(contracts) = built.get_mut("contracts").and_then(Value::as_object_mut) {
        for contracts in contracts.values_mut() {
            for contract in contracts.as_object_mut().into_iter().flat_map(|map| map.values_mut()) {
                for field in ["bytecode", "deployedBytecode"] {
                    if let Some(entry) = contract.get_mut("evm").and_then(|evm| evm.get_mut(field)) {
                        let linked = linked_object(entry, &libraries)?;
                        entry["object"] = Value::String(linked);
                    }
                }
            }
        }
    }
    let optimized = settings.pointer("/optimizer/enabled").and_then(Value::as_bool).unwrap_or(false);
    let remappings = settings.get("remappings").and_then(Value::as_array).map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let mut project = build_project(&built, sources, &version, optimized, remappings);
    if project.artifacts.is_empty() {
        return Err(CompileError::new("build-info contains no contract artifacts"));
    }
    project.compiler_settings = settings;
    Ok(project)
}

/// Read a build-info file (or the single `*.json` in a directory).
pub fn load_build_info(path: &std::path::Path) -> Result<Project, CompileError> {
    let file = if path.is_dir() {
        let mut files: Vec<_> = std::fs::read_dir(path)
            .map_err(|_| CompileError::new("cannot read build-info JSON"))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .collect();
        files.sort();
        if files.len() != 1 {
            return Err(CompileError::new("select one build-info JSON file explicitly"));
        }
        files.remove(0)
    } else {
        path.to_path_buf()
    };
    let text = std::fs::read_to_string(&file).map_err(|_| CompileError::new("cannot read build-info JSON"))?;
    let document: Value = serde_json::from_str(&text).map_err(|_| CompileError::new("cannot read build-info JSON"))?;
    let base = file.parent().map(|parent| parent.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into());
    project_from_build_info(&document, &base)
}
