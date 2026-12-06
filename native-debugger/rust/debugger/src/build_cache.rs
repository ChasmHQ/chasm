//! On-disk build cache and forge-shaped artifacts, ported from `cache.py`,
//! `compile/build.py` (`_compile_unit`) and `artifacts.py`.
//!
//! A compilation unit (settings + every source's content hash) is stored as one gzipped
//! copy of solc's standard-JSON output, so a re-run with nothing edited skips solc. On a
//! miss, the newest unit with the same settings and source set is the base for a
//! partial build: solc still gets every source, but `outputSelection` narrows to the
//! dirty files and their importers. Every failure here is a miss, never an error.
//!
//! The files are interchangeable with Python's: the same unit and settings hashes, the
//! same `index.json` and the same `out/chasm/<File.sol>/<Contract>.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::artifact::{Artifact, Project};
use crate::compile::solc::{CompileError, compile_standard, default_output_selection};
use crate::web::json::Json;

/// Bump when the cached document's meaning changes. Settings and output selection are
/// hashed, not versioned.
pub const CACHE_SCHEMA: u64 = 1;

/// Units kept per project.
const MAX_UNITS: usize = 5;

/// Above this share of dirty sources a partial build saves nothing worth the merge.
const PARTIAL_LIMIT: f64 = 0.6;

/// Artifacts nest one level under the project's `out` directory.
pub const SUBDIR: &str = "chasm";

fn sha256_hex(bytes: &[u8]) -> String {
    crate::artifact::hex_lower(&Sha256::digest(bytes))
}

/// `cache_dir`: `cache/chasm/` in a Foundry project, else a per-root directory under the
/// user cache.
pub fn cache_dir(root: &Path) -> PathBuf {
    if root.join("foundry.toml").is_file() {
        return root.join("cache").join("chasm");
    }
    let absolute = crate::foundry::absolute(root);
    let digest = sha256_hex(absolute.to_string_lossy().as_bytes());
    PathBuf::from(crate::doctor::user_cache_dir()).join("projects").join(&digest[..16])
}

/// Source key -> content hash.
pub fn hash_sources(sources: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    sources.iter().map(|(key, text)| (key.clone(), sha256_hex(text.as_bytes()))).collect()
}

/// `settings_hash`: `json.dumps(..., sort_keys=True)` of the settings, hashed.
pub fn settings_hash(solc_version: &str, optimize: bool, evm_version: Option<&str>, remappings: &[String], output_selection: &Value) -> String {
    let mut sorted: Vec<String> = remappings.to_vec();
    sorted.sort();
    let payload = Json::obj([
        ("schema", Json::from(CACHE_SCHEMA)),
        ("solc", Json::from(solc_version)),
        ("optimize", Json::from(optimize)),
        ("evm", evm_version.map(Json::from).unwrap_or(Json::Null)),
        ("remappings", Json::Arr(sorted.into_iter().map(Json::from).collect())),
        ("selection", Json::from(output_selection)),
    ]);
    sha256_hex(payload.sorted().dumps_spaced().as_bytes())
}

/// `unit_hash`: `json.dumps([settings, sorted(hashes.items())], sort_keys=True)`.
pub fn unit_hash(settings: &str, hashes: &BTreeMap<String, String>) -> String {
    let pairs = hashes.iter().map(|(key, hash)| Json::Arr(vec![Json::from(key.as_str()), Json::from(hash.as_str())])).collect();
    let payload = Json::Arr(vec![Json::from(settings), Json::Arr(pairs)]);
    sha256_hex(payload.sorted().dumps_spaced().as_bytes())
}

/// `dependents`: `seed` plus every source that transitively imports one of them.
pub fn dependents(edges: &BTreeMap<String, Vec<String>>, seed: &BTreeSet<String>) -> BTreeSet<String> {
    let mut importers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (importer, imported) in edges {
        for target in imported {
            importers.entry(target.as_str()).or_default().push(importer.as_str());
        }
    }
    let mut reached = seed.clone();
    let mut queue: Vec<String> = seed.iter().cloned().collect();
    while let Some(next) = queue.pop() {
        for importer in importers.get(next.as_str()).into_iter().flatten() {
            if reached.insert(importer.to_string()) {
                queue.push(importer.to_string());
            }
        }
    }
    reached
}

/// `dirty_sources`: sources whose output cannot be reused from a build of `base`.
pub fn dirty_sources(current: &BTreeMap<String, String>, base: &BTreeMap<String, String>, edges: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    let changed: BTreeSet<String> = current.iter().filter(|(key, hash)| base.get(*key) != Some(*hash)).map(|(key, _)| key.clone()).collect();
    dependents(edges, &changed).into_iter().filter(|key| current.contains_key(key)).collect()
}

