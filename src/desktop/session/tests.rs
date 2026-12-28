use super::*;

#[test]
fn impersonation_is_an_address_not_a_key() {
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.active = true;
    state.workspace_ready = true;
    state.impersonate("not an address");
    assert!(state.notice.contains("20-byte") && state.wallet_key.is_none());
    state.impersonate("0x000000000000000000000000000000000000BEEF");
    assert_eq!(state.wallet_address, "0x000000000000000000000000000000000000beef");
    assert!(state.impersonating());
    assert_eq!(super::super::contract_service::impersonated(state.wallet_key.as_deref().unwrap()).map(|address| format!("{address:#x}")).as_deref(), Some("0x000000000000000000000000000000000000beef"));
    assert!(state.notice.contains("tx.origin"));
    state.use_anvil_key(0);
    assert!(!state.impersonating(), "a dev key replaces the impersonated address");
    assert!(super::super::contract_service::impersonated("0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80").is_none());
}

fn state_with_contracts() -> DesktopState {
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.contracts = ["Vault", "Bank", "Token"]
        .into_iter()
        .map(|name| ContractItem {
            artifact_id: Some(super::super::contract_state::ArtifactId(name.into())),
            abi: Default::default(),
            name: name.into(),
            kind: "src".into(),
            functions: vec![FunctionInfo {
                name: "withdraw".into(),
                inputs: "uint256 amount".into(),
                mutability: "nonpayable".into(),
                params: vec![("amount".into(), "uint256".into())],
            }],
            bytecode: "0x6000".into(),
            constructor_sig: "constructor(uint256)".into(),
            constructor: None,
            constructor_error: None,
        })
        .collect();
    state
}

#[test]
fn restored_tabs_keep_distinct_document_ids_and_explicit_sources() {
    let mut state = state_with_contracts();
    state.build_state = BuildState::Ready;
    let artifact_id = super::super::contract_state::ArtifactId("ab".repeat(32));
    state.contracts.iter_mut().find(|contract| contract.name == "Bank").unwrap().artifact_id = Some(artifact_id.clone());
    let address = format!("0x{}", "12".repeat(20));
    let deployment = super::super::network::ArtifactBinding {
        name: "Bank".into(), address: address.clone(), artifact_id: Some(artifact_id.clone()), tab_id: None, tab_source: None,
    };
    assert!(state.restore_artifact_deployment(&deployment));
    for (tab_id, source) in [
        ("document-first", super::super::network::TabSource::Deployment),
        ("document-second", super::super::network::TabSource::Deployment),
        ("document-manual", super::super::network::TabSource::Attachment),
    ] {
        let tab = super::super::network::ArtifactBinding { tab_id: Some(tab_id.into()), tab_source: Some(source.clone()), ..deployment.clone() };
        assert!(state.restore_artifact_tab(&tab));
        assert!(!state.restore_artifact_tab(&tab));
        let doc = state.documents.iter().find(|doc| doc.id == tab_id).unwrap();
        let target = doc.contract_view.target.as_ref().unwrap();
        assert_eq!(target.artifact_id, Some(artifact_id.clone()));
        assert_eq!(target.deployment_id.is_some(), source == super::super::network::TabSource::Deployment);
    }
    let bindings = state.current_artifact_bindings();
    let tab_ids: Vec<_> = bindings.tabs.iter().filter_map(|tab| tab.tab_id.as_deref())
        .filter(|id| id.starts_with("document-")).collect();
    assert!(tab_ids.contains(&"document-first"));
    assert!(tab_ids.contains(&"document-second"));
    assert!(tab_ids.contains(&"document-manual"));
}

fn deployment_state() -> DesktopState {
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.build_state = BuildState::Ready;
    state.contracts = contracts_from_compile(
        &json!({
            "type": "compile_success",
            "contracts": [
                {"name": "Bank", "source_type": "src", "artifact": {
                    "bytecode": {"object": "6000"},
                    "abi": [{"type": "constructor", "stateMutability": "payable", "inputs": [
                        {"name": "owner", "type": "address"},
                        {"name": "limit", "type": "uint256"},
                        {"name": "label", "type": "string"}
                    ]}]
                }},
                {"name": "Vault", "source_type": "src", "artifact": {
                    "bytecode": {"object": "6001"},
                    "abi": [{"type": "constructor", "stateMutability": "nonpayable", "inputs": [
                        {"name": "delay", "type": "uint256"}
                    ]}]
                }}
            ]
        })
        .to_string(),
    )
    .unwrap();
    state
}

fn populated_state() -> DesktopState {
    let mut state = state_with_contracts();
    state.select_contract(0);
    state.open_deploy_doc();
    state.select_contract(1);
    state.open_wallet_doc();
    state.open_trace_doc();
    state.select_document(0);
    state.select_function(0);
    state.documents[0].body = "Existing document body".into();
    state.activity = 4;
    state.submenu = 2;
    state.deployments = vec![
        Deployment {
            name: "Vault".into(),
            address: "0x1111111111111111111111111111111111111111".into(),
        },
        Deployment {
            name: "Bank".into(),
            address: "0x2222222222222222222222222222222222222222".into(),
        },
        Deployment {
            name: "Vault".into(),
            address: "0x3333333333333333333333333333333333333333".into(),
        },
    ];
    state.macros.push(MacroNote {
        name: "Saved macro".into(),
        body: "Saved steps".into(),
    });
    state.logs.push("Session log".into());
    let existing = state.begin_request(Operation::Call, "Existing job", false);
    state.finish_request(&existing, &Ok(String::new()), None);
    state.notice = "Existing notice".into();
    state.status_left = "VM paused".into();
    state.compile_label = "3 contracts".into();
    state.debugger_label = "Debugger paused".into();
    state.debugger_body = "PC 7, stack [42], memory 0x1234".into();
    state.debugger_live = true;
    state.explorer_result = "Existing lookup".into();
    state.converter_output = "decimal 17\nhex 0x11".into();
    state.block_number = 91;
    state.keystores = vec!["local-key".into()];
    state.selected_keystore = "local-key".into();
    state.wallet_key = Some("existing-key".into());
    state.wallet_address = "0x4444444444444444444444444444444444444444".into();
    state.address_input = "0x5555555555555555555555555555555555555555".into();
    state.deploy_output = "Existing deploy output".into();
    state.deploy_busy = true;
    state.deployment_drafts.insert(
        "Vault".into(),
        DeploymentDraft {
            values: vec![" 42 ".into()],
            value_wei: "17".into(),
        },
    );
    state.deployment_drafts.insert(
        "Bank".into(),
        DeploymentDraft {
            values: vec!["[1, 2]".into()],
            value_wei: "0".into(),
        },
    );
    state.call_output = "Existing call output".into();
    state.storage_output = "Existing storage output".into();
    state.trace_output = "Existing trace".into();
    state.last_tx = format!("0x{}", "6".repeat(64));
    state.snapshot_id = "snapshot-3".into();
    state.menu_open = 2;
    state.dock_tab = 1;
    state.show_logs = false;
    state.rpc = "http://127.0.0.1:9545".into();
    state.csrf = "existing-owner-token".into();
    state.session_id = Some("existing-vm-session".into());
    state.generation = 7;
    state.revision = 11;
    state
}

