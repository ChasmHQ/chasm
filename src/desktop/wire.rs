//! Connects the main window's callbacks to the application state.
use super::*;

macro_rules! on_int {
    ($ui:expr, $state:expr, $method:ident, $apply:expr) => {{
        let weak = $ui.as_weak();
        let held = $state.clone();
        $ui.global::<Logic>().$method(move |value| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() { return; }
            $apply(&mut state, value);
            drop(state);
            if matches!(stringify!($method), "on_open_activity" | "on_select_contract" | "on_select_deployment" | "on_select_document" | "on_close_document") { panels::focus_current(); }
            paint(&weak, &held);
        });
    }};
}

macro_rules! on_length {
    ($ui:expr, $state:expr, $method:ident, $apply:expr) => {{
        let weak = $ui.as_weak();
        let held = $state.clone();
        $ui.global::<Logic>().$method(move |value| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() { return; }
            $apply(&mut state, value);
            drop(state);
            if matches!(stringify!($method), "on_open_activity" | "on_select_contract" | "on_select_deployment" | "on_select_document" | "on_close_document") { panels::focus_current(); }
            paint(&weak, &held);
        });
    }};
}

macro_rules! on_void {
    ($ui:expr, $state:expr, $method:ident, $apply:expr) => {{
        let weak = $ui.as_weak();
        let held = $state.clone();
        $ui.global::<Logic>().$method(move || {
            let mut state = held.lock().unwrap();
            if state.transition_pending() && !matches!(stringify!($method), "on_cancel_delete_keystore" | "on_cancel_open_folder" | "on_close_menu" | "on_dismiss_notice") { return; }
            $apply(&mut state);
            drop(state);
            if matches!(stringify!($method), "on_open_wallet" | "on_open_deploy" | "on_new_macro" | "on_open_foundry_build" | "on_open_toolchain") { panels::focus_current(); }
            paint(&weak, &held);
        });
    }};
}