/// `worth_partial`.
pub fn worth_partial(dirty: &BTreeSet<String>, total: usize) -> bool {
    let limit = ((total as f64 * PARTIAL_LIMIT) as usize).max(1);
    !dirty.is_empty() && dirty.len() <= limit
}

/// `merge_output`: overlay a narrowed compile onto the base, or `None` when a reused
/// source id moved.
pub fn merge_output(base: &Value, new: &Value, dirty: &BTreeSet<String>) -> Option<Value> {
    let empty = Map::new();
    let section = |document: &Value, key: &str| document.get(key).and_then(Value::as_object).cloned().unwrap_or_else(|| empty.clone());
    let (base_sources, new_sources) = (section(base, "sources"), section(new, "sources"));
    let (base_contracts, new_contracts) = (section(base, "contracts"), section(new, "contracts"));
    let mut sources = Map::new();
    let mut contracts = Map::new();
    for (key, entry) in &new_sources {
        if dirty.contains(key) {
            entry.get("ast")?;
            sources.insert(key.clone(), entry.clone());
            if let Some(contract) = new_contracts.get(key) {
                contracts.insert(key.clone(), contract.clone());
            }
            continue;
        }
        let cached = base_sources.get(key)?;
        if cached.get("id") != entry.get("id") {
            return None;
        }
        sources.insert(key.clone(), cached.clone());
        if let Some(contract) = base_contracts.get(key) {
            contracts.insert(key.clone(), contract.clone());
        }
    }
    Some(json!({"sources": sources, "contracts": contracts}))
}

/// The unit store for one project root.
pub struct BuildCache {
    pub dir: PathBuf,
}

impl BuildCache {
    fn path(&self, unit: &str) -> PathBuf {
        self.dir.join(format!("{unit}.json.gz"))
    }

    pub fn load(&self, unit: &str) -> Option<Value> {
        let file = std::fs::File::open(self.path(unit)).ok()?;
        let mut text = Vec::new();
        flate2::read::GzDecoder::new(file).read_to_end(&mut text).ok()?;
        let document: Value = serde_json::from_slice(&text).ok()?;
        (document.is_object() && document.get("sources").is_some()).then_some(document)
    }

    /// Newest unit built with the same settings from the same source set, if any.
    pub fn base_for(&self, settings: &str, keys: &BTreeSet<String>) -> Option<(Value, BTreeMap<String, String>)> {
        let index = self.index();
        let units = index.get("units").and_then(Value::as_object)?;
        let mut entries: Vec<(&String, &Value)> = units
            .iter()
            .filter(|(_, meta)| {
                let names: BTreeSet<String> = meta.get("sources").and_then(Value::as_object).map(|sources| sources.keys().cloned().collect()).unwrap_or_default();
                meta.get("settings").and_then(Value::as_str) == Some(settings) && names == *keys
            })
            .collect();
        // Newest first; `sort_by` is stable, as `sorted(..., reverse=True)` is.
        entries.sort_by(|left, right| created(right.1).partial_cmp(&created(left.1)).unwrap_or(std::cmp::Ordering::Equal));
        for (name, meta) in entries {
            if let Some(document) = self.load(name) {
                let hashes = meta.get("sources").and_then(Value::as_object).map(|sources| sources.iter().filter_map(|(key, hash)| Some((key.clone(), hash.as_str()?.to_string()))).collect()).unwrap_or_default();
                return Some((document, hashes));
            }
        }
        None
    }

    /// Store one unit and record it in `index.json`; any failure is ignored. `order` is
    /// Python's dict order for the sources (own files, then libraries).
    pub fn store(&self, unit: &str, document: &Value, settings: &str, hashes: &BTreeMap<String, String>, order: &[String]) {
        let _ = self.try_store(unit, document, settings, hashes, order);
    }

