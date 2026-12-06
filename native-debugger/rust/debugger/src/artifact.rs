//! The artifact model: what a compiled project looks like to the rest of the debugger.
//!
//! Ported from `src/chasm_debugger/compile/model.py`. Downstream modules depend only on
//! these shapes, so a Foundry `out/*.json` importer can produce the same model later.
//! Bytecode identity is metadata-stripped and immutable-masked: a contract with
//! immutables still resolves to its artifact, and pc parity is only claimed over the
//! source-mapped body.

use std::collections::BTreeMap;

use revm::primitives::keccak256;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::metadata::strip_metadata;

/// One .sol file as solc sees it.
#[derive(Clone, Debug)]
pub struct SourceFile {
    /// The identifier solc uses in its input/output, e.g. "Vault.sol".
    pub key: String,
    pub abs_path: String,
    pub text: String,
    /// solc's numeric source index, used by source maps.
    pub file_id: i64,
}

impl SourceFile {
    pub fn name(&self) -> &str {
        self.abs_path.rsplit(['/', '\\']).next().unwrap_or(&self.abs_path)
    }
}

/// One compiled contract, with everything the debugger maps against.
#[derive(Clone, Debug)]
pub struct Artifact {
    pub name: String,
    pub source_key: String,
    pub abi: Vec<serde_json::Value>,
    /// Creation code.
    pub bytecode: Vec<u8>,
    /// Runtime code.
    pub deployed_bytecode: Vec<u8>,
    /// For `bytecode` (constructor debugging).
    pub source_map: String,
    /// For `deployed_bytecode` (the common case).
    pub deployed_source_map: String,
    pub storage_layout: serde_json::Value,
    pub method_identifiers: BTreeMap<String, String>,
    pub immutable_references: BTreeMap<String, Vec<serde_json::Value>>,
    /// Byte range of the `contract X { ... }` declaration.
    pub source_range: (i64, i64),
}

impl Artifact {
    pub fn qualified_name(&self) -> String {
        format!("{}:{}", self.source_key, self.name)
    }

    /// 4-byte selector -> full signature. Malformed entries are skipped, never fatal.
    pub fn selectors(&self) -> BTreeMap<[u8; 4], String> {
        let mut selectors = BTreeMap::new();
        for (signature, selector) in &self.method_identifiers {
            let digits = selector.strip_prefix("0x").unwrap_or(selector);
            if digits.len() != 8 {
                continue;
            }
            let Ok(bytes) = hex_decode(digits) else { continue };
            let mut value = [0u8; 4];
            value.copy_from_slice(&bytes);
            selectors.insert(value, signature.clone());
        }
        selectors
    }
}

/// A compiled set of sources plus the lookups the debugger performs at runtime.
#[derive(Clone, Debug)]
pub struct Project {
    /// By solc source key.
    pub sources: BTreeMap<String, SourceFile>,
    /// By qualified name ("File.sol:Name").
    pub artifacts: BTreeMap<String, Artifact>,
    /// By solc source key.
    pub asts: BTreeMap<String, serde_json::Value>,
    pub solc_version: String,
    pub optimized: bool,
    /// solc import remappings (Foundry projects); needed to recompile for evaluation.
    pub remappings: Vec<String>,
    pub compiler_settings: serde_json::Value,
    code_index: BTreeMap<[u8; 32], String>,
}

impl Project {
    pub fn new(
        sources: BTreeMap<String, SourceFile>,
        artifacts: BTreeMap<String, Artifact>,
        asts: BTreeMap<String, serde_json::Value>,
        solc_version: String,
    ) -> Self {
        let mut code_index = BTreeMap::new();
        for artifact in artifacts.values() {
            if !artifact.deployed_bytecode.is_empty() {
                code_index.insert(code_fingerprint(&artifact.deployed_bytecode, Some(artifact)), artifact.qualified_name());
            }
        }
        Self {
            sources,
            artifacts,
            asts,
            solc_version,
            optimized: false,
            remappings: Vec::new(),
            compiler_settings: serde_json::Value::Null,
            code_index,
        }
    }

    pub fn source_by_id(&self, file_id: i64) -> Option<&SourceFile> {
        self.sources.values().find(|source| source.file_id == file_id)
    }

