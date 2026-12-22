//! Turns a workspace compile into the contract list.
use super::*;

/// Recursively render a Solidity ABI type, expanding tuple components so that
/// same-name overloads with differently shaped tuples stay distinguishable.
pub fn abi_type_label(entry: &Value) -> String {
    let raw = entry.get("type").and_then(Value::as_str).unwrap_or("");
    if let Some(suffix) = raw.strip_prefix("tuple") {
        let inner = entry
            .get("components")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(abi_type_label)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        format!("({inner}){suffix}")
    } else {
        raw.to_string()
    }
}

fn checked_abi_type_label(entry: &Value) -> Result<String, String> {
    fn check(entry: &Value, depth: usize, remaining: &mut usize) -> Result<(), String> {
        if depth > 32 || *remaining == 0 {
            return Err("ABI type nesting is too large.".into());
        }
        *remaining -= 1;
        let raw = entry
            .get("type")
            .and_then(Value::as_str)
            .ok_or("ABI parameter type is missing.")?;
        let end = raw.find('[').unwrap_or(raw.len());
        let (base, mut suffix) = raw.split_at(end);
        let mut dimensions = 0;
        while !suffix.is_empty() {
            let rest = suffix.strip_prefix('[').ok_or("Invalid ABI array type.")?;
            let close = rest.find(']').ok_or("Invalid ABI array type.")?;
            let size = &rest[..close];
            if !size.is_empty()
                && (!size.bytes().all(|byte| byte.is_ascii_digit())
                    || size.starts_with('0')
                    || size.parse::<usize>().is_err())
            {
                return Err("Invalid ABI array length.".into());
            }
            dimensions += 1;
            if depth + dimensions > 32 {
                return Err("ABI type nesting is too large.".into());
            }
            suffix = &rest[close + 1..];
        }
        match base {
            "address" | "bool" | "string" | "bytes" => (),
            "tuple" => {
                let components = entry
                    .get("components")
                    .and_then(Value::as_array)
                    .ok_or("Tuple components are missing.")?;
                for component in components {
                    check(component, depth + dimensions + 1, remaining)?;
                }
            }
            _ if base.starts_with("uint") || base.starts_with("int") => {
                let width = if let Some(width) = base.strip_prefix("uint") {
                    width
                } else {
                    &base[3..]
                };
                let bits = if width.is_empty() {
                    256
                } else {
                    if width.starts_with('0') || !width.bytes().all(|byte| byte.is_ascii_digit()) {
                        return Err("Invalid ABI integer width.".into());
                    }
                    width
                        .parse::<usize>()
                        .map_err(|_| "Invalid ABI integer width.")?
                };
                if bits == 0 || bits > 256 || bits % 8 != 0 {
                    return Err("Invalid ABI integer width.".into());
                }
            }
            _ if base.starts_with("bytes") => {
                let width = &base[5..];
                if width.starts_with('0')
                    || !width.bytes().all(|byte| byte.is_ascii_digit())
                    || !(1..=32).contains(&width.parse::<usize>().unwrap_or(0))
                {
                    return Err("Invalid ABI bytes width.".into());
                }
            }
            _ => return Err("Unsupported ABI parameter type.".into()),
        }
        if base != "tuple" && entry.get("components").is_some() {
            return Err("Only tuple types may declare components.".into());
        }
        Ok(())
    }
    check(entry, 0, &mut 4096)?;
    Ok(abi_type_label(entry))
}