fn state_snapshot(state: &DesktopState) -> Value {
    let mut snapshot = json!({
        "activity": state.activity,
        "submenu": state.submenu,
        "zoom": state.zoom,
        "zoom_index": state.zoom_index,
        "contracts": format!("{:?}", state.contracts),
        "documents": format!("{:?}", state.documents),
        "active_document": state.active_document,
        "selected_contract": state.selected_contract,
        "selected_function": state.selected_function,
        "deployments": format!("{:?}", state.deployments),
        "macros": format!("{:?}", state.macros),
        "logs": state.logs,
        "jobs": format!("{:?}", state.jobs),
        "notice": state.notice,
        "status_left": state.status_left,
        "compile_label": state.compile_label,
        "debugger_label": state.debugger_label,
        "debugger_body": state.debugger_body,
        "debugger_live": state.debugger_live,
        "explorer_result": state.explorer_result,
        "converter_output": state.converter_output,
        "block_number": state.block_number,
        "keystores": state.keystores,
        "selected_keystore": state.selected_keystore,
    });
    let remaining = json!({
        "wallet_key": state.wallet_key,
        "wallet_address": state.wallet_address,
        "address_input": state.address_input,
        "deploy_output": state.deploy_output,
        "deploy_busy": state.deploy_busy,
        "deployment_drafts": state.deployment_drafts.iter().map(|(name, draft)| {
            (name.clone(), json!({"values": draft.values, "value_wei": draft.value_wei}))
        }).collect::<serde_json::Map<String, Value>>(),
        "call_output": state.call_output,
        "storage_output": state.storage_output,
        "trace_output": state.trace_output,
        "last_tx": state.last_tx,
        "snapshot_id": state.snapshot_id,
        "menu_open": state.menu_open,
        "dock_tab": state.dock_tab,
        "show_logs": state.show_logs,
        "rpc": state.rpc,
        "csrf": state.csrf,
        "client": format!("{:?}", state.client),
        "session_id": state.session_id,
        "generation": state.generation,
        "revision": state.revision,
        "workspace": state.workspace,
    });
    snapshot
        .as_object_mut()
        .unwrap()
        .extend(remaining.as_object().unwrap().clone());
    snapshot
}

fn assert_unchanged_except(before: Value, after: Value, changed: &[&str]) {
    let mut before = before.as_object().unwrap().clone();
    let mut after = after.as_object().unwrap().clone();
    for key in changed {
        before.remove(*key);
        after.remove(*key);
    }
    assert_eq!(before, after);
}

#[test]
fn compiled_constructor_keeps_bank_field_names_and_abi_types() {
    let state = deployment_state();
    let bank = &state.contracts[0];
    assert!(bank.constructor_error.is_none());
    let spec = bank.constructor.as_ref().unwrap();
    assert!(spec.payable);
    assert_eq!(
        spec.inputs
            .iter()
            .map(|param| (param.name.as_str(), param.kind.to_string()))
            .collect::<Vec<_>>(),
        vec![
            ("owner", "address".into()),
            ("limit", "uint256".into()),
            ("label", "string".into()),
        ]
    );
    assert_eq!(bank.constructor_sig, "constructor(address,uint256,string)");

    let raw = json!({"type": "compile_success", "contracts": [{"name": "Nested", "artifact": {
        "bytecode": {"object": "6000"},
        "abi": [{"type": "constructor", "stateMutability": "nonpayable", "inputs": [
            {"name": "records", "type": "tuple[][2]", "components": [
                {"name": "owner", "type": "address"},
                {"name": "config", "type": "tuple", "components": [{"name": "enabled", "type": "bool"}]}
            ]}
        ]}]
    }}]});
    let items = contracts_from_compile(&raw.to_string()).unwrap();
    assert!(items[0].constructor_error.is_none());
    let param = &items[0].constructor.as_ref().unwrap().inputs[0];
    assert_eq!(param.name, "records");
    assert_eq!(param.kind.to_string(), "(address,(bool))[][2]");
    assert_eq!(
        items[0].constructor_sig,
        "constructor((address,(bool))[][2])"
    );
}

#[test]
fn contracts_leaves_the_wallet_for_the_last_contract() {
    let mut state = deployment_state();
    state.open_wallet_doc();
    state.open_activity(0);
    assert_eq!(state.active_document, -1, "no contract tab is open yet");
    state.select_contract(0);
    let contract = state.current_document_id();
    state.open_wallet_doc();
    state.open_activity(4);
    state.open_activity(0);
    assert_eq!(state.current_document_id(), contract);
}

#[test]
fn deployment_drafts_are_keyless_per_target_and_survive_navigation() {
    let mut state = deployment_state();
    assert!(state.deployment_drafts.is_empty());
    assert!(state.selected_deployment_draft().values.is_empty());
    state.select_contract(0);
    let before = state_snapshot(&state);
    assert_eq!(state.selected_deployment_draft().values, vec!["", "", ""]);
    assert_eq!(state.selected_deployment_draft().value_wei, "0");
    assert_eq!(state_snapshot(&state), before);
    let owner = "0x1111111111111111111111111111111111111111";
    assert!(state.edit_constructor_argument(0, owner.into()));
    assert!(state.edit_constructor_argument(1, " 42 ".into()));
    assert!(state.edit_constructor_argument(2, "  Bank treasury  ".into()));
    state.edit_deployment_value("123".into());
    let bank = state.selected_deployment_draft();
    assert_eq!(bank.values, vec![owner, " 42 ", "  Bank treasury  "]);
    assert_eq!(state.wallet_key, None);
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("wallet key"));
    state.open_deploy_doc();
    state.select_contract(1);
    assert_eq!(state.selected_deployment_draft().values, vec![""]);
    assert!(state.edit_constructor_argument(0, "77".into()));
    let vault = state.selected_deployment_draft();
    assert_eq!(vault.value_wei, "0");
    state.open_deploy_doc();
    for activity in 0..=4 {
        state.open_activity(activity);
        state.open_wallet_doc();
        state.open_trace_doc();
        state.select_document(1);
        assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
        assert_eq!(state.selected_deployment_draft().values, bank.values);
        assert_eq!(state.selected_deployment_draft().value_wei, bank.value_wei);
        state.select_document(3);
        assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
        assert_eq!(state.selected_deployment_draft().values, vault.values);
        assert_eq!(state.selected_deployment_draft().value_wei, vault.value_wei);
    }
    for index in 0..ZOOM_LEVELS.len() as i32 {
        let before = state_snapshot(&state);
        assert!(state.set_zoom_level(index));
        assert_unchanged_except(before, state_snapshot(&state), &["zoom", "zoom_index"]);
    }
    state.select_contract(0);
    state.open_deploy_doc();
    assert_eq!(state.selected_deployment_draft().values, bank.values);
    state.close_document(state.active_document);
    state.select_contract(0);
    state.open_deploy_doc();
    assert_eq!(state.selected_deployment_draft().value_wei, bank.value_wei);
    assert_eq!(state.deployment_drafts.len(), 2);
    assert!(state.jobs.is_empty());
}