pub(super) fn wire(ui: &MainWindow, state: &Arc<Mutex<DesktopState>>, runtime: tokio::runtime::Handle) {
    native_live_wallet::wire(ui, state, runtime.clone());
    on_int!(ui, state, on_open_activity, |state: &mut DesktopState, value| state.open_activity(value));
    {
        let held = state.clone();
        ui.global::<Logic>().on_request_input_edited(move || {
            let mut state = held.lock().unwrap();
            if state.transition_pending() { return; }
            state.view_revision = state.view_revision.wrapping_add(1);
        });
    }
    on_int!(ui, state, on_select_contract, |state: &mut DesktopState, value| state.select_contract(value));
    on_int!(ui, state, on_select_deployment, |state: &mut DesktopState, value| state.select_deployment(value));
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let weak_toggle = ui.as_weak();
        let held_toggle = state.clone();
        ui.global::<Logic>().on_toggle_instance(move |deployment| {
            {
                let mut state = held_toggle.lock().unwrap();
                let Some(address) = state.deployments.get(deployment as usize).map(|item| item.address.to_lowercase()) else { return };
                let crowded = state.deployments.len() > 3;
                let active = state.current_contract_view().and_then(|view| view.target.as_ref()).is_some_and(|target| target.address.to_lowercase() == address);
                let open = !state.collapsed_instances.contains(&address) && (!crowded || active || state.expanded_instances.contains(&address));
                if open {
                    state.collapsed_instances.insert(address.clone());
                    state.expanded_instances.remove(&address);
                } else {
                    state.collapsed_instances.remove(&address);
                    state.expanded_instances.insert(address);
                }
            }
            paint(&weak_toggle, &held_toggle);
        });
        ui.global::<Logic>().on_open_instance_function(move |deployment, function| {
            {
                let mut state = held.lock().unwrap();
                if state.transition_pending() || state.send_busy { return; }
                state.select_deployment(deployment);
                if function >= 0 {
                    if let Some(owner) = state.current_document_id() {
                        state.select_document_function(&owner, function);
                    }
                }
            }
            panels::focus_current();
            paint(&weak, &held);
        });
    }
    on_int!(ui, state, on_select_function, |state: &mut DesktopState, value| state.select_function(value));
    on_int!(ui, state, on_select_keystore, |state: &mut DesktopState, value| state.select_keystore(value));
    on_int!(ui, state, on_select_document, |state: &mut DesktopState, value| state.select_document(value));
    on_int!(ui, state, on_close_document, |state: &mut DesktopState, value| state.close_document(value));
    on_int!(ui, state, on_set_converter_tool, |state: &mut DesktopState, value| state.set_converter_tool(value));
    on_int!(ui, state, on_set_converter_mode, |state: &mut DesktopState, value| state.set_converter_mode(value));
    on_void!(ui, state, on_open_foundry_build, |state: &mut DesktopState| state.open_foundry_build());
    on_void!(ui, state, on_open_toolchain, |state: &mut DesktopState| state.open_toolchain());
    on_void!(ui, state, on_clear_logs, |state: &mut DesktopState| state.clear_logs());
    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_filter_logs(move |query| {
            held.lock().unwrap().log_filter = query.to_string();
            paint(&weak, &held);
        });
    }
    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_select_job(move |id| {
            let mut state = held.lock().unwrap();
            state.selected_job = id.parse::<u64>().ok().map(jobs::JobId).filter(|id| state.jobs.iter().any(|job| job.id == *id));
            drop(state);
            paint(&weak, &held);
        });
    }
    on_int!(ui, state, on_dock_tab_clicked, |state: &mut DesktopState, value: i32| state.dock_tab = value.clamp(0, 1));
    on_int!(ui, state, on_toggle_menu, |state: &mut DesktopState, value| {
        state.menu_open = if state.menu_open == value { -1 } else { value };
    });
    on_void!(ui, state, on_close_menu, |state: &mut DesktopState| state.menu_open = -1);
    on_void!(ui, state, on_toggle_logs, |state: &mut DesktopState| state.show_logs = !state.show_logs);
    on_void!(ui, state, on_open_wallet, |state: &mut DesktopState| state.open_wallet_doc());
    on_void!(ui, state, on_open_deploy, |state: &mut DesktopState| { state.open_inline_deploy(); });
    on_int!(ui, state, on_use_anvil_key, |state: &mut DesktopState, index| state.use_anvil_key(index));
    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_impersonate(move |address| {
            held.lock().unwrap().impersonate(address.as_str());
            paint(&weak, &held);
        });
    }
    on_int!(ui, state, on_remove_deployment, |state: &mut DesktopState, index| { state.remove_deployment(index); state.deployment_menu = -1; });
    on_int!(ui, state, on_open_deployment_menu, |state: &mut DesktopState, index| state.deployment_menu = index);
    on_length!(ui, state, on_sidebar_drag_started, |state: &mut DesktopState, pointer_x| state.start_sidebar_drag(pointer_x));
    on_length!(ui, state, on_sidebar_resized, |state: &mut DesktopState, pointer_x| state.drag_sidebar(pointer_x));
    on_void!(ui, state, on_sidebar_drag_finished, |state: &mut DesktopState| {
        if !state.workspace_ready { return; }
        state.sidebar_drag = None;
        if let Err(error) = save_sidebar(&state.workspace, state.sidebar_width, state.sidebar_collapsed) { state.notice = error; }
    });
    on_int!(ui, state, on_adjust_sidebar, |state: &mut DesktopState, direction: i32| {
        if !state.workspace_ready { return; }
        state.set_sidebar_width(state.sidebar_width + direction.clamp(-1, 1) as f32 * 20.0);
        state.sidebar_collapsed = false;
        if let Err(error) = save_sidebar(&state.workspace, state.sidebar_width, false) { state.notice = error; }
    });
    on_void!(ui, state, on_reset_sidebar, |state: &mut DesktopState| {
        if !state.workspace_ready { return; }
        state.sidebar_width = 250.0;
        state.sidebar_collapsed = false;
        if let Err(error) = save_sidebar(&state.workspace, 250.0, false) { state.notice = error; }
    });
    on_void!(ui, state, on_toggle_sidebar, |state: &mut DesktopState| {
        if !state.workspace_ready { return; }
        state.sidebar_collapsed = !state.sidebar_collapsed;
        if let Err(error) = save_sidebar(&state.workspace, state.sidebar_width, state.sidebar_collapsed) { state.notice = error; }
    });
    on_void!(ui, state, on_refresh_wallet, |state: &mut DesktopState| {
        if state.can_start_wallet_operation() { state.refresh_keystores(); }
    });
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let runtime_create = runtime.clone();
        ui.global::<Logic>().on_create_keystore(move || {
            let generation = match held.lock().unwrap().begin_wallet_operation() {
                Some(generation) => generation,
                None => return,
            };
            let Some(ui) = weak.upgrade() else {
                held.lock().unwrap().wallet_busy = false;
                return;
            };
            let data = ui.global::<AppData>();
            let name = data.get_keystore_name().to_string();
            let password = data.get_keystore_password().to_string();
            let confirm = data.get_keystore_confirm().to_string();
            let imported = data.get_keystore_import().to_string();
            held.lock().unwrap().status_left = "Creating keystore…".into();
            paint(&weak, &held);
            let held_task = held.clone();
            let weak_task = weak.clone();
            runtime_create.spawn(async move {
                let result = tokio::task::spawn_blocking(move || create_keystore(&name, &password, &confirm, &imported)).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let mut state = held_task.lock().unwrap();
                    if !state.accepts_wallet_result(generation) { return; }
                    state.wallet_busy = false;
                    match result {
                        Ok(Ok(name)) => {
                            state.refresh_keystores();
                            state.selected_keystore = name.clone();
                            state.notice.clear();
                            state.status_left = format!("Created keystore {name}");
                            state.push_log(format!("Created keystore {name}"));
                            if let Some(ui) = weak_task.upgrade() {
                                ui.global::<AppData>().set_keystore_password("".into());
                                ui.global::<AppData>().set_keystore_confirm("".into());
                                ui.global::<AppData>().set_keystore_import("".into());
                            }
                        }
                        Ok(Err(error)) => {
                            state.status_left = "Keystore not created".into();
                            state.notice = error;
                        }
                        Err(_) => {
                            state.status_left = "Keystore not created".into();
                            state.notice = "Keystore creation failed.".into();
                        }
                    }
                    drop(state);
                    paint(&weak_task, &held_task);
                });
            });
        });
    }
    on_void!(ui, state, on_about, |state: &mut DesktopState| {
        state.notice = "Chasm desktop 0.1.0. Rust binary, local only. Offline debugger: local Chasm worker.".into();
    });
    on_void!(ui, state, on_dismiss_notice, |state: &mut DesktopState| state.notice.clear());
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let rt = runtime.clone();
        ui.global::<Logic>().on_notice_action(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let logic = ui.global::<Logic>();
            let app = ui.global::<AppData>();
            match action.as_str() {
                "toolchain" => logic.invoke_open_toolchain(),
                "recompile" => logic.invoke_recompile(),
                "timeline" => {
                    app.set_explorer_tab(3);
                    logic.invoke_open_activity(1);
                }
                "dev_account" => logic.invoke_use_anvil_key(0),
                "debugger" => logic.invoke_open_activity(4),
                "contracts" => logic.invoke_open_activity(0),
                "refresh" => logic.invoke_fetch_block(),
                "retry_chain" => {
                    let weak = weak.clone();
                    let held = held.clone();
                    rt.spawn(async move {
                        let url = held.lock().unwrap().network.fork_url.clone();
                        let result = if url.is_empty() { None } else { Some(network::fetch_source_chain_id(&url).await) };
                        let _ = slint::invoke_from_event_loop(move || {
                            let mut state = held.lock().unwrap();
                            match result {
                                Some(Ok(id)) => {
                                    state.fork_chain_id = Some(id);
                                    if let Some(identity) = state.network_identity.as_mut() {
                                        identity.source_chain_id = Some(id);
                                    }
                                    // The chain's imports load now that it is known.
                                    let contracts = state.contracts.clone();
                                    state.replace_compiled_contracts(contracts);
                                    state.notice = if state.profile_state_held {
                                        format!("Source chain is {}. This network's saved state was held back at boot; reopen the project to restore it.", toolchain::chain_name(id))
                                    } else {
                                        String::new()
                                    };
                                }
                                Some(Err(error)) => {
                                    state.notice = format!("Source chain unknown: {error}. Import, verified source and the chain name wait until it is fetched again.");
                                }
                                None => {}
                            }
                            drop(state);
                            paint(&weak, &held);
                        });
                    });
                    return;
                }
                "jobs" => ui.global::<PanelLogic>().invoke_dock("jobs".into(), -1),
                "reopen" => {
                    let path = held.lock().unwrap().workspace.clone();
                    request_exit(&weak, &held, &rt, ExitIntent::Open(path));
                    return;
                }
                _ => return,
            }
            held.lock().unwrap().notice.clear();
            paint(&weak, &held);
        });
    }

    {
        let weak = ui.as_weak();
        let held = state.clone();
        let rt = runtime.clone();
        ui.global::<Logic>().on_quit(move || request_exit(&weak, &held, &rt, ExitIntent::Close));
        let weak = ui.as_weak();
        let held = state.clone();
        let rt = runtime.clone();
        ui.window().on_close_requested(move || {
            request_exit(&weak, &held, &rt, ExitIntent::Close);
            slint::CloseRequestResponse::KeepWindowShown
        });
    }
    wire_file_actions(ui, state, runtime.clone());
    wire_keystore_actions(ui, state, runtime.clone());
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let runtime_save = runtime.clone();
        ui.global::<Logic>().on_save_output(move |text| {
            if text.is_empty() { return; }
            {
                let mut state = held.lock().unwrap();
                if state.transition_pending() || state.folder_picker_busy { return; }
                state.folder_picker_busy = true;
            }
            let weak = weak.clone();
            let held = held.clone();
            runtime_save.spawn(async move {
                let result = tokio::task::spawn_blocking(move || platform::save_text_file(text.as_str())).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let mut state = held.lock().unwrap();
                    state.folder_picker_busy = false;
                    if !state.active { return; }
                    match result {
                        Ok(Ok(Some(path))) => state.status_left = format!("Saved output to {}", path.display()),
                        Ok(Ok(None)) => {},
                        Ok(Err(error)) => state.notice = error,
                        Err(_) => state.notice = "Could not save output.".into(),
                    }
                    drop(state);
                    paint(&weak, &held);
                });
            });
        });
    }

    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<Logic>().on_select_zoom(move |index| {
        let (workspace, zoom) = {
            let mut state = held.lock().unwrap();
            if !state.workspace_ready || state.transition_pending() { return; }
            if !state.set_zoom_level(index) {
                return;
            }
            state.menu_open = -1;
            state.view_revision = state.view_revision.wrapping_add(1);
            (state.workspace.clone(), state.zoom)
        };
        // Updating only the presentation properties leaves models, focus and VM state intact.
        if let Some(ui) = weak.upgrade() {
            ui.global::<Theme>().set_zoom(zoom);
            ui.global::<AppData>().set_zoom_percent((zoom * 100.0).round() as i32);
            ui.global::<AppData>().set_menu_open(-1);
        }
        if let Err(error) = save_zoom(&workspace, zoom) {
            held.lock().unwrap().notice = error.clone();
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppData>().set_notice(error.into());
            }
        }
    });

    {
        let held = state.clone();
        ui.global::<Logic>().on_address_edited(move |address| {
            let mut state = held.lock().unwrap();
            state.set_contract_address(address.to_string());
        });
    }

    // New contract from a template, then recompile so it shows in the sidebar.
    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_new_from_template(move |kind, name| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || !state.workspace_ready { return; }
            match templates::create(&state.workspace, kind.as_str(), name.as_str()) {
                Ok(path) => {
                    let shown = path.strip_prefix(&state.workspace).unwrap_or(&path).display().to_string();
                    let openzeppelin = toolchain::used_version(&state.workspace, "openzeppelin-contracts").is_some()
                        || state.workspace.join("lib/openzeppelin-contracts").is_dir()
                        || state.workspace.join("node_modules/@openzeppelin/contracts").is_dir();
                    state.notice = if openzeppelin {
                        String::new()
                    } else {
                        format!("Created {shown}. It imports OpenZeppelin, which is not mapped in this project: missing libraries. Install and Use it in Compiler and libraries.")
                    };
                    state.status_left = format!("Created {shown}. Recompiling…");
                    drop(state);
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<AppData>().set_template_name("".into());
                        ui.global::<Logic>().invoke_recompile();
                    }
                }
                Err(error) => {
                    state.notice = error;
                    drop(state);
                    paint(&weak, &held);
                }
            }
        });
    }

    // Recompile
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_compile = runtime.clone();
    ui.global::<Logic>().on_recompile(move || {
        let token = {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || !state.workspace_ready { return; }
            state.build_state = session::BuildState::Compiling;
            state.compile_label = "Compiling…".into();
            state.begin_request(Operation::Compile, "compile workspace", false)
        };
        paint(&weak, &held);
        let held = held.clone();
        let weak = weak.clone();
        runtime_compile.spawn(async move {
            let root = held.lock().unwrap().workspace.clone();
            let config_warning: Option<String> = None;
            let compiled = tokio::task::spawn_blocking(move || compile_workspace_report(&root)).await;
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held.lock().unwrap();
                let compiled = compiled.unwrap_or_else(|_| Err("Compile task failed.".into()));
                let summary = compiled.as_ref().map(|report| format!("Compiled {} contracts, {} invalid artifacts skipped.", report.contracts.len(), report.skipped)).map_err(Clone::clone);
                state.finish_request(&token, &summary, None);
                if state.accepts_request(&token) {
                    match compiled {
                        Ok(report) => {
                            let warning = report.warning();
                            state.compile_label = format!("{} contract{}", report.contracts.len(), if report.contracts.len() == 1 { "" } else { "s" });
                            state.notice.clear();
                            state.accept_compile_report(report);
                            for warning in [config_warning, warning].into_iter().flatten() {
                                if !state.notice.is_empty() { state.notice.push('\n'); }
                                state.notice.push_str(&warning);
                            }
                            state.push_log("Recompile finished.".into());
                        }
                        Err(error) => {
                            state.build_state = session::BuildState::Failed;
                            state.compile_label = "Compile failed".into();
                            // An unmapped library import is the usual cause; name the fix.
                            let missing: Vec<&str> = toolchain::missing_imports(&state.workspace).iter().map(|library| library.title).collect();
                            state.notice = if missing.is_empty() {
                                error.clone()
                            } else {
                                format!("Missing libraries: {}. Open Workspace > Compiler and libraries to install and use them.
{error}", missing.join(", "))
                            };
                            state.push_log(error);
                        }
                    }
                }
                drop(state);
                paint(&weak, &held);
            });
        });
    });

    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_constructor_edited(move |index, value| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.deploy_busy { return; }
            if state.edit_constructor_argument(index, value.to_string()) {
                state.view_revision = state.view_revision.wrapping_add(1);
                if let Some(ui) = weak.upgrade() {
                    render_deployment_form(&ui, &state);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_reset_constructor(move || {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.deploy_busy { return; }
            if state.reset_constructor_draft() {
                state.view_revision = state.view_revision.wrapping_add(1);
                if let Some(ui) = weak.upgrade() {
                    render_deployment_form(&ui, &state);
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let held = state.clone();
        ui.global::<Logic>().on_deployment_value_edited(move |value| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.deploy_busy { return; }
            state.edit_deployment_value(value.to_string());
            state.view_revision = state.view_revision.wrapping_add(1);
            if let Some(ui) = weak.upgrade() {
                render_deployment_form(&ui, &state);
            }
        });
    }

    // Validate and encode all constructor fields before starting a deployment job.
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_deploy = runtime.clone();
    ui.global::<Logic>().on_deploy_contract(move || {
        let prepared = {
            let mut state = held.lock().unwrap();
            match prepare_deployment(&state) {
                Ok(prepared) => {
                    match state.owned_node.clone().filter(|node| node.valid()) {
                        Some(owned) => {
                            let Some(lease) = state.mutation_gate.try_acquire() else {
                                let error = "Another local chain mutation is in progress. Wait for it to finish before deploying.".to_string();
                                state.notice = error.clone();
                                return;
                            };
                            state.deploy_busy = true;
                            let token = state.begin_request(Operation::Deploy, "deploy contract", false);
                            state.notice.clear();
                            state.status_left = format!("Deploying {}…", prepared.name);
                            Ok((prepared, token, owned, state.current_document_id(), lease))
                        }
                        None => {
                            let error = "The owned local Anvil node is unavailable; deployment signing is disabled.".to_string();
                            state.notice = error.clone();
                            Err(error)
                        }
                    }
                }
                Err(error) => {
                    state.notice = error.clone();
                    Err(error)
                }
            }
        };
        paint(&weak, &held);
        let Ok((prepared, token, owned, deployment_document, lease)) = prepared else { return };
        let held_task = held.clone();
        let weak_task = weak.clone();
        runtime_deploy.spawn(async move {
            let _lease = lease;
            let name = prepared.name;
            let origin = prepared.origin;
            let artifact_id = prepared.artifact_id;
            let point = chain_tools::snapshot(&prepared.rpc).await.ok();
            // The same creation as a call, for Debug this call when the estimate reverts.
            let creation_call = serde_json::json!({
                "from": prepared.from,
                "data": format!("0x{}", ethers::utils::hex::encode(&prepared.creation)),
                "value": format!("{:#x}", prepared.value.parse::<u128>().unwrap_or(0)),
                "gas": "0x1c9c380",
            });
            let rpc = prepared.rpc.clone();
            let result = contract_service::deploy(prepared.rpc, prepared.key, prepared.creation, prepared.value, prepared.chain_id, owned).await;
            let head = chain_tools::block_number(&rpc).await.ok();
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held_task.lock().unwrap();
                let summary = result.as_ref().map(|result| result.simple.clone()).map_err(Clone::clone);
                let transaction_hash = result.as_ref().ok().and_then(|result| result.context.request["transactionHash"].as_str()).map(str::to_string);
                state.finish_request(&token, &summary, transaction_hash.clone());
                if !state.active || state.workspace_epoch != token.workspace_epoch || state.network_epoch != token.network_epoch || state.rpc != token.rpc { return; }
                if let Some((id, block)) = point {
                    let keys = state.current_deployment_keys();
                    state.push_timeline(id, block, format!("before deploy {name}"), keys);
                }
                if let Some(block) = head { state.block_number = block; }
                state.deploy_busy = false;
                if let Some(hash) = transaction_hash { state.last_tx = hash; }
                match result {
                    Ok(result) => {
                        let output = result.simple;
                        let address = result.raw["result"]["contractAddress"].as_str().map(str::to_string);
                        let confirmed = result.context.request["submissionState"] == "confirmed" && result.raw["result"]["status"] == "0x1";
                        if confirmed {
                            if let Some(address) = address {
                                match state.complete_deployment(&origin, &name, &address, &token, &artifact_id) {
                                    Ok(Some(instance)) => {
                                        state.notice.clear();
                                        state.status_left = format!("Deployed {name}");
                                        // Land on the new instance so its functions are one click away.
                                        if let Some(index) = state.documents.iter().position(|doc| doc.id == instance) {
                                            state.select_document(index as i32);
                                        }
                                    }
                                    Ok(None) => state.status_left = format!("Deployed {name}; no tab was bound"),
                                    Err(error) => state.notice = error,
                                }
                            } else { state.notice = "The confirmed receipt has no valid contract address. Check the transaction before retrying.".into(); }
                        } else {
                            if let Some(job) = state.jobs.iter_mut().find(|job| job.id == token.id) { job.status = if result.context.request["submissionState"] == "unknown" { "unknown" } else { "failed" }.into(); }
                            state.notice = output.clone();
                            state.status_left = format!("Deployment of {name} needs attention");
                        }
                        state.deploy_output = output.clone();
                        if let Some(doc) = state.documents.iter_mut().find(|doc| Some(&doc.id) == deployment_document.as_ref()) {
                            match doc.kind {
                                1 => doc.body = output,
                                // A tab that deployed inline and is still unbound shows why.
                                0 if doc.contract_view.target.is_none() => doc.contract_view.call_status = output,
                                _ => {}
                            }
                        }
                    }
                    Err(error) => {
                        state.deploy_output = error.clone();
                        // A deploy that reverts in its estimate is traced as a creation call.
                        if error.starts_with(contract_service::REVERTED_BEFORE_SENDING) {
                            if let Some(doc) = state.documents.iter_mut().find(|doc| Some(&doc.id) == deployment_document.as_ref() && doc.kind == 0) {
                                doc.contract_view.reverted_call = Some(creation_call.clone());
                                doc.contract_view.call_status = error.clone();
                            }
                        }
                        state.notice = error;
                        state.status_left = format!("Deployment of {name} failed");
                    }
                }
                drop(state);
                panels::focus_current();
                paint(&weak_task, &held_task);
            });
        });
    });

    // Wallet unlock
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_unlock = runtime.clone();
    ui.global::<Logic>().on_unlock_wallet(move || {
        let ui_handle = weak.upgrade();
        let (name, password) = {
            let state = held.lock().unwrap();
            let password = ui_handle.as_ref().map(|ui| ui.global::<AppData>().get_wallet_password().to_string()).unwrap_or_default();
            (state.selected_keystore.clone(), password)
        };
        if name.is_empty() {
            held.lock().unwrap().notice = "Select a keystore first.".into();
            paint(&weak, &held);
            return;
        }
        let generation = match held.lock().unwrap().begin_wallet_operation() {
            Some(generation) => generation,
            None => return,
        };
        let source_name = name.clone();
        if let Some(ui) = ui_handle { ui.global::<AppData>().set_wallet_password("".into()); }
        held.lock().unwrap().status_left = format!("Unlocking {name}…");
        paint(&weak, &held);
        let held_task = held.clone();
        let weak_task = weak.clone();
        runtime_unlock.spawn(async move {
            let result = tokio::task::spawn_blocking(move || cast_unlock(&name, &password)).await;
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held_task.lock().unwrap();
                if !state.accepts_wallet_result(generation) { return; }
                state.wallet_busy = false;
                match result {
                    Ok(Ok((key, address))) => {
                        state.wallet_source = Some(source_name);
                        state.wallet_key = Some(key);
                        state.wallet_address = address.clone();
                        state.note_live_wallet_keystore_unlock();
                        state.notice.clear();
                        state.push_log(format!("Unlocked {address}"));
                        state.status_left = format!("Unlocked {address}");
                    }
                    Ok(Err(error)) => {
                        state.notice = error;
                        state.status_left = "Could not unlock keystore.".into();
                    }
                    Err(_) => state.notice = "Unlock task failed.".into(),
                }
                drop(state);
                paint(&weak_task, &held_task);
            });
        });
    });

    // Explorer
    let held = state.clone();
    let weak = ui.as_weak();
    ui.global::<Logic>().on_explorer_edited(move |input| {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || input.len() > 4096 { return; }
        if state.explorer_input != input.as_str() {
            state.explorer_input = input.to_string();
            state.explorer_result.clear();
        }
        drop(state);
        paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_search = runtime.clone();
    ui.global::<Logic>().on_explorer_search(move |query| {
        search_chain(weak.clone(), held.clone(), runtime_search.clone(), query.to_string());
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_import = runtime.clone();
    ui.global::<Logic>().on_import_contract(move |address| {
        native_contract::import(weak.clone(), held.clone(), runtime_import.clone(), address.trim().to_string());
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_open = runtime.clone();
    ui.global::<Logic>().on_explorer_open(move |query| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<AppData>().set_explorer_input(query.clone());
        }
        search_chain(weak.clone(), held.clone(), runtime_open.clone(), query.to_string());
    });

    // Block number
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_block = runtime.clone();
    ui.global::<Logic>().on_fetch_block(move || {
        let (rpc, token, chain_id) = {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || !state.workspace_ready { return; }
            let token = state.begin_request(Operation::Chain, "refresh chain", false);
            (state.rpc.clone(), token, state.fork_chain_id)
        };
        paint(&weak, &held);
        let state = held.clone();
        let weak = weak.clone();
        runtime_block.spawn(async move {
            let result = latest_chain(&rpc, 100, chain_id).await;
            let _ = slint::invoke_from_event_loop(move || {
                let mut borrowed = state.lock().unwrap();
                let summary = result.as_ref().map(|(number, _, _)| format!("Block {number}")).map_err(Clone::clone);
                borrowed.finish_request(&token, &summary, None);
                if !borrowed.accepts_request(&token) {
                    drop(borrowed);
                    paint(&weak, &state);
                    return;
                }
                match result {
                    Ok((number, blocks, transactions)) => {
                        borrowed.block_number = number;
                        borrowed.recent_blocks = blocks;
                        borrowed.recent_transactions = transactions;
                        borrowed.status_left = format!("Block {number}");
                        borrowed.notice.clear();
                    }
                    Err(error) => borrowed.notice = error,
                }
                drop(borrowed);
                paint(&weak, &state);
            });
        });
    });

    ui.global::<Logic>().on_warp(rpc_closure(ui, state, &runtime, RpcAction::Warp));
    ui.global::<Logic>().on_roll(rpc_closure(ui, state, &runtime, RpcAction::Roll));
    ui.global::<Logic>().on_snapshot(rpc_closure(ui, state, &runtime, RpcAction::Snapshot));
    ui.global::<Logic>().on_revert(rpc_closure(ui, state, &runtime, RpcAction::Revert));

    // Converter text
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<Logic>().on_converter_edited(move |text| {
        held.lock().unwrap().convert(&text);
        paint(&weak, &held);
    });

    native_macro::wire(ui, state, runtime.clone());
    native_macro::set_platform(state, Some(Arc::new(macro_platform::NativeMacroPlatform)));
    let foundry = native_foundry_ui::wire(ui, state, runtime.clone());
    native_macro::ensure_executor(state, || {
        Arc::new(macro_executor::TrustedMacroExecutor::new(state.clone(), foundry))
    });
    native_debugger::wire(ui, state, runtime.clone());
    native_trace::wire(ui, state, runtime.clone());
    native_history::wire(ui, state, runtime.clone());
    native_chain::wire(ui, state, runtime.clone());
    native_toolchain::wire(ui, state, runtime.clone());
    native_palette::wire(ui, state, runtime.clone());
    native_contract::wire(ui, state, runtime);
}

#[derive(Clone, Copy)]
enum RpcAction {
    Warp,
    Roll,
    Snapshot,
    Revert,
}

fn rpc_closure(
    ui: &MainWindow,
    state: &Arc<Mutex<DesktopState>>,
    runtime: &tokio::runtime::Handle,
    action: RpcAction,
) -> impl Fn() + 'static {
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime = runtime.clone();
    move || {
        let (rpc, snapshot_id, lease) = {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.rpc_busy || !state.workspace_ready { return; }
            let Some(lease) = state.mutation_gate.try_acquire() else {
                state.notice = "Another local chain mutation is in progress. Wait for it to finish before changing chain state.".into();
                drop(state);
                paint(&weak, &held);
                return;
            };
            if matches!(action, RpcAction::Revert) && state.snapshot_id.is_empty() {
                state.notice = "Take a snapshot first. Revert only returns to a snapshot taken in this session.".into();
                drop(state);
                paint(&weak, &held);
                return;
            }
            state.rpc_busy = true;
            (state.rpc.clone(), state.snapshot_id.clone(), lease)
        };
        let held_task = held.clone();
        let weak_task = weak.clone();
        runtime.spawn(async move {
            let _lease = lease;
            let node = rpc.clone();
            let result = tokio::task::spawn_blocking(move || match action {
                RpcAction::Warp => cast_rpc(&rpc, "evm_increaseTime", &["3600".to_string()]),
                RpcAction::Roll => cast_rpc(&rpc, "evm_mine", &[]),
                RpcAction::Snapshot => cast_rpc(&rpc, "evm_snapshot", &[]),
                RpcAction::Revert => cast_rpc(&rpc, "evm_revert", &[snapshot_id.clone()]),
            })
            .await;
            let head = chain_tools::block_number(&node).await.ok();
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held_task.lock().unwrap();
                state.rpc_busy = false;
                if let Some(block) = head.filter(|_| state.rpc == node) { state.block_number = block; }
                match result {
                    Ok(Ok(out)) => {
                        let out = out.trim().to_string();
                        match action {
                            RpcAction::Warp => state.status_left = "Warped chain +1 hour".into(),
                            RpcAction::Roll => state.status_left = "Mined one block".into(),
                            RpcAction::Snapshot => {
                                state.record_snapshot(out.clone());
                                state.status_left = format!("Snapshot {out}");
                            }
                            // `cast` exits successfully even when Anvil answers `false`
                            // for an unknown or already-consumed snapshot.
                            RpcAction::Revert if out != "true" => {
                                state.snapshot_id.clear();
                                state.notice = "Anvil did not revert: the snapshot is unknown or was already used. Take a new snapshot.".into();
                                state.status_left = "Revert rejected".into();
                            }
                            RpcAction::Revert => {
                                state.apply_revert();
                                state.status_left = "Reverted to snapshot".into();
                            }
                        }
                        let line = state.status_left.clone();
                        state.push_log(line);
                    }
                    Ok(Err(error)) => {
                        state.notice = error.clone();
                        state.push_log(error);
                    }
                    Err(_) => state.notice = "RPC task failed.".into(),
                }
                drop(state);
                paint(&weak_task, &held_task);
            });
        });
    }
}

pub(super) struct PreparedDeployment {
    name: String,
    /// Public signer address, for replaying the creation as a call.
    from: String,
    origin: String,
    artifact_id: contract_state::ArtifactId,
    rpc: String,
    key: String,
    pub(super) creation: Vec<u8>,
    value: String,
    /// The chain id the node must report before this deployment is signed.
    chain_id: u64,
}

pub(super) fn prepare_deployment(state: &DesktopState) -> Result<PreparedDeployment, String> {
    let problem = state.deployment_problem();
    if !problem.is_empty() {
        return Err(problem);
    }
    let name = state.selected_contract.clone().ok_or("Select a contract before deploying.")?;
    let origin = state.deployment_origin_document().ok_or("The originating contract document is unavailable.")?;
    let doc = state.documents.iter().find(|doc| doc.id == origin).ok_or("The originating contract document is unavailable.")?;
    let contract = state.document_artifact(doc).filter(|contract| contract.name == name)
        .ok_or("The selected artifact is missing or changed.")?;
    let artifact_id = contract.artifact_id.clone().ok_or("The selected artifact has no identity.")?;
    let draft = state.selected_deployment_draft();
    let creation = deployment::prepare_creation(&contract.bytecode, contract.constructor.as_ref(), &draft)?;
    let key = state.wallet_key.clone().filter(|key| !key.trim().is_empty())
        .ok_or("Select a signing account before deploying.")?;
    let chain_id = state.known_execution_chain_id().ok_or("The node's chain id is not known yet; wait for the workspace to finish loading, then deploy again.")?;
    Ok(PreparedDeployment { name, from: state.wallet_address.clone(), origin, artifact_id, rpc: state.rpc.clone(), key, creation, value: draft.value_wei, chain_id })
}

pub(super) fn deployment_presentation(state: &DesktopState, doc: &session::Document) -> DeploymentView {
    let contract = doc.contract_name().and_then(|name| {
        let mut items = state.contracts.iter().filter(|item| item.name == name);
        let first = items.next();
        if items.next().is_some() { None } else { first }
    });
    let draft = state.deployment_draft_for_document(&doc.id);
    let spec = contract.and_then(|contract| contract.constructor.as_ref());
    let validation = deployment::validate_draft(spec, &draft);
    let fields = spec.map(|spec| spec.inputs.iter().enumerate().map(|(index, param)| ConstructorFieldRow {
        name: if param.name.is_empty() { format!("Argument {}", index + 1) } else { param.name.clone() }.into(),
        kind: param.kind.to_string().into(),
        value: draft.values.get(index).cloned().unwrap_or_default().into(),
        hint: deployment::field_hint(&param.kind).into(),
        placeholder: deployment::field_placeholder(&param.kind).into(),
        error: draft.values.get(index).filter(|value| !value.is_empty()).and(validation.field_errors.get(index)).cloned().unwrap_or_default().into(),
    }).collect()).unwrap_or_default();
    let mut problem = state.deployment_problem_for_document(&doc.id);
    if problem.is_empty() && !state.owned_node.as_ref().is_some_and(|node| node.valid()) {
        problem = "The owned local Anvil node is unavailable; signing is disabled.".into();
    }
    let note = match contract {
        None => "The original contract artifact is missing or ambiguous. Recompile before deploying.".into(),
        Some(contract) if contract.constructor_error.is_some() => format!("Cannot read constructor ABI: {}", contract.constructor_error.as_deref().unwrap_or("Invalid ABI")),
        Some(_) if !validation.form_error.is_empty() => validation.form_error.clone(),
        Some(_) if spec.is_none() => "No constructor is declared. No constructor arguments are required.".into(),
        Some(_) => "Enter each argument. Arrays and tuples use positional JSON arrays.".into(),
    };
    DeploymentView {
        fields: model(fields), note: note.into(), value_error: validation.value_error.into(),
        ready: problem.is_empty(), block_reason: problem.into(), busy: state.deploy_busy,
        value: draft.value_wei.into(), output: doc.body.clone().into(),
    }
}

pub(super) fn render_deployment_form(ui: &MainWindow, state: &DesktopState) {
    let data = ui.global::<AppData>();
    let contract = state.selected_contract.as_ref().and_then(|name| {
        state.contracts.iter().find(|contract| &contract.name == name)
    });
    let draft = state.selected_deployment_draft();
    let spec = contract.and_then(|contract| contract.constructor.as_ref());
    let validation = deployment::validate_draft(spec, &draft);
    let fields: Vec<ConstructorFieldRow> = spec.map(|spec| {
        spec.inputs.iter().enumerate().map(|(index, param)| ConstructorFieldRow {
            name: if param.name.is_empty() { format!("Argument {}", index + 1) } else { param.name.clone() }.into(),
            kind: param.kind.to_string().into(),
            value: draft.values.get(index).cloned().unwrap_or_default().into(),
            hint: deployment::field_hint(&param.kind).into(),
            placeholder: deployment::field_placeholder(&param.kind).into(),
            error: draft.values.get(index).filter(|value| !value.is_empty()).and(validation.field_errors.get(index)).cloned().unwrap_or_default().into(),
        }).collect()
    }).unwrap_or_default();
    let current = data.get_constructor_fields();
    let same_schema = current.row_count() == fields.len() && fields.iter().enumerate().all(|(index, field)| {
        current.row_data(index).is_some_and(|row| row.name == field.name && row.kind == field.kind)
    });
    if same_schema {
        for (index, field) in fields.into_iter().enumerate() {
            if current.row_data(index).as_ref() != Some(&field) {
                current.set_row_data(index, field);
            }
        }
    } else {
        data.set_constructor_fields(model(fields));
    }
    data.set_deploy_value(draft.value_wei.into());
    data.set_deployment_value_error(validation.value_error.into());
    data.set_constructor_note(match contract {
        None => "Select a contract to load its constructor inputs.".to_string(),
        Some(contract) if contract.constructor_error.is_some() => format!("Cannot read constructor ABI: {}", contract.constructor_error.as_deref().unwrap_or("Invalid ABI")),
        Some(_) => match spec {
            None if !draft.values.is_empty() => "The constructor ABI changed. Use Reset constructor fields to remove the previous argument draft.".to_string(),
            None => "No constructor is declared. No constructor arguments are required.".to_string(),
            Some(spec) if draft.values.len() != spec.inputs.len() => "The constructor ABI changed. Your previous draft is preserved. Use Reset constructor fields to load the current parameter list.".to_string(),
            Some(spec) if spec.inputs.is_empty() => "This constructor takes no arguments.".to_string(),
            Some(_) => "Enter each constructor argument below. Arrays and tuples use JSON arrays.".to_string(),
        },
    }.into());
    data.set_deploy_busy(state.deploy_busy);
    data.set_deploy_ready(state.deployment_can_submit());
    data.set_deploy_block_reason(state.deployment_problem().into());
}

fn wire_keystore_actions(ui: &MainWindow, state: &Arc<Mutex<DesktopState>>, runtime: tokio::runtime::Handle) {
    for reveal in [false, true] {
        let weak = ui.as_weak();
        let held = state.clone();
        let runtime = runtime.clone();
        let action = move || {
            let (name, root) = {
                let state = held.lock().unwrap();
                if state.transition_pending() || state.wallet_busy { return; }
                (state.selected_keystore.clone(), state.keystore_root.clone())
            };
            let weak = weak.clone();
            let held = held.clone();
            runtime.spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    let store = keystore::KeystoreStore::new(root.ok_or("Could not resolve the keystore folder.")?);
                    if reveal { platform::reveal_file(&store.file_path(&name)?) }
                    else { platform::open_folder(&store.directory()?) }
                }).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let mut state = held.lock().unwrap();
                    if !state.active { return; }
                    match result {
                        Ok(Ok(())) => state.status_left = "Opened keystore location in File Explorer.".into(),
                        Ok(Err(error)) => state.notice = error,
                        Err(_) => state.notice = "Could not open the keystore location.".into(),
                    }
                    drop(state);
                    paint(&weak, &held);
                });
            });
        };
        if reveal { ui.global::<Logic>().on_reveal_keystore(action); }
        else { ui.global::<Logic>().on_open_keystore_folder(action); }
    }
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_prepare = runtime.clone();
    ui.global::<Logic>().on_request_delete_keystore(move || {
        let (name, root, generation) = {
            let mut state = held.lock().unwrap();
            if state.selected_keystore.is_empty() { return; }
            let Some(generation) = state.begin_wallet_operation() else { return };
            (state.selected_keystore.clone(), state.keystore_root.clone(), generation)
        };
        paint(&weak, &held);
        let held = held.clone();
        let weak = weak.clone();
        runtime_prepare.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                keystore::KeystoreStore::new(root.ok_or("Could not resolve the keystore folder.")?).prepare_delete(&name)
            }).await;
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held.lock().unwrap();
                if !state.accepts_wallet_result(generation) { return; }
                state.wallet_busy = false;
                match result {
                    Ok(Ok(pending)) => state.pending_keystore_delete = Some(pending),
                    Ok(Err(error)) => state.notice = error,
                    Err(_) => state.notice = "Could not prepare the keystore for deletion.".into(),
                }
                drop(state);
                paint(&weak, &held);
            });
        });
    });
    on_void!(ui, state, on_cancel_delete_keystore, |state: &mut DesktopState| {
        if !state.wallet_busy { state.pending_keystore_delete = None; }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<Logic>().on_confirm_delete_keystore(move || {
        let (pending, generation) = {
            let mut state = held.lock().unwrap();
            if !state.active || state.wallet_busy || state.workspace_busy { return; }
            let Some(pending) = state.pending_keystore_delete.take() else { return };
            state.wallet_generation = state.wallet_generation.wrapping_add(1);
            state.wallet_busy = true;
            (pending, state.wallet_generation)
        };
        let name = pending.name().to_string();
        paint(&weak, &held);
        let held = held.clone();
        let weak = weak.clone();
        runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || pending.delete()).await;
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held.lock().unwrap();
                if !state.accepts_wallet_result(generation) { return; }
                state.wallet_busy = false;
                match result {
                    Ok(Ok(())) => {
                        state.finish_keystore_delete(&name);
                        if let Some(ui) = weak.upgrade() {
                            let data = ui.global::<AppData>();
                            data.set_wallet_password("".into());
                            data.set_keystore_password("".into());
                            data.set_keystore_confirm("".into());
                            data.set_keystore_import("".into());
                        }
                    }
                    Ok(Err(error)) => state.notice = error,
                    Err(_) => state.notice = "Could not delete the keystore.".into(),
                }
                drop(state);
                paint(&weak, &held);
            });
        });
    });
}

