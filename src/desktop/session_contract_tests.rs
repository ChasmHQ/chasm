use super::*;
use crate::desktop::call_result::{CallResult, ResultContext, TraceState};

fn bank_state() -> DesktopState {
    let raw = json!({"type":"compile_success","contracts":[{"name":"Bank","artifact":{
        "bytecode":{"object":"6000"},
        "abi":[
            {"type":"constructor","inputs":[{"name":"limit","type":"uint256"}],"stateMutability":"nonpayable"},
            {"type":"function","name":"read","inputs":[],"outputs":[],"stateMutability":"view"},
            {"type":"function","name":"write","inputs":[{"name":"amount","type":"uint256"}],"outputs":[],"stateMutability":"nonpayable"}
        ]
    }}]});
    let mut state = DesktopState::new(PathBuf::from("."), 1.0);
    state.contracts = contracts_from_compile(&raw.to_string()).unwrap();
    state.build_state = BuildState::Ready;
    state
}

fn result(address: &str) -> CallResult {
    CallResult {
        context: ResultContext {
            contract: "Bank".into(),
            address: address.into(),
            signature: "read()".into(),
            request: json!({}),
            workspace_epoch: 1,
            network_epoch: 1,
            source: json!({}),
        },
        raw: json!("0x"),
        abi: Default::default(),
        simple: "result A".into(),
        trace: TraceState::Empty,
    }
}

fn verified_import(address: &str) -> crate::desktop::contract_import::Imported {
    let import = crate::desktop::contract_import::Import {
        chain: 1,
        address: address.into(),
        source: address.into(),
        note: String::new(),
    };
    let answer = json!({
        "verified": true,
        "name": "Bank",
        "abi": [{"type":"function","name":"read","inputs":[],"outputs":[],"stateMutability":"view"}]
    });
    crate::desktop::contract_import::from_answer(&import, &answer).unwrap()
}

#[test]
fn stale_build_never_authorizes_import_marker_after_same_name_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = DesktopState::new(dir.path().to_path_buf(), 1.0);
    state.open_import(verified_import("0x0000000000000000000000000000000000001111"));
    let workspace = json!({"type":"compile_success","contracts":[
        {"name":"Bank@1111","artifact":{"abi":[],"bytecode":{"object":"6000"}}}
    ]});
    let contracts = contracts_from_compile(&workspace.to_string()).unwrap();
    state.build_state = BuildState::Failed;
    state.replace_compiled_contracts(contracts);
    assert!(state.artifact_block_reason(Some("Bank@1111")).is_some());
    state.build_state = BuildState::Compiling;
    assert!(state.artifact_block_reason(Some("Bank@1111")).is_some());
    state.build_state = BuildState::Ready;
    assert!(state.artifact_block_reason(Some("Bank@1111")).is_some());
}

#[test]
fn colliding_import_and_workspace_keep_documents_and_drafts_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = DesktopState::new(dir.path().to_path_buf(), 1.0);
    let raw = json!({"type":"compile_success","contracts":[
        {"name":"Bank@1111","artifact":{"abi":[],"bytecode":{"object":"6000"}}}
    ]});
    state.accept_compile_report(contracts_from_compile_report(&raw.to_string()).unwrap());
    state.select_contract(0);
    let workspace_doc = state.current_document_id().unwrap();
    state.current_contract_view_mut().unwrap().arguments = "keep this draft".into();
    state.open_import(verified_import("0x0000000000000000000000000000000000001111"));
    assert_eq!(state.contracts.iter().filter(|item| item.name == "Bank@1111").count(), 2);
    assert!(state.artifact_block_reason(Some("Bank@1111")).is_some());
    let doc = state.documents.iter().find(|doc| doc.id == workspace_doc).unwrap();
    assert_eq!(doc.contract_view.arguments, "keep this draft");
    assert!(state.notice.contains("blocked"));
    state.accept_compile_report(contracts_from_compile_report(&raw.to_string()).unwrap());
    assert!(state.artifact_block_reason(Some("Bank@1111")).is_some());
    let doc = state.documents.iter().find(|doc| doc.id == workspace_doc).unwrap();
    assert_eq!(doc.contract_view.arguments, "keep this draft");
}

