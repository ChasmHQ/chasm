//! Reading and compiling a Foundry project without installing anything.
//!
//! Ported from `src/chasm_debugger/compile/{foundry_config,build,versions}.py`,
//! `src/chasm_debugger/libs.py` (the import closure) and `src/chasm_debugger/foundry.py`
//! (project preparation, test discovery). The native build never fetches: where Python
//! would clone a missing library or download a compiler, this reports what Python reports
//! when installing is off (`--no-install`, or a declined prompt) and stops.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::artifact::{Project, SourceFile};
use crate::compile::solc::{CompileError, DEFAULT_SOLC_VERSION, default_output_selection};

const SKIP_DIRS: [&str; 6] = [".git", "node_modules", "out", "cache", "broadcast", ".venv"];

/// `foundry_config.FoundryConfig`.
#[derive(Clone, Debug)]
pub struct FoundryConfig {
    pub root: PathBuf,
    pub src: String,
    pub test: String,
    pub out: String,
    pub libs: Vec<String>,
    pub solc_version: Option<String>,
    pub evm_version: Option<String>,
    pub remappings: Vec<String>,
}

/// `find_foundry_root`: the nearest directory at or above `start` holding a foundry.toml.
pub fn find_foundry_root(start: &Path) -> Option<PathBuf> {
    let mut here = absolute(start);
    if here.is_file() {
        here = here.parent()?.to_path_buf();
    }
    loop {
        if here.join("foundry.toml").is_file() {
            return Some(here);
        }
        here = here.parent()?.to_path_buf();
    }
}

/// `os.path.abspath`: absolute and normalised, without resolving links.
pub fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn text_list(value: Option<&toml::Value>) -> Option<Vec<String>> {
    match value? {
        toml::Value::Array(items) => Some(items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()),
        toml::Value::String(text) => Some(vec![text.clone()]),
        _ => None,
    }
}

/// `read_foundry_config`: profile.default of foundry.toml, then remappings.txt.
pub fn read_foundry_config(root: &Path) -> FoundryConfig {
    let mut config = FoundryConfig {
        root: root.to_path_buf(),
        src: "src".to_string(),
        test: "test".to_string(),
        out: "out".to_string(),
        libs: vec!["lib".to_string()],
        solc_version: None,
        evm_version: None,
        remappings: Vec::new(),
    };
    if let Ok(text) = read_text(&root.join("foundry.toml")) {
        if let Ok(parsed) = text.parse::<toml::Table>() {
            let profile = parsed.get("profile").and_then(|value| value.get("default")).cloned();
            if let Some(profile) = profile {
                let text_of = |key: &str| profile.get(key).and_then(toml::Value::as_str).map(str::to_string);
                config.src = text_of("src").unwrap_or(config.src);
                config.test = text_of("test").unwrap_or(config.test);
                config.out = text_of("out").unwrap_or(config.out);
                if let Some(libs) = text_list(profile.get("libs")) {
                    config.libs = libs;
                }
                config.solc_version = text_of("solc").filter(|value| !value.is_empty()).or_else(|| text_of("solc_version"));
                config.evm_version = text_of("evm_version");
                config.remappings = text_list(profile.get("remappings")).unwrap_or_default();
            }
        }
    }
    if let Ok(text) = read_text(&root.join("remappings.txt")) {
        for line in text.lines() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') && line.contains('=') {
                config.remappings.push(line.to_string());
            }
        }
    }
    config
}

/// Foundry's implicit `<name>/=lib/<name>/src/` remappings for each installed lib.
fn autodetect_lib_remappings(root: &Path, libs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for lib in libs {
        let lib_dir = root.join(lib);
        let Ok(entries) = std::fs::read_dir(&lib_dir) else { continue };
        let mut names: Vec<String> = entries.flatten().filter(|entry| entry.path().is_dir()).filter_map(|entry| entry.file_name().to_str().map(str::to_string)).collect();
        names.sort();
        for name in names {
            let relative = if lib_dir.join(&name).join("src").is_dir() { format!("{lib}/{name}/src/") } else { format!("{lib}/{name}/") };
            out.push(format!("{name}/={relative}"));
        }
    }
    out
}

