//! `chasm doctor`: what the debugger found on this machine, and what it would do about it.
//!
//! Ported from `src/chasm_debugger/doctor.py`. The report lines, their order, the `!`
//! problem marker and the exit status are Python's. One deliberate difference: Python
//! fetches the solc release list when its day-old cache entry is missing or stale; the
//! native build never touches the network, so it reads that cache entry regardless of age
//! and reports the list as unavailable when there is none.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use crate::compile::solc::DEFAULT_SOLC_VERSION;

/// One reported fact. `problem` marks the ones that stop the debugger working.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub label: String,
    pub value: String,
    pub problem: bool,
}

impl Line {
    fn new(label: &str, value: impl Into<String>) -> Self {
        Self { label: label.to_string(), value: value.into(), problem: false }
    }

    fn problem(label: &str, value: impl Into<String>, problem: bool) -> Self {
        Self { label: label.to_string(), value: value.into(), problem }
    }
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default()
}

/// Python's `os.path.expanduser("~/.cache")`: forward-slash tail on Windows too.
fn expand(tail: &str) -> String {
    format!("{}/{tail}", home().to_string_lossy())
}

/// `cache.user_cache_dir()`: `$XDG_CACHE_HOME/chasm`, else `~/.cache` joined with `chasm`.
pub fn user_cache_dir() -> String {
    let base = std::env::var("XDG_CACHE_HOME").ok().filter(|value| !value.is_empty()).unwrap_or_else(|| expand(".cache"));
    join(&base, "chasm")
}

/// `os.path.join`: the platform separator, unless the left side already ends in one.
fn join(left: &str, right: &str) -> String {
    let separator = if cfg!(windows) { '\\' } else { '/' };
    if left.ends_with('/') || left.ends_with('\\') { format!("{left}{right}") } else { format!("{left}{separator}{right}") }
}

/// `solcbin.platform_key()`.
pub fn platform_key() -> &'static str {
    let arm = matches!(std::env::consts::ARCH, "aarch64" | "arm");
    match std::env::consts::OS {
        "linux" => {
            if arm { "linux-arm64" } else { "linux-amd64" }
        }
        "macos" => {
            if arm { "macosx-arm64" } else { "macosx-amd64" }
        }
        // No arm64 Windows build exists; arm64 Windows runs the x86-64 one emulated.
        "windows" => "windows-amd64",
        _ => "unsupported",
    }
}

/// `platform.system()` and `platform.machine()` as Python reports them.
fn system_and_machine() -> (String, String) {
    let system = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "Darwin",
        "linux" => "Linux",
        other => other,
    }
    .to_string();
    let machine = if cfg!(windows) {
        // Python reads PROCESSOR_ARCHITECTURE on Windows: AMD64, ARM64, x86.
        std::env::var("PROCESSOR_ARCHITECTURE").unwrap_or_else(|_| "AMD64".to_string())
    } else {
        match std::env::consts::ARCH {
            "x86_64" => "x86_64",
            "aarch64" => {
                if cfg!(target_os = "macos") { "arm64" } else { "aarch64" }
            }
            other => other,
        }
        .to_string()
    };
    (system, machine)
}

