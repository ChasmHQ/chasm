#[cfg(test)]
mod tests {
    use crate::compiler::debug_build_info;
    use std::{path::PathBuf, process::Command};

    #[test]
    fn workspace_snapshot_remains_the_compiler_input_after_edit() {
        if !foundry_compilers::solc::Solc::installed_versions().iter().any(|version| version.to_string() == "0.8.26") {
            return;
        }
        let project = tempfile::tempdir().unwrap();
        let path = project.path().join("Probe.sol");
        let original = "pragma solidity =0.8.26; contract Probe { function f() public pure returns (uint) { return 1; } }";
        std::fs::write(&path, original).unwrap();
        let compiler = crate::compiler::Compiler::new_for_storage_layout_with_solc(project.path().to_path_buf(), vec![], "0.8.26").unwrap();
        let compiled = compiler.compile_workspace().unwrap();
        std::fs::write(&path, "pragma solidity =0.8.26; contract Probe {} ").unwrap();
        let report: serde_json::Value = serde_json::from_str(compiled.json()).unwrap();
        let (index, contract) = report["contracts"].as_array().unwrap().iter().enumerate().find(|(_, item)| item["name"] == "Probe").unwrap();
        let (source, unit) = compiled.provenance(index).expect("compiler output must bind the source");
        assert!(source == original);
        assert!(unit.len() == 64);
        assert!(contract.get("source_snapshot").is_none());
        assert!(contract["artifact"]["id"].as_u64().is_some());
    }

    #[test]
    fn artifact_provenance_requires_matching_unit_output() {
        let artifact = serde_json::json!({"id":0, "abi":[], "bytecode":{"object":"0x01", "sourceMap":"1:1:0", "linkReferences":{}}, "deployedBytecode":{"object":"0x00", "sourceMap":"0:1:0", "linkReferences":{}}, "storageLayout":{"storage":[], "types":{}}, "ast":{"nodeType":"SourceUnit"}});
        let info = serde_json::json!({"output":{"sources":{"A.sol":{"id":0, "ast":{"nodeType":"SourceUnit"}}}, "contracts":{"A.sol":{"A":{"abi":[], "evm":{"bytecode":{"object":"01", "sourceMap":"1:1:0", "linkReferences":{}}, "deployedBytecode":{"object":"00", "sourceMap":"0:1:0", "linkReferences":{}}}}}}}});
        assert!(crate::compiler::artifact_matches_unit(&info, "A", 0, &artifact));
        assert!(!crate::compiler::artifact_matches_unit(&info, "B", 0, &artifact));
        assert!(!crate::compiler::artifact_matches_unit(&info, "A", 1, &artifact));
        for (field, value) in [("object", serde_json::json!("02")), ("object", serde_json::json!("__$unlinked$__")), ("sourceMap", serde_json::json!("2:1:0")), ("linkReferences", serde_json::json!({"A.sol":{"L":[{"start":0,"length":20}]}})), ("linkReferences", serde_json::Value::Null)] {
            let mut changed = info.clone();
            changed["output"]["contracts"]["A.sol"]["A"]["evm"]["bytecode"][field] = value;
            assert!(!crate::compiler::artifact_matches_unit(&changed, "A", 0, &artifact));
        }
        let mut changed = info.clone();
        changed["output"]["contracts"]["A.sol"]["A"]["evm"]["deployedBytecode"]["sourceMap"] = serde_json::json!("1:1:0");
        assert!(!crate::compiler::artifact_matches_unit(&changed, "A", 0, &artifact));
        let mut nonempty = artifact.clone();
        nonempty["storageLayout"]["storage"] = serde_json::json!([{}]);
        assert!(!crate::compiler::artifact_matches_unit(&info, "A", 0, &nonempty));
    }

    #[test]
    fn snapshot_rejects_ambiguous_ids_and_untrusted_paths() {
        let root = std::path::Path::new("workspace");
        let mut info = serde_json::json!({
            "input": {"sources": {"A.sol": {"content": "snapshot"}}},
            "output": {"sources": {"A.sol": {"id": 0}}}
        });
        assert!(crate::compiler::snapshot_for_artifact(&info, root, std::path::Path::new("A.sol"), 0).is_some());
        assert!(crate::compiler::snapshot_for_artifact(&info, root, std::path::Path::new("../A.sol"), 0).is_none());
        info["output"]["sources"]["B.sol"] = serde_json::json!({"id": 0});
        assert!(crate::compiler::snapshot_for_artifact(&info, root, std::path::Path::new("A.sol"), 0).is_none());
    }