#[test]
fn deployment_completion_keeps_two_banks_and_owner_drafts_separate() {
    let mut state = bank_state();
    state.select_contract(0);
    let a = state.current_document_id().unwrap();
    assert!(state.edit_constructor_argument(0, "11".into()));
    state.edit_deployment_value("0".into());
    state.current_contract_view_mut().unwrap().arguments = "draft A".into();
    state.current_contract_view_mut().unwrap().slot = "5".into();
    state.current_contract_view_mut().unwrap().storage = "storage A".into();
    assert!(state.select_document_function(&a, 0));
    assert!(state.open_deploy_for_document(&a));
    let deploy_a = state.current_document_id().unwrap();
    assert_eq!(
        state.deployment_origin_document().as_deref(),
        Some(a.as_str())
    );
    let token = state.begin_request(Operation::Deploy, "deploy A", false);
    state.open_wallet_doc();
    let active = state.current_document_id().unwrap();
    let bound_a = state
        .complete_fixture_deployment(
            &a,
            "Bank",
            "0x1111111111111111111111111111111111111111",
            &token,
        )
        .unwrap()
        .unwrap();
    assert_eq!(bound_a, a);
    assert_eq!(
        state.current_document_id().as_deref(),
        Some(active.as_str())
    );
    let token = state.begin_request(Operation::Deploy, "deploy B", false);
    let b = state
        .complete_fixture_deployment(
            &a,
            "Bank",
            "0x2222222222222222222222222222222222222222",
            &token,
        )
        .unwrap()
        .unwrap();
    let ai = state.documents.iter().position(|doc| doc.id == a).unwrap();
    let bi = state.documents.iter().position(|doc| doc.id == b).unwrap();
    state.documents[ai].contract_view.result =
        Some(result("0x1111111111111111111111111111111111111111"));
    assert_eq!(state.documents[ai].title, "Bank");
    assert_eq!(state.documents[bi].title, "Bank 2");
    assert_eq!(state.documents[bi].contract_name(), Some("Bank"));
    assert_ne!(
        state.documents[ai].contract_view.target,
        state.documents[bi].contract_view.target
    );
    state.select_document(bi as i32);
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert!(state.edit_constructor_argument(0, "22".into()));
    state.current_contract_view_mut().unwrap().arguments = "draft B".into();
    state.open_deploy_for_document(&b);
    let deploy_b = state.current_document_id().unwrap();
    assert_ne!(deploy_a, deploy_b);
    assert_eq!(
        state.deployment_draft_for_document(&deploy_a).values,
        vec!["11"]
    );
    assert_eq!(
        state.deployment_draft_for_document(&deploy_b).values,
        vec!["22"]
    );
    state.select_document(ai as i32);
    for section in 0..=2 {
        state.current_contract_view_mut().unwrap().section = section;
        state.select_document(bi as i32);
        assert_eq!(state.current_contract_view().unwrap().arguments, "draft B");
        state.select_document(ai as i32);
        let view = state.current_contract_view().unwrap();
        assert_eq!(view.arguments, "draft A");
        assert_eq!(view.slot, "5");
        assert_eq!(view.storage, "storage A");
        assert_eq!(view.result.as_ref().unwrap().simple, "result A");
        assert_eq!(view.selected_function, 0);
    }
    let a_id = state.deployment_id(0).unwrap();
    let b_id = state.deployment_id(1).unwrap();
    assert!(state.select_deployment_by_id(&b_id));
    assert_eq!(state.current_document_id().as_deref(), Some(b.as_str()));
    assert!(state.select_deployment_by_id(&a_id));
    assert_eq!(state.current_document_id().as_deref(), Some(a.as_str()));
    assert!(state.remove_deployment(0));
    let target_a = state.documents[ai].contract_view.target.as_ref().unwrap();
    assert_eq!(
        target_a.address,
        "0x1111111111111111111111111111111111111111"
    );
    assert!(target_a.deployment_id.is_none());
    assert_eq!(state.deployment_id(0).as_deref(), Some(b_id.as_str()));
    assert!(state.select_deployment_by_id(&b_id));
    assert_eq!(state.current_document_id().as_deref(), Some(b.as_str()));
}