#[test]
fn constructor_edits_change_only_one_field_and_reject_invalid_targets() {
    let mut state = deployment_state();
    let before = state_snapshot(&state);
    assert!(!state.edit_constructor_argument(0, "ignored".into()));
    state.edit_deployment_value("ignored".into());
    assert_eq!(state_snapshot(&state), before);
    state.select_contract(0);
    for index in [-1, i32::MIN, 3, i32::MAX] {
        let before = state_snapshot(&state);
        assert!(!state.edit_constructor_argument(index, "ignored".into()));
        assert_eq!(state_snapshot(&state), before);
    }
    state.edit_deployment_value(" 900 ".into());
    let before = state_snapshot(&state);
    assert!(state.edit_constructor_argument(2, "  literal text with spaces  ".into()));
    assert_unchanged_except(before, state_snapshot(&state), &["deployment_drafts"]);
    let draft = state.selected_deployment_draft();
    assert_eq!(draft.values, vec!["", "", "  literal text with spaces  "]);
    assert_eq!(draft.value_wei, " 900 ");
    state.contracts.clear();
    let before = state_snapshot(&state);
    assert!(!state.edit_constructor_argument(0, "ignored".into()));
    state.edit_deployment_value("ignored".into());
    assert_eq!(state_snapshot(&state), before);
}

#[test]
fn deployment_readiness_requires_valid_fields_value_key_code_and_idle_state() {
    let mut state = deployment_state();
    assert!(!state.deploy_busy);
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("Select"));
    state.select_contract(0);
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("owner"));
    assert!(
        state.edit_constructor_argument(0, "0x1111111111111111111111111111111111111111".into())
    );
    assert!(state.edit_constructor_argument(1, "42".into()));
    assert!(state.edit_constructor_argument(2, "Bank treasury".into()));
    assert!(!state.deployment_can_submit());
    for key in [None, Some(String::new()), Some(" \t ".into())] {
        state.wallet_key = key;
        assert!(!state.deployment_can_submit());
        assert!(state.deployment_problem().contains("wallet key"));
    }
    state.use_anvil_key(0);
    assert!(state.deployment_can_submit());
    assert!(state.deployment_problem().is_empty());
    for build in [BuildState::NotBuilt, BuildState::Compiling, BuildState::Failed] {
        state.build_state = build;
        assert!(!state.deployment_can_submit(), "only a finished compile may deploy");
    }
    state.build_state = BuildState::Ready;
    assert!(state.edit_constructor_argument(1, "not a uint".into()));
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("limit"));
    assert!(state.edit_constructor_argument(1, "42".into()));
    for value in ["-1", "1.5", "1 ether", "not wei"] {
        state.edit_deployment_value(value.into());
        assert!(!state.deployment_can_submit());
        assert!(state.deployment_problem().contains("wei"));
    }
    state.edit_deployment_value("123".into());
    assert!(state.deployment_can_submit());
    state.deploy_busy = true;
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("progress"));
    state.deploy_busy = false;
    for code in ["", "0x", "0x0", "0xzz", "0x__unlinked__"] {
        state.contracts[0].bytecode = code.into();
        assert!(!state.deployment_can_submit());
        assert!(state.deployment_problem().contains("creation bytecode"));
    }
    state.contracts[0].bytecode = "0x6000".into();
    state.contracts[0].constructor_error = Some("invalid constructor inputs".into());
    assert!(!state.deployment_can_submit());
    assert!(state
        .deployment_problem()
        .contains("invalid constructor inputs"));
    state.contracts[0].constructor_error = None;
    assert!(state.deployment_can_submit());
    state.select_contract(1);
    assert!(state.edit_constructor_argument(0, "77".into()));
    state.edit_deployment_value("1".into());
    assert!(!state.deployment_can_submit());
    state.edit_deployment_value("0".into());
    assert!(state.deployment_can_submit());
    state.contracts.clear();
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("compile output"));
    assert!(state.jobs.is_empty());
}

#[test]
fn recompiled_constructor_validates_existing_draft_against_current_abi() {
    let mut state = deployment_state();
    state.select_contract(1);
    state.use_anvil_key(0);
    assert!(state.edit_constructor_argument(0, "77".into()));
    assert!(state.deployment_can_submit());
    let draft = state.selected_deployment_draft();
    state.contracts[1].constructor = ConstructorSpec::from_abi(&json!([{
        "type": "constructor", "stateMutability": "nonpayable", "inputs": [{"name": "owner", "type": "address"}]
    }])).unwrap();
    assert!(!state.deployment_can_submit());
    assert!(state.deployment_problem().contains("owner"));
    assert_eq!(state.selected_deployment_draft().values, draft.values);
    state.contracts[1].constructor = ConstructorSpec::from_abi(&json!([{
        "type": "constructor", "stateMutability": "nonpayable", "inputs": [
            {"name": "delay", "type": "uint256"}, {"name": "extra", "type": "uint256"}
        ]
    }]))
    .unwrap();
    assert!(!state.deployment_can_submit());
    assert!(!state.deployment_problem().is_empty());
    assert_eq!(state.selected_deployment_draft().values, draft.values);
}

#[test]
fn explicit_reset_recovers_constructor_arity_changes_without_silent_draft_loss() {
    let mut state = deployment_state();
    state.select_contract(1);
    state.use_anvil_key(0);
    state.edit_constructor_argument(0, "77".into());
    state.edit_deployment_value("0".into());
    state.contracts[1].constructor = ConstructorSpec::from_abi(&json!([{
        "type":"constructor", "stateMutability":"nonpayable", "inputs":[
            {"name":"delay","type":"uint256"}, {"name":"extra","type":"uint256"}
        ]
    }]))
    .unwrap();
    assert_eq!(state.selected_deployment_draft().values, vec!["77"]);
    assert!(!state.deployment_can_submit());
    assert!(state.reset_constructor_draft());
    assert_eq!(state.selected_deployment_draft().values, vec!["", ""]);
    assert!(state.edit_constructor_argument(0, "7".into()));
    assert!(state.edit_constructor_argument(1, "8".into()));
    assert!(state.deployment_can_submit());
    state.contracts[1].constructor = ConstructorSpec::from_abi(&json!([{
        "type":"constructor", "stateMutability":"nonpayable", "inputs":[{"name":"delay","type":"uint256"}]
    }])).unwrap();
    assert_eq!(state.selected_deployment_draft().values, vec!["7", "8"]);
    assert!(!state.deployment_can_submit());
    assert!(state.reset_constructor_draft());
    assert!(state.edit_constructor_argument(0, "9".into()));
    assert!(state.deployment_can_submit());
    state.deploy_busy = true;
    assert!(!state.reset_constructor_draft());
    assert_eq!(state.selected_deployment_draft().values, vec!["9"]);
    assert_eq!(state.selected_deployment_draft().value_wei, "0");
}