    #[test]
    fn debugger_build_info_imports_into_python_with_exact_runtime() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let python = root.join("debugger/.venv").join(if cfg!(windows) {
            "Scripts/python.exe"
        } else {
            "bin/python"
        });
        if !python.is_file() {
            eprintln!("Skipping build-info check: run `uv sync --project debugger --locked` to install the worker");
            return;
        }
        if !foundry_compilers::solc::Solc::installed_versions().iter().any(|version| version.to_string() == "0.8.26") {
            eprintln!("Skipping: solc 0.8.26 must be installed");
            return;
        }
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("contracts")).unwrap();
        std::fs::write(
            project.path().join("contracts/Probe.sol"),
            "// SPDX-License-Identifier: MIT\npragma solidity =0.8.26; contract Probe { uint96 public feeBps; mapping(address=>uint256) public balances; function fee(uint256 n) public view returns(uint256) { return n * feeBps / 10000; } }",
        ).unwrap();
        let info = debug_build_info(project.path().to_path_buf(), vec![]).unwrap();
        assert!(info["input"]["sources"].as_object().unwrap().len() >= 1);
        assert!(!info["chasmBuildId"].as_str().unwrap().is_empty());
        let output = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(output.path(), serde_json::to_vec(&info).unwrap()).unwrap();
        let check = Command::new(python)
            .arg("-I").arg("-c")
            .arg("import sys; from chasm_debugger.compile import load_build_info, compare_runtime; p=load_build_info(sys.argv[1]); a=p.artifact('Probe'); assert a and a.deployed_source_map and a.storage_layout; assert p.asts and all(s.file_id >= 0 for s in p.sources.values()); assert compare_runtime(a,a.deployed_bytecode)['exact_match']; print('build-info source map, AST, storage layout, runtime verified')")
            .arg(output.path()).output().unwrap();
        assert!(check.status.success(), "{}", String::from_utf8_lossy(&check.stderr));
        assert!(!project.path().join("out").exists());
        assert!(!project.path().join("cache").exists());
        println!("{}", String::from_utf8_lossy(&check.stdout));
    }

    /// The worker's build-info uses the solc the workspace locked, not the
    /// newest one the pragma allows; two versions name both.
    #[test]
    fn debugger_build_info_follows_the_workspace_solc_lock() {
        let installed = foundry_compilers::solc::Solc::installed_versions();
        let has = |version: &str| installed.iter().any(|item| item.to_string() == version);
        if !has("0.8.26") || !has("0.8.28") {
            eprintln!("Skipping: solc 0.8.26 and 0.8.28 must both be installed");
            return;
        }
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("contracts")).unwrap();
        std::fs::write(project.path().join("contracts/A.sol"), "// SPDX-License-Identifier: MIT\npragma solidity ^0.8.20; contract A { uint public x; }").unwrap();
        crate::config::ChasmConfig::update(project.path(), |config| config.compiler.solc = "0.8.26".into()).unwrap();
        let info = debug_build_info(project.path().to_path_buf(), vec![]).unwrap();
        assert_eq!(info["solcVersion"], "0.8.26", "the lock wins over the newest matching solc");
        assert_eq!((info["chasmSettings"]["locked"].as_bool(), info["chasmSettings"]["source"].as_str()), (Some(true), Some("chasm")));
        // Unlocked, two files that need different compilers give two units.
        crate::config::ChasmConfig::update(project.path(), |config| config.compiler.solc.clear()).unwrap();
        std::fs::write(project.path().join("contracts/A.sol"), "// SPDX-License-Identifier: MIT\npragma solidity =0.8.26; contract A {}").unwrap();
        std::fs::write(project.path().join("contracts/B.sol"), "// SPDX-License-Identifier: MIT\npragma solidity =0.8.28; contract B {}").unwrap();
        let error = debug_build_info(project.path().to_path_buf(), vec![]).unwrap_err().to_string();
        assert!(error.contains("2 solc versions") && error.contains("0.8.26") && error.contains("0.8.28"), "{error}");
    }
}