    /// Identify a deployed contract from the code sitting at its address.
    pub fn artifact_for_code(&self, runtime_code: &[u8]) -> Option<&Artifact> {
        if runtime_code.is_empty() {
            return None;
        }
        if let Some(exact) = self.code_index.get(&code_fingerprint(runtime_code, None)) {
            return self.artifacts.get(exact);
        }
        // Retry per artifact so each one's immutable offsets can be masked.
        let reference_len = strip_metadata(runtime_code).len();
        for artifact in self.artifacts.values() {
            if artifact.deployed_bytecode.is_empty() || strip_metadata(&artifact.deployed_bytecode).len() != reference_len {
                continue;
            }
            if code_fingerprint(runtime_code, Some(artifact)) == code_fingerprint(&artifact.deployed_bytecode, Some(artifact)) {
                return Some(artifact);
            }
        }
        None
    }

    /// Look up by contract name or by qualified "File.sol:Name".
    pub fn artifact(&self, name: &str) -> Option<&Artifact> {
        if let Some(artifact) = self.artifacts.get(name) {
            return Some(artifact);
        }
        let mut matches = self.artifacts.values().filter(|artifact| artifact.name == name);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, ()> {
    if text.len() % 2 != 0 {
        return Err(());
    }
    (0..text.len()).step_by(2).map(|index| u8::from_str_radix(&text[index..index + 2], 16).map_err(|_| ())).collect()
}

/// Metadata-stripped, immutable-masked hash of runtime code.
fn code_fingerprint(code: &[u8], artifact: Option<&Artifact>) -> [u8; 32] {
    let digest = Sha256::digest(masked_body(code, artifact));
    let mut fingerprint = [0u8; 32];
    fingerprint.copy_from_slice(&digest);
    fingerprint
}

/// The metadata-stripped, immutable-masked bytes a fingerprint hashes.
fn masked_body(code: &[u8], artifact: Option<&Artifact>) -> Vec<u8> {
    let mut body = strip_metadata(code);
    if let Some(artifact) = artifact {
        for references in artifact.immutable_references.values() {
            for reference in references {
                let Some(start) = json_int(&reference["start"]) else { continue };
                let Some(length) = json_int(&reference["length"]) else { continue };
                let (Ok(start), Ok(length)) = (usize::try_from(start), usize::try_from(length)) else { continue };
                if start + length <= body.len() {
                    body[start..start + length].fill(0);
                }
            }
        }
    }
    body
}

fn json_int(value: &serde_json::Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.trim().parse().ok())
}

/// Compare a compiled artifact's runtime code against a reference deployment.
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeComparison {
    pub exact_match: bool,
    pub compiled_code_hash: String,
    pub reference_code_hash: String,
    pub comparison: String,
    #[serde(rename = "match")]
    pub matched: bool,
    pub difference: String,
    pub compiled_size: usize,
    pub reference_size: usize,
    pub first_diff_offset: Option<usize>,
}

/// Reports the first divergence over the metadata-stripped, immutable-masked body, so a
/// differing metadata tail or immutable values never count as divergence.
pub fn compare_runtime(artifact: &Artifact, reference: &[u8]) -> RuntimeComparison {
    let compiled = masked_body(&artifact.deployed_bytecode, Some(artifact));
    let other = masked_body(reference, Some(artifact));
    let exact_match = artifact.deployed_bytecode == reference;
    let compiled_code_hash = format!("0x{}", hex_lower(&keccak256(&artifact.deployed_bytecode).0));
    let reference_code_hash = format!("0x{}", hex_lower(&keccak256(reference).0));
    let (matched, difference, first_diff_offset) = if compiled == other {
        (true, "none", None)
    } else {
        let first = compiled.iter().zip(other.iter()).position(|(a, b)| a != b).unwrap_or(compiled.len().min(other.len()));
        (false, "code", Some(first))
    };
    RuntimeComparison {
        exact_match,
        compiled_code_hash,
        reference_code_hash,
        comparison: "source-map-body".to_string(),
        matched,
        difference: difference.to_string(),
        compiled_size: artifact.deployed_bytecode.len(),
        reference_size: reference.len(),
        first_diff_offset,
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}