#[test]
fn selection_recompile_tracks_signature_or_clears_it_per_document() {
    let mut state = bank_state();
    state.select_contract(0);
    let a = state.current_document_id().unwrap();
    assert!(state.select_document_function(&a, 1));
    state.current_contract_view_mut().unwrap().arguments = "17".into();
    assert!(state.set_contract_address("0x1111111111111111111111111111111111111111".into()));
    let token = state.begin_request(Operation::Deploy, "deploy B", false);
    let b = state.complete_fixture_deployment(&a, "Bank", "0x2222222222222222222222222222222222222222", &token).unwrap().unwrap();
    state.select_document(state.documents.iter().position(|doc| doc.id == b).unwrap() as i32);
    assert!(state.select_document_function(&b, 0));
    let mut reordered = state.contracts.clone();
    reordered[0].functions.swap(0, 1);
    state.replace_compiled_contracts(reordered.clone());
    let ai = state.documents.iter().position(|doc| doc.id == a).unwrap();
    let bi = state.documents.iter().position(|doc| doc.id == b).unwrap();
    assert_eq!(state.documents[ai].contract_view.selected_function, 0);
    assert_eq!(state.documents[bi].contract_view.selected_function, 1);
    assert_eq!(state.selected_function, 1);
    assert_eq!(state.documents[ai].contract_view.arguments, "17");
    reordered[0].functions[0].params[0].1 = "address".into();
    state.replace_compiled_contracts(reordered);
    assert_eq!(state.documents[ai].contract_view.selected_function, -1);
    assert_eq!(state.documents[bi].contract_view.selected_function, 1);
    assert!(state.notice.contains("Cleared 1"));
    state.select_document(ai as i32);
    assert_eq!(state.selected_function, -1);
    assert_eq!(state.current_contract_view().unwrap().arguments, "17");
    assert!(!state.select_document_function(&a, 999));
    assert_eq!(state.selected_function, -1);
}

#[test]
fn duplicate_name_with_invalid_abi_blocks_the_valid_artifact() {
    for invalid_first in [false, true] {
        let valid = json!({"name":"Twin","artifact":{"abi":[],"bytecode":{"object":"6000"},"storageLayout":{"storage":[],"types":{}}}});
        let invalid = json!({"name":"Twin","artifact":{"abi":null}});
        let contracts = if invalid_first { vec![invalid, valid] } else { vec![valid, invalid] };
        let raw = json!({"type":"compile_success","contracts":contracts}).to_string();
        let report = contracts_from_compile_report(&raw).unwrap();
        assert!(report.contracts.is_empty());
        assert!(report.ambiguous_names.contains("Twin"));
        assert!(!report.layouts.contains_key("Twin"));
        assert!(!report.runtimes.contains_key("Twin"));
        let mut state = bank_state();
        state.accept_compile_report(report);
        assert!(state.artifact_block_reason(Some("Twin")).is_some());
    }
}

#[test]
fn invalid_abi_is_counted_without_discarding_valid_artifacts() {
    let raw = json!({"type":"compile_success","contracts":[
        {"name":"Good","artifact":{"abi":[]}},
        {"name":"BadJson","artifact":{"abi":null}},
        {"name":"BadFunction","artifact":{"abi":[{"type":"function","name":"f","inputs":[{"name":"x","type":"not_a_type"}],"outputs":[]}]}},
        {"name":"BadShape","artifact":{"abi":[{"type":"function","name":"f","inputs":[]} ]}}
    ]}).to_string();
    let report = contracts_from_compile_report(&raw).unwrap();
    assert_eq!(report.contracts.len(), 1);
    assert_eq!(report.contracts[0].name, "Good");
    assert_eq!(report.skipped, 3);
    assert!(report.warning().unwrap().contains("3 artifact"));
    assert!(contracts_from_compile(&raw).is_err());
}

