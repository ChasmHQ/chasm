use super::*;

fn fixture() -> DesktopState {
    let mut state = DesktopState::welcome();
    state.workspace_ready = true;
    state.documents.push(Document::new("Bank A".into(), String::new(), 0));
    state.documents.push(Document::new("Bank B".into(), String::new(), 0));
    state.active_document = 1;
    state
}

fn geometry() -> Geometry {
    Geometry { x: -1700, y: -150, width: 900, height: 600, maximized: false }
}

#[test]
fn exact_owner_and_orphan_saved_panes_never_fall_back() {
    let mut state = fixture();
    let first = state.documents[0].id.clone();
    let id = PaneId::new(PaneKind::CallResult, Some(first.clone()));
    state.layout.ensure(id.clone(), Zone::Right).unwrap();
    assert_eq!(resolve(&state, &id.stable_key()), Some(id.clone()));
    assert!(resolve(&state, "call_result:document-missing").is_none());
    state.documents.remove(0);
    assert!(resolve(&state, &id.stable_key()).is_none());
    let mut saved = state.layout.clone();
    retain_live_owners(&mut saved, &state);
    assert!(saved.placement(&id).is_none());
    assert!(saved.placement(&PaneId::new(PaneKind::Console, None)).is_some());
    saved.validate().unwrap();
}

#[test]
fn opening_foundry_restores_hidden_document_pane() {
    let mut state = fixture();
    let generic = PaneId::new(PaneKind::Document, None);
    state.layout.hide(&generic).unwrap();
    state.open_foundry_build();
    focus_document(&mut state.layout, &generic);
    assert_eq!(state.documents[state.active_document as usize].kind, 7);
    assert_eq!(state.layout.placement(&generic), Some(&Placement::Docked { zone: Zone::Center }));
    assert_eq!(state.layout.active.get(&Zone::Center), Some(&generic.stable_key()));
    assert_eq!(zone_projection(&state, Zone::Center).document_kind, 7);
}

#[test]
fn generic_document_placeholder_does_not_duplicate_floating_owner() {
    let mut state = fixture();
    state.activity = 0;
    let generic = PaneId::new(PaneKind::Document, None);
    let first = PaneId::new(PaneKind::Document, Some(state.documents[0].id.clone()));
    let second = PaneId::new(PaneKind::Document, Some(state.documents[1].id.clone()));
    state.layout = prepare_float(&state.layout, &second, geometry()).unwrap();
    assert!(!displayed(&state, &generic));
    state.layout.hide(&second).unwrap();
    assert!(!displayed(&state, &generic));
    state.active_document = 0;
    assert!(displayed(&state, &generic));
    assert_ne!(first, second);
    state.documents.push(Document::new("Converter".into(), String::new(), 5));
    state.activity = 2;
    state.active_document = 2;
    assert!(displayed(&state, &generic));
    assert_eq!(projection(&state, Some(&generic)).3, 5);
}

#[test]
fn per_owner_presentation_uses_the_requested_document() {
    let mut state = fixture();
    // Storage shows only for a compiled artifact bound to the current network.
    state.build_state = super::super::session::BuildState::Ready;
    let raw = serde_json::json!({"type": "compile_success", "contracts": [
        {"name": "Bank A", "artifact": {"abi": [], "bytecode": {"object": "6000"}}},
        {"name": "Bank B", "artifact": {"abi": [], "bytecode": {"object": "6001"}}}
    ]});
    state.contracts = super::super::session::contracts_from_compile(&raw.to_string()).unwrap();
    for (index, storage) in ["first storage", "second storage"].into_iter().enumerate() {
        let id = Some(super::super::contract_state::ArtifactId(format!("artifact-{index}")));
        state.contracts[index].artifact_id = id.clone();
        let network_epoch = state.network_epoch;
        let doc = &mut state.documents[index];
        doc.artifact_id = id.clone();
        doc.contract_view.target = Some(super::super::contract_state::Target {
            artifact_id: id, contract: doc.title.clone(), address: format!("0x{}", "11".repeat(20)),
            deployment_id: None, network_epoch,
        });
        doc.contract_view.storage = storage.into();
    }
    let first = PaneId::new(PaneKind::Storage, Some(state.documents[0].id.clone()));
    let projected = projection(&state, Some(&first));
    assert_eq!(projected.2, state.documents[0].id);
    assert_eq!(projected.6.storage_output.as_str(), "first storage");
    assert_ne!(projected.6.storage_output.as_str(), "second storage");
    let missing = PaneId::new(PaneKind::Storage, Some("document-missing".into()));
    let projected = projection(&state, Some(&missing));
    assert!(projected.2.is_empty());
    assert_ne!(projected.6.storage_output.as_str(), "second storage");
    state.build_state = super::super::session::BuildState::Failed;
    assert!(projection(&state, Some(&first)).6.storage_output.is_empty(), "stale storage must stay hidden");
}

