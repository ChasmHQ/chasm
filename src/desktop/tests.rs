use super::*;

#[tokio::test]
async fn gateway_graceful_timeout_is_not_reported_as_success() {
    let mut stopped = tokio::spawn(async {});
    assert!(stop_gateway(&mut stopped, std::time::Duration::from_secs(1)).await.is_ok());
    let mut stuck = tokio::spawn(std::future::pending());
    let error = stop_gateway(&mut stuck, std::time::Duration::from_millis(10)).await.unwrap_err();
    assert!(error.to_string().contains("shutdown timed out"));
}

#[test]
fn failed_foundry_stop_restores_workspace_without_switching() {
    let mut state = DesktopState::new(std::path::PathBuf::new(), 1.0);
    state.active = false;
    state.workspace_busy = true;
    state.next_workspace = Some(std::path::PathBuf::from("other-workspace"));
    state.profile_state_saved = true;
    restore_after_foundry_stop_failure(&mut state, "synthetic timeout", true);
    assert!(state.active);
    assert!(!state.workspace_busy);
    assert!(state.next_workspace.is_none());
    assert!(!state.profile_state_saved);
    assert!(state.notice.contains("synthetic timeout"));
}

#[test]
fn incomplete_checkpoint_metadata_requires_a_hold() {
    // A complete restore of a modern checkpoint stays re-savable even with deployments.
    assert!(!checkpoint_restore_incomplete(0, 0, 0, 0, true, false));
    assert!(!checkpoint_restore_incomplete(2, 2, 3, 3, true, false));
    // A missing deployment, tab or signer, or an accounts-only restore, holds it.
    assert!(checkpoint_restore_incomplete(1, 2, 3, 3, true, false));
    assert!(checkpoint_restore_incomplete(2, 2, 2, 3, true, false));
    assert!(checkpoint_restore_incomplete(2, 2, 3, 3, false, false));
    assert!(checkpoint_restore_incomplete(2, 2, 3, 3, true, true));
}

#[test]
fn explorer_lookup_cannot_replace_results_after_query_changes() {
    let mut state = DesktopState::new(std::path::PathBuf::new(), 1.0);
    state.explorer_input = "first".into();
    let first = state.begin_request(Operation::Explorer, "explorer lookup", false);
    assert!(explorer_request_is_current(&state, &first, "first"));
    state.explorer_input = "second".into();
    assert!(!explorer_request_is_current(&state, &first, "first"));
    let second = state.begin_request(Operation::Explorer, "explorer lookup", false);
    assert!(!explorer_request_is_current(&state, &first, "first"));
    assert!(explorer_request_is_current(&state, &second, "second"));
}

