use super::*;
use slint::Model;

fn definition(name: &str) -> MacroDefinition {
    MacroDefinition {
        schema_version: MACRO_SCHEMA_VERSION,
        id: MacroId::new(),
        name: name.into(),
        description: String::new(),
        variables: BTreeMap::new(),
        snapshot_before_run: false,
        revert_on_failure: false,
        rollback_probes: Vec::new(),
        bundle: false,
        network: None,
        steps: Vec::new(),
        legacy_notes: Vec::new(),
    }
}

fn record(definition: MacroDefinition) -> Record {
    Record {
        draft: encode_definition(&definition).unwrap(),
        definition,
    }
}

fn snapshot(library: &mut Library) -> ValidationSnapshot {
    let (id, json, revision) = library.validate_draft().unwrap();
    let definition = macro_model::decode_macro(json.as_bytes()).unwrap();
    ValidationSnapshot {
        id,
        json,
        revision,
        result: definition.validate(),
        definition: Some(definition),
    }
}

#[test]
fn preflight_discloses_unsupported_automatic_controls_without_blocking_bundle() {
    let mut item = run_definition();
    assert!(automatic_control_warning(&item).is_none());
    item.bundle = true;
    assert!(automatic_control_warning(&item).is_none());
    item.snapshot_before_run = true;
    let warning = automatic_control_warning(&item).unwrap();
    assert!(warning.contains("unsupported"));
    assert!(warning.contains("explicit snapshot steps and bundle mode are separate"));
    item.snapshot_before_run = false;
    item.revert_on_failure = true;
    assert!(automatic_control_warning(&item).is_some());
}

#[test]
fn validation_is_exact_and_stale_responses_do_not_reauthorize() {
    let first = record(definition("First"));
    let second = record(definition("Second"));
    let first_id = first.definition.id.clone();
    let first_json = first.draft.clone();
    let mut library = Library::default();
    library.records = vec![first, second];
    library.selected = Some(first_id.clone());

    let old = snapshot(&mut library);
    library.edit(format!("{} ", first_json));
    assert!(library.validation_current().is_none());
    assert!(!library.install_validation(old));

    let old = snapshot(&mut library);
    library.select(1);
    library.select(0);
    assert_eq!(library.selected, Some(first_id));
    assert!(!library.install_validation(old));
    let current = snapshot(&mut library);
    assert!(library.install_validation(current));
    assert!(library.validation_current().is_some());
    library.edit(first_json);
    assert!(library.validation_current().is_none());
}

#[test]
fn versioned_library_round_trips_and_refuses_invalid_or_duplicate_ids() {
    let dir = tempfile::tempdir().unwrap();
    let definition = definition("Example");
    save_library(dir.path(), &[definition.clone()]).unwrap();
    assert_eq!(load_library(dir.path()).unwrap(), vec![definition.clone()]);
    let before = fs::read(dir.path().join(".chasm").join(LIBRARY_FILE)).unwrap();
    assert_eq!(
        save_library(dir.path(), &[definition.clone(), definition]),
        Err(StorageError::Invalid)
    );
    assert_eq!(
        fs::read(dir.path().join(".chasm").join(LIBRARY_FILE)).unwrap(),
        before
    );
    assert!(matches!(
        decode_library(br#"{"version":99,"macros":[]}"#),
        Err(StorageError::Invalid)
    ));
}

#[test]
fn legacy_migration_is_inert_and_never_changes_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".chasm");
    fs::create_dir(&folder).unwrap();
    let source = folder.join(LEGACY_FILE);
    let original = br#"[{"name":"old note","body":"ordinary historical text"}]"#;
    fs::write(&source, original).unwrap();
    let migrated = load_library(dir.path()).unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(migrated.len(), 1);
    assert!(migrated[0].steps.is_empty());
    assert_eq!(migrated[0].legacy_notes[0].body, "ordinary historical text");
    assert!(migrated[0].validate().is_err());
    assert_eq!(load_library(dir.path()).unwrap(), migrated);
}

#[test]
fn unsafe_legacy_or_corrupt_library_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".chasm");
    fs::create_dir(&folder).unwrap();
    let legacy = folder.join(LEGACY_FILE);
    let unsafe_bytes = br#"[{"name":"old note","body":"password: disposable fixture"}]"#;
    fs::write(&legacy, unsafe_bytes).unwrap();
    assert!(matches!(
        load_library(dir.path()),
        Err(StorageError::UnsafeLegacy)
    ));
    assert_eq!(fs::read(&legacy).unwrap(), unsafe_bytes);
    assert!(!folder.join(LIBRARY_FILE).exists());

    let damaged = br#"{"version":1,"macros":["#;
    fs::write(folder.join(LIBRARY_FILE), damaged).unwrap();
    assert!(matches!(
        load_library(dir.path()),
        Err(StorageError::Invalid)
    ));
    assert_eq!(fs::read(folder.join(LIBRARY_FILE)).unwrap(), damaged);
    assert_eq!(fs::read(&legacy).unwrap(), unsafe_bytes);
}