#[test]
fn invalid_constructor_abi_is_reported_and_no_constructor_is_valid() {
    for abi in [
        Value::Null,
        json!([{"type": "constructor", "inputs": [{"name": "bad", "type": "not_a_type"}]}]),
    ] {
        let raw = json!({"type": "compile_success", "contracts": [{"name": "Bad", "artifact": {
            "bytecode": {"object": "6000"}, "abi": abi
        }}]});
        let report = contracts_from_compile_report(&raw.to_string()).unwrap();
        assert!(report.contracts.is_empty());
        assert_eq!(report.skipped, 1);
        assert!(report.warning().unwrap().contains("1 artifact"));
        assert!(contracts_from_compile(&raw.to_string()).is_err());
    }
    let raw = json!({"type": "compile_success", "contracts": [{"name": "Simple", "artifact": {
        "bytecode": {"object": "6000"}, "abi": []
    }}]});
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.build_state = BuildState::Ready;
    state.contracts = contracts_from_compile(&raw.to_string()).unwrap();
    assert!(state.contracts[0].constructor.is_none());
    assert!(state.contracts[0].constructor_error.is_none());
    state.select_contract(0);
    assert!(state.selected_deployment_draft().values.is_empty());
    assert!(!state.edit_constructor_argument(0, "unused".into()));
    state.use_anvil_key(0);
    assert!(state.deployment_can_submit());
    let args = cast_deploy_args("0xkey", &[0x60, 0x00], "0").unwrap();
    let value_at = args.iter().position(|arg| arg == "--value").unwrap();
    let create_at = args.iter().position(|arg| arg == "--create").unwrap();
    assert!(value_at < create_at);
    assert_eq!(args[value_at + 1], "0");
    assert_eq!(args.last().map(String::as_str), Some("0x6000"));
    assert!(cast_deploy_args("0xkey", &[], "0").is_err());
}

#[test]
fn activity_switch_keeps_documents_and_macros() {
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.contracts.push(ContractItem {
        artifact_id: Some(super::super::contract_state::ArtifactId("test".into())),
        abi: Default::default(),
        name: "WorkshopVault".into(),
        kind: "src".into(),
        functions: vec![FunctionInfo {
            name: "withdraw".into(),
            inputs: "uint256 amount".into(),
            mutability: "nonpayable".into(),
            params: vec![("amount".into(), "uint256".into())],
        }],
        bytecode: "0x6000".into(),
        constructor_sig: String::new(),
        constructor: None,
        constructor_error: None,
    });
    state.select_contract(0);
    state.new_macro();
    state.open_activity(2);
    state.open_activity(0);
    assert_eq!(state.documents.len(), 3);
    assert_eq!(state.documents[0].title, "WorkshopVault");
    assert_eq!(state.documents[1].title, "Macros");
    assert_eq!(state.documents[2].title, "Converter");
    assert_eq!(state.macros.len(), 1);
    assert_eq!(state.active_document, 0);
}

#[test]
fn deploy_and_wallet_docs_are_separate_tabs() {
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.contracts.push(ContractItem {
        artifact_id: Some(super::super::contract_state::ArtifactId("test".into())),
        abi: Default::default(),
        name: "Bank".into(),
        kind: "src".into(),
        functions: Vec::new(),
        bytecode: "0x6000".into(),
        constructor_sig: "constructor(address)".into(),
        constructor: None,
        constructor_error: None,
    });
    state.select_contract(0);
    state.open_deploy_doc();
    assert_eq!(state.current_doc_kind(), 1);
    state.open_wallet_doc();
    assert_eq!(state.current_doc_kind(), 2);
    assert_eq!(state.documents.len(), 3);
    state.select_document(0);
    assert_eq!(state.current_doc_kind(), 0);
}

#[test]
fn multiple_contract_tabs_reopen_without_duplicates() {
    let mut state = state_with_contracts();
    for index in 0..3 {
        state.select_contract(index);
    }
    state.select_contract(1);
    assert_eq!(state.documents.len(), 3);
    assert_eq!(state.active_document, 1);
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert!(state.documents.iter().all(|doc| doc.kind == 0));
}

#[test]
fn closing_inactive_tabs_preserves_active_document_identity() {
    let mut state = populated_state();
    state.select_document(2);
    state.select_function(0);
    let before = state_snapshot(&state);
    state.close_document(0);
    assert_eq!(state.active_document, 1);
    assert_eq!(state.documents[1].title, "Bank");
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert_eq!(state.selected_function, 0);
    assert_unchanged_except(
        before,
        state_snapshot(&state),
        &["documents", "active_document"],
    );

    let before = state_snapshot(&state);
    state.close_document(3);
    assert_eq!(state.active_document, 1);
    assert_eq!(state.documents[1].title, "Bank");
    assert_unchanged_except(before, state_snapshot(&state), &["documents"]);
    for index in [-1, i32::MIN, 3, i32::MAX] {
        let before = state_snapshot(&state);
        state.close_document(index);
        assert_eq!(state_snapshot(&state), before);
    }
}

#[test]
fn closing_active_tabs_selects_next_then_previous_contract() {
    let mut state = state_with_contracts();
    for index in 0..3 {
        state.select_contract(index);
    }
    state.select_document(0);
    state.select_function(0);
    state.close_document(0);
    assert_eq!(state.active_document, 0);
    assert_eq!(state.documents[0].title, "Bank");
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert_eq!(state.selected_function, -1);

    state.select_document(1);
    state.select_function(0);
    state.close_document(1);
    assert_eq!(state.active_document, 0);
    assert_eq!(state.documents[0].title, "Bank");
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert_eq!(state.selected_function, -1);
}

#[test]
fn closing_active_contract_selects_deploy_tab_contract() {
    let mut state = state_with_contracts();
    state.select_contract(0);
    state.open_deploy_doc();
    state.select_contract(1);
    state.select_document(0);
    state.close_document(0);
    assert_eq!(state.active_document, 0);
    assert_eq!(state.current_doc_kind(), 1);
    assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
    state.close_document(0);
    assert_eq!(state.current_doc_kind(), 0);
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
}

#[test]
fn closing_last_document_clears_only_document_selection() {
    for kind in 0..=3 {
        let mut state = populated_state();
        let title = match kind {
            0 => "Vault",
            1 => "Deploy Vault",
            2 => "Wallet",
            _ => "Trace",
        };
        state.documents = vec![Document::new(title.into(), "Existing body".into(), kind)];
        state.active_document = 0;
        let before = state_snapshot(&state);
        state.close_document(0);
        assert!(state.documents.is_empty());
        assert_eq!(state.active_document, -1);
        assert_eq!(state.selected_contract, None);
        assert_eq!(state.selected_function, -1);
        assert_unchanged_except(
            before,
            state_snapshot(&state),
            &[
                "documents",
                "active_document",
                "selected_contract",
                "selected_function",
            ],
        );
    }
}