#[test]
fn tool_activity_documents_keep_stable_owners_and_contract_context() {
    use crate::desktop::layout::{Geometry, PaneId, PaneKind, Placement, Zone};

    let mut state = bank_state();
    state.select_contract(0);
    let bank_id = state.current_document_id().unwrap();
    assert!(state.set_contract_address("0x1111111111111111111111111111111111111111".into()));
    state.current_contract_view_mut().unwrap().arguments = "bank draft".into();
    assert!(state.select_document_function(&bank_id, 1));
    let bank_target = state.current_contract_view().unwrap().target.clone();
    state.open_wallet_doc();
    state.select_document(0);

    for (activity, kind, title) in [
        (1, 4, "Explorer"),
        (2, 5, "Converter"),
        (3, 6, "Macros"),
    ] {
        state.open_activity(activity);
        assert_eq!(state.activity, activity);
        assert_eq!(state.current_doc_kind(), kind);
        assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
        let owner = state.current_document_id().unwrap();
        assert_eq!(state.documents[state.active_document as usize].title, title);
        let pane = PaneId::new(PaneKind::Document, Some(owner.clone()));
        state.layout.ensure(pane.clone(), Zone::Center).unwrap();
        state
            .layout
            .float(
                &pane,
                Geometry {
                    x: 100,
                    y: 100,
                    width: 800,
                    height: 600,
                    maximized: false,
                },
            )
            .unwrap();
        assert!(matches!(
            state.layout.placement(&pane),
            Some(Placement::Floating { .. })
        ));
        state.open_activity(0);
        assert_eq!(
            state.current_document_id().as_deref(),
            Some(bank_id.as_str())
        );
        state.open_activity(activity);
        assert_eq!(state.current_document_id().as_deref(), Some(owner.as_str()));
        assert_eq!(
            state
                .documents
                .iter()
                .filter(|doc| doc.kind == kind)
                .count(),
            1
        );
        assert!(matches!(
            state.layout.placement(&pane),
            Some(Placement::Floating { .. })
        ));
    }

    state.select_document(0);
    assert_eq!(state.activity, 0);
    assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    assert_eq!(state.current_contract_view().unwrap().target, bank_target);
    assert_eq!(
        state.current_contract_view().unwrap().arguments,
        "bank draft"
    );
    assert_eq!(state.selected_function, 1);

    for (kind, activity) in [(4, 1), (5, 2), (6, 3)] {
        let index = state
            .documents
            .iter()
            .position(|doc| doc.kind == kind)
            .unwrap();
        state.select_document(index as i32);
        assert_eq!(state.activity, activity);
        assert_eq!(state.selected_contract.as_deref(), Some("Bank"));
    }
}

#[test]
fn tool_document_reuse_keeps_drafts_after_close_and_reopen() {
    let mut state = bank_state();
    state.select_contract(0);
    state.open_activity(2);
    let original_converter = state.current_document_id().unwrap();
    state.convert(" 17 ");
    let output = state.converter_output.clone();
    state.open_activity(1);
    state.explorer_input = " 0x1234 ".into();
    state.explorer_result = "retained lookup".into();
    state.open_activity(3);
    let macros = state.current_document_id().unwrap();
    state.new_macro();
    assert_eq!(
        state.current_document_id().as_deref(),
        Some(macros.as_str())
    );
    assert_eq!(state.macros.len(), 1);
    state.open_activity(2);
    assert_eq!(
        state.current_document_id().as_deref(),
        Some(original_converter.as_str())
    );
    assert_eq!(state.converter_input, " 17 ");
    assert_eq!(state.converter_output, output);
    state.close_document(state.active_document);
    state.open_activity(2);
    assert_ne!(
        state.current_document_id().as_deref(),
        Some(original_converter.as_str())
    );
    assert_eq!(state.converter_input, " 17 ");
    assert_eq!(state.converter_output, output);
    state.open_activity(1);
    assert_eq!(state.explorer_input, " 0x1234 ");
    assert_eq!(state.explorer_result, "retained lookup");
}