    fn try_store(&self, unit: &str, document: &Value, settings: &str, hashes: &BTreeMap<String, String>, order: &[String]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(1));
        encoder.write_all(Json::from(document).dumps_spaced().as_bytes())?;
        write_atomic(&self.path(unit), &encoder.finish()?)?;
        let mut index = self.index_json();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_secs_f64()).unwrap_or(0.0);
        let mut units: Vec<(String, Json)> = match index.iter().find(|(key, _)| key == "units") {
            Some((_, Json::Obj(units))) => units.clone(),
            _ => Vec::new(),
        };
        let sources = Json::Obj(order.iter().filter_map(|key| Some((key.clone(), Json::from(hashes.get(key)?.as_str())))).collect());
        let meta = Json::obj([("settings", Json::from(settings)), ("sources", sources), ("created", Json::Int(python_float(now)))]);
        match units.iter_mut().find(|(name, _)| name == unit) {
            Some(entry) => entry.1 = meta,
            None => units.push((unit.to_string(), meta)),
        }
        self.prune(&mut units);
        set_key(&mut index, "units", Json::Obj(units));
        set_key(&mut index, "schema", Json::from(CACHE_SCHEMA));
        write_atomic(&self.dir.join("index.json"), python_indent1(&Json::Obj(index)).as_bytes())
    }

    fn index(&self) -> Value {
        let Ok(text) = std::fs::read(self.dir.join("index.json")) else {
            return json!({});
        };
        match serde_json::from_slice::<Value>(&text) {
            Ok(index) if index.is_object() && index.get("schema").and_then(Value::as_u64) == Some(CACHE_SCHEMA) => index,
            _ => json!({}),
        }
    }

    /// The index with Python's key order kept, for rewriting.
    fn index_json(&self) -> Vec<(String, Json)> {
        let Ok(text) = std::fs::read_to_string(self.dir.join("index.json")) else {
            return Vec::new();
        };
        if self.index().as_object().is_none_or(Map::is_empty) {
            return Vec::new();
        }
        match parse_index(&text) {
            Some(Json::Obj(entries)) => entries,
            _ => Vec::new(),
        }
    }

    fn prune(&self, units: &mut Vec<(String, Json)>) {
        let mut order: Vec<usize> = (0..units.len()).collect();
        order.sort_by(|left, right| created_json(&units[*right].1).partial_cmp(&created_json(&units[*left].1)).unwrap_or(std::cmp::Ordering::Equal));
        let stale: BTreeSet<String> = order.iter().skip(MAX_UNITS).map(|index| units[*index].0.clone()).collect();
        for name in &stale {
            let _ = std::fs::remove_file(self.path(name));
        }
        units.retain(|(name, _)| !stale.contains(name));
    }
}

fn created(meta: &Value) -> f64 {
    meta.get("created").and_then(Value::as_f64).unwrap_or(0.0)
}

fn created_json(meta: &Json) -> f64 {
    match meta {
        Json::Obj(entries) => entries.iter().find(|(key, _)| key == "created").and_then(|(_, value)| match value {
            Json::Int(text) => text.parse().ok(),
            _ => None,
        }),
        _ => None,
    }
    .unwrap_or(0.0)
}

fn set_key(entries: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match entries.iter_mut().find(|(name, _)| name == key) {
        Some(entry) => entry.1 = value,
        None => entries.push((key.to_string(), value)),
    }
}

/// Python's `repr(float)`: the shortest round-tripping digits.
fn python_float(value: f64) -> String {
    let text = format!("{value:?}");
    if text.contains('.') || text.contains('e') { text } else { format!("{text}.0") }
}

/// `index.json` keeps float timestamps, which `Json::parse` refuses; read them as raw
/// number text so a rewrite keeps every other unit byte for byte.
fn parse_index(text: &str) -> Option<Json> {
    let value: Value = serde_json::from_str(text).ok()?;
    fn convert(value: &Value) -> Json {
        match value {
            Value::Null => Json::Null,
            Value::Bool(flag) => Json::Bool(*flag),
            Value::Number(number) => Json::Int(match number.as_f64() {
                Some(float) if !number.is_i64() && !number.is_u64() => python_float(float),
                _ => number.to_string(),
            }),
            Value::String(text) => Json::Str(text.clone()),
            Value::Array(items) => Json::Arr(items.iter().map(convert).collect()),
            Value::Object(object) => Json::Obj(object.iter().map(|(key, child)| (key.clone(), convert(child))).collect()),
        }
    }
    let converted = convert(&value);
    // serde_json's map is sorted; Python's index keeps insertion order. Re-read the key
    // order from the text itself.
    Some(reorder(converted, text))
}

/// Restore the document's own key order (serde_json without `preserve_order` sorts).
fn reorder(value: Json, text: &str) -> Json {
    match Json::parse(&strip_floats(text)) {
        Ok(ordered) => merge_order(ordered, value),
        Err(_) => value,
    }
}