#[test]
fn subpanel_returns_to_exact_bank_from_any_placement() {
    for kind in [PaneKind::CallResult, PaneKind::Storage] {
        for mode in 0..3 {
            let mut state = fixture();
            let owner = state.documents[0].id.clone();
            let other = state.documents[1].id.clone();
            let id = PaneId::new(kind, Some(owner.clone()));
            let unrelated = PaneId::new(kind, Some(other.clone()));
            state.layout.ensure(id.clone(), Zone::Right).unwrap();
            state.layout.ensure(unrelated.clone(), Zone::Bottom).unwrap();
            if mode == 1 {
                state.layout.float(&id, geometry()).unwrap();
            }
            if mode == 2 {
                state.layout.hide(&id).unwrap();
            }
            assert!(state.layout.placement(&id).is_some());
            let other_before = state.layout.placement(&unrelated).cloned();
            let other_section = state.documents[1].contract_view.section;
            apply_return_to_bank(&mut state, kind, &owner).unwrap();
            assert_eq!(state.current_document_id().as_deref(), Some(owner.as_str()));
            assert_eq!(state.documents[0].contract_view.section, if kind == PaneKind::Storage { 1 } else { 0 });
            assert_eq!(state.documents[1].contract_view.section, other_section);
            assert!(state.layout.placement(&id).is_none());
            assert_eq!(state.layout.placement(&unrelated).cloned(), other_before);
            let view = projection(&state, Some(&PaneId::new(PaneKind::Document, None))).6;
            if kind == PaneKind::Storage {
                assert!(!view.storage_detached);
            } else {
                assert!(!view.result_detached);
            }
            assert_eq!(state.layout.active.get(&Zone::Center), Some(&"document".to_owned()));
            state.layout.validate().unwrap();
            state.layout = prepare_float(&state.layout, &id, geometry()).unwrap();
            let redetached = projection(&state, Some(&PaneId::new(PaneKind::Document, None))).6;
            if kind == PaneKind::Storage {
                assert!(redetached.storage_detached);
            } else {
                assert!(redetached.result_detached);
            }
            apply_return_to_bank(&mut state, kind, &owner).unwrap();
            assert!(state.layout.placement(&id).is_none());
        }
    }
}

#[test]
fn subpanel_return_preserves_floating_bank_and_rejects_orphan() {
    let mut state = fixture();
    let owner = state.documents[0].id.clone();
    let bank = PaneId::new(PaneKind::Document, Some(owner.clone()));
    let storage = PaneId::new(PaneKind::Storage, Some(owner.clone()));
    state.layout = prepare_float(&state.layout, &bank, geometry()).unwrap();
    state.layout.ensure(storage.clone(), Zone::Right).unwrap();
    state.layout.float(&storage, geometry()).unwrap();
    let bank_before = state.layout.placement(&bank).cloned();
    let before = state.layout.clone();
    assert!(apply_return_to_bank(&mut state, PaneKind::Storage, "document-missing").is_err());
    assert_eq!(state.layout, before);
    assert_eq!(state.active_document, 1);
    state.security_confirmation = true;
    assert!(apply_return_to_bank(&mut state, PaneKind::Storage, &owner).is_err());
    assert_eq!(state.layout, before);
    assert_eq!(state.active_document, 1);
    state.security_confirmation = false;
    apply_return_to_bank(&mut state, PaneKind::Storage, &owner).unwrap();
    assert_eq!(state.layout.placement(&bank).cloned(), bank_before);
    assert!(state.layout.placement(&storage).is_none());
    assert_eq!(state.documents[0].contract_view.section, 1);
    assert_eq!(state.current_document_id().as_deref(), Some(owner.as_str()));
    assert!(!projection(&state, Some(&bank)).6.storage_detached);
    assert!(!displayed(&state, &PaneId::new(PaneKind::Document, None)));
    state.layout.validate().unwrap();
}