#[test]
fn special_tabs_open_from_every_activity_without_contract_aliases() {
    let mut state = state_with_contracts();
    state.select_contract(0);
    for activity in 0..=4 {
        state.activity = activity;
        state.open_wallet_doc();
        assert_eq!(state.activity, 0);
        assert_eq!(state.current_doc_kind(), 2);
        assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
        state.select_document(state.active_document);
        assert_eq!(state.selected_contract.as_deref(), Some("Vault"));

        state.activity = activity;
        state.open_trace_doc();
        assert_eq!(state.activity, 0);
        assert_eq!(state.current_doc_kind(), 3);
        state.select_document(state.active_document);
        assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
    }
    assert_eq!(state.documents.len(), 3);
    state.select_document(0);
    state.close_document(0);
    assert_eq!(state.current_doc_kind(), 2);
    assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
    state.close_document(0);
    assert_eq!(state.current_doc_kind(), 3);
    assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
    state.close_document(0);
    assert_eq!(state.selected_contract, None);
    assert_eq!(state.selected_function, -1);

    state.open_trace_doc();
    state.open_wallet_doc();
    state.select_document(0);
    assert_eq!(state.selected_contract, None);
    state.close_document(0);
    assert_eq!(state.selected_contract, None);
}

#[test]
fn contracts_named_wallet_and_trace_have_distinct_special_tabs() {
    let mut state = state_with_contracts();
    state.contracts[0].name = "Wallet".into();
    state.contracts[1].name = "Trace".into();
    state.select_contract(0);
    state.select_contract(1);
    state.open_wallet_doc();
    state.open_trace_doc();
    assert_eq!(state.documents.len(), 4);
    assert_eq!(
        state
            .documents
            .iter()
            .map(|doc| doc.kind)
            .collect::<Vec<_>>(),
        vec![0, 0, 2, 3]
    );
    state.select_document(0);
    assert_eq!(state.selected_contract.as_deref(), Some("Wallet"));
    state.select_document(3);
    assert_eq!(state.selected_contract.as_deref(), Some("Wallet"));
    state.select_contract(1);
    assert_eq!(state.active_document, 1);
    assert_eq!(state.documents.len(), 4);
}

#[test]
fn deployment_selection_opens_distinct_stable_documents() {
    let mut state = populated_state();
    let original_bank = state.documents[2].id.clone();
    let bank_id = state.deployment_id(1).unwrap();
    assert!(state.select_deployment_by_id(&bank_id));
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert_eq!(state.address_input, state.deployments[1].address);
    assert_eq!(
        state.documents[state.active_document as usize].title,
        "Bank 2"
    );
    assert!(state.documents[2].contract_view.target.is_none());
    let bank_doc = state.current_document_id().unwrap();
    assert_ne!(bank_doc, original_bank);
    state.select_deployment(2);
    assert_eq!(state.selected_contract.as_deref(), Some("Vault"));
    assert_eq!(state.address_input, state.deployments[2].address);
    let vault_doc = state.current_document_id().unwrap();
    assert_eq!(
        state.documents[state.active_document as usize].title,
        "Vault 2"
    );
    assert!(state.select_deployment_by_id(&bank_id));
    assert_eq!(
        state.current_document_id().as_deref(),
        Some(bank_doc.as_str())
    );
    state.select_deployment(0);
    assert_eq!(
        state.documents[state.active_document as usize].title,
        "Vault 3"
    );
    assert_ne!(
        state.current_document_id().as_deref(),
        Some(vault_doc.as_str())
    );
    assert_eq!(state.deployments.len(), 3);
    for index in [-1, i32::MIN, 3, i32::MAX] {
        let before = state_snapshot(&state);
        state.select_deployment(index);
        assert_eq!(state_snapshot(&state), before);
    }
}

#[test]
fn deployment_without_compile_output_still_opens_its_contract() {
    let mut state = state_with_contracts();
    state.deployments.push(Deployment {
        name: "PreviousBuild".into(),
        address: "0x7777777777777777777777777777777777777777".into(),
    });
    state.select_deployment(0);
    assert_eq!(state.selected_contract.as_deref(), Some("PreviousBuild"));
    assert_eq!(state.address_input, state.deployments[0].address);
    assert_eq!(state.active_document, 0);
    assert_eq!(state.documents[0].title, "PreviousBuild");
    assert_eq!(state.current_doc_kind(), 0);
    assert!(state.selected_contract_functions().is_empty());
}

#[test]
fn zoom_levels_leave_live_session_forms_and_documents_unchanged() {
    let mut state = populated_state();
    let workspace = tempfile::tempdir().unwrap();
    state.workspace = workspace.path().to_path_buf();
    let before = state_snapshot(&state);
    for index in [0, 2, 3, 0, 1] {
        assert!(state.set_zoom_level(index));
        assert_eq!(state.zoom, ZOOM_LEVELS[index as usize]);
        assert_eq!(state.zoom_index, index);
        assert_unchanged_except(
            before.clone(),
            state_snapshot(&state),
            &["zoom", "zoom_index"],
        );
        assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 0);
    }
    for index in [-1, i32::MIN, 4, i32::MAX] {
        let before = state_snapshot(&state);
        assert!(!state.set_zoom_level(index));
        assert_eq!(state_snapshot(&state), before);
    }
}

#[test]
fn source_chain_id_mode_blocks_personal_keystores_only() {
    let root = tempfile::tempdir().unwrap();
    let mut state = DesktopState::new(root.path().to_path_buf(), 1.0);
    let dev_key = anvil_dev_account(1).unwrap().1;
    let personal = &format!("0x{}", "11".repeat(32));
    assert!(state.signer_block_reason(personal).is_none(), "Local mode accepts any signer");
    assert_eq!(state.execution_chain_id(), 31337);
    state.network.chain_id_mode = crate::config::ChainIdMode::Source;
    state.network_identity = Some(super::super::network::NetworkIdentity {
        profile_id: "mainnet".into(), source_chain_id: Some(1), fork_block: Some(7),
        anchor_hash: Some(format!("0x{}", "ab".repeat(32))), execution_chain_id: 1,
    });
    assert_eq!(state.execution_chain_id(), 1, "Source mode reports the forked chain id");
    assert!(state.signer_block_reason(dev_key).is_none(), "Anvil dev keys may send");
    // A Local-mode fork of a chain that itself uses 31337 is just as risky:
    // the local chain id is no protection there.
    state.network.chain_id_mode = crate::config::ChainIdMode::Local;
    state.fork_chain_id = Some(31337);
    assert!(state.keystores_blocked());
    assert!(state.signer_block_reason(personal).is_some(), "keystores are blocked when the source chain uses 31337 too");
    assert!(state.signer_block_reason(dev_key).is_none());
    state.fork_chain_id = Some(1);
    assert!(!state.keystores_blocked(), "a Local fork of another chain keeps keystores available");
    state.network.chain_id_mode = crate::config::ChainIdMode::Source;
    assert!(state.signer_block_reason("impersonate:0x00000000000000000000000000000000000000aa").is_none(), "impersonation signs nothing and may send");
    let reason = state.signer_block_reason(personal).unwrap();
    assert!(reason.contains("Personal keystores are blocked") && reason.contains("valid on the real network"), "{reason}");

    // The same rule reaches deployment readiness.
    let mut deploy = deployment_state();
    deploy.network.chain_id_mode = crate::config::ChainIdMode::Source;
    deploy.select_contract(0);
    deploy.edit_constructor_argument(0, "0x1111111111111111111111111111111111111111".into());
    deploy.edit_constructor_argument(1, "42".into());
    deploy.edit_constructor_argument(2, "treasury".into());
    deploy.wallet_key = Some(personal.to_string());
    deploy.wallet_address = "0x00000000000000000000000000000000000000aa".into();
    let problem = deploy.deployment_problem();
    assert!(problem.contains("Personal keystores are blocked") && problem.contains("drafts can still be edited"), "{problem}");
    deploy.use_anvil_key(0);
    assert!(deploy.deployment_problem().is_empty(), "a dev key may deploy");
}