#[test]
fn contract_owners_share_controllers_without_retargeting_or_starting_unowned_jobs() {
    i_slint_backend_testing::init_no_event_loop();
    let root = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let raw = serde_json::json!({"type":"compile_success","contracts":[
        {"name":"BankA","artifact":{"abi":[{"type":"function","name":"writeA","inputs":[{"name":"amount","type":"uint256"}],"outputs":[],"stateMutability":"nonpayable"}]}},
        {"name":"BankB","artifact":{"abi":[{"type":"function","name":"readB","inputs":[],"outputs":[{"name":"value","type":"bool"}],"stateMutability":"view"}]}}
    ]});
    let mut initial = DesktopState::new(root.path().into(), 1.0);
    initial.build_state = session::BuildState::Ready;
    initial.contracts = session::contracts_from_compile(&raw.to_string()).unwrap();
    initial.select_contract(0);
    let first = initial.current_document_id().unwrap();
    initial.set_contract_address("0x1111111111111111111111111111111111111111".into());
    initial.select_document_function(&first, 0);
    initial.select_contract(1);
    let second = initial.current_document_id().unwrap();
    initial.set_contract_address("0x2222222222222222222222222222222222222222".into());
    initial.select_document_function(&second, 0);
    initial.wallet_key = Some("synthetic-not-used".into());
    let state = Arc::new(Mutex::new(initial));
    let main = MainWindow::new().unwrap();
    let floating = MainWindow::new().unwrap();
    floating.set_panel_host(true);
    floating.set_host_pane(1);
    floating.set_host_owner(first.clone().into());
    wire(&main, &state, runtime.handle().clone());
    wire(&floating, &state, runtime.handle().clone());
    floating.global::<ContractLogic>().invoke_arguments_edited(first.clone().into(), "17".into());
    floating.global::<ContractLogic>().invoke_section(first.clone().into(), 1);
    {
        let state = state.lock().unwrap();
        assert_eq!(state.current_document_id().as_deref(), Some(second.as_str()));
        let first_doc = state.documents.iter().find(|doc| doc.id == first).unwrap();
        let second_doc = state.documents.iter().find(|doc| doc.id == second).unwrap();
        assert_eq!(first_doc.contract_view.arguments, "17");
        assert_eq!(first_doc.contract_view.section, 1);
        assert!(second_doc.contract_view.arguments.is_empty());
        assert_eq!(native_contract::presentation(&state, first_doc).selected_name, "writeA(uint256 amount)");
        assert_eq!(native_contract::presentation(&state, second_doc).selected_name, "readB()");
    }
    floating.global::<ContractLogic>().invoke_send(first.clone().into());
    {
        let mut state = state.lock().unwrap();
        assert!(!state.send_busy);
        assert!(state.jobs.is_empty());
        assert!(state.notice.contains("owned local Anvil"));
        state.security_confirmation = true;
    }
    floating.global::<ContractLogic>().invoke_arguments_edited(first.clone().into(), "unauthorized".into());
    let state = state.lock().unwrap();
    assert_eq!(state.documents.iter().find(|doc| doc.id == first).unwrap().contract_view.arguments, "17");
    assert_eq!(state.current_document_id().as_deref(), Some(second.as_str()));
}