#[test]
fn stale_network_and_confirmation_do_not_rebind_or_edit_targets() {
    let mut state = bank_state();
    state.select_contract(0);
    let owner = state.current_document_id().unwrap();
    let token = state.begin_request(Operation::Deploy, "deploy", false);
    state.network_epoch += 1;
    assert!(state
        .complete_fixture_deployment(
            &owner,
            "Bank",
            "0x1111111111111111111111111111111111111111",
            &token
        )
        .is_err());
    assert!(state.deployments.is_empty());
    state.network_epoch -= 1;
    state
        .complete_fixture_deployment(
            &owner,
            "Bank",
            "0x1111111111111111111111111111111111111111",
            &token,
        )
        .unwrap();
    let id = state.deployment_id(0).unwrap();
    state.network_epoch += 1;
    assert_eq!(state.deployment_id(0).as_deref(), Some(id.as_str()));
    assert!(!state.select_deployment_by_id(&id));
    state.security_confirmation = true;
    assert!(state.transition_pending());
    assert!(!state.can_change_workspace());
    assert!(!state.set_contract_address("0x2222222222222222222222222222222222222222".into()));
    state.security_confirmation = false;
    state.folder_picker_busy = true;
    assert!(state.transition_pending());
    assert!(!state.can_change_workspace());
    state.folder_picker_busy = false;
    assert!(state.set_contract_address("0x2222222222222222222222222222222222222222".into()));
    assert_eq!(
        state
            .current_contract_view()
            .unwrap()
            .target
            .as_ref()
            .unwrap()
            .network_epoch,
        token.network_epoch
    );
}

#[test]
fn revert_drops_post_snapshot_deployments_and_rebinds_survivors() {
    const OLD: &str = "0x1111111111111111111111111111111111111111";
    const NEW: &str = "0x2222222222222222222222222222222222222222";
    let mut state = bank_state();
    state.select_contract(0);
    let a = state.current_document_id().unwrap();
    let token = state.begin_request(Operation::Deploy, "deploy old", false);
    state.complete_fixture_deployment(&a, "Bank", OLD, &token).unwrap();
    state.record_snapshot("0x5".into());
    let token = state.begin_request(Operation::Deploy, "deploy new", false);
    let b = state.complete_fixture_deployment(&a, "Bank", NEW, &token).unwrap().unwrap();
    let before = state.network_epoch;

    state.apply_revert();

    assert_eq!(state.network_epoch, before + 1);
    assert!(state.snapshot_id.is_empty(), "Anvil consumes the snapshot");
    let addresses: Vec<_> = state.deployments.iter().map(|d| d.address.as_str()).collect();
    assert_eq!(addresses, [OLD], "the post-snapshot contract no longer exists");
    let target = |state: &DesktopState, id: &str| {
        let doc = state.documents.iter().find(|doc| doc.id == id).unwrap();
        doc.contract_view.target.clone().unwrap()
    };
    let survivor = target(&state, &a);
    assert_eq!(survivor.network_epoch, state.network_epoch);
    assert_eq!(survivor.deployment_id, state.deployment_id(0));
    assert_ne!(
        target(&state, &b).network_epoch,
        state.network_epoch,
        "a document for a reverted deployment must not reach the chain"
    );
    let id = state.deployment_id(0).unwrap();
    assert!(state.select_deployment_by_id(&id));
    // The reverted address can be deployed again in the new context.
    let token = state.begin_request(Operation::Deploy, "redeploy", false);
    assert!(state.complete_fixture_deployment(&a, "Bank", NEW, &token).is_ok());
}

#[test]
fn new_deployment_keeps_artifact_identity_when_reselected() {
    let mut state = bank_state();
    state.select_contract(0);
    let owner = state.current_document_id().unwrap();
    let expected = state.documents[state.active_document as usize].artifact_id.clone().unwrap();
    let token = state.begin_request(Operation::Deploy, "deploy", false);
    state.complete_fixture_deployment(&owner, "Bank", "0x1111111111111111111111111111111111111111", &token).unwrap();
    let id = state.deployment_id(0).unwrap();
    state.close_document(state.active_document);
    assert!(state.select_deployment_by_id(&id));
    let doc = &state.documents[state.active_document as usize];
    assert_eq!(doc.artifact_id.as_ref(), Some(&expected));
    assert_eq!(doc.contract_view.target.as_ref().unwrap().artifact_id.as_ref(), Some(&expected));
    assert!(state.document_artifact(doc).is_some());
}