#[test]
fn zoom_save_load_roundtrip_preserves_other_settings() {
    let workspace = tempfile::tempdir().unwrap();
    assert_eq!(load_zoom(workspace.path()), 1.0);
    assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 0);
    save_zoom(workspace.path(), 1.25).unwrap();
    assert_eq!(load_zoom(workspace.path()), 1.25);
    let dir = workspace.path().join(".chasm");
    let path = dir.join("desktop-settings.json");
    let other = json!({"theme": "dark", "layout": {"dock": 240}, "recent": ["one", "two"], "custom": null});
    std::fs::write(&path, serde_json::to_vec_pretty(&other).unwrap()).unwrap();
    for zoom in ZOOM_LEVELS {
        save_zoom(workspace.path(), zoom).unwrap();
        assert_eq!(load_zoom(workspace.path()), zoom);
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            saved
                .as_object_mut()
                .unwrap()
                .remove("zoom")
                .unwrap()
                .as_f64()
                .unwrap() as f32,
            zoom
        );
        assert_eq!(saved, other);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let state =
            DesktopState::new(workspace.path().to_path_buf(), load_zoom(workspace.path()));
        assert_eq!(state.zoom, zoom);
        assert_eq!(state.zoom_index, zoom_index_for(zoom));
    }
}

#[cfg(windows)]
#[test]
fn zoom_save_replaces_existing_settings_with_open_reader_on_windows() {
    use std::io::Read as _;

    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join(".chasm");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("desktop-settings.json");
    std::fs::write(
        &path,
        br#"{"zoom":1.0,"theme":"dark","layout":{"dock":240}}"#,
    )
    .unwrap();
    for zoom in [1.0, 1.25, 1.5, 1.0, 1.1] {
        let mut reader = std::fs::File::open(&path).unwrap();
        let previous = std::fs::read(&path).unwrap();
        save_zoom(workspace.path(), zoom).unwrap_or_else(|error| {
            panic!("save_zoom failed with a Windows settings reader open: {error}");
        });
        let mut old_bytes = Vec::new();
        reader.read_to_end(&mut old_bytes).unwrap();
        assert_eq!(old_bytes, previous);
        assert_eq!(load_zoom(workspace.path()), zoom);
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["theme"], "dark");
        assert_eq!(saved["layout"], json!({"dock": 240}));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
}

#[cfg(windows)]
#[test]
fn zoom_save_preserves_settings_when_windows_reader_denies_delete_sharing() {
    use std::io::Read as _;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join(".chasm");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("desktop-settings.json");
    let original: &[u8] = br#"{"zoom":1.0,"theme":"dark"}"#;
    std::fs::write(&path, original).unwrap();
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)
        .unwrap();
    assert!(save_zoom(workspace.path(), 1.25).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let mut read_bytes = Vec::new();
    reader.read_to_end(&mut read_bytes).unwrap();
    assert_eq!(read_bytes, original);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    drop(reader);
    save_zoom(workspace.path(), 1.25).unwrap();
    assert_eq!(load_zoom(workspace.path()), 1.25);
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["theme"], "dark");
}

#[test]
fn malformed_settings_are_not_clobbered() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join(".chasm");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("desktop-settings.json");
    for text in [
        "{broken",
        "",
        "{\"zoom\":1.25,}",
        "[]",
        "null",
        "42",
        "\"settings\"",
    ] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(load_zoom(workspace.path()), 1.0);
        assert!(save_zoom(workspace.path(), 1.5).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    assert_eq!(load_zoom(workspace.path()), 1.0);
    assert!(save_zoom(workspace.path(), 1.5).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), vec![0xff, 0xfe]);
}

#[test]
fn invalid_zoom_is_not_saved_and_invalid_stored_zoom_defaults() {
    let workspace = tempfile::tempdir().unwrap();
    for zoom in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.75, 1.2, 2.0] {
        assert!(save_zoom(workspace.path(), zoom).is_err());
        assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 0);
    }
    let dir = workspace.path().join(".chasm");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("desktop-settings.json");
    let original: &[u8] = br#"{"zoom":1.25,"theme":"dark"}"#;
    std::fs::write(&path, original).unwrap();
    for zoom in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.75, 1.2, 2.0] {
        assert!(save_zoom(workspace.path(), zoom).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
    for text in [
        r#"{"zoom":"1.25"}"#,
        r#"{"zoom":null}"#,
        r#"{"zoom":0.75}"#,
        r#"{"zoom":2.0}"#,
        r#"{"zoom":1e300}"#,
        "{}",
    ] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(load_zoom(workspace.path()), 1.0);
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
    }
    save_zoom(workspace.path(), 1.1).unwrap();
    assert_eq!(load_zoom(workspace.path()), 1.1);
}

#[test]
fn zoom_settings_io_errors_do_not_replace_existing_target() {
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace
        .path()
        .join(".chasm")
        .join("desktop-settings.json");
    std::fs::create_dir_all(&path).unwrap();
    let marker = path.join("keep");
    std::fs::write(&marker, "existing data").unwrap();
    assert_eq!(load_zoom(workspace.path()), 1.0);
    assert!(save_zoom(workspace.path(), 1.25).is_err());
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "existing data");
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
}

#[test]
fn compile_payload_keeps_function_names_and_bytecode() {
    let raw = r#"{"type":"compile_success","contracts":[{"name":"Vault","source_type":"src","artifact":{"bytecode":{"object":"6000"},"abi":[{"type":"function","name":"withdraw","inputs":[{"name":"amount","type":"uint256"}],"outputs":[],"stateMutability":"nonpayable"},{"type":"constructor","inputs":[]}]}}]}"#;
    let items = contracts_from_compile(raw).unwrap();
    assert_eq!(items[0].functions[0].name, "withdraw");
    assert_eq!(items[0].functions[0].inputs, "uint256 amount");
    assert_eq!(items[0].functions[0].mutability, "nonpayable");
    assert_eq!(items[0].bytecode, "0x6000");
}

#[test]
fn tuple_overloads_render_distinguishable_signatures() {
    let raw = r#"{"type":"compile_success","contracts":[{"name":"Pairs","source_type":"src","artifact":{"abi":[
        {"type":"function","name":"f","inputs":[{"name":"a","type":"tuple","components":[{"name":"","type":"uint256"},{"name":"","type":"address"}]}],"outputs":[]},
        {"type":"function","name":"f","inputs":[{"name":"a","type":"tuple","components":[{"name":"","type":"address"},{"name":"","type":"uint256"}]}],"outputs":[]},
        {"type":"function","name":"g","inputs":[{"name":"a","type":"tuple[]","components":[{"name":"","type":"uint256"}]}],"outputs":[]}
    ]}}]}"#;
    let items = contracts_from_compile(raw).unwrap();
    let signatures: Vec<String> = items[0]
        .functions
        .iter()
        .map(|item| format!("{}({})", item.name, item.inputs))
        .collect();
    assert_eq!(signatures[0], "f((uint256,address) a)");
    assert_eq!(signatures[1], "f((address,uint256) a)");
    assert_ne!(signatures[0], signatures[1]);
    assert_eq!(signatures[2], "g((uint256)[] a)");
}