#[test]
fn failed_save_leaves_existing_destination_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".chasm");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(folder.join(LIBRARY_FILE)).unwrap();
    assert_eq!(
        save_library(dir.path(), &[definition("Example")]),
        Err(StorageError::Unavailable)
    );
    assert!(folder.join(LIBRARY_FILE).is_dir());
}

fn test_controller(root: &Path) -> Arc<Controller> {
    let mut state = DesktopState::new(root.to_path_buf(), 1.0);
    state.workspace_epoch = 11;
    state.network_epoch = 21;
    let state = Arc::new(Mutex::new(state));
    let runtime = tokio::runtime::Handle::current();
    Arc::new(Controller::new(state, runtime))
}

fn run_definition() -> MacroDefinition {
    let mut definition = definition("Ordered");
    definition.steps = vec![
        macro_model::MacroStep {
            id: macro_model::StepId("first".into()),
            enabled: true,
            kind: StepKind::Delay { millis: 1 },
        },
        macro_model::MacroStep {
            id: macro_model::StepId("disabled".into()),
            enabled: false,
            kind: StepKind::Delay { millis: 2 },
        },
        macro_model::MacroStep {
            id: macro_model::StepId("last".into()),
            enabled: true,
            kind: StepKind::Assert {
                left: "${var.check}".into(),
                comparator: macro_model::AssertComparator::True,
                right: None,
            },
        },
    ];
    definition
        .variables
        .insert("check".into(), serde_json::json!(true));
    definition
}

fn active_run(definition: MacroDefinition, token: ExecutionToken) -> ActiveRun {
    ActiveRun {
        id: RunId::new(),
        macro_id: definition.id.clone(),
        json: encode_definition(&definition).unwrap(),
        revision: 4,
        workspace_epoch: token.workspace_epoch,
        network_epoch: token.network_epoch,
        token,
        owned_node: super::super::owned_node::OwnedNode::from_child_handle(0, 0),
        definition,
        dry_run: false,
        cancel: CancellationToken::new(),
        started: Instant::now(),
    }
}

fn output_for(active: &ActiveRun) -> ExecutionOutput {
    let steps = active
        .definition
        .steps
        .iter()
        .filter(|step| step.enabled)
        .enumerate()
        .map(|(index, step)| {
            let kind = match &step.kind {
                StepKind::Delay { .. } => macro_runner::StepKind::Delay,
                StepKind::Assert { .. } => macro_runner::StepKind::Assert,
                _ => unreachable!(),
            };
            macro_runner::StepReport {
                id: macro_runner::StepId(index as u64 + 1),
                kind,
                status: StepStatus::Succeeded,
                failure: None,
                unknown: None,
                skipped: None,
                output: macro_runner::OutputSummary::default(),
            }
        })
        .collect();
    ExecutionOutput {
        report: RunReport {
            id: macro_runner::RunId(1),
            token: active.token.clone(),
            dry_run: active.dry_run,
            status: macro_runner::RunStatus::Completed,
            failure: None,
            steps,
            bundle: None,
        },
        step_ids: active
            .definition
            .steps
            .iter()
            .filter(|step| step.enabled)
            .map(|step| step.id.clone())
            .collect(),
    }
}

#[test]
fn runner_results_require_exact_order_and_context() {
    let token = ExecutionToken {
        workspace_epoch: 11,
        network_epoch: 21,
        rpc_token: 7,
    };
    let run = active_run(run_definition(), token);
    let mut output = output_for(&run);
    assert!(valid_output(&run, &output));
    output.step_ids.swap(0, 1);
    assert!(!valid_output(&run, &output));
    output.step_ids.swap(0, 1);
    output.report.token.network_epoch += 1;
    assert!(!valid_output(&run, &output));
    output.report.token.network_epoch -= 1;
    output.report.steps[1].status = StepStatus::Running;
    assert!(!valid_output(&run, &output));
}

#[test]
fn unsafe_adapter_output_does_not_enter_run_history() {
    let token = ExecutionToken {
        workspace_epoch: 11,
        network_epoch: 21,
        rpc_token: 7,
    };
    let run = active_run(run_definition(), token);
    let mut output = output_for(&run);
    output.report.steps[0].output.transaction_hash = Some("password: disposable fixture".into());
    assert!(!valid_output(&run, &output));
}