/// Replace float literals by `0` so `Json::parse` accepts the text for its key order.
fn strip_floats(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            out.push(byte as char);
            if byte == b'\\' && index + 1 < bytes.len() {
                out.push(bytes[index + 1] as char);
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            out.push('"');
            index += 1;
            continue;
        }
        if byte == b'-' || byte.is_ascii_digit() {
            let start = index;
            while index < bytes.len() && (bytes[index].is_ascii_digit() || matches!(bytes[index], b'-' | b'+' | b'.' | b'e' | b'E')) {
                index += 1;
            }
            let literal = &text[start..index];
            out.push_str(if literal.contains(['.', 'e', 'E']) { "0" } else { literal });
            continue;
        }
        out.push(byte as char);
        index += 1;
    }
    out
}

/// Take the key order from `ordered` and the values from `values`.
fn merge_order(ordered: Json, values: Json) -> Json {
    match (ordered, values) {
        (Json::Obj(order), Json::Obj(mut entries)) => Json::Obj(
            order
                .into_iter()
                .filter_map(|(key, shape)| {
                    let at = entries.iter().position(|(name, _)| *name == key)?;
                    let (_, value) = entries.remove(at);
                    Some((key, merge_order(shape, value)))
                })
                .collect(),
        ),
        (Json::Arr(order), Json::Arr(items)) => Json::Arr(order.into_iter().zip(items).map(|(shape, value)| merge_order(shape, value)).collect()),
        (_, value) => value,
    }
}

/// `json.dumps(index, indent=1)` (ASCII-escaped, `", "` never used with an indent).
fn python_indent1(value: &Json) -> String {
    let mut out = String::new();
    write_indented(value, &mut out, 0);
    out
}

fn write_indented(value: &Json, out: &mut String, depth: usize) {
    match value {
        Json::Arr(items) if !items.is_empty() => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                out.push_str(if index > 0 { ",\n" } else { "\n" });
                out.push_str(&" ".repeat(depth + 1));
                write_indented(item, out, depth + 1);
            }
            out.push('\n');
            out.push_str(&" ".repeat(depth));
            out.push(']');
        }
        Json::Obj(entries) if !entries.is_empty() => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                out.push_str(if index > 0 { ",\n" } else { "\n" });
                out.push_str(&" ".repeat(depth + 1));
                out.push_str(&Json::from(key.as_str()).dumps());
                out.push_str(": ");
                write_indented(item, out, depth + 1);
            }
            out.push('\n');
            out.push_str(&" ".repeat(depth));
            out.push('}');
        }
        other => out.push_str(&other.dumps()),
    }
}

/// `open_cache`: `None` when caching is off or `CHASM_NO_CACHE` is set.
pub fn open_cache(root: &Path, enabled: bool) -> Option<BuildCache> {
    if !enabled || std::env::var_os("CHASM_NO_CACHE").is_some_and(|value| !value.is_empty()) {
        return None;
    }
    Some(BuildCache { dir: cache_dir(root) })
}

fn write_atomic(path: &Path, payload: &[u8]) -> std::io::Result<()> {
    let temporary = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    std::fs::write(&temporary, payload)?;
    std::fs::rename(&temporary, path)
}

/// `_partial_selection`: output for the dirty sources only.
fn partial_selection(dirty: &BTreeSet<String>) -> Value {
    let every = default_output_selection()["*"].clone();
    Value::Object(dirty.iter().map(|key| (key.clone(), every.clone())).collect())
}

fn cacheable(output: &Value) -> Value {
    json!({
        "sources": output.get("sources").cloned().unwrap_or_else(|| json!({})),
        "contracts": output.get("contracts").cloned().unwrap_or_else(|| json!({})),
    })
}

/// `_compile_unit`: run solc for this unit, narrowing to what changed when possible.
#[allow(clippy::too_many_arguments)]
pub fn compile_unit(
    texts: &BTreeMap<String, String>,
    version: &str,
    optimize: bool,
    evm_version: Option<&str>,
    remappings: &[String],
    base: Option<(Value, BTreeMap<String, String>)>,
    hashes: &BTreeMap<String, String>,
    edges: &BTreeMap<String, Vec<String>>,
    on_notice: &mut dyn FnMut(&str),
) -> Result<Value, CompileError> {
    if let Some((base_document, base_hashes)) = base {
        let dirty = dirty_sources(hashes, &base_hashes, edges);
        if worth_partial(&dirty, texts.len()) {
            let output = compile_standard(texts, version, optimize, Some(partial_selection(&dirty)), Some(remappings), None, evm_version)?;
            if let Some(merged) = merge_output(&base_document, &output, &dirty) {
                on_notice(&format!("recompiled {} of {} sources", dirty.len(), texts.len()));
                return Ok(merged);
            }
        }
    }
    let output = compile_standard(texts, version, optimize, Some(default_output_selection()), Some(remappings), None, evm_version)?;
    Ok(cacheable(&output))
}