#[derive(Clone)]
pub(super) enum ExitIntent {
    Close,
    Open(std::path::PathBuf),
}

struct ExitSnapshot {
    workspace: std::path::PathBuf,
    workspace_epoch: u64,
    network_epoch: u64,
    identity: Option<network::NetworkIdentity>,
    rpc: String,
    deployments: Vec<(String, String)>,
    tabs: Vec<(String, String)>,
    signer: Option<network::SignerChoice>,
    workspace_ready: bool,
}

impl ExitSnapshot {
    fn capture(state: &DesktopState) -> Self {
        Self {
            workspace: state.workspace.clone(), workspace_epoch: state.workspace_epoch,
            network_epoch: state.network_epoch, identity: state.network_identity.clone(), rpc: state.rpc.clone(),
            deployments: state.current_network_deployments(), tabs: state.current_network_tabs(),
            signer: state.saved_signer(), workspace_ready: state.workspace_ready,
        }
    }

    fn matches(&self, state: &DesktopState) -> bool {
        state.active && state.workspace_busy && state.workspace == self.workspace
            && state.workspace_epoch == self.workspace_epoch && state.network_epoch == self.network_epoch
            && state.network_identity == self.identity && state.rpc == self.rpc
            && state.workspace_ready == self.workspace_ready
            && state.current_network_deployments() == self.deployments
            && state.current_network_tabs() == self.tabs && state.saved_signer() == self.signer
    }
}