/// `shutil.which`, including Windows' PATHEXT.
pub fn which(command: &str) -> Option<PathBuf> {
    // A path, not a bare name, is checked as-is (`shutil.which` does the same).
    let direct = std::path::Path::new(command);
    if direct.components().count() > 1 {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string()).split(';').map(str::to_string).collect()
    } else {
        vec![String::new()]
    };
    for directory in std::env::split_paths(&path) {
        let plain = directory.join(command);
        if !cfg!(windows) && plain.is_file() {
            return Some(plain);
        }
        for extension in &extensions {
            let candidate = directory.join(format!("{command}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// `_tool_version`: the first line of `<tool> <args>` on success.
fn tool_version(command: &str, args: &[&str]) -> Option<String> {
    let path = which(command)?;
    let output = Command::new(path).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().lines().next().map(str::to_string)
}

/// `solcbin.version_of`: the version a binary reports, or None if it will not run.
pub fn version_of_binary(path: &str) -> Option<String> {
    version_of(path)
}

fn version_of(path: &str) -> Option<String> {
    let output = Command::new(path).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let at = text.find("Version:")?;
    let digits: String = text[at + "Version:".len()..].trim_start().chars().take_while(|character| character.is_ascii_digit() || *character == '.').collect();
    let parts: Vec<&str> = digits.split('.').collect();
    (parts.len() >= 3 && parts.iter().take(3).all(|part| !part.is_empty())).then(|| parts[..3].join("."))
}

/// `solcbin.install_dir()`: solcx's folder, `~/.solcx` unless `SOLCX_BINARY_PATH` moves it.
pub fn install_dir() -> String {
    std::env::var("SOLCX_BINARY_PATH").ok().filter(|value| !value.is_empty()).unwrap_or_else(|| home().join(".solcx").to_string_lossy().into_owned())
}

fn override_path() -> Option<String> {
    std::env::var("CHASM_SOLC").ok().filter(|value| !value.is_empty())
}

fn parse_version(text: &str) -> Option<Vec<u64>> {
    let parts: Vec<u64> = text.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    (!parts.is_empty()).then_some(parts)
}

/// `solcbin.installed_versions()`: newest first.
pub fn installed_versions() -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(install_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().and_then(|name| name.strip_prefix("solc-v")).map(str::to_string))
        .filter(|version| parse_version(version).is_some())
        .collect();
    found.sort_by_key(|version| std::cmp::Reverse(parse_version(version)));
    found.dedup();
    found
}

/// The release list, read from the cache entry Python writes (never fetched here).
pub fn release_index() -> Vec<(String, String)> {
    let path = join(&user_cache_dir(), &format!("solc-index-{}.json", platform_key()));
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(entry) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let Some(payload) = entry.get("payload").and_then(Value::as_object) else { return Vec::new() };
    payload
        .iter()
        .filter_map(|(version, release)| {
            let release = release.as_array().filter(|release| release.len() == 2)?;
            Some((version.clone(), release[0].as_str()?.to_string()))
        })
        .collect()
}

/// `solcbin.find(version)` with the override handled by the caller.
fn find(version: &str) -> Option<String> {
    crate::compile::solc::find(version).map(|path| path.to_string_lossy().into_owned())
}

/// `wasm.runtime()`: `CHASM_NODE`, else `node` on PATH.
fn node_runtime() -> Option<String> {
    let named = std::env::var("CHASM_NODE").ok().filter(|value| !value.is_empty());
    let candidate = named.unwrap_or_else(|| "node".to_string());
    which(&candidate).map(|path| path.to_string_lossy().into_owned())
}

fn solc_lines(version: &str, node: Option<&str>) -> Vec<Line> {
    let mut lines = Vec::new();
    if let Some(chosen) = override_path() {
        let reported = version_of(&chosen);
        let value = format!("{chosen} (CHASM_SOLC or --solc-binary){}", reported.as_ref().map(|version| format!(", reports {version}")).unwrap_or_else(|| ", DOES NOT RUN".to_string()));
        lines.push(Line::problem("solc", value, reported.is_none()));
        return lines;
    }
    let found = find(version);
    let index = release_index();
    if let Some(found) = &found {
        lines.push(Line::new("solc", format!("{version} at {found}")));
    } else if let Some((_, url)) = index.iter().find(|(candidate, _)| candidate == version) {
        lines.push(Line::new("solc", format!("{version} would be fetched from {url}")));
    }
    let installed = installed_versions();
    lines.push(Line::new("installed", if installed.is_empty() { "none".to_string() } else { installed.join(", ") }));
    if !index.is_empty() {
        let mut versions: Vec<&String> = index.iter().map(|(version, _)| version).collect();
        versions.sort_by_key(|version| parse_version(version));
        lines.push(Line::new("available", format!("{} releases, {} .. {}", index.len(), versions[0], versions[versions.len() - 1])));
        return lines;
    }
    let mut detail = format!("no release list for {}", platform_key());
    if node.is_some() {
        detail.push_str(" — solc's WebAssembly build will be used instead");
    } else {
        detail.push_str(" (offline, or nothing is published for this platform)");
    }
    lines.push(Line::problem("available", detail, found.is_none() && installed.is_empty() && node.is_none()));
    lines
}

/// Everything `doctor` prints, in order.
pub fn report() -> Vec<Line> {
    let node = node_runtime();
    let node_version = node.as_deref().and_then(|node| tool_version(node, &["--version"]));
    let git = tool_version("git", &["--version"]);
    let (system, machine) = system_and_machine();
    let mut lines = vec![
        Line::new("chasm", env!("CARGO_PKG_VERSION")),
        // The native build has no interpreter; the line names the build instead.
        Line::new("python", format!("none (native build) at {}", std::env::current_exe().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default())),
        Line::new("platform", format!("{} ({system} {machine})", platform_key())),
        Line::problem("git", git.clone().unwrap_or_else(|| "not found — library resolution needs it".to_string()), git.is_none()),
    ];
    lines.extend(solc_lines(DEFAULT_SOLC_VERSION, node.as_deref()));
    lines.push(Line::new(
        "wasm solc",
        match &node {
            Some(node) => format!("{node} {}", node_version.clone().unwrap_or_else(|| "None".to_string())),
            None => "no JS runtime (install node)".to_string(),
        },
    ));
    lines.push(Line::new("binaries", install_dir()));
    lines.push(Line::new("cache", user_cache_dir()));
    let overrides: Vec<String> = ["CHASM_SOLC", "CHASM_NODE", "SOLCX_BINARY_PATH", "CHASM_NO_CACHE"]
        .iter()
        .filter_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()).map(|value| format!("{name}={value}")))
        .collect();
    if !overrides.is_empty() {
        lines.push(Line::new("overrides", overrides.join(" ")));
    }
    lines
}

/// The exit status: whether everything reported is in working order.
pub fn ok(lines: &[Line]) -> bool {
    !lines.iter().any(|line| line.problem)
}

pub fn render(lines: &[Line]) -> String {
    let width = lines.iter().map(|line| line.label.chars().count()).max().unwrap_or(0);
    lines
        .iter()
        .map(|line| format!("{} {:<width$}  {}", if line.problem { '!' } else { ' ' }, line.label, line.value))
        .collect::<Vec<_>>()
        .join("\n")
}