// ---- artifacts.py ---------------------------------------------------------

pub fn out_dir(root: &Path, out: &str) -> PathBuf {
    root.join(out).join(SUBDIR)
}

fn basename(key: &str) -> &str {
    key.rsplit(['/', '\\']).next().unwrap_or(key)
}

/// `write_out`: one JSON per compiled contract; a directory with no foundry.toml is never
/// written into.
pub fn write_out(project: &Project, root: &Path, out: &str) -> std::io::Result<usize> {
    if !root.join("foundry.toml").is_file() {
        return Ok(0);
    }
    let target = out_dir(root, out);
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut ordered: Vec<&Artifact> = project.artifacts.values().collect();
    ordered.sort_by_key(|artifact| artifact.qualified_name());
    for artifact in ordered {
        let directory = target.join(basename(&artifact.source_key));
        let mut path = directory.join(format!("{}.json", artifact.name));
        let mut suffix = 1;
        while seen.contains(&path) {
            path = directory.join(format!("{}.{suffix}.json", artifact.name));
            suffix += 1;
        }
        seen.insert(path.clone());
        std::fs::create_dir_all(&directory)?;
        // `open(path, "w")` is text mode: newlines become the platform's.
        let text = python_indent2(&document(artifact, project));
        let text = if cfg!(windows) { text.replace('\n', "\r\n") } else { text };
        std::fs::write(&path, text)?;
    }
    Ok(seen.len())
}

fn document(artifact: &Artifact, project: &Project) -> Json {
    let id = project.sources.get(&artifact.source_key).map(|source| source.file_id).unwrap_or(-1);
    let method_identifiers = Json::Obj(artifact.method_identifiers.iter().map(|(signature, selector)| (signature.clone(), Json::from(selector.as_str()))).collect());
    let immutables = Json::Obj(artifact.immutable_references.iter().map(|(key, refs)| (key.clone(), Json::Arr(refs.iter().map(Json::from).collect()))).collect());
    Json::obj([
        ("contractName", Json::from(artifact.name.as_str())),
        ("sourceName", Json::from(artifact.source_key.as_str())),
        ("abi", Json::Arr(artifact.abi.iter().map(Json::from).collect())),
        (
            "bytecode",
            Json::obj([
                ("object", Json::from(format!("0x{}", crate::artifact::hex_lower(&artifact.bytecode)))),
                ("sourceMap", Json::from(artifact.source_map.as_str())),
                ("linkReferences", Json::Obj(Vec::new())),
            ]),
        ),
        (
            "deployedBytecode",
            Json::obj([
                ("object", Json::from(format!("0x{}", crate::artifact::hex_lower(&artifact.deployed_bytecode)))),
                ("sourceMap", Json::from(artifact.deployed_source_map.as_str())),
                ("linkReferences", Json::Obj(Vec::new())),
                ("immutableReferences", immutables),
            ]),
        ),
        ("methodIdentifiers", method_identifiers),
        ("storageLayout", Json::from(&artifact.storage_layout)),
        ("id", Json::Int(id.to_string())),
    ])
}

/// `json.dump(document, fh, indent=2)`.
fn python_indent2(value: &Json) -> String {
    let mut out = String::new();
    write_indented2(value, &mut out, 0);
    out
}

fn write_indented2(value: &Json, out: &mut String, depth: usize) {
    let pad = |depth: usize| "  ".repeat(depth);
    match value {
        Json::Arr(items) if !items.is_empty() => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                out.push_str(if index > 0 { ",\n" } else { "\n" });
                out.push_str(&pad(depth + 1));
                write_indented2(item, out, depth + 1);
            }
            out.push('\n');
            out.push_str(&pad(depth));
            out.push(']');
        }
        Json::Obj(entries) if !entries.is_empty() => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                out.push_str(if index > 0 { ",\n" } else { "\n" });
                out.push_str(&pad(depth + 1));
                out.push_str(&Json::from(key.as_str()).dumps());
                out.push_str(": ");
                write_indented2(item, out, depth + 1);
            }
            out.push('\n');
            out.push_str(&pad(depth));
            out.push('}');
        }
        other => out.push_str(&other.dumps()),
    }
}