#[tokio::test]
async fn startup_panics_and_errors_return_to_recovery_instead_of_stranding_opening() {
    let panic = recover_startup(async { panic!("fixture startup failure"); #[allow(unreachable_code)] Ok::<(), anyhow::Error>(()) }).await;
    assert!(panic.unwrap_err().to_string().contains("startup failed unexpectedly"));
    let error = recover_startup(async { Err::<(), _>(anyhow::anyhow!("fixture boot error")) }).await;
    assert_eq!(error.unwrap_err().to_string(), "fixture boot error");
}

#[test]
fn welcome_does_not_write_settings_or_start_jobs_from_hidden_actions() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut welcome = DesktopState::welcome();
    welcome.workspace = fixture.path().to_path_buf();
    let state = Arc::new(Mutex::new(welcome));
    let ui = MainWindow::new().unwrap();
    render(&ui, &state.lock().unwrap());
    wire(&ui, &state, runtime.handle().clone());
    ui.global::<Logic>().invoke_select_zoom(2);
    ui.global::<Logic>().invoke_adjust_sidebar(1);
    ui.global::<Logic>().invoke_toggle_sidebar();
    ui.global::<Logic>().invoke_reset_sidebar();
    ui.global::<Logic>().invoke_sidebar_drag_finished();
    ui.global::<Logic>().invoke_recompile();
    assert!(!fixture.path().join(".chasm").exists());
    assert!(state.lock().unwrap().jobs.is_empty());
    assert!(state.lock().unwrap().contracts.is_empty());
    assert!(!ui.global::<AppData>().get_workspace_ready());
    assert!(ui.global::<AppData>().get_startup_screen());
}

#[test]
fn project_confirmation_cancel_and_stale_paint_keep_live_session() {
    i_slint_backend_testing::init_no_event_loop();
    let workspace = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut original = DesktopState::new(workspace.path().canonicalize().unwrap(), 1.0);
    original.keystore_root = Some(workspace.path().to_path_buf());
    original.session_id = Some("live-test-session".into());
    original.address_input = "address-sentinel".into();
    original.open_wallet_doc();
    original.pending_workspace = Some(target.path().canonicalize().unwrap());
    let state = Arc::new(Mutex::new(original));
    let ui = MainWindow::new().unwrap();
    render(&ui, &state.lock().unwrap());
    wire(&ui, &state, runtime.handle().clone());
    ui.global::<Logic>().invoke_cancel_open_folder();
    let data = ui.global::<AppData>();
    assert!(data.get_pending_workspace().is_empty());
    assert_eq!(data.get_address_input(), "address-sentinel");
    assert_eq!(state.lock().unwrap().session_id.as_deref(), Some("live-test-session"));
    state.lock().unwrap().active = false;
    data.set_status_left("new-project-sentinel".into());
    state.lock().unwrap().status_left = "obsolete callback result".into();
    paint(&ui.as_weak(), &state);
    assert_eq!(data.get_status_left(), "new-project-sentinel");
}

#[test]
fn wallet_page_navigation_preserves_signer_and_debugger_context() {
    i_slint_backend_testing::init_no_event_loop();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut original = DesktopState::new(workspace.path().to_path_buf(), 1.0);
    original.use_anvil_key(1);
    original.session_id = Some("fixture debugger".into());
    let address = original.wallet_address.clone();
    let state = Arc::new(Mutex::new(original));
    let ui = MainWindow::new().unwrap();
    render(&ui, &state.lock().unwrap());
    wire(&ui, &state, runtime.handle().clone());
    ui.global::<Logic>().invoke_open_wallet();
    assert_eq!(ui.global::<AppData>().get_doc_kind(), 2);
    assert_eq!(ui.global::<AppData>().get_wallet_address(), address.as_str());
    ui.global::<Logic>().invoke_open_activity(1);
    ui.global::<Logic>().invoke_open_wallet();
    assert_eq!(state.lock().unwrap().wallet_address, address);
    assert_eq!(state.lock().unwrap().session_id.as_deref(), Some("fixture debugger"));
    assert_eq!(state.lock().unwrap().documents.iter().filter(|doc| doc.kind == 2).count(), 1);
}

#[test]
fn deployment_preparation_requires_valid_fields_account_and_explicit_idle_state() {
    let raw = r#"{"type":"compile_success","contracts":[{"name":"Vault","source_type":"src","artifact":{"bytecode":{"object":"6000"},"abi":[{"type":"constructor","stateMutability":"nonpayable","inputs":[{"name":"amount","type":"uint8"}]}]}}]}"#;
    let mut state = DesktopState::new(std::path::PathBuf::from("."), 1.0);
    state.build_state = session::BuildState::Ready;
    state.contracts = session::contracts_from_compile(raw).unwrap();
    state.select_contract(0);
    state.open_deploy_doc();
    assert!(prepare_deployment(&state).is_err());
    assert!(state.jobs.is_empty());
    state.wallet_key = Some("test-only-account-not-sent".into());
    state.edit_constructor_argument(0, "256".into());
    assert!(prepare_deployment(&state).is_err());
    assert!(state.jobs.is_empty());
    state.edit_constructor_argument(0, "42".into());
    // Deployment signs against the node's chain id, which boot pins.
    state.network_identity = Some(network::NetworkIdentity {
        profile_id: String::new(), source_chain_id: None, fork_block: None,
        anchor_hash: None, execution_chain_id: 31337,
    });
    let prepared = prepare_deployment(&state).unwrap();
    assert_eq!(&prepared.creation[..2], &[0x60, 0x00]);
    assert_eq!(prepared.creation.len(), 34);
    assert_eq!(prepared.creation[33], 42);
    assert!(state.jobs.is_empty());
    state.edit_deployment_value("1".into());
    assert!(prepare_deployment(&state).is_err());
    state.edit_deployment_value("0".into());
    state.deploy_busy = true;
    assert!(prepare_deployment(&state).is_err());
}

#[test]
fn constructor_callbacks_keep_fields_stable_and_validate_before_submission() {
    i_slint_backend_testing::init_no_event_loop();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let raw = r#"{"type":"compile_success","contracts":[{"name":"Bank","source_type":"src","artifact":{"bytecode":{"object":"6000"},"abi":[{"type":"constructor","stateMutability":"nonpayable","inputs":[{"name":"_owner","type":"address"},{"name":"_luckyNumbers","type":"uint256[]"}]}]}}]}"#;
    let mut state = DesktopState::new(workspace.path().to_path_buf(), 1.0);
    state.build_state = session::BuildState::Ready;
    state.contracts = session::contracts_from_compile(raw).unwrap();
    state.select_contract(0);
    state.open_deploy_doc();
    let state = Arc::new(Mutex::new(state));
    let ui = MainWindow::new().unwrap();
    render(&ui, &state.lock().unwrap());
    wire(&ui, &state, runtime.handle().clone());
    let data = ui.global::<AppData>();
    let fields = data.get_constructor_fields();
    assert_eq!(fields.row_count(), 2);
    assert_eq!(fields.row_data(0).unwrap().name, "_owner");
    assert_eq!(fields.row_data(1).unwrap().kind, "uint256[]");
    assert!(!data.get_deploy_ready());
    ui.global::<Logic>().invoke_constructor_edited(0, "0x0000000000000000000000000000000000000042".into());
    ui.global::<Logic>().invoke_constructor_edited(1, "[1,2,9007199254740993]".into());
    assert!(data.get_constructor_fields() == fields);
    assert!(fields.row_data(0).unwrap().error.is_empty());
    assert!(fields.row_data(1).unwrap().error.is_empty());
    assert!(!data.get_deploy_ready());
    ui.global::<Logic>().invoke_deploy_contract();
    assert!(state.lock().unwrap().jobs.is_empty());
    assert!(!state.lock().unwrap().deploy_busy);
    state.lock().unwrap().wallet_key = Some("test-only-account-not-sent".into());
    render(&ui, &state.lock().unwrap());
    assert!(data.get_deploy_ready());
    ui.global::<Logic>().invoke_deployment_value_edited("1".into());
    assert!(!data.get_deploy_ready());
    assert!(data.get_deployment_value_error().contains("nonpayable"));
    ui.global::<Logic>().invoke_deployment_value_edited("0".into());
    assert!(data.get_deploy_ready());
    ui.global::<Logic>().invoke_select_zoom(2);
    ui.global::<Logic>().invoke_open_activity(1);
    ui.global::<Logic>().invoke_open_activity(0);
    assert!(data.get_constructor_fields() == fields);
    assert_eq!(fields.row_data(1).unwrap().value, "[1,2,9007199254740993]");
    assert_eq!(data.get_deploy_value(), "0");
    ui.global::<Logic>().invoke_constructor_edited(1, "[1.5]".into());
    assert!(!data.get_deploy_ready());
    assert!(!fields.row_data(1).unwrap().error.is_empty());
}

#[test]
fn live_zoom_callback_preserves_ui_and_session() {
    i_slint_backend_testing::init_no_event_loop();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut state = DesktopState::new(workspace.path().to_path_buf(), 1.0);
    state.session_id = Some("offline-session-sentinel".into());
    state.generation = 7;
    state.revision = 11;
    state.address_input = "0x0000000000000000000000000000000000000042".into();
    state.open_wallet_doc();
    let state = Arc::new(Mutex::new(state));
    let ui = MainWindow::new().unwrap();
    render(&ui, &state.lock().unwrap());
    wire(&ui, &state, runtime.handle().clone());
    ui.show().unwrap();
    let data = ui.global::<AppData>();
    data.set_call_args("[1,2,3] sentinel".into());
    data.set_call_value("1000000000000000000".into());
    data.set_deploy_value("0".into());
    data.set_storage_slot("42".into());
    state.lock().unwrap().converter_input = "0x19".into();
    state.lock().unwrap().explorer_input = "explorer-sentinel".into();
    data.set_converter_input("0x19".into());
    data.set_explorer_input("explorer-sentinel".into());
    let documents = data.get_documents();
    let dpi = ui.window().scale_factor();

    for (index, expected) in [(0, 1.0), (2, 1.25), (3, 1.5), (0, 1.0)] {
        ui.global::<Logic>().invoke_select_zoom(index);
        assert_eq!(ui.global::<Theme>().get_zoom(), expected);
        assert_eq!(data.get_zoom_percent(), (expected * 100.0) as i32);
        assert_eq!(ui.window().scale_factor(), dpi);
        assert!(ui.window().is_visible());
        assert_eq!(data.get_call_args(), "[1,2,3] sentinel");
        assert_eq!(data.get_call_value(), "1000000000000000000");
        assert_eq!(data.get_deploy_value(), "0");
        assert_eq!(data.get_storage_slot(), "42");
        assert_eq!(data.get_converter_input(), "0x19");
        assert_eq!(data.get_explorer_input(), "explorer-sentinel");
        assert_eq!(data.get_address_input(), "0x0000000000000000000000000000000000000042");
        assert!(data.get_documents() == documents);
        assert_eq!(load_zoom(workspace.path()), expected);
        let borrowed = state.lock().unwrap();
        assert_eq!(borrowed.session_id.as_deref(), Some("offline-session-sentinel"));
        assert_eq!((borrowed.generation, borrowed.revision), (7, 11));
        assert_eq!(borrowed.documents.len(), 1);
    }

    data.set_menu_open(3);
    ui.global::<Logic>().invoke_select_zoom(-1);
    assert_eq!(ui.global::<Theme>().get_zoom(), 1.0);
    assert_eq!(data.get_menu_open(), 3);
    let edited_address = "0x0000000000000000000000000000000000000099";
    data.set_address_input(edited_address.into());
    ui.global::<Logic>().invoke_address_edited(edited_address.into());
    render(&ui, &state.lock().unwrap());
    assert_eq!(data.get_address_input(), "0x0000000000000000000000000000000000000042");
    {
        let mut state = state.lock().unwrap();
        state.documents.push(session::Document::new("Bank".into(), String::new(), 0));
        let index = state.documents.len() as i32 - 1;
        state.select_document(index);
    }
    ui.global::<Logic>().invoke_address_edited(edited_address.into());
    render(&ui, &state.lock().unwrap());
    assert_eq!(data.get_address_input(), edited_address);
    assert_eq!(data.get_call_args(), "[1,2,3] sentinel");
    assert!(ui.window().is_visible());

    state.lock().unwrap().status_left = "Ready".into();
    render(&ui, &state.lock().unwrap());
    assert_eq!(data.get_status_left(), "Ready");
    ui.global::<Logic>().invoke_sidebar_drag_started(400.0);
    ui.global::<Logic>().invoke_sidebar_resized(200.0);
    assert_eq!(state.lock().unwrap().sidebar_width, 180.0);
    ui.global::<Logic>().invoke_sidebar_resized(470.0);
    assert_eq!(data.get_sidebar_width(), 320.0);
    ui.global::<Logic>().invoke_sidebar_drag_finished();
    render(&ui, &state.lock().unwrap());
    assert!((ui.window().size().width as f32) > 0.0);
    state.lock().unwrap().deployments.push(session::Deployment { name: "Bank".into(), address: "0x1111111111111111111111111111111111111111".into() });
    render(&ui, &state.lock().unwrap());
    ui.global::<Logic>().invoke_remove_deployment(0);
    assert!(state.lock().unwrap().deployments.is_empty());
    ui.global::<Logic>().invoke_use_anvil_key(2);
    assert_eq!(state.lock().unwrap().wallet_address, "0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC");
}