#[tokio::test]
async fn stale_completion_does_not_clear_the_active_run_or_publish_old_results() {
    let dir = tempfile::tempdir().unwrap();
    let controller = test_controller(dir.path());
    let token = ExecutionToken {
        workspace_epoch: 11,
        network_epoch: 21,
        rpc_token: 7,
    };
    let run = active_run(run_definition(), token);
    let id = run.id.clone();
    let output = output_for(&run);
    {
        let mut library = controller.library.lock().unwrap();
        library.records = vec![Record {
            definition: run.definition.clone(),
            draft: run.json.clone(),
        }];
        library.selected = Some(run.macro_id.clone());
        library.revision = run.revision;
        library.active_run = Some(run);
    }
    {
        let library = controller.library.lock().unwrap();
        let run = library.active_run.as_ref().unwrap();
        assert!(completion_is_current(&library, run, 11, 21, true));
        assert!(!completion_is_current(&library, run, 11, 22, true));
        assert!(!completion_is_current(&library, run, 11, 21, false));
    }
    finish_run(&controller, &RunId::new(), Err(ExecutionFailure::Failed));
    assert!(controller.library.lock().unwrap().active_run.is_some());
    controller.state.lock().unwrap().network_epoch += 1;
    finish_run(&controller, &id, Ok(output));
    let library = controller.library.lock().unwrap();
    assert!(library.active_run.is_none());
    assert!(library.runs.is_empty());
}

#[tokio::test]
async fn failed_save_keeps_the_committed_library_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let controller = test_controller(dir.path());
    let original = record(definition("Original"));
    let mut library = controller.library.lock().unwrap();
    library.records.push(original.clone());
    let folder = dir.path().join(".chasm");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(folder.join(LIBRARY_FILE)).unwrap();
    let candidate = vec![record(definition("Replacement"))];
    assert!(!commit_records(&controller, &mut library, candidate));
    assert_eq!(library.records[0].definition, original.definition);
}

#[test]
fn preflight_blocks_automatic_controls_before_either_run() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = MainWindow::new().unwrap();
    let mut item = run_definition();
    item.snapshot_before_run = true;
    let mut library = Library::default();
    library.selected = Some(item.id.clone());
    library.records.push(record(item));
    let validation = snapshot(&mut library);
    assert!(validation.result.is_ok());
    assert!(library.install_validation(validation));
    project(&ui, &library, true, true, true, false, &Default::default());
    let data = ui.global::<MacroData>();
    assert!(data.get_preflight_status().as_str().contains("unsupported"));
    assert!(!data.get_can_run());
    assert!(!data.get_can_dry_run());
}

#[test]
fn preflight_blocks_read_only_bundle_but_allows_normal_run() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = MainWindow::new().unwrap();
    for bundle in [false, true] {
        let mut item = run_definition();
        item.bundle = bundle;
        let mut library = Library::default();
        library.selected = Some(item.id.clone());
        library.records.push(record(item));
        let validation = snapshot(&mut library);
        assert!(validation.result.is_ok());
        assert!(library.install_validation(validation));
        project(&ui, &library, true, true, true, false, &Default::default());
        let data = ui.global::<MacroData>();
        assert_eq!(data.get_can_run(), !bundle);
        assert_eq!(data.get_can_dry_run(), !bundle);
        if bundle {
            assert!(data.get_preflight_status().as_str().contains("at least one enabled transaction send"));
        }
    }
}