#[test]
fn prospective_layout_rejects_invalid_geometry_without_mutating_source() {
    let state = fixture();
    let before = state.layout.clone();
    let id = PaneId::new(PaneKind::Document, Some(state.documents[0].id.clone()));
    assert!(prepare_float(&state.layout, &id, Geometry { width: 1, ..geometry() }).is_err());
    assert_eq!(state.layout, before);
    let candidate = prepare_float(&state.layout, &id, geometry()).unwrap();
    assert_eq!(state.layout, before);
    assert!(matches!(candidate.placement(&id), Some(Placement::Floating { return_zone: Zone::Center, .. })));
    let generic = PaneId::new(PaneKind::Document, None);
    let mut moved = before.clone();
    moved.dock(&generic, Zone::Right).unwrap();
    let candidate = prepare_float(&moved, &id, geometry()).unwrap();
    assert!(matches!(candidate.placement(&id), Some(Placement::Floating { return_zone: Zone::Right, .. })));
    let mut redocked = candidate;
    redocked.close_float(&id).unwrap();
    merge_current_document(&mut redocked, &id).unwrap();
    assert!(redocked.placement(&id).is_none());
    assert_eq!(redocked.placement(&generic), Some(&Placement::Docked { zone: Zone::Right }));
    assert_eq!(redocked.active.get(&Zone::Right), Some(&generic.stable_key()));
    redocked.validate().unwrap();
}