pub(super) fn request_exit(weak: &Weak<MainWindow>, held: &Arc<Mutex<DesktopState>>, runtime: &tokio::runtime::Handle, intent: ExitIntent) {
    let (snapshot, lease, held_checkpoint) = {
        let mut state = held.lock().unwrap();
        if !state.active || !state.can_change_workspace() || state.folder_picker_busy {
            state.notice = "Wait for the current operation to finish before closing or changing projects.".into();
            if let Some(ui) = weak.upgrade() { render(&ui, &state); }
            return;
        }
        if !state.workspace_ready && state.owned_node.is_some() {
            state.notice = "The network is not ready to save; the project remains open.".into();
            if let Some(ui) = weak.upgrade() { render(&ui, &state); }
            return;
        }
        let held = state.profile_state_held;
        let warned = state.close_without_save.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(10));
        if held && !warned {
            state.close_without_save = Some(std::time::Instant::now());
            state.notice = "The saved checkpoint is held because it cannot be updated safely, so the latest changes will not be saved. Close again within a few seconds to leave without saving, or keep working.".into();
            if let Some(ui) = weak.upgrade() { render(&ui, &state); }
            return;
        }
        let Some(lease) = state.mutation_gate.try_acquire() else {
            state.notice = "Wait for the current chain operation to finish before closing or changing projects.".into();
            if let Some(ui) = weak.upgrade() { render(&ui, &state); }
            return;
        };
        let snapshot = ExitSnapshot::capture(&state);
        state.workspace_busy = true;
        state.status_left = "Saving the current network before leaving…".into();
        (snapshot, lease, held)
    };
    paint(weak, held);
    let weak = weak.clone();
    let held = held.clone();
    runtime.spawn(async move {
        let result: Result<Option<std::path::PathBuf>, String> = if snapshot.workspace_ready {
            if held_checkpoint {
                network::save_held_candidate(&held).await.map(Some)
            } else {
                network::save_running_profile(&held).await.and_then(|saved| {
                    if saved { Ok(None) } else { Err("The current network state was not saved.".into()) }
                })
            }
        } else {
            Ok(None)
        };
        let _ = slint::invoke_from_event_loop(move || {
            let _lease = lease;
            let mut state = held.lock().unwrap();
            if !snapshot.matches(&state) {
                if state.active && state.workspace_busy {
                    state.workspace_busy = false;
                    state.notice = "The workspace changed during save; the project remains open.".into();
                }
                drop(state);
                paint(&weak, &held);
                return;
            }
            if let Err(error) = &result {
                state.workspace_busy = false;
                state.next_workspace = None;
                state.notice = format!("Could not save the current network: {error} The project remains open.");
                state.status_left = "Project remains open".into();
                drop(state);
                paint(&weak, &held);
                return;
            }
            if let Ok(Some(candidate)) = &result {
                state.push_log(format!(
                    "Left the held profile without saving: the latest chain state was written to {} and is not restored automatically.",
                    candidate.display()
                ));
            }
            state.profile_state_saved = snapshot.workspace_ready && !held_checkpoint;
            state.close_without_save = None;
            state.pending_workspace = None;
            state.next_workspace = match intent { ExitIntent::Close => None, ExitIntent::Open(path) => Some(path) };
            state.wallet_generation = state.wallet_generation.wrapping_add(1);
            state.active = false;
            drop(state);
            let _ = slint::quit_event_loop();
        });
    });
}