/// `os.path.relpath(full, root)` with forward slashes, for paths under `root`.
fn source_key(full: &Path, root: &Path) -> String {
    let full = absolute(full);
    let root = absolute(root);
    match full.strip_prefix(&root) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => {
            // Outside the root: Python's relpath climbs with `..`.
            let mut up = PathBuf::new();
            let mut base = root.as_path();
            loop {
                if let Ok(rest) = full.strip_prefix(base) {
                    return up.join(rest).to_string_lossy().replace('\\', "/");
                }
                up.push("..");
                match base.parent() {
                    Some(parent) => base = parent,
                    None => return full.to_string_lossy().replace('\\', "/"),
                }
            }
        }
    }
}

/// Python's `open(path, encoding="utf-8").read()`: text mode with universal newlines,
/// so CRLF and a lone CR both read as LF. solc sees the same text Python feeds it,
/// which keeps source offsets and the metadata hash identical.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    Ok(if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text })
}

fn read_source(full: &Path, key: &str) -> Result<SourceFile, CompileError> {
    let text = read_text(full).map_err(|error| CompileError::new(format!("cannot read {}: {error}", full.display())))?;
    Ok(SourceFile { key: key.to_string(), abs_path: full.to_string_lossy().into_owned(), text, file_id: -1 })
}

/// `os.walk` in its default top-down order, children sorted as Python sorts them.
fn walk_sol(base: &Path, skip: &[String], out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(base) else { return };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !skip.contains(&name) {
                dirs.push(path);
            }
        } else {
            files.push((name, path));
        }
    }
    files.sort();
    for (name, path) in files {
        if name.ends_with(".sol") {
            out.push(path);
        }
    }
    // os.walk visits directories in listdir order; Windows' listdir is alphabetical.
    dirs.sort();
    for dir in dirs {
        walk_sol(&dir, skip, out);
    }
}

/// `_collect_project_sources`: the project's own .sol files, keyed relative to root.
pub fn collect_project_sources(root: &Path, extra_files: &[PathBuf], source_dirs: Option<&[PathBuf]>, libs: &[String]) -> Result<BTreeMap<String, SourceFile>, CompileError> {
    let mut skip: Vec<String> = SKIP_DIRS.iter().map(|name| name.to_string()).collect();
    for lib in libs {
        if let Some(name) = Path::new(lib.trim_end_matches('/')).file_name().and_then(|name| name.to_str()) {
            skip.push(name.to_string());
        }
    }
    let bases: Vec<PathBuf> = source_dirs.map(<[PathBuf]>::to_vec).unwrap_or_else(|| vec![root.to_path_buf()]);
    let mut found = BTreeMap::new();
    for base in bases {
        let mut files = Vec::new();
        walk_sol(&base, &skip, &mut files);
        for full in files {
            let key = source_key(&full, root);
            found.insert(key.clone(), read_source(&full, &key)?);
        }
    }
    for extra in extra_files {
        let full = absolute(extra);
        let key = source_key(&full, root);
        if !found.contains_key(&key) && full.is_file() {
            found.insert(key.clone(), read_source(&full, &key)?);
        }
    }
    Ok(found)
}

/// `libs.iter_imports`: every import path, comments stripped first.
pub fn iter_imports(text: &str) -> Vec<String> {
    let stripped = strip_comments(text);
    let mut out = Vec::new();
    for line in stripped.split('\n') {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("import") else { continue };
        if !rest.starts_with(|character: char| character.is_whitespace() || character == '"' || character == '\'') {
            continue;
        }
        // `import "x";`, `import {A} from "x";`, `import * as A from "x";`.
        let Some(end) = rest.find(';') else { continue };
        let statement = &rest[..end];
        let quoted = match statement.rfind(" from ").or_else(|| statement.find("from")).filter(|_| statement.contains("from")) {
            Some(at) => &statement[at..],
            None => statement,
        };
        let Some(open) = quoted.find(['"', '\'']) else { continue };
        let quote = quoted.as_bytes()[open] as char;
        let Some(close) = quoted[open + 1..].find(quote) else { continue };
        out.push(quoted[open + 1..open + 1 + close].to_string());
    }
    out
}