#[test]
fn keystore_names_reject_paths_and_errors_hide_private_keys() {
    assert!(validate_keystore_name("local-dev").is_ok());
    assert!(validate_keystore_name("../wallet").is_err());
    assert!(validate_keystore_name("wallet.json").is_err());
    assert!(validate_keystore_name("").is_err());
    let leaked =
        "Private key: 0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    let cleaned = redact_keystore_secret(leaked);
    assert!(!cleaned.contains("0xac0974"));
    assert!(!cleaned.to_ascii_lowercase().contains("private"));
    let workspace = tempfile::tempdir().unwrap();
    assert!(
        super::super::keystore::KeystoreStore::new(workspace.path().to_path_buf())
            .file_path("missing-keystore")
            .is_err()
    );
    assert!(address_from_private_key(
        "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
    )
    .unwrap()
    .eq_ignore_ascii_case("0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"));
    assert!(create_keystore("bad", "one", "two", "0x1234").is_err());
}

/// Keystores made by `cast wallet import` before this change still unlock.
#[test]
#[ignore = "needs a keystore at CHASM_CAST_KEYSTORE written by cast with password pw"]
fn cast_written_keystores_still_unlock() {
    let path = std::env::var("CHASM_CAST_KEYSTORE").unwrap();
    let wallet = ethers::signers::LocalWallet::decrypt_keystore(path, "pw").unwrap();
    use ethers::signers::Signer;
    assert!(format!("{:?}", wallet.address())
        .eq_ignore_ascii_case("0x70997970C51812dc3A010C7d01b50e0d17dc79C8"));
}

#[test]
fn keystores_round_trip_in_process_without_cast() {
    let dir = tempfile::tempdir().unwrap();
    let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    let mut rng = rand::rngs::OsRng;
    let secret = ethers::utils::hex::decode(&key[2..]).unwrap();
    ethers::signers::LocalWallet::encrypt_keystore(dir.path(), &mut rng, secret, "pw", Some("dev"))
        .unwrap();
    let wallet = ethers::signers::LocalWallet::decrypt_keystore(dir.path().join("dev"), "pw").unwrap();
    use ethers::signers::Signer;
    assert_eq!(format!("0x{}", ethers::utils::hex::encode(wallet.signer().to_bytes())), key);
    assert!(format!("{:?}", wallet.address())
        .eq_ignore_ascii_case("0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"));
    assert!(ethers::signers::LocalWallet::decrypt_keystore(dir.path().join("dev"), "wrong").is_err());
}

#[test]
fn welcome_cancel_and_first_project_do_not_act_like_a_switch() {
    let mut state = DesktopState::welcome();
    assert!(state.startup_screen);
    assert!(!state.workspace_ready);
    assert!(state.workspace.as_os_str().is_empty());
    assert!(state.logs.is_empty());
    assert!(state.contracts.is_empty());
    assert!(state.can_change_workspace());
    assert!(!state.can_start_wallet_operation());
    state.folder_picker_busy = true;
    state.folder_picker_busy = false;
    assert!(state.startup_screen);
    assert!(state.next_workspace.is_none());
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().to_path_buf();
    assert!(state.accept_project_folder(path.clone()));
    assert!(state.pending_workspace.is_none());
    // The exit that follows is refused unless the state can still change.
    assert!(!state.project_opening);
    assert!(state.can_change_workspace());
    let mut ready = DesktopState::new(path.clone(), 1.0);
    assert!(!ready.accept_project_folder(path));
    assert!(ready.pending_workspace.is_none());
    let other = tempfile::tempdir().unwrap();
    assert!(!ready.accept_project_folder(other.path().to_path_buf()));
    assert_eq!(ready.pending_workspace.as_deref(), Some(other.path()));
    assert!(!ready.project_opening);
}

#[test]
fn request_results_are_scoped_and_history_survives_selection_changes() {
    let mut state = state_with_contracts();
    state.select_contract(0);
    let first = state.begin_request(Operation::Call, "first", true);
    let second = state.begin_request(Operation::Call, "second", true);
    state.finish_request(&second, &Ok("new result".into()), None);
    assert!(state.accepts_request(&second));
    state.finish_request(&first, &Err("old error".into()), None);
    assert!(!state.accepts_request(&first));
    assert_eq!(
        state
            .jobs
            .iter()
            .find(|job| job.id == first.id)
            .unwrap()
            .status,
        "failed"
    );
    assert_eq!(
        state
            .jobs
            .iter()
            .find(|job| job.id == second.id)
            .unwrap()
            .output,
        "new result"
    );
    let submitted = state.begin_request(Operation::Call, "submitted", true);
    state.select_contract(1);
    state.finish_request(
        &submitted,
        &Ok("receipt".into()),
        Some("fixture hash".into()),
    );
    assert!(!state.accepts_request(&submitted));
    assert_eq!(
        state
            .jobs
            .iter()
            .find(|job| job.id == submitted.id)
            .unwrap()
            .transaction_hash
            .as_deref(),
        Some("fixture hash")
    );
    let old_abi_call = state.begin_request(Operation::Call, "old ABI call", true);
    state.replace_compiled_contracts(state.contracts.clone());
    assert!(!state.accepts_request(&old_abi_call));
    assert_eq!(state.selected_function, -1);
    state.finish_request(&old_abi_call, &Ok("old ABI result retained".into()), None);
    assert_eq!(
        state
            .jobs
            .iter()
            .find(|job| job.id == old_abi_call.id)
            .unwrap()
            .output,
        "old ABI result retained"
    );
    state.deployments.push(Deployment {
        name: "Bank".into(),
        address: "fixture-address".into(),
    });
    state.address_input = "fixture-address".into();
    let storage = state.begin_request(Operation::Storage, "read", true);
    assert!(state.remove_deployment(0));
    assert!(!state.accepts_request(&storage));
    let query = state.begin_request(Operation::Explorer, "lookup", false);
    state.rpc = "other fixture endpoint".into();
    assert!(!state.accepts_request(&query));
}