fn wire_file_actions(ui: &MainWindow, state: &Arc<Mutex<DesktopState>>, runtime: tokio::runtime::Handle) {
    let weak = ui.as_weak();
    let held = state.clone();
    let runtime_open = runtime.clone();
    ui.global::<Logic>().on_open_folder(move || {
        let initial = {
            let mut state = held.lock().unwrap();
            if !state.can_change_workspace() || state.folder_picker_busy || state.pending_workspace.is_some() {
                state.notice = "Wait for the current wallet or chain operation to finish before opening another project.".into();
                drop(state);
                paint(&weak, &held);
                return;
            }
            state.folder_picker_busy = true;
            state.menu_open = -1;
            state.workspace.is_dir().then(|| state.workspace.clone())
        };
        paint(&weak, &held);
        let weak = weak.clone();
        let held = held.clone();
        let rt = runtime_open.clone();
        runtime_open.spawn(async move {
            let result = tokio::task::spawn_blocking(move || platform::pick_folder(initial.as_deref())).await;
            let _ = slint::invoke_from_event_loop(move || {
                let mut state = held.lock().unwrap();
                if !state.active { return; }
                state.folder_picker_busy = false;
                match result {
                    Ok(Ok(Some(path))) => match platform::validate_workspace(&path) {
                        Ok(path) => {
                            if state.accept_project_folder(path.clone()) {
                                drop(state);
                                request_exit(&weak, &held, &rt, ExitIntent::Open(path));
                                return;
                            }
                        }
                        Err(error) => state.notice = error,
                    },
                    Ok(Ok(None)) => {},
                    Ok(Err(error)) => state.notice = error,
                    Err(_) => state.notice = "The folder picker could not be opened.".into(),
                }
                drop(state);
                paint(&weak, &held);
            });
        });
    });
    on_void!(ui, state, on_cancel_open_folder, |state: &mut DesktopState| state.pending_workspace = None);
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<Logic>().on_confirm_open_folder(move || {
        let pending = {
            let state = held.lock().unwrap();
            if !state.can_change_workspace() { return; }
            state.pending_workspace.clone()
        };
        let Some(path) = pending else { return };
        match platform::validate_workspace(&path) {
            Ok(path) => request_exit(&weak, &held, &rt, ExitIntent::Open(path)),
            Err(error) => {
                let mut state = held.lock().unwrap();
                state.pending_workspace = None;
                state.notice = error;
                drop(state);
                paint(&weak, &held);
            }
        }
    });
}

