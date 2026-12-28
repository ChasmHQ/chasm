//! Foundry test files of the open project and the tests in one of them, for
//! the test debugger's form. Read from the source text, so nothing is compiled.
use std::path::{Component, Path};

const MAX_FILES: usize = 500;
const MAX_BYTES: u64 = 1024 * 1024;
/// Dependencies and build output.
const SKIPPED: [&str; 6] = ["lib", "node_modules", "out", "cache", "artifacts", "target"];

/// Workspace-relative paths of the `.t.sol` files, with forward slashes.
pub fn files(workspace: &Path) -> Vec<String> {
    let mut found: Vec<String> = walkdir::WalkDir::new(workspace)
        .max_depth(8)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || !entry.file_type().is_dir() || !(name.starts_with('.') || SKIPPED.contains(&name.as_ref()))
        })
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && entry.file_name().to_string_lossy().ends_with(".t.sol"))
        .filter_map(|entry| Some(entry.path().strip_prefix(workspace).ok()?.to_string_lossy().replace('\\', "/")))
        .take(MAX_FILES)
        .collect();
    found.sort();
    found
}

/// Tests written in `file`: `test...` and `invariant...` functions without
/// parameters. Inherited tests are not listed.
pub fn names(workspace: &Path, file: &str) -> Vec<String> {
    if file.is_empty() || Path::new(file).components().any(|part| !matches!(part, Component::Normal(_))) {
        return Vec::new();
    }
    let path = workspace.join(file);
    if !std::fs::metadata(&path).is_ok_and(|data| data.is_file() && data.len() <= MAX_BYTES) {
        return Vec::new();
    }
    let source = without_comments(&std::fs::read_to_string(&path).unwrap_or_default());
    let mut found: Vec<String> = Vec::new();
    for rest in source.split("function ").skip(1) {
        let rest = rest.trim_start();
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
        let (name, rest) = rest.split_at(end);
        let bare = rest.trim_start().strip_prefix('(').is_some_and(|rest| rest.trim_start().starts_with(')'));
        if bare && (name.starts_with("test") || name.starts_with("invariant")) && !found.iter().any(|item| item == name) {
            found.push(name.into());
        }
    }
    found
}

fn without_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(at) = rest.find("//").into_iter().chain(rest.find("/*")).min() {
        out.push_str(&rest[..at]);
        out.push(' ');
        let tail = &rest[at + 2..];
        rest = if rest[at..].starts_with("//") {
            tail.find('\n').map_or("", |end| &tail[end..])
        } else {
            tail.find("*/").map_or("", |end| &tail[end + 2..])
        };
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_files_and_their_tests_are_listed_without_dependencies() {
        let root = tempfile::tempdir().unwrap();
        let vault = "contract VaultTest {\n function setUp() public {}\n // function testOld() public {}\n /* function testGone() public {} */\n function testDeposit() public {}\n function test_fuzz(uint256 x) public {}\n function  invariant_sum( ) public {}\n}\n";
        for (path, text) in [
            ("test/Vault.t.sol", vault),
            ("sub/test/Other.t.sol", ""),
            ("lib/forge-std/test/Std.t.sol", ""),
            (".chasm/x/Hidden.t.sol", ""),
            ("src/Vault.sol", ""),
        ] {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        assert_eq!(files(root.path()), ["sub/test/Other.t.sol", "test/Vault.t.sol"]);
        assert_eq!(names(root.path(), "test/Vault.t.sol"), ["testDeposit", "invariant_sum"]);
        for bad in ["", "missing.t.sol", "../outside.t.sol", "test"] {
            assert!(names(root.path(), bad).is_empty(), "{bad}");
        }
    }
}
