//! Per-code-object lookups, cached by code identity.
//!
//! Ported from `src/chasm_debugger/session/code.py`. A contract's code is resolved
//! once, not once per opcode: which artifact it came from, its source map, its
//! disassembly. Creation and runtime code use separate identities because their source
//! maps differ.
//!
//! Pending breakpoint resolution and the local-declaration table belong to the session
//! layer (they need `LocalsIndex` and the breakpoint set); they are added there rather
//! than duplicated here.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use revm::primitives::keccak256;

use crate::artifact::{Artifact, Project};
use crate::disasm::Disassembly;
use crate::locals::index::{LocalVar, LocalsIndex, declaration_pcs};
use crate::mapping::{LineIndex, PcMap};

/// Keccak of the code plus 'C' for creation code, 'R' for runtime code.
fn code_key(code: &[u8], is_create: bool) -> [u8; 33] {
    let mut key = [0u8; 33];
    key[..32].copy_from_slice(&keccak256(code).0);
    key[32] = if is_create { b'C' } else { b'R' };
    key
}

/// Resolves running bytecode back to the source it was compiled from.
pub struct CodeIndex {
    project: Project,
    line_indexes: HashMap<i64, LineIndex>,
    artifact_cache: HashMap<[u8; 33], Option<String>>,
    pcmap_cache: HashMap<[u8; 33], Option<Arc<PcMap>>>,
    disasm_cache: HashMap<[u8; 33], Arc<Disassembly>>,
    decl_cache: HashMap<[u8; 33], Arc<BTreeMap<usize, LocalVar>>>,
}

impl CodeIndex {
    pub fn new(project: Project, line_indexes: HashMap<i64, LineIndex>) -> Self {
        Self { project, line_indexes, artifact_cache: HashMap::new(), pcmap_cache: HashMap::new(), disasm_cache: HashMap::new(), decl_cache: HashMap::new() }
    }

    /// Accepts "Bank.sol" or a suffix of the path, as gdb accepts a basename.
    pub fn file_id_for(&self, source_key: &str) -> Option<i64> {
        if let Some(source) = self.project.sources.get(source_key) {
            return Some(source.file_id);
        }
        self.project
            .sources
            .iter()
            .find(|(key, candidate)| key.ends_with(source_key) || candidate.abs_path.ends_with(source_key))
            .map(|(_, candidate)| candidate.file_id)
    }

    pub fn artifact_for(&mut self, code: &[u8], is_create: bool) -> Option<&Artifact> {
        let key = code_key(code, is_create);
        if !self.artifact_cache.contains_key(&key) {
            let name = if is_create {
                // Creation code is `constructor bytecode + abi-encoded args`; match on prefix.
                self.project.artifacts.values().find(|candidate| !candidate.bytecode.is_empty() && code.starts_with(&candidate.bytecode)).map(|artifact| artifact.qualified_name())
            } else {
                self.project.artifact_for_code(code).map(|artifact| artifact.qualified_name())
            };
            self.artifact_cache.insert(key, name);
        }
        self.artifact_cache.get(&key).and_then(Option::as_ref).and_then(|name| self.project.artifacts.get(name))
    }

    pub fn pcmap_for(&mut self, code: &[u8], artifact: Option<&Artifact>, is_create: bool) -> Option<&PcMap> {
        let artifact = artifact?;
        let key = code_key(code, is_create);
        if !self.pcmap_cache.contains_key(&key) {
            let source_map = if is_create { &artifact.source_map } else { &artifact.deployed_source_map };
            let pcmap = (!source_map.is_empty()).then(|| Arc::new(PcMap::new(code, source_map, &self.line_indexes)));
            self.pcmap_cache.insert(key, pcmap);
        }
        self.pcmap_cache.get(&key).and_then(|cached| cached.as_deref())
    }

    /// Shared pc map, so a live frame can hold it while the index caches it.
    pub fn pcmap_shared(&mut self, code: &[u8], artifact: Option<&Artifact>, is_create: bool) -> Option<Arc<PcMap>> {
        let source_map = artifact.map(|artifact| if is_create { artifact.source_map.clone() } else { artifact.deployed_source_map.clone() })?;
        self.pcmap_from_map(code, Some(&source_map), is_create)
    }

    /// Build or reuse the pc map for a code object from its source map text.
    pub fn pcmap_from_map(&mut self, code: &[u8], source_map: Option<&str>, is_create: bool) -> Option<Arc<PcMap>> {
        let key = code_key(code, is_create);
        if !self.pcmap_cache.contains_key(&key) {
            let pcmap = source_map.filter(|source_map| !source_map.is_empty()).map(|source_map| Arc::new(PcMap::new(code, source_map, &self.line_indexes)));
            self.pcmap_cache.insert(key, pcmap);
        }
        self.pcmap_cache.get(&key).and_then(Clone::clone)
    }

    pub fn disassembly_for(&mut self, code: &[u8]) -> &Disassembly {
        self.disassembly_shared(code).as_ref()
    }

    pub fn disassembly_shared(&mut self, code: &[u8]) -> &Arc<Disassembly> {
        let key = code_key(code, false);
        self.disasm_cache.entry(key).or_insert_with(|| Arc::new(Disassembly::new(code)))
    }

    /// pc -> local declaration for this code object, built once and shared.
    pub fn declarations_shared(&mut self, code: &[u8], pcmap: Option<&PcMap>, is_create: bool, locals: &LocalsIndex) -> Arc<BTreeMap<usize, LocalVar>> {
        let key = code_key(code, is_create);
        if !self.decl_cache.contains_key(&key) {
            let declarations = pcmap.map(|pcmap| declaration_pcs(pcmap, locals)).unwrap_or_default();
            self.decl_cache.insert(key, Arc::new(declarations));
        }
        Arc::clone(self.decl_cache.get(&key).expect("declarations cached"))
    }

    /// Snap a source line to the nearest line with code and return its pcs.
    ///
    /// Every artifact is searched, because `break Foo.sol:12` should work before the
    /// contract in question has been deployed. The snapped line is chosen across all
    /// artifacts first, then pcs are collected only for that line.
    pub fn resolve_line(&self, file_id: i64, line: usize) -> (usize, Vec<usize>) {
        let maps: Vec<PcMap> = self
            .project
            .artifacts
            .values()
            .filter(|artifact| !artifact.deployed_bytecode.is_empty() && !artifact.deployed_source_map.is_empty())
            .map(|artifact| PcMap::new(&artifact.deployed_bytecode, &artifact.deployed_source_map, &self.line_indexes))
            .collect();
        let Some(best_line) = maps.iter().filter_map(|pcmap| pcmap.nearest_executable_line(file_id, line)).min() else {
            return (line, Vec::new());
        };
        let mut pcs: Vec<usize> = maps.iter().filter_map(|pcmap| pcmap.pcs_for_line(file_id, best_line).iter().copied().min()).collect();
        pcs.sort_unstable();
        pcs.dedup();
        (best_line, pcs)
    }
}