pub struct CompileReport {
    pub contracts: Vec<ContractItem>,
    pub ambiguous_names: HashSet<String>,
    pub skipped: usize,
    /// Storage layout per contract name, when the compiler emitted one.
    pub layouts: HashMap<String, Value>,
    /// Runtime code, deployed source map and source path per contract name.
    pub runtimes: HashMap<String, RuntimeInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeInfo {
    pub code: Vec<u8>,
    pub source_map: String,
    pub source_path: String,
    pub source_snapshot: Option<String>,
    pub source_unit: Option<String>,
    /// solc source id of `source_path`; source map entries with another id
    /// are imports or compiler-generated code.
    pub source_id: Option<u32>,
    /// solc AST of `source_path`, for naming local variables in the debugger.
    pub ast: Option<Value>,
    /// Immutable and link byte ranges of `code`, ignored when matching.
    pub variable: Vec<(usize, usize)>,
}

impl CompileReport {
    pub fn warning(&self) -> Option<String> {
        (self.skipped > 0).then(|| {
            format!(
                "Skipped {} artifact(s) with an invalid ABI, ambiguous name or missing name.",
                self.skipped
            )
        })
    }
}

pub fn contracts_from_compile_report(raw: &str) -> Result<CompileReport, String> {
    parse_compile_report(raw, None)
}

fn report_from_workspace(compiled: crate::compiler::WorkspaceCompile) -> Result<CompileReport, String> {
    parse_compile_report(compiled.json(), Some(&compiled))
}

fn parse_compile_report(raw: &str, compiled: Option<&crate::compiler::WorkspaceCompile>) -> Result<CompileReport, String> {
    let value: Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    if value.get("type").and_then(Value::as_str) != Some("compile_success") {
        return Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("compile failed")
            .to_string());
    }
    let Some(items) = value.get("contracts").and_then(Value::as_array) else {
        return Ok(CompileReport {
            contracts: Vec::new(),
            ambiguous_names: HashSet::new(),
            skipped: 0,
            layouts: HashMap::new(),
            runtimes: HashMap::new(),
        });
    };
    let mut contracts = Vec::new();
    let mut skipped = 0;
    let mut layouts = HashMap::new();
    let mut runtimes = HashMap::new();
    let mut name_counts = HashMap::new();
    for name in items.iter().filter_map(|item| item.get("name").and_then(Value::as_str).filter(|name| !name.is_empty())) {
        *name_counts.entry(name).or_insert(0usize) += 1;
    }
    let ambiguous_names: HashSet<String> = name_counts.iter()
        .filter(|(_, count)| **count > 1)
        .map(|(name, _)| (*name).to_string())
        .collect();
    for (index, item) in items.iter().enumerate() {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            skipped += 1;
            continue;
        };
        if ambiguous_names.contains(name) {
            skipped += 1;
            continue;
        }
        let kind = item
            .get("source_type")
            .and_then(Value::as_str)
            .unwrap_or("src")
            .to_string();
        let artifact = item.get("artifact");
        let bytecode = artifact
            .and_then(|a| a.pointer("/bytecode/object"))
            .and_then(Value::as_str)
            .map(|s| {
                if s.starts_with("0x") {
                    s.to_string()
                } else {
                    format!("0x{s}")
                }
            })
            .unwrap_or_default();
        let raw_abi = artifact.and_then(|a| a.get("abi")).unwrap_or(&Value::Null);
        let Ok(constructor) = ConstructorSpec::from_abi(raw_abi) else {
            skipped += 1;
            continue;
        };
        let Ok(abi) = serde_json::from_value::<ethers::abi::Abi>(raw_abi.clone()) else {
            skipped += 1;
            continue;
        };
        let constructor_sig = constructor
            .as_ref()
            .filter(|spec| !spec.inputs.is_empty())
            .map(|spec| {
                format!(
                    "constructor({})",
                    spec.inputs
                        .iter()
                        .map(|param| param.kind.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .unwrap_or_default();
        let functions = raw_abi
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry.get("type").and_then(Value::as_str) == Some("function"))
            .map(|entry| -> Result<FunctionInfo, String> {
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .ok_or("Function name is missing.")?
                    .to_string();
                let inputs = entry
                    .get("inputs")
                    .and_then(Value::as_array)
                    .ok_or("Function inputs are missing.")?;
                let mut params = Vec::new();
                for input in inputs {
                    let kind = checked_abi_type_label(input)?;
                    let param_name = input
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    params.push((param_name, kind));
                }
                for output in entry
                    .get("outputs")
                    .and_then(Value::as_array)
                    .ok_or("Function outputs are missing.")?
                {
                    checked_abi_type_label(output)?;
                }
                let inputs = params
                    .iter()
                    .map(|(param_name, kind)| format!("{kind} {param_name}").trim().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let mutability = entry
                    .get("stateMutability")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(FunctionInfo {
                    name,
                    inputs,
                    mutability,
                    params,
                })
            })
            .collect::<Result<Vec<_>, _>>();
        let Ok(functions) = functions else {
            skipped += 1;
            continue;
        };
        if name_counts.get(name) == Some(&1) {
            if let Some(layout) = item.pointer("/artifact/storageLayout").filter(|layout| layout["storage"].is_array()) {
                layouts.insert(name.to_string(), layout.clone());
            }
            if let Some(code) = item.pointer("/artifact/deployedBytecode/object").and_then(Value::as_str)
                .and_then(|code| ethers::utils::hex::decode(code.trim_start_matches("0x")).ok()) {
                runtimes.insert(name.to_string(), RuntimeInfo {
                    code,
                    source_map: item.pointer("/artifact/deployedBytecode/sourceMap").and_then(Value::as_str).unwrap_or("").to_string(),
                    source_path: item.get("source_path").and_then(Value::as_str).unwrap_or("").to_string(),
                    source_snapshot: compiled.and_then(|compiled| compiled.provenance(index)).map(|(source, _)| source.to_owned()),
                    source_unit: compiled.and_then(|compiled| compiled.provenance(index)).map(|(_, unit)| unit.to_owned()),
                    source_id: item.pointer("/artifact/id").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok()),
                    ast: item.pointer("/artifact/ast").filter(|ast| ast.is_object()).cloned(),
                    variable: item.pointer("/artifact/deployedBytecode").map(crate::desktop::trace_debug::variable_ranges).unwrap_or_default(),
                });
            }
        }
        let artifact_id = crate::desktop::contract_state::ArtifactId::from_parts(&serde_json::json!({
            "version": 1, "origin": "workspace", "name": name,
            "source": item.get("source_path"), "abi": raw_abi, "bytecode": bytecode,
            "storage_layout": artifact.and_then(|value| value.get("storageLayout")),
        }));
        contracts.push(ContractItem {
            artifact_id: Some(artifact_id),
            abi,
            name: name.to_string(),
            kind,
            functions,
            bytecode,
            constructor_sig,
            constructor,
            constructor_error: None,
        });
    }
    Ok(CompileReport { contracts, ambiguous_names, skipped, layouts, runtimes })
}

#[cfg(test)]
pub fn contracts_from_compile(raw: &str) -> Result<Vec<ContractItem>, String> {
    let report = contracts_from_compile_report(raw)?;
    if let Some(warning) = report.warning() {
        return Err(warning);
    }
    Ok(report.contracts)
}

pub fn compile_workspace_report(root: &Path) -> Result<CompileReport, String> {
    // Only workspace sources are compiled, so the storage layout stays small
    // and the Storage tab can name every variable without a second compile.
    // Remappings and solc settings come from foundry.toml or chasm.toml, never both.
    let effective = crate::build_config::resolve(root)?;
    let (remappings, settings) = (effective.remappings.clone(), effective.compiler.clone());
    let compile = || -> Result<crate::compiler::WorkspaceCompile, String> {
        Compiler::new_for_storage_layout_with_solc(root.to_path_buf(), remappings.clone(), &settings.solc)
            .and_then(|mut compiler| compiler.apply_settings(&settings).map(|_| compiler))
            .and_then(|compiler| compiler.compile_workspace())
            .map_err(|error| error.to_string())
    };
    // solc can be interrupted (0xc000013a) while the desktop detaches from its
    // launching console at startup; that is not a source error, so retry once.
    let raw = match compile() {
        Err(error) if error.contains("0xc000013a") => compile(),
        other => other,
    };
    let raw = raw.map_err(|error| match crate::build_config::duplicate_library_hint(&error, &remappings) {
        Some(hint) => format!("{hint}\n\n{error}"),
        None => error,
    })?;
    report_from_workspace(raw)
}

// ── Foundry workspace client ────────────────────────────────────────────────