#[test]
fn tabs_reorder_and_maximization_follow_exact_active_pane() {
    let mut layout = Layout::preset(Preset::Debugging);
    let code = PaneId::new(PaneKind::DebugCode, None);
    let doc = PaneId::new(PaneKind::Document, None);
    layout.maximized = Some(code.stable_key());
    layout.select(Zone::Center, &doc).unwrap();
    assert_eq!(layout.maximized, None);
    layout.reorder(&doc, Zone::Center, 0).unwrap();
    let center = layout
        .panes
        .iter()
        .filter(|pane| pane.placement == Placement::Docked { zone: Zone::Center })
        .map(|pane| pane.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(center, vec![doc.clone(), code]);
    let before = layout.clone();
    assert!(layout.reorder(&doc, Zone::Center, 5).is_err());
    assert_eq!(layout, before);
    layout.maximized = Some(doc.stable_key());
    layout.validate().unwrap();
}

#[test]
fn autosave_waits_for_stable_changes_and_deduplicates_success() {
    let mut autosave = LayoutAutosave::default();
    let start = Instant::now();
    let first = serde_json::json!({"left_width": 240});
    let changed = serde_json::json!({"left_width": 260});
    assert!(!autosave.observe(&first, start));
    assert!(!autosave.observe(&first, start + Duration::from_millis(500)));
    assert!(!autosave.observe(&changed, start + Duration::from_millis(500)));
    assert!(!autosave.observe(&changed, start + Duration::from_millis(1249)));
    assert!(autosave.observe(&changed, start + Duration::from_millis(1250)));
    autosave.saved(changed.clone());
    assert!(!autosave.observe(&changed, start + Duration::from_secs(3)));
    assert!(!autosave.observe(&first, start + Duration::from_secs(4)));
    autosave.suspend();
    assert!(!autosave.observe(&first, start + Duration::from_secs(20)));
    assert!(autosave.observe(&first, start + Duration::from_millis(20_750)));
    autosave.last_failure = Some(start + Duration::from_millis(20_750));
    assert!(!autosave.observe(&first, start + Duration::from_secs(21)));
    assert!(autosave.observe(&first, start + Duration::from_millis(21_500)));
    autosave.disabled = true;
    assert!(!autosave.observe(&changed, start + Duration::from_secs(30)));
    assert!(!autosave.observe(&changed, start + Duration::from_secs(60)));
}

#[test]
fn monitor_clamp_handles_negative_offsets_and_high_dpi() {
    let work = super::super::platform::WorkArea { left: -1920, top: -200, right: 0, bottom: 880 };
    let input = Geometry { x: -2500, y: -500, width: 2000, height: 1300, maximized: false };
    let result = super::super::platform::clamp_panel_to_work_area(input, 1.5, work).unwrap();
    assert_eq!((result.x, result.y, result.width, result.height), (-1920, -200, 1280, 720));
    let small = super::super::platform::WorkArea { left: 0, top: 0, right: 200, bottom: 100 };
    assert!(super::super::platform::clamp_panel_to_work_area(input, 1.0, small).is_none());
    assert!(super::super::platform::clamp_panel_to_work_area(input, f32::NAN, work).is_none());
}

#[test]
fn side_response_follows_the_bound_contract_tab_only() {
    let mut state = fixture();
    state.layout = Layout::preset(Preset::Contracts);
    let generic = PaneId::new(PaneKind::CallResult, None);
    // An unbound contract tab has nothing to show on the side.
    assert!(!displayed(&state, &generic));
    state.documents[1].contract_view.target = Some(super::super::contract_state::Target {
        artifact_id: None,
        contract: "Bank".into(),
        address: "0x0000000000000000000000000000000000000001".into(),
        deployment_id: None,
        network_epoch: state.network_epoch,
    });
    assert!(displayed(&state, &generic));
    let right = zone_projection(&state, Zone::Right);
    assert_eq!((right.kind, right.title.as_str(), right.owner.as_str()), (2, "Result", state.documents[1].id.as_str()));
    assert_eq!(zone_projection(&state, Zone::Center).title, "Bank B · 0x0000…0001");
    assert!(!zone_projection(&state, Zone::Center).contract.functions_shown, "the sidebar has the functions");
    state.sidebar_collapsed = true;
    assert!(zone_projection(&state, Zone::Center).contract.functions_shown);
    state.sidebar_collapsed = false;
    // Too narrow for three columns: the result goes below the inputs.
    state.window_width = 1000.0;
    assert!(!displayed(&state, &generic));
    let center = zone_projection(&state, Zone::Center).contract;
    assert!(!center.result_side && !center.result_detached);
    assert_eq!(menu_rows(&state).into_iter().find(|row| row.id == "call_result").unwrap().reason, "below the inputs");
    state.window_width = 1360.0;
    assert!(displayed(&state, &generic));
    // An owned result pane wins, and the generic one steps aside.
    let owned = PaneId::new(PaneKind::CallResult, Some(state.documents[1].id.clone()));
    state.layout.ensure(owned, Zone::Bottom).unwrap();
    assert!(!displayed(&state, &generic));
    state.active_document = 0;
    assert!(!displayed(&state, &generic));
}

#[test]
fn request_fields_keep_their_model_while_typing() {
    i_slint_backend_testing::init_no_event_loop();
    let raw = r#"{"type":"compile_success","contracts":[{"name":"Bank","source_type":"src","artifact":{"bytecode":{"object":"6000"},"abi":[{"type":"function","name":"withdraw","stateMutability":"nonpayable","inputs":[{"name":"_amount","type":"uint256"}],"outputs":[]},{"type":"function","name":"send","stateMutability":"nonpayable","inputs":[{"name":"_amount","type":"uint256"}],"outputs":[]}]}}]}"#;
    let mut state = DesktopState::welcome();
    state.workspace_ready = true;
    state.contracts = super::super::session::contracts_from_compile(raw).unwrap();
    state.select_contract(0);
    state.select_function(0);
    let owner = state.current_document_id().unwrap();
    let ui = MainWindow::new().unwrap();
    let data = ui.global::<PanelData>();
    let shown = || {
        [data.get_left_contract(), data.get_center_contract(), data.get_right_contract(), data.get_bottom_contract()]
            .into_iter()
            .map(|view| view.fields)
            .find(|fields| fields.row_count() > 0)
    };
    render_host(&ui, &state, None);
    let fields = shown().expect("no zone shows the request fields");
    assert_eq!(fields.row_count(), 1);
    for text in ["5", "50", "500"] {
        let doc = state.documents.iter_mut().find(|doc| doc.id == owner).unwrap();
        doc.contract_view.arguments = format!("[\"{text}\"]");
        render_host(&ui, &state, None);
        assert!(shown().unwrap() == fields, "typing {text} rebuilt the field model");
        assert_eq!(fields.row_data(0).unwrap().value, text);
    }
    // Another function with the same field schema is a new form.
    state.select_function(1);
    render_host(&ui, &state, None);
    let next = shown().unwrap();
    assert!(next != fields);
    assert_eq!(next.row_data(0).unwrap().value, "");
}

#[test]
fn tracing_preset_docks_trace_panes_like_the_sevm_tui() {
    let layout = Layout::preset(Preset::Tracing);
    layout.validate().unwrap();
    let zone = |kind| match layout.placement(&PaneId::new(kind, None)) {
        Some(Placement::Docked { zone }) => Some(*zone),
        _ => None,
    };
    assert_eq!(zone(PaneKind::TraceOps), Some(Zone::Left));
    assert_eq!(zone(PaneKind::TraceState), Some(Zone::Right));
    assert_eq!(zone(PaneKind::TraceConsole), Some(Zone::Bottom));
    assert_eq!(layout.active[&Zone::Left], PaneId::new(PaneKind::TraceOps, None).stable_key());
    let json = layout.to_json().unwrap();
    assert_eq!(Layout::from_json(&json).unwrap(), layout);
    assert_eq!(default_zone(PaneKind::TraceConsole), Zone::Bottom);
}

fn paused(state: &mut DesktopState) {
    let start = state.debug.begin_start().unwrap();
    let envelope = serde_json::json!({"id":"panes","generation":1,"revision":1,"sequence":1,"state":"paused","busy":false,"error":null,"result":null,
        "snapshot":{"status":{"stopped":true,"pc":1},"capabilities":{},"panes":{}}});
    state.debug.accept(&start, &envelope).unwrap();
}

#[test]
fn each_debugger_shows_only_its_own_panes() {
    let mut state = fixture();
    let center = |state: &DesktopState| zone_projection(state, Zone::Center);
    state.activity = 4;
    state.debugger_mode = 1;
    // The user had hidden Code, which left the last page's document in the middle.
    state.layout = Layout::preset(Preset::Debugging);
    state.layout.hide(&PaneId::new(PaneKind::DebugCode, None)).unwrap();
    show_test_panes(&mut state.layout);
    assert!(center(&state).rows.is_empty(), "before a run only the form shows");
    paused(&mut state);
    assert_eq!(center(&state).kind, kind_index(PaneKind::DebugCode));
    assert_eq!(center(&state).rows.len(), 1, "no document of another page");
    state.debugger_mode = 0;
    assert!(center(&state).rows.is_empty());
    assert!(!displayed(&state, &PaneId::new(PaneKind::Console, None)));
    state.activity = 0;
    assert_eq!(center(&state).kind, kind_index(PaneKind::Document));
}

#[test]
fn test_panes_are_added_once_and_stay_hidden_when_hidden() {
    let mut layout = Layout::preset(Preset::Contracts);
    show_test_panes(&mut layout);
    let variables = PaneId::new(PaneKind::DebugInspector, None);
    assert_eq!(layout.placement(&variables), Some(&Placement::Docked { zone: Zone::Right }));
    assert_eq!(layout.active.get(&Zone::Right), Some(&variables.stable_key()));
    assert_eq!(layout.placement(&PaneId::new(PaneKind::Console, None)), Some(&Placement::Docked { zone: Zone::Bottom }));
    layout.hide(&variables).unwrap();
    show_test_panes(&mut layout);
    assert!(matches!(layout.placement(&variables), Some(Placement::Hidden { .. })));
    layout.validate().unwrap();
}

#[test]
fn the_panels_menu_says_what_cannot_be_shown() {
    let mut state = fixture();
    state.activity = 0;
    let reason = |state: &DesktopState, id: &str| menu_rows(state).into_iter().find(|row| row.id == id).unwrap().reason.to_string();
    assert_eq!(reason(&state, "storage"), "");
    assert_eq!(reason(&state, "call_result"), "open a deployed contract");
    state.active_document = -1;
    assert_eq!(reason(&state, "storage"), "open a contract");
    state.activity = 4;
    assert_eq!(reason(&state, "document"), "not in the debugger");
    assert!(!menu_rows(&state).iter().any(|row| row.id == "debug_code"), "only while a test runs");
    state.sidebar_collapsed = true;
    assert!(!sidebar_shown(&state));
    state.sidebar_collapsed = false;
    assert!(sidebar_shown(&state));
}
