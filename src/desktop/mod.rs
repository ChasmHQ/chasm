mod application;
mod boot;
mod render;
mod wire;
mod call_result;
mod call_trace;
mod contract_state;
mod contract_service;
mod native_contract;
mod live_wallet_service;
mod native_live_wallet;
mod wallet_balance;
#[cfg(test)]
mod contract_owner_interaction_tests;
mod console;
mod layout;
mod panels;
#[cfg(test)]
mod panel_interaction_tests;
#[cfg(all(test, windows))]
mod native_uia_fixture_tests;
mod owned_node;

#[cfg(all(windows, test))]
pub(crate) fn owned_replay_fixture_reader(
    child: &std::process::Child, port: u16,
) -> anyhow::Result<impl crate::debugger::ForkRpcReader> {
    use std::os::windows::io::{AsHandle, IntoRawHandle};
    use owned_node::verified_child_rpc::VerifiedChildRpc;

    struct Reader(VerifiedChildRpc);
    impl crate::debugger::ForkRpcReader for Reader {
        fn read<'a>(&'a self, method: &'a str, params: serde_json::Value)
            -> futures::future::BoxFuture<'a, Result<serde_json::Value, ()>> {
            Box::pin(async move { self.0.call(method, params).await.map_err(|_| ()) })
        }
    }

    let handle = child.as_handle().try_clone_to_owned()?.into_raw_handle();
    let node = owned_node::OwnedNode::from_ephemeral_child_handle(handle as usize, port)?;
    Ok(Reader(VerifiedChildRpc::new(node)))
}

mod cases;
mod chain_read;
mod explorer_values;
#[cfg(test)]
mod explorer_rpc_tests;
mod investigation;
#[cfg(test)]
mod investigation_tests;
mod control;
mod control_http;
mod native_control;
mod native_investigation;
mod converter;
#[cfg(test)]
mod copy_tests;
mod deployment;
mod request_form;
mod storage_layout;
mod trace_debug;
mod address_book;
mod notice_action;
mod native_palette;
mod toolchain;
mod templates;
mod sourcify;
mod foundry_import;
mod foundry_tests;
mod trace_condition;
mod trace_compare;
mod network;
mod proxy;
mod retry;
mod contract_import;
mod gas_profile;
mod trace_locals;
mod captures;
mod revert_cause;
mod call_tree;
mod native_toolchain;
mod chain_tools;
mod native_chain;
mod history;
mod native_history;
mod native_trace;
mod trace_console;
mod complete;
mod macro_form;
pub(crate) mod debug_session;
mod debug_transport;
#[cfg(test)]
mod debug_layout_tests;
#[cfg(test)]
mod view_capture_tests;
#[cfg(test)]
mod ux_driver_tests;
mod native_debugger;
mod jobs;
mod macro_model;
mod macro_runner;
mod macro_backend;
mod macro_adapter;
mod native_macro;
mod macro_platform;
mod macro_executor;
mod foundry_build;
#[cfg(windows)]
pub(crate) mod foundry_launcher;
mod native_foundry;
mod native_foundry_ui;
mod mutation_gate;
mod keystore;
mod platform;
mod session;

use crate::anvil::AnvilNode;
use crate::config::ChasmConfig;
use crate::debugger::{self, Manager};
use crate::Cli;
use session::{
    cast_block_number, cast_rpc,
    cast_unlock, compile_workspace_report,
    create_keystore, establish_debugger_at, latest_chain, load_zoom,
    load_sidebar, save_sidebar, save_zoom, DesktopState,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use std::sync::{Arc, Mutex};
use jobs::Operation;

use boot::*;
use render::*;
#[cfg(test)]
pub use render::compile_workspace_probe;
use wire::*;

slint::include_modules!();

/// Shows a console's suggestions, leaving an unchanged list and its scrolling alone.
fn set_choices(items: &[complete::Choice], shown: &ModelRc<ChoiceRow>, set: impl FnOnce(ModelRc<ChoiceRow>)) {
    let rows: Vec<ChoiceRow> = items.iter().map(|item| ChoiceRow { text: item.text.as_str().into(), detail: item.detail.as_str().into() }).collect();
    if !shown.iter().eq(rows.iter().cloned()) {
        set(model(rows));
    }
}

/// As `set_choices`, for a list of names.
fn set_strings(items: &[String], shown: &ModelRc<slint::SharedString>, set: impl FnOnce(ModelRc<slint::SharedString>)) {
    if !shown.iter().map(String::from).eq(items.iter().cloned()) {
        set(model(items.iter().map(Into::into).collect()));
    }
}

pub fn show_startup_error(message: &str) {
    platform::show_error("Chasm", message);
}

const MAX_RAW_MACRO_REPORT_BYTES: usize = 256 * 1024;

pub(crate) fn convert_macro_report_bytes(bytes: &[u8]) -> Result<String, &'static str> {
    if bytes.len() > MAX_RAW_MACRO_REPORT_BYTES {
        return Err("Raw Macro report exceeds the 256 KiB limit.");
    }
    let raw = serde_json::from_slice(bytes).map_err(|_| "Raw Macro report is not valid JSON.")?;
    let selected = macro_runner::convert_raw_bundle_projection(&raw)
        .map_err(|_| "Raw Macro bundle report has an invalid or unsupported schema.")?;
    serde_json::to_string(&selected).map_err(|_| "Raw Macro report could not be encoded.")
}

