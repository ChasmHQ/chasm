//! Running the native solc, ported from `compile/solc.py` and the binary resolution in
//! `compile/solcbin.py`.
//!
//! Only the native path is ported: this finds a compiler the machine already has and
//! never downloads one, because provisioning belongs to the Python frontend and a
//! network fetch inside a debugger is not something the native build should do. The
//! resolution order is Python's: `CHASM_SOLC`, `~/.solcx`, svm, then `solc` on PATH,
//! each confirmed by asking the binary its version.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

pub const DEFAULT_SOLC_VERSION: &str = "0.8.28";

/// Everything the debugger needs, requested in one pass.
pub fn default_output_selection() -> Value {
    json!({
        "*": {
            "*": [
                "abi",
                "evm.bytecode.object",
                "evm.bytecode.sourceMap",
                "evm.deployedBytecode.object",
                "evm.deployedBytecode.sourceMap",
                "evm.deployedBytecode.immutableReferences",
                "evm.methodIdentifiers",
                "storageLayout",
            ],
            "": ["ast"],
        }
    })
}

/// solc rejected the input, or it could not be run. Carries the error diagnostics.
#[derive(Debug, Clone)]
pub struct CompileError {
    pub message: String,
    pub diagnostics: Vec<Value>,
}

impl CompileError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), diagnostics: Vec::new() }
    }
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from)
}

fn executable_name() -> &'static str {
    if cfg!(windows) { "solc.exe" } else { "solc" }
}

/// Python's `binary_path(version)`: `~/.solcx/solc-v{version}/solc[.exe]`.
fn solcx_path(version: &str) -> Option<PathBuf> {
    Some(home()?.join(".solcx").join(format!("solc-v{version}")).join(executable_name()))
}

/// svm's layout, which Python checks second.
fn svm_path(version: &str) -> Option<PathBuf> {
    Some(home()?.join(".svm").join(version).join(format!("solc-{version}")))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

fn version_of(path: &Path) -> Option<String> {
    let output = Command::new(path).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().find(|line| line.contains("Version:"))?;
    Some(line.split("Version:").nth(1)?.trim().split('+').next()?.to_string())
}

/// The solc this machine will compile `version` with, or None. Never downloads.
pub fn find(version: &str) -> Option<PathBuf> {
    if let Some(chosen) = std::env::var_os("CHASM_SOLC").map(PathBuf::from) {
        if chosen.is_file() {
            return Some(chosen);
        }
    }
    let candidates = [solcx_path(version), svm_path(version), which(executable_name())];
    candidates.into_iter().flatten().find(|path| path.is_file() && version_of(path).as_deref() == Some(version))
}

/// Build the standard-JSON payload, as Python's `compile_standard` does.
pub fn standard_input(sources: &BTreeMap<String, String>, optimize: bool, output_selection: Option<Value>, remappings: Option<&[String]>, compiler_settings: Option<&Value>, evm_version: Option<&str>) -> Value {
    let mut settings = match compiler_settings {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        _ => json!({}),
    };
    let object = settings.as_object_mut().expect("settings is an object");
    if !object.contains_key("optimizer") {
        object.insert("optimizer".to_string(), json!({"enabled": optimize}));
    }
    object.insert("outputSelection".to_string(), output_selection.unwrap_or_else(default_output_selection));
    if let Some(remappings) = remappings.filter(|remappings| !remappings.is_empty()) {
        object.insert("remappings".to_string(), json!(remappings));
    }
    if let Some(evm_version) = evm_version {
        object.insert("evmVersion".to_string(), json!(evm_version));
    }
    let sources: serde_json::Map<String, Value> = sources.iter().map(|(key, text)| (key.clone(), json!({"content": text}))).collect();
    json!({"language": "Solidity", "sources": sources, "settings": settings})
}

/// Compile through `solc --standard-json`, as `compile_standard` does.
pub fn compile_standard(sources: &BTreeMap<String, String>, solc_version: &str, optimize: bool, output_selection: Option<Value>, remappings: Option<&[String]>, compiler_settings: Option<&Value>, evm_version: Option<&str>) -> Result<Value, CompileError> {
    let payload = standard_input(sources, optimize, output_selection, remappings, compiler_settings, evm_version);
    run(payload, solc_version)
}

pub fn run(payload: Value, solc_version: &str) -> Result<Value, CompileError> {
    let binary = find(solc_version).ok_or_else(|| CompileError::new(format!("no solc {solc_version} found on this machine (set CHASM_SOLC to a compiler)")))?;
    let mut child = Command::new(&binary)
        .arg("--standard-json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| CompileError::new(format!("could not run {}: {error}", binary.display())))?;
    let input = serde_json::to_vec(&payload).map_err(|error| CompileError::new(error.to_string()))?;
    {
        let stdin = child.stdin.as_mut().ok_or_else(|| CompileError::new("solc stdin is closed"))?;
        stdin.write_all(&input).map_err(|error| CompileError::new(format!("could not write to solc: {error}")))?;
    }
    let output = child.wait_with_output().map_err(|error| CompileError::new(format!("could not wait for solc: {error}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let document: Value = serde_json::from_str(&stdout).map_err(|_| {
        // solc prints nothing on stdout when it cannot even start a compile.
        let stderr = String::from_utf8_lossy(&output.stderr);
        CompileError::new(if stderr.trim().is_empty() { "solc produced no output".to_string() } else { stderr.trim().to_string() })
    })?;
    if let Some(errors) = document.get("errors").and_then(Value::as_array) {
        let failures: Vec<&Value> = errors.iter().filter(|error| error.get("severity").and_then(Value::as_str) == Some("error")).collect();
        if !failures.is_empty() {
            let message = failures.iter().filter_map(|error| error.get("formattedMessage").and_then(Value::as_str)).collect::<Vec<_>>().join("\n");
            return Err(CompileError { message, diagnostics: failures.into_iter().cloned().collect() });
        }
    }
    Ok(document)
}