#[test]
fn sidebar_preferences_and_converter_modes_preserve_exact_input() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".chasm")).unwrap();
    let settings = root.path().join(".chasm").join("desktop-settings.json");
    std::fs::write(&settings, r#"{"zoom":1.25,"unknown":"preserve"}"#).unwrap();
    save_sidebar(root.path(), 320.0, true).unwrap();
    assert_eq!(load_sidebar(root.path()), (320.0, true));
    assert_eq!(load_zoom(root.path()), 1.25);
    assert_eq!(
        serde_json::from_str::<Value>(&std::fs::read_to_string(&settings).unwrap()).unwrap()
            ["unknown"],
        "preserve"
    );
    std::fs::write(&settings, "broken settings").unwrap();
    assert!(save_sidebar(root.path(), 300.0, false).is_err());
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        "broken settings"
    );
    let mut state = DesktopState::new(root.path().to_path_buf(), 1.25);
    state.start_sidebar_drag(500.0);
    state.drag_sidebar(625.0);
    assert_eq!(state.sidebar_width, 350.0);
    state.set_converter_tool(0);
    state.set_converter_mode(2);
    state.convert(" x ");
    assert_eq!(state.converter_output, "0x207820");
    state.set_converter_tool(2);
    assert_eq!(state.converter_input, " x ");
    assert_eq!(
        state.converter_output,
        super::super::converter::convert(2, 0, " x ").unwrap()
    );
    let hash = state.converter_output.clone();
    state.new_macro();
    state.open_activity(2);
    assert_eq!(state.converter_tool, 2);
    assert_eq!(state.converter_output, hash);
    assert_eq!(state.converter_input, " x ");
    state.activity = 1;
    state.open_wallet_doc();
    state.activity = 2;
    state.select_document(state.active_document);
    assert_eq!(state.activity, 0);
}

#[test]
fn wallet_delete_preserves_unrelated_signer_and_rejects_old_results() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("active.json"), "encrypted fixture").unwrap();
    let mut state = DesktopState::new(folder.path().to_path_buf(), 1.0);
    state.keystore_root = Some(folder.path().to_path_buf());
    state.refresh_keystores();
    state.wallet_source = Some("active.json".into());
    state.wallet_key = Some("not-a-real-key".into());
    state.wallet_address = "active-address".into();
    let generation = state.begin_wallet_operation().unwrap();
    assert!(!state.can_change_workspace());
    assert!(state.begin_wallet_operation().is_none());
    state.wallet_busy = false;
    state.finish_keystore_delete("other.json");
    assert_eq!(state.wallet_key.as_deref(), Some("not-a-real-key"));
    assert_eq!(state.wallet_address, "active-address");
    assert!(!state.accepts_wallet_result(generation));
    state.finish_keystore_delete("active.json");
    assert!(state.wallet_key.is_none());
    assert!(state.wallet_address.is_empty());
    state.use_anvil_key(1);
    let address = state.wallet_address.clone();
    state.finish_keystore_delete("active.json");
    assert_eq!(state.wallet_address, address);
    state.pending_workspace = Some(folder.path().join("other"));
    assert!(!state.can_start_wallet_operation());
    state.send_busy = true;
    assert!(!state.can_change_workspace());
}

#[test]
fn anvil_accounts_sidebar_and_deployment_removal_are_bounded() {
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.use_anvil_key(1);
    assert_eq!(
        state.wallet_address,
        "0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
    );
    state.use_anvil_key(2);
    assert_eq!(
        state.wallet_address,
        "0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC"
    );
    state.use_anvil_key(3);
    assert!(state.notice.contains("first three"));
    state.deployments = vec![
        Deployment {
            name: "Bank".into(),
            address: "0x1111111111111111111111111111111111111111".into(),
        },
        Deployment {
            name: "Vault".into(),
            address: "0x2222222222222222222222222222222222222222".into(),
        },
    ];
    state.address_input = state.deployments[0].address.clone();
    assert!(state.remove_deployment(0));
    assert!(state.address_input.is_empty());
    assert_eq!(state.deployments.len(), 1);
    assert!(!state.remove_deployment(4));
    state.set_sidebar_width(20.0);
    assert_eq!(state.sidebar_width, 180.0);
    state.set_sidebar_width(900.0);
    assert_eq!(state.sidebar_width, 460.0);
    state.set_sidebar_width(f32::NAN);
    assert_eq!(state.sidebar_width, 460.0);
}

#[test]
fn chain_queries_distinguish_address_hash_and_block() {
    assert_eq!(
        classify_chain_query(" 0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266 "),
        ChainQuery::Address("0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266".into())
    );
    assert_eq!(
        classify_chain_query(
            "0x1111111111111111111111111111111111111111111111111111111111111111"
        ),
        ChainQuery::Hash(
            "0x1111111111111111111111111111111111111111111111111111111111111111".into()
        )
    );
    assert_eq!(
        classify_chain_query("12"),
        ChainQuery::BlockNumber("12".into())
    );
    assert_eq!(classify_chain_query("0x12"), ChainQuery::Invalid);
    assert_eq!(classify_chain_query("latest"), ChainQuery::Invalid);
    assert_eq!(hex_quantity("0").as_deref(), Some("0x0"));
    assert_eq!(hex_quantity("12").as_deref(), Some("0xc"));
    assert!(hex_quantity("not-a-number").is_none());
    assert!(hex_quantity(&format!("0x1{}", "0".repeat(64))).is_none());
}

#[test]
fn explorer_does_not_replace_missing_values_with_zero_or_pending() {
    let pending = json!({"hash":"synthetic", "blockNumber":null, "value":"0x0", "input":"0x"});
    let mined = json!({"hash":"synthetic", "blockNumber":"0x1", "value":"0x100000000000000000000000000000000", "input":"0x"});
    let missing = json!({"hash":"synthetic"});
    assert!(format_transaction(&pending, Ok(&Value::Null)).contains("Status    pending"));
    assert!(format_transaction(&pending, Err(())).contains("Status    unknown (receipt lookup failed)"));
    assert!(format_transaction(&mined, Ok(&Value::Null)).contains("Status    unknown (mined transaction has no receipt)"));
    assert!(format_transaction(&missing, Ok(&Value::Null)).contains("Status    unknown"));
    let success = json!({"status":"0x1", "gasUsed":"0x5", "logs":[]});
    assert!(format_transaction(&mined, Ok(&success)).contains("Status    success"));
    assert!(format_transaction(&pending, Ok(&success)).contains("Status    unknown"));
    let malformed = json!({"status":"0x2"});
    let display = format_transaction(&mined, Ok(&malformed));
    assert!(display.contains("Status    unknown"));
    assert!(display.contains("Logs      unknown"));
    assert!(!display.contains("Value     0 ETH"));
    assert_eq!(wei_to_ether(&Value::Null), "unknown");
    assert_eq!(wei_to_ether(&json!("not-a-quantity")), "unknown");
}

#[test]
fn args_parsing() {
    assert_eq!(split_args("1 0xabc"), vec!["1", "0xabc"]);
    assert_eq!(
        split_args("[1,2,3] 0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"),
        vec!["[1,2,3]", "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"]
    );
}

#[test]
fn a_gateway_without_a_worker_is_not_ready() {
    let owner = |value| debugger_client::debugger_owner(&value);
    assert_eq!(owner(json!({"csrfToken":"t","available":true,"reason":null})).unwrap().unavailable, None);
    let missing = owner(json!({"csrfToken":"t","available":false,"reason":"The worker is missing."})).unwrap();
    assert_eq!((missing.csrf.as_str(), missing.unavailable.as_deref()), ("t", Some("The worker is missing.")));
    assert!(owner(json!({"available":true})).is_err());
}