#[test]
fn multiple_hosts_share_drafts_validation_and_legacy_new_action() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let state = Arc::new(Mutex::new(DesktopState::new(dir.path().to_path_buf(), 1.0)));
    let main = MainWindow::new().unwrap();
    let floating = MainWindow::new().unwrap();
    wire(&main, &state, runtime.handle().clone());
    let controller = controller_for(&state).unwrap();
    wire(&floating, &state, runtime.handle().clone());
    assert!(Arc::ptr_eq(&controller, &controller_for(&state).unwrap()));

    main.global::<MacroLogic>().invoke_new_macro();
    assert_eq!(main.global::<MacroData>().get_macros().row_count(), 1);
    assert_eq!(floating.global::<MacroData>().get_macros().row_count(), 1);
    assert_eq!(
        main.global::<MacroData>().get_selected_id(),
        floating.global::<MacroData>().get_selected_id()
    );
    floating.global::<MacroLogic>().invoke_validate();
    assert!(main.global::<MacroData>().get_validation_ready());
    assert!(floating.global::<MacroData>().get_validation_ready());
    assert!(!main.global::<MacroData>().get_can_run());
    assert!(!floating.global::<MacroData>().get_can_dry_run());

    let edited = format!("{} ", main.global::<MacroData>().get_definition_json());
    main.global::<MacroLogic>()
        .invoke_edited(edited.clone().into());
    assert!(!main.global::<MacroData>().get_validation_ready());
    assert!(!floating.global::<MacroData>().get_validation_ready());
    assert_eq!(
        floating
            .global::<MacroData>()
            .get_definition_json()
            .as_str(),
        edited
    );
    floating.global::<MacroLogic>().invoke_validate();
    assert!(main.global::<MacroData>().get_validation_ready());
    floating.global::<Logic>().invoke_new_macro();
    assert_eq!(main.global::<MacroData>().get_macros().row_count(), 2);
    assert_eq!(floating.global::<MacroData>().get_macros().row_count(), 2);
    assert!(!main.global::<MacroData>().get_validation_ready());

    let names = || main.global::<MacroData>().get_macros().iter().map(|row| row.name.to_string()).collect::<Vec<_>>();
    let selected = || main.global::<MacroData>().get_selected_id();
    assert_eq!(names(), ["Macro 1", "Macro 2"]);
    main.global::<MacroLogic>().invoke_select(0);
    let first = selected();
    main.global::<MacroLogic>().invoke_select(1);
    main.global::<MacroLogic>().invoke_delete_macro(first.clone());
    assert_eq!(names().len(), 2, "only the macro that is shown can be deleted");
    main.global::<MacroLogic>().invoke_select(0);
    floating.global::<MacroLogic>().invoke_delete_macro(first);
    assert_eq!(names(), ["Macro 2"]);
    assert_eq!(main.global::<MacroData>().get_selected(), 0, "the next macro is shown");
    assert_eq!(load_library(dir.path()).unwrap().len(), 1, "the file no longer has it");
    main.global::<MacroLogic>().invoke_new_macro();
    assert_eq!(names(), ["Macro 2", "Macro 3"], "a deleted number does not repeat a name");

    detach_host(&floating);
    floating.global::<MacroLogic>().invoke_new_macro();
    assert_eq!(main.global::<MacroData>().get_macros().row_count(), 2);
    for _ in 0..2 {
        main.global::<MacroLogic>().invoke_delete_macro(selected());
    }
    assert_eq!((names().len(), selected().as_str()), (0, ""));
    assert!(load_library(dir.path()).unwrap().is_empty());
    shutdown(&state);
}

fn raw(id: &str, kind: StepKind) -> macro_model::MacroStep {
    macro_model::MacroStep { id: macro_model::StepId(id.into()), enabled: true, kind }
}

#[test]
fn run_checks_first_and_opens_the_step_that_is_wrong() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let state = Arc::new(Mutex::new(DesktopState::new(dir.path().to_path_buf(), 1.0)));
    let ui = MainWindow::new().unwrap();
    wire(&ui, &state, runtime.handle().clone());
    let (data, logic) = (ui.global::<MacroData>(), ui.global::<MacroLogic>());
    logic.invoke_new_macro();
    logic.invoke_add_step("snapshot".into());
    logic.invoke_add_step("call".into());
    logic.invoke_select_step(0);
    logic.invoke_check_and_run(false);
    assert_eq!(data.get_selected_step(), 1, "the wrong step is opened");
    assert_eq!(data.get_problem_field(), "target");
    assert!(!data.get_form_error().is_empty());
    assert!(data.get_problem().starts_with("Nothing was run. Step 2, Contract address: "), "{}", data.get_problem());
    assert!(!data.get_run_busy() && data.get_results().row_count() == 0);
    // Another step does not show the message, and an edit removes it.
    logic.invoke_select_step(0);
    assert_eq!((data.get_form_error().as_str(), data.get_problem_field().as_str()), ("", ""));
    logic.invoke_set_field(1, "target".into(), "0x5fbdb2315678afecb367f032d93f642f64180aa3".into());
    assert_eq!(data.get_problem(), "");
    // Text that is not a macro opens the JSON editor instead.
    logic.invoke_edited("{".into());
    logic.invoke_check_and_run(true);
    assert!(data.get_json_mode());
    shutdown(&state);
}