fn strip_comments(text: &str) -> String {
    let without_line: String = text.split('\n').map(|line| match line.find("//") { Some(at) => &line[..at], None => line }).collect::<Vec<_>>().join("\n");
    let mut out = String::with_capacity(without_line.len());
    let mut rest = without_line.as_str();
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// `libs.apply_remappings`: longest prefix wins, ties go to the last entry.
fn apply_remappings(path: &str, remappings: &[String]) -> String {
    let mut best_from = "";
    let mut best_to = "";
    for entry in remappings {
        let (prefix, target) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
        if path.starts_with(prefix) && prefix.len() >= best_from.len() {
            best_from = prefix;
            best_to = target;
        }
    }
    if best_from.is_empty() { path.to_string() } else { format!("{best_to}{}", &path[best_from.len()..]) }
}

/// `os.path.normpath` on a forward-slash key.
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn resolve_import(path: &str, importer: &str, root: &Path, remappings: &[String]) -> Option<String> {
    let joined = if path.starts_with("./") || path.starts_with("../") {
        let directory = importer.rsplit_once('/').map(|(directory, _)| directory).unwrap_or("");
        normpath(&format!("{directory}/{path}"))
    } else {
        normpath(&apply_remappings(path, remappings))
    };
    if joined.starts_with("../") {
        return None;
    }
    root.join(&joined).is_file().then_some(joined)
}

/// `libs.Closure`.
pub struct Closure {
    pub extra: BTreeMap<String, String>,
    /// Import path -> the importing key, in first-seen order.
    pub unresolved: Vec<(String, String)>,
    /// Source key -> the keys it imports (resolved ones only).
    pub edges: BTreeMap<String, Vec<String>>,
}

/// `libs.import_closure`: follow imports until nothing new is reachable.
pub fn import_closure(sources: &BTreeMap<String, String>, root: &Path, remappings: &[String]) -> Closure {
    let mut extra = BTreeMap::new();
    let mut unresolved: Vec<(String, String)> = Vec::new();
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Python pops from the end of a list seeded in dict order.
    let mut queue: Vec<(String, String)> = sources.iter().map(|(key, text)| (key.clone(), text.clone())).collect();
    while let Some((key, text)) = queue.pop() {
        edges.entry(key.clone()).or_default();
        for path in iter_imports(&text) {
            let Some(target) = resolve_import(&path, &key, root, remappings) else {
                if !unresolved.iter().any(|(seen, _)| *seen == path) {
                    unresolved.push((path.clone(), key.clone()));
                }
                continue;
            };
            edges.entry(key.clone()).or_default().push(target.clone());
            if sources.contains_key(&target) || extra.contains_key(&target) {
                continue;
            }
            let target_text = read_text(&root.join(&target)).unwrap_or_default();
            extra.insert(target.clone(), target_text.clone());
            queue.push((target, target_text));
        }
    }
    Closure { extra, unresolved, edges }
}

/// `libs.package_of`.
pub fn package_of(import: &str) -> String {
    let parts: Vec<&str> = import.split('/').collect();
    if import.starts_with('@') && parts.len() >= 2 { parts[..2].join("/") } else { parts[0].to_string() }
}

/// Python's `repr(str)` for the paths in messages.
fn repr(text: &str) -> String {
    crate::cheatcodes::util::str_repr(text)
}

fn install_hint(import: &str, importer: &str) -> String {
    format!(
        "unresolved import {} in {importer}, and chasm was told not to install it. Run again with -y to let it, or install it yourself:\n  forge install <org>/<repo>\n  echo '{}/=lib/<repo>/src/' >> remappings.txt",
        repr(import),
        package_of(import)
    )
}

/// `resolve_dependencies` with installing off: the closure, or the error Python raises.
pub fn resolve_dependencies(root: &Path, sources: &BTreeMap<String, SourceFile>, config: &FoundryConfig) -> Result<(BTreeMap<String, SourceFile>, Vec<String>, BTreeMap<String, Vec<String>>), CompileError> {
    let mut remappings = autodetect_lib_remappings(root, &config.libs);
    remappings.extend(config.remappings.iter().cloned());
    let texts: BTreeMap<String, String> = sources.iter().map(|(key, source)| (key.clone(), source.text.clone())).collect();
    let closure = import_closure(&texts, root, &remappings);
    for (path, importer) in &closure.unresolved {
        if path.starts_with('.') {
            return Err(CompileError::new(format!("no such import {} from {importer}", repr(path))));
        }
    }
    if let Some((path, importer)) = closure.unresolved.first() {
        return Err(CompileError::new(install_hint(path, importer)));
    }
    let extra = closure
        .extra
        .into_iter()
        .map(|(key, text)| (key.clone(), SourceFile { key: key.clone(), abs_path: root.join(&key).to_string_lossy().into_owned(), text, file_id: -1 }))
        .collect();
    Ok((extra, remappings, closure.edges))
}

// ---- versions -----------------------------------------------------------

type Version = Vec<u64>;

fn parse_version(text: &str) -> Option<Version> {
    let parts: Vec<u64> = text.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    (parts.len() == 3).then_some(parts)
}

/// `_extract_pragmas`: each distinct constraint, in sorted-key order.
fn extract_pragmas(sources: &BTreeMap<String, SourceFile>) -> Vec<(String, Vec<String>)> {
    let mut by_constraint: Vec<(String, Vec<String>)> = Vec::new();
    for (key, source) in sources {
        let text = &source.text;
        let mut rest = text.as_str();
        while let Some(at) = rest.find("pragma") {
            let after = &rest[at + "pragma".len()..];
            rest = after;
            let trimmed = after.trim_start();
            if !after.starts_with(char::is_whitespace) || !trimmed.starts_with("solidity") {
                continue;
            }
            let body = &trimmed["solidity".len()..];
            if !body.starts_with(char::is_whitespace) {
                continue;
            }
            let Some(end) = body.find(';') else { continue };
            let constraint = body[..end].trim().to_string();
            match by_constraint.iter_mut().find(|(seen, _)| *seen == constraint) {
                Some((_, files)) => {
                    if !files.contains(key) {
                        files.push(key.clone());
                    }
                }
                None => by_constraint.push((constraint, vec![key.clone()])),
            }
        }
    }
    by_constraint
}

/// One comparator, as solcx maps it: `^a.b.c` -> `~=a.b.c` (PEP 440 compatible release).
fn comparator_matches(token: &str, version: &Version) -> bool {
    let (operator, number) = match token.find(|character: char| character.is_ascii_digit()) {
        Some(at) => (&token[..at], &token[at..]),
        None => return false,
    };
    let Some(target) = parse_version(number) else { return false };
    match operator {
        "" | "=" => version == &target,
        ">" => version > &target,
        ">=" => version >= &target,
        "<" => version < &target,
        "<=" => version <= &target,
        // `~=a.b.c` means >= a.b.c and == a.b.*.
        "^" => version >= &target && version[0] == target[0] && version[1] == target[1],
        _ => false,
    }
}

fn comparator_tokens(set: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let characters: Vec<char> = set.chars().collect();
    let mut index = 0;
    while index < characters.len() {
        let start = index;
        while index < characters.len() && matches!(characters[index], '<' | '>' | '=' | '^') {
            index += 1;
        }
        let digits_start = index;
        while index < characters.len() && (characters[index].is_ascii_digit() || characters[index] == '.') {
            index += 1;
        }
        let token: String = characters[start..index].iter().collect();
        let digits: String = characters[digits_start..index].iter().collect();
        if parse_version(&digits).is_some() {
            tokens.push(token);
        }
        if index == start {
            index += 1;
        }
    }
    tokens
}

fn pragma_matches(constraint: &str, version: &Version) -> bool {
    constraint.replace(' ', "").split("||").any(|set| {
        let tokens = comparator_tokens(set);
        !tokens.is_empty() && tokens.iter().all(|token| comparator_matches(token, version))
    })
}

fn select_from(constraints: &[String], versions: &[Version]) -> Option<Version> {
    versions.iter().filter(|version| constraints.iter().all(|constraint| pragma_matches(constraint, version))).max().cloned()
}

fn conflict_message(pragmas: &[(String, Vec<String>)]) -> String {
    let mut lines = vec!["no solc release satisfies every pragma (they conflict):".to_string()];
    for (constraint, files) in pragmas {
        let mut shown = files.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        if files.len() > 3 {
            shown.push_str(&format!(" (+{} more)", files.len() - 3));
        }
        lines.push(format!("  {constraint:<18} {shown}"));
    }
    lines.push("Align the pragmas so one version fits (e.g. set the test's pragma to match the contracts it imports), or force one with --solc.".to_string());
    lines.join("\n")
}

/// `resolve_solc_version`: override, `--solc`, foundry.toml pin, then the pragmas.
pub fn resolve_solc_version(sources: &BTreeMap<String, SourceFile>, explicit: Option<&str>, config_pinned: Option<&str>) -> Result<String, CompileError> {
    if let Some(chosen) = std::env::var("CHASM_SOLC").ok().filter(|value| !value.is_empty()) {
        if let Some(version) = crate::doctor::version_of_binary(&chosen) {
            return Ok(version);
        }
    }
    if let Some(explicit) = explicit {
        return Ok(explicit.to_string());
    }
    if let Some(pinned) = config_pinned {
        return Ok(pinned.to_string());
    }
    let pragmas = extract_pragmas(sources);
    if pragmas.is_empty() {
        return Ok(DEFAULT_SOLC_VERSION.to_string());
    }
    let constraints: Vec<String> = pragmas.iter().map(|(constraint, _)| constraint.clone()).collect();
    // Python considers every installable release first; the native build reads the same
    // cached release list it would have fetched.
    let installable: Vec<Version> = crate::doctor::release_index().iter().filter_map(|(version, _)| parse_version(version)).collect();
    let selected = select_from(&constraints, &installable).or_else(|| {
        let installed: Vec<Version> = crate::doctor::installed_versions().iter().filter_map(|version| parse_version(version)).collect();
        select_from(&constraints, &installed)
    });
    match selected {
        Some(version) => Ok(version.iter().map(u64::to_string).collect::<Vec<_>>().join(".")),
        None => Err(CompileError::new(conflict_message(&pragmas))),
    }
}

/// `solcbin.ensure`, without downloading: the binary must already be here.
fn ensure_solc(version: &str) -> Result<(), CompileError> {
    if let Some(chosen) = std::env::var("CHASM_SOLC").ok().filter(|value| !value.is_empty()) {
        if crate::doctor::version_of_binary(&chosen).is_none() {
            return Err(CompileError::new(format!("the solc at {chosen} will not run on this machine")));
        }
        return Ok(());
    }
    if crate::compile::solc::find(version).is_some() {
        return Ok(());
    }
    Err(CompileError::new(format!("solc {version} is not installed, and the native build never downloads one; install it with the Python frontend (`chasm doctor` shows where it would come from) or set CHASM_SOLC")))
}

/// Python's dict order for the collected sources: the project's own files (sorted walk),
/// then the library files the import closure added.
pub fn dict_order(sources: &BTreeMap<String, SourceFile>, remappings: &[String]) -> Vec<String> {
    let is_library = |key: &str| remappings.iter().any(|entry| entry.split_once('=').is_some_and(|(_, target)| key.starts_with(target.trim_start_matches("./"))));
    let mut keys: Vec<String> = sources.keys().cloned().collect();
    keys.sort_by_key(|key| (is_library(key), key.clone()));
    keys
}

/// How `compile_foundry_project` may touch the project: `--no-cache` turns both the build
/// cache and the `out/` artifacts off, `--force` recompiles and rewrites the entry.
#[derive(Clone, Copy, Debug, Default)]
pub struct CacheMode {
    pub use_cache: bool,
    pub force: bool,
}

impl CacheMode {
    /// `use_cache=False`: write nothing.
    pub const OFF: CacheMode = CacheMode { use_cache: false, force: false };
    pub const ON: CacheMode = CacheMode { use_cache: true, force: false };
}

/// `compile_foundry_project` with installing off. Notices (`cache hit`, `recompiled N of
/// M sources`, `wrote N artifact(s)`) go to `on_notice` as Python reports them.
pub fn compile_foundry_project(
    root: &Path,
    target_file: Option<&Path>,
    source_dirs: Option<&[PathBuf]>,
    solc_version: Option<&str>,
    optimize: bool,
    cache_mode: CacheMode,
    on_notice: &mut dyn FnMut(&str),
) -> Result<Project, CompileError> {
    let config = read_foundry_config(root);
    let extras: Vec<PathBuf> = target_file.map(|file| vec![file.to_path_buf()]).unwrap_or_default();
    let mut sources = collect_project_sources(root, &extras, source_dirs, &config.libs)?;
    let (lib_sources, remappings, edges) = resolve_dependencies(root, &sources, &config)?;
    sources.extend(lib_sources);
    let version = resolve_solc_version(&sources, solc_version, config.solc_version.as_deref())?;
    ensure_solc(&version)?;
    let texts: BTreeMap<String, String> = sources.iter().map(|(key, source)| (key.clone(), source.text.clone())).collect();
    let evm_version = config.evm_version.clone();

    let store = crate::build_cache::open_cache(root, cache_mode.use_cache);
    let settings = crate::build_cache::settings_hash(&version, optimize, evm_version.as_deref(), &remappings, &default_output_selection());
    let hashes = crate::build_cache::hash_sources(&texts);
    let unit = crate::build_cache::unit_hash(&settings, &hashes);
    let hit = match &store {
        Some(store) if !cache_mode.force => store.load(&unit),
        _ => None,
    };
    let output = match &hit {
        Some(document) => {
            on_notice(&format!("cache hit ({} sources)", texts.len()));
            document.clone()
        }
        None => {
            let base = match &store {
                Some(store) if !cache_mode.force => store.base_for(&settings, &texts.keys().cloned().collect()),
                _ => None,
            };
            let output = crate::build_cache::compile_unit(&texts, &version, optimize, evm_version.as_deref(), &remappings, base, &hashes, &edges, on_notice)?;
            if let Some(store) = &store {
                store.store(&unit, &output, &settings, &hashes, &dict_order(&sources, &remappings));
            }
            output
        }
    };
    let project = crate::importer::build_project(&output, sources, &version, optimize, remappings);
    // A hit means the artifacts are already there from the build that filled the cache,
    // unless they have since been removed.
    if store.is_some() && (hit.is_none() || !crate::build_cache::out_dir(root, &config.out).is_dir()) {
        if let Ok(count) = crate::build_cache::write_out(&project, root, &config.out) {
            if count > 0 {
                on_notice(&format!("wrote {count} artifact(s) to {}/{}", config.out, crate::build_cache::SUBDIR));
            }
        }
    }
    Ok(project)
}

// ---- foundry.py ---------------------------------------------------------

/// `foundry.Prepared`, for the paths the native build takes (it never writes or installs).
#[derive(Clone, Debug)]
pub struct Prepared {
    pub root: PathBuf,
    pub existing: bool,
    pub may_install: bool,
    pub declined: bool,
    pub missing: Vec<String>,
}

/// `_infer_root`: a file's directory, unless a nearby ancestor has `src/` and `test/`.
fn infer_root(start: &Path) -> PathBuf {
    let start = absolute(start);
    let here = if start.is_dir() { start } else { start.parent().map(Path::to_path_buf).unwrap_or(start) };
    let mut probe = here.clone();
    for _ in 0..4 {
        if probe.join("src").is_dir() && probe.join("test").is_dir() {
            return probe;
        }
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent.to_path_buf(),
            _ => break,
        }
    }
    here
}