pub(crate) fn convert_macro_report_file(path: &std::path::Path) -> Result<String, &'static str> {
    use std::io::Read;

    if path == std::path::Path::new("-") {
        return Err("Select a regular input file; stdin is not supported.");
    }
    let file = network::regular_open(path).map_err(|_| "Raw Macro report file could not be opened.")?;
    let metadata = file.metadata().map_err(|_| "Raw Macro report file could not be opened.")?;
    if metadata.len() > MAX_RAW_MACRO_REPORT_BYTES as u64 {
        return Err("Raw Macro report exceeds the 256 KiB limit.");
    }
    let mut bytes = Vec::new();
    file.take(MAX_RAW_MACRO_REPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Raw Macro report file could not be read.")?;
    convert_macro_report_bytes(&bytes)
}

pub fn launch(cli: Cli, explicit_path: bool) -> anyhow::Result<()> {
    run(cli, explicit_path)
}

fn run(mut cli: Cli, explicit_path: bool) -> anyhow::Result<()> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-skia");
    }
    let ui = MainWindow::new()?;
    #[cfg(test)]
    ux_driver_tests::attach(&ui);
    let control_runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let control_hub = control::Hub::new();
    let investigation_root = std::env::var_os("CHASM_CASE_DIR").map(std::path::PathBuf::from).filter(|path|path.is_absolute())
        .unwrap_or_else(||crate::config::app_data_dir().unwrap_or_else(||std::env::temp_dir().join("Chasm")).join("investigations"));
    let investigation = Arc::new(investigation::Investigation::new(investigation_root));
    control_hub.set_investigation(investigation.clone());
    let control_host = control_http::ControlHost::new(control_hub.clone());
    #[cfg(debug_assertions)]
    let token_file = cli.control_token_file.clone();
    #[cfg(debug_assertions)]
    if let Some(path) = &token_file {
        let endpoint = control_runtime.block_on(control_host.enable()).map_err(|error| anyhow::anyhow!(error.message))?;
        let (_, token) = control_hub.pair_local(control::Tier::Full).map_err(|error| anyhow::anyhow!(error.message))?;
        std::fs::write(path, format!("{endpoint}\n{token}\n"))?;
    }
    let mut project = explicit_path.then(|| cli.path.clone());
    loop {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let booted = if let Some(path) = project.as_ref() {
            let opening = Arc::new(Mutex::new(DesktopState::opening(path.clone())));
            clear_session_inputs(&ui);
            render(&ui, &opening.lock().unwrap());
            wire(&ui, &opening, runtime.handle().clone());
            let _control_timer = native_control::wire(&ui, &opening, &control_hub, &control_host, control_runtime.handle().clone());
            native_investigation::wire(&ui, &opening, &investigation, control_runtime.handle().clone());
            ui.show()?;
            cli.path = path.clone();
            let root = path.clone();
            let boot_cli = cli.clone();
            let weak = ui.as_weak();
            let task = runtime.spawn(async move {
                let booted = recover_startup(async {
                    match platform::validate_workspace(&root) {
                        Ok(root) => boot(boot_cli, load_zoom(&root)).await,
                        Err(error) => Err(anyhow::Error::msg(error)),
                    }
                }).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<AppData>().set_status_left("Project startup finished".into());
                    }
                    let _ = slint::quit_event_loop();
                });
                booted
            });
            slint::run_event_loop_until_quit()?;
            control_hub.unbind();
            Some(runtime.block_on(task).map_err(|error| anyhow::anyhow!("Project startup task failed: {error}"))?)
        } else {
            None
        };
        let (services, mut state) = match booted {
            Some(Ok((services, state))) => (Some(services), state),
            Some(Err(error)) => {
                let mut state = DesktopState::welcome();
                state.startup_screen = false;
                state.workspace = project.clone().unwrap_or_default();
                state.status_left = "Could not open project. Choose another folder or retry.".into();
                state.notice = format!("{error:#}");
                (None, state)
            }
            None => (None, DesktopState::welcome()),
        };
        state.active = true;
        let state = Arc::new(Mutex::new(state));
        clear_session_inputs(&ui);
        render(&ui, &state.lock().unwrap());
        wire(&ui, &state, runtime.handle().clone());
        let control_timer = native_control::wire(&ui, &state, &control_hub, &control_host, control_runtime.handle().clone());
        let balance_timer = wallet_balance::wire(&ui, &state, runtime.handle().clone());
        native_investigation::wire(&ui, &state, &investigation, control_runtime.handle().clone());
        panels::bind(&ui, &state, runtime.handle().clone(), investigation.clone());
        // The opening screen had the keyboard focus and is gone once a project is ready.
        if services.is_some() { ui.invoke_focus_workspace_shortcuts(); }
        let foundry = native_foundry::FoundryController::for_session(&state, runtime.handle().clone());
        let mut retry_foundry_cleanup = false;
        let ui_result = loop {
            let result = ui.show().and_then(|_| slint::run_event_loop_until_quit());
            if result.is_ok() && retry_foundry_cleanup {
                if matches!(foundry.cleanup_retry_available(), Ok(Some(true))) {
                    let _ = runtime.block_on(foundry.retry_cleanup());
                }
            }
            match runtime.block_on(foundry.cancel_and_wait()) {
                Ok(()) => break result,
                Err(error) if result.is_ok() => {
                    retry_foundry_cleanup = true;
                    let retry_available = matches!(foundry.cleanup_retry_available(), Ok(Some(true)));
                    let mut state = state.lock().unwrap();
                    restore_after_foundry_stop_failure(&mut state, &error, retry_available);
                    render(&ui, &state);
                }
                Err(error) => {
                    show_startup_error(&format!("The UI failed and Foundry cleanup is unconfirmed: {error} The process and its cleanup handles will remain owned; closing may require intervention."));
                    // Keep ownership if the UI cannot offer an explicit retry.
                    let mut reported_no_retry = false;
                    loop {
                        match foundry.cleanup_status() {
                            Ok(native_foundry::FoundryCleanupStatus::Clean | native_foundry::FoundryCleanupStatus::Returned) => {
                                if runtime.block_on(foundry.cancel_and_wait()).is_ok() { break; }
                            }
                            Ok(native_foundry::FoundryCleanupStatus::Unconfirmed(reason)) => {
                                match foundry.cleanup_retry_available() {
                                    Ok(Some(true)) => {
                                        let message = format!("Foundry cleanup is still unconfirmed: {reason} Select OK to request one cleanup retry. The process and its handles remain owned while cleanup is pending.");
                                        if platform::error_message("Chasm", &message).is_ok() {
                                            if let Err(error) = runtime.block_on(foundry.retry_cleanup()) {
                                                eprintln!("Foundry cleanup retry did not confirm termination: {error}");
                                            }
                                        }
                                    }
                                    Ok(Some(false)) if !reported_no_retry => {
                                        show_startup_error("Foundry cleanup is unconfirmed and no retained process is available to retry. The application will keep monitoring; manual intervention may be required.");
                                        reported_no_retry = true;
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }
                    break result;
                }
            }
        };
        control_timer.stop();
        balance_timer.stop();
        panels::shutdown();
        native_macro::shutdown(&state);
        foundry.shutdown();
        control_hub.unbind();
        investigation.bind_source(None);
        let generation=ui.global::<InvestigationData>().get_binding_generation().wrapping_add(1);
        ui.global::<InvestigationData>().set_binding_generation(generation);
        // Dump before shutdown; a switch may already have saved or archived this profile.
        let mut close_save_error = None;
        if services.is_some() {
            let (held, active) = {
                let state = state.lock().unwrap();
                (state.profile_state_held, state.active)
            };
            if held && active {
                match runtime.block_on(network::save_held_candidate(&state)) {
                    Ok(path) => eprintln!("Chasm: the held network's latest state was saved as a candidate at {} and will not be restored automatically.", path.display()),
                    Err(error) => close_save_error = Some(format!("The held network's latest state could not be saved as a candidate: {error}")),
                }
            } else if !held {
                if let Err(error) = runtime.block_on(network::save_running_profile(&state)) {
                    eprintln!("Chasm: this network's state was not saved on close: {error}");
                }
            }
        }
        let next = {
            let mut state = state.lock().unwrap();
            state.active = false;
            state.wallet_generation = state.wallet_generation.wrapping_add(1);
            state.wallet_key = None;
            state.console.cancel_all_pending("Workspace closed.");
            if let Some(node)=&state.owned_node{node.revoke();}
            state.pending_keystore_delete = None;
            state.next_workspace.take()
        };
        let stopped = match services {
            Some(services) => runtime.block_on(services.shutdown()),
            None => Ok(()),
        };
        // Runtime drop also joins blocking compiler jobs before the next project boots.
        drop(runtime);
        if let Some(error) = close_save_error {
            show_startup_error(&error);
            return Err(anyhow::Error::msg(error));
        }
        ui_result?;
        if let Err(error) = stopped {
            show_startup_error(&format!("Could not close the previous project: {error:#}"));
            return Err(error);
        }
        let Some(next) = next else { break };
        project = Some(next);
    }
    control_host.disable();
    #[cfg(debug_assertions)]
    if let Some(path) = &token_file {
        let _ = std::fs::remove_file(path);
    }
    ui.hide()?;
    Ok(())
}

#[cfg(test)]
mod tests;