#[test]
fn edits_are_saved_without_validating_and_incomplete_ones_are_kept_out() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let state = Arc::new(Mutex::new(DesktopState::new(dir.path().to_path_buf(), 1.0)));
    let ui = MainWindow::new().unwrap();
    wire(&ui, &state, runtime.handle().clone());
    let controller = controller_for(&state).unwrap();
    let logic = ui.global::<MacroLogic>();
    logic.invoke_new_macro();
    logic.invoke_add_step("snapshot".into());
    assert!(load_library(dir.path()).unwrap()[0].steps.is_empty(), "written after a pause, not on every key");
    assert!(save_edits(&controller));
    assert_eq!(load_library(dir.path()).unwrap()[0].steps.len(), 1);
    assert!(!save_edits(&controller), "nothing new to write");
    logic.invoke_edited("{".into());
    assert!(save_edits(&controller));
    assert!(controller.library.lock().unwrap().status.starts_with("Not saved yet"));
    assert_eq!(load_library(dir.path()).unwrap()[0].steps.len(), 1, "the last complete version stays");
    let id = ui.global::<MacroData>().get_selected_id();
    logic.invoke_edited(format!(r#"{{"schemaVersion":1,"id":"{id}","name":"Renamed","description":"","steps":[]}}"#).into());
    // Closing right after an edit does not lose it.
    shutdown(&state);
    assert_eq!(load_library(dir.path()).unwrap()[0].name, "Renamed");
}

#[test]
fn a_revert_nobody_checked_is_never_marked_good() {
    let mut step = macro_runner::StepReport {
        id: macro_runner::StepId(1),
        kind: macro_runner::StepKind::Revert,
        status: StepStatus::RevertAcknowledgedUnverified,
        failure: None,
        unknown: None,
        skipped: None,
        output: macro_runner::OutputSummary::default(),
    };
    assert_eq!(step_mark(step.status), ("Not verified", 0));
    assert!(step_outcome(&step).contains("Not verified"));
    step.kind = macro_runner::StepKind::RawSend;
    step.status = StepStatus::Skipped;
    step.skipped = Some(macro_runner::SkipReason::DryRunMutation);
    assert!(step_outcome(&step).contains("nothing was sent"));
    step.status = StepStatus::Unknown;
    assert_eq!(step_mark(step.status).1, 2);
    assert!(step_outcome(&step).contains("may still have changed the chain"));
    step.status = StepStatus::Succeeded;
    assert_eq!(step_mark(step.status), ("Done", 1));
}

/// A finished macro for the view captures.
pub(crate) fn show_finished_macro(state: &State, bank: &str) {
    let controller = controller_for(state).unwrap();
    let call = |data: &str| (bank.to_string(), data.to_string(), Signer::AnvilAccount0, "0".to_string(), "300000".to_string());
    let mut item = definition("Deposit check");
    item.steps = vec![
        raw("before", StepKind::Snapshot { probes: Vec::new() }),
        { let (target, data, signer, value, gas_limit) = call("0xa9059cbb"); raw("transfer", StepKind::RawSend { target, data, signer, value, gas_limit }) },
        { let (target, data, signer, value, gas_limit) = call("0x70a08231"); raw("balance", StepKind::RawCall { target, data, signer, value, gas_limit }) },
        raw("check", StepKind::Assert { left: "${step.balance.returnData}".into(), comparator: macro_model::AssertComparator::Nonzero, right: None }),
        raw("restore", StepKind::Revert { snapshot: "${step.before.snapshotId}".into() }),
    ];
    let kinds = [macro_runner::StepKind::Snapshot, macro_runner::StepKind::RawSend, macro_runner::StepKind::RawCall, macro_runner::StepKind::Assert, macro_runner::StepKind::Revert];
    let steps = kinds
        .into_iter()
        .enumerate()
        .map(|(index, kind)| macro_runner::StepReport {
            id: macro_runner::StepId(index as u64 + 1),
            kind,
            status: if kind == macro_runner::StepKind::Revert { StepStatus::RevertAcknowledgedUnverified } else { StepStatus::Succeeded },
            failure: None,
            unknown: None,
            skipped: None,
            output: macro_runner::OutputSummary::default(),
        })
        .collect();
    let report = RunReport {
        id: macro_runner::RunId(1),
        token: ExecutionToken { workspace_epoch: 0, network_epoch: 0, rpc_token: 0 },
        dry_run: false,
        status: macro_runner::RunStatus::RevertAcknowledgedUnverified,
        failure: None,
        steps,
        bundle: None,
    };
    let mut library = controller.library.lock().unwrap();
    let step_ids = item.steps.iter().map(|step| step.id.clone()).collect();
    let saved = record(item);
    let run = StoredRun { id: RunId::new(), macro_id: saved.definition.id.clone(), json: saved.draft.clone(), report, step_ids, elapsed_ms: 12, evidence_saved: false };
    library.selected = Some(run.macro_id.clone());
    library.selected_run = Some(run.id.clone());
    library.records = vec![saved, record(definition("Withdraw twice"))];
    library.runs.push_front(run);
}