/// `prepare_project` as `--no-install` runs it: find the root and write nothing.
pub fn prepare_project(path: &Path) -> Prepared {
    let found = find_foundry_root(path);
    let existing = found.is_some();
    let root = found.unwrap_or_else(|| infer_root(path));
    Prepared { root, existing, may_install: false, declined: false, missing: Vec::new() }
}

/// `foundry.TestTarget`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestTarget {
    pub contract: String,
    pub function: String,
    pub has_setup: bool,
}

/// `discover_tests`: every no-argument `test*`/`invariant*` in the project's own contracts.
pub fn discover_tests(project: &Project, libs: &[String]) -> Vec<TestTarget> {
    let prefixes: Vec<String> = libs.iter().map(|lib| format!("{}/", lib.trim_end_matches('/'))).collect();
    let mut targets = Vec::new();
    // Python iterates artifacts in insertion order: source key, then contract, as solc emits.
    for artifact in project.artifacts.values() {
        if prefixes.iter().any(|prefix| artifact.source_key.starts_with(prefix.as_str())) {
            continue;
        }
        let functions: Vec<&Value> = artifact.abi.iter().filter(|entry| entry.get("type").and_then(Value::as_str) == Some("function")).collect();
        let has_setup = functions.iter().any(|entry| entry.get("name").and_then(Value::as_str) == Some("setUp"));
        for entry in functions {
            let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
            let no_inputs = entry.get("inputs").and_then(Value::as_array).is_none_or(Vec::is_empty);
            if (name.starts_with("test") || name.starts_with("invariant")) && no_inputs {
                targets.push(TestTarget { contract: artifact.name.clone(), function: name.to_string(), has_setup });
            }
        }
    }
    targets
}