pub(super) fn explorer_request_is_current(state: &DesktopState, token: &jobs::RequestToken, query: &str) -> bool {
    state.accepts_request(token) && state.explorer_input == query
}

fn search_chain(weak: Weak<MainWindow>, state: Arc<Mutex<DesktopState>>, runtime: tokio::runtime::Handle, query: String) {
    let (rpc, token) = {
        let mut state = state.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready { return; }
        state.explorer_input = query.clone();
        let token = state.begin_request(Operation::Explorer, "explorer lookup", false);
        (state.rpc.clone(), token)
    };
    paint(&weak, &state);
    let held = state.clone();
    runtime.spawn(async move {
        // Looks the item up on the node directly, so anything the node still has
        // is found even when it is older than the listed 100.
        let result = session::lookup_chain(&rpc, query.trim()).await;
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            state.finish_request(&token, &result, None);
            if explorer_request_is_current(&state, &token, &query) {
                match result {
                    Ok(text) => {
                        state.explorer_result = text;
                        state.notice.clear();
                        state.push_log(format!("Explorer lookup {query}"));
                        state.status_left = format!("Looked up {query}");
                    }
                    Err(error) => {
                        state.explorer_result = error.clone();
                        state.notice = error;
                    }
                }
            }
            drop(state);
            paint(&weak, &held);
        });
    });
}