#[test]
fn deployment_completion_keeps_snapshot_when_origin_was_closed() {
    let mut state = bank_state();
    state.select_contract(0);
    let owner = state.current_document_id().unwrap();
    let artifact = state.documents[state.active_document as usize].artifact_id.clone().unwrap();
    let token = state.begin_request(Operation::Deploy, "deploy", false);
    state.close_document(state.active_document);
    assert!(state.complete_deployment(&owner, "Bank", "0x1111111111111111111111111111111111111111", &token, &artifact).unwrap().is_none());
    let id = state.deployment_id(0).unwrap();
    assert!(state.select_deployment_by_id(&id));
    let doc = &state.documents[state.active_document as usize];
    assert_eq!(doc.artifact_id.as_ref(), Some(&artifact));
    assert_eq!(doc.contract_view.target.as_ref().unwrap().artifact_id.as_ref(), Some(&artifact));
    assert!(state.document_artifact(doc).is_some());
}

#[test]
fn deployment_completion_records_snapshot_but_does_not_bind_changed_artifact() {
    for change_document in [false, true] {
        let mut state = bank_state();
        state.select_contract(0);
        let owner = state.current_document_id().unwrap();
        let index = state.active_document as usize;
        let artifact = state.documents[index].artifact_id.clone().unwrap();
        let token = state.begin_request(Operation::Deploy, "deploy", false);
        let changed = super::super::contract_state::ArtifactId("changed".into());
        if change_document {
            state.documents[index].artifact_id = Some(changed);
        } else {
            state.contracts[0].artifact_id = Some(changed);
        }
        assert!(state.complete_deployment(&owner, "Bank", "0x1111111111111111111111111111111111111111", &token, &artifact).unwrap().is_none());
        assert!(state.documents[index].contract_view.target.is_none());
        assert_eq!(state.deployments.len(), 1);
        let id = state.deployment_id(0).unwrap();
        assert!(state.select_deployment_by_id(&id));
        let doc = &state.documents[state.active_document as usize];
        assert_eq!(doc.artifact_id.as_ref(), Some(&artifact));
        assert_eq!(doc.contract_view.target.as_ref().unwrap().artifact_id.as_ref(), Some(&artifact));
        if !change_document { assert!(state.document_artifact(doc).is_none()); }
    }
}

#[test]
fn changing_address_invalidates_variable_reads() {
    let mut state = bank_state();
    state.select_contract(0);
    let view = state.current_contract_view_mut().unwrap();
    view.variables_generation = 4;
    view.variables_busy = true;
    view.variables_status = "reading".into();
    assert!(state.set_contract_address("0x1111111111111111111111111111111111111111".into()));
    let view = state.current_contract_view().unwrap();
    assert_eq!(view.variables_generation, 5);
    assert!(!view.variables_busy);
    assert!(view.variables.is_empty());
    assert!(view.variables_status.is_empty());
}

#[test]
fn inline_deploy_uses_an_unbound_tab_and_opens_one_when_all_are_bound() {
    let mut state = bank_state();
    state.select_contract(0);
    let a = state.current_document_id().unwrap();
    state.current_contract_view_mut().unwrap().section = 2;
    assert!(state.open_inline_deploy());
    assert_eq!(state.current_document_id().as_deref(), Some(a.as_str()));
    assert_eq!(state.current_contract_view().unwrap().section, 0);
    assert!(state.edit_constructor_argument(0, "5".into()));
    assert!(state.deployment_problem().contains("wallet key") || state.deployment_problem().contains("account"));
    let token = state.begin_request(Operation::Deploy, "deploy A", false);
    state
        .complete_fixture_deployment(&a, "Bank", "0x1111111111111111111111111111111111111111", &token)
        .unwrap();
    assert!(state.open_inline_deploy());
    let b = state.current_document_id().unwrap();
    assert_ne!(a, b);
    assert!(state.current_contract_view().unwrap().target.is_none());
    assert!(state.documents.iter().all(|doc| doc.kind == 0));
    assert!(state.open_inline_deploy());
    assert_eq!(state.current_document_id(), Some(b));
    state.deploy_busy = true;
    assert!(!state.open_inline_deploy());
}