/// `select_tests`: contract then function substring filters; none selects all.
pub fn select_tests(targets: &[TestTarget], match_function: Option<&str>, match_contract: Option<&str>) -> Vec<TestTarget> {
    targets
        .iter()
        .filter(|target| match_contract.is_none_or(|needle| needle.is_empty() || target.contract.contains(needle)))
        .filter(|target| match_function.is_none_or(|needle| needle.is_empty() || target.function.contains(needle)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_in_every_form_and_comments_are_ignored() {
        let text = "import \"a.sol\";\nimport {A, B} from './b.sol';\nimport * as C from \"c/d.sol\";\n// import \"no.sol\";\n/* import \"nor.sol\"; */\n  import 'e.sol' ;";
        assert_eq!(iter_imports(text), vec!["a.sol", "./b.sol", "c/d.sol", "e.sol"]);
    }

    #[test]
    fn pragmas_follow_solidity_caret_and_ranges() {
        let v = |text: &str| parse_version(text).unwrap();
        assert!(pragma_matches("^0.8.0", &v("0.8.28")));
        assert!(!pragma_matches("^0.8.0", &v("0.9.0")));
        assert!(pragma_matches(">=0.6.2 <0.9.0", &v("0.8.28")));
        assert!(!pragma_matches(">=0.6.2 <0.9.0", &v("0.9.0")));
        assert!(pragma_matches("0.8.21", &v("0.8.21")));
        assert!(pragma_matches("^0.7.0 || ^0.8.0", &v("0.7.6")));
    }

    #[test]
    fn remappings_prefer_the_longest_and_then_the_last() {
        let remappings = vec!["a/=x/".to_string(), "a/b/=y/".to_string(), "a/=z/".to_string()];
        assert_eq!(apply_remappings("a/b/c.sol", &remappings), "y/c.sol");
        assert_eq!(apply_remappings("a/c.sol", &remappings), "z/c.sol");
    }
}
