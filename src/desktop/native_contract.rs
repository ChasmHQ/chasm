use super::call_result::TraceState;
use super::contract_state::{ContractView, Target};
use super::session::{DesktopState, Document};
use super::history;
use super::{ContractData, ContractFunction, ContractLogic, ContractViewData, MainWindow};
use serde_json::Value;
use slint::{ComponentHandle, Weak};
use std::sync::{Arc, Mutex};

type State = Arc<Mutex<DesktopState>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallOutcome {
    Simulation,
    Confirmed,
    Reverted,
    Pending,
    Unknown,
    RpcError,
}

fn call_outcome(result: &super::call_result::CallResult) -> CallOutcome {
    match result.context.request.get("submissionState").and_then(Value::as_str) {
        Some("unknown") => CallOutcome::Unknown,
        Some("pending") => if result.raw.is_null() { CallOutcome::Pending } else { CallOutcome::Unknown },
        Some("confirmed") => match result.raw.pointer("/result/status").and_then(Value::as_str) {
            Some("0x1") => CallOutcome::Confirmed,
            Some("0x0") => CallOutcome::Reverted,
            _ => CallOutcome::Unknown,
        },
        Some(_) => CallOutcome::Unknown,
        None if result.raw.get("error").is_some_and(|error| !error.is_null()) => CallOutcome::RpcError,
        None if result.context.request["method"] == "eth_call" && result.raw.get("result").and_then(Value::as_str).is_some() => CallOutcome::Simulation,
        None => CallOutcome::Unknown,
    }
}

fn call_status(outcome: CallOutcome) -> &'static str {
    match outcome {
        CallOutcome::Simulation => "Simulation completed. No transaction was submitted.",
        CallOutcome::Confirmed => "Transaction confirmed. The receipt is in the result.",
        CallOutcome::Reverted => "Transaction reverted. The receipt is in the result.",
        CallOutcome::Pending => "Transaction submitted and pending. Check its receipt before retrying.",
        CallOutcome::Unknown => "Outcome unknown. Check the chain and history before retrying.",
        CallOutcome::RpcError => "The node returned an error. The result has the details.",
    }
}

/// Who the next call comes from: a known name first, then the short address.
fn signer_label(state: &DesktopState) -> String {
    let address = &state.wallet_address;
    if address.len() != 42 || !address.is_ascii() {
        return String::new();
    }
    let short = format!("{}…{}", &address[..6], &address[38..]);
    let known = (0..10).find(|index| super::session::anvil_dev_account(*index).is_some_and(|(account, _)| account.eq_ignore_ascii_case(address)));
    match known {
        _ if state.impersonating() => format!("{short} (impersonated)"),
        Some(index) => format!("Anvil #{index} · {short}"),
        None => short,
    }
}

fn document_index(state: &DesktopState, owner: &str) -> Option<usize> {
    if owner.is_empty() {
        usize::try_from(state.active_document)
            .ok()
            .filter(|index| state.documents.get(*index).is_some_and(|doc| doc.kind == 0))
    } else {
        state
            .documents
            .iter()
            .position(|doc| doc.id == owner && doc.kind == 0)
    }
}

fn storage_identity_block_reason(state: &DesktopState, doc: &Document) -> Option<&'static str> {
    if let Some(reason) = state.artifact_block_reason(doc.contract_name()) {
        return Some(reason);
    }
    if state.document_artifact(doc).is_none() {
        return Some("The document's artifact is missing or changed. Select the artifact and attach again.");
    }
    let Some(target) = doc.contract_view.target.as_ref() else {
        return Some("Attach or deploy the contract to read its storage.");
    };
    if target.artifact_id.as_ref() != doc.artifact_id.as_ref() || target.contract != doc.contract_name().unwrap_or_default() {
        return Some("The attached target belongs to a different artifact. Attach it again.");
    }
    if target.network_epoch != state.network_epoch {
        return Some("This deployment belongs to an earlier network context. Attach it again.");
    }
    None
}

fn variables_read_is_current(state: &DesktopState, doc: &Document, generation: u64, target: &Target, layout: &Value) -> bool {
    storage_identity_block_reason(state, doc).is_none()
        && doc.contract_view.variables_generation == generation
        && doc.contract_view.target.as_ref() == Some(target)
        && doc.contract_name().and_then(|name| state.storage_layouts.get(name)) == Some(layout)
}

fn edit_view(state: &mut DesktopState, owner: &str, edit: impl FnOnce(&mut ContractView)) -> bool {
    if state.transition_pending() || !state.workspace_ready {
        return false;
    }
    let Some(index) = document_index(state, owner) else {
        return false;
    };
    edit(&mut state.documents[index].contract_view);
    state.view_revision = state.view_revision.wrapping_add(1);
    state.restore_contract_view();
    true
}

pub fn wire(ui: &MainWindow, state: &State, runtime: tokio::runtime::Handle) {
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>()
        .on_section(move |owner, section| {
            let first_open = {
                let mut state = held.lock().unwrap();
                edit_view(&mut state, owner.as_str(), |view| view.section = section.clamp(0, 2));
                section == 1
                    && document_index(&state, owner.as_str())
                        .is_some_and(|index| state.documents[index].contract_view.variables.is_empty())
            };
            super::paint(&weak, &held);
            if first_open {
                read_variables(weak.clone(), held.clone(), rt.clone(), owner.to_string());
            }
        });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>()
        .on_select_function(move |owner, selected| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.send_busy {
                return;
            }
            let Some(index) = document_index(&state, owner.as_str()) else {
                return;
            };
            let owner = state.documents[index].id.clone();
            state.select_document_function(&owner, selected);
            drop(state);
            super::paint(&weak, &held);
        });
    for field in 0..4 {
        let held = state.clone();
        let weak = ui.as_weak();
        let callback = move |owner: slint::SharedString, value: slint::SharedString| {
            if value.len() > 64 * 1024 {
                return;
            }
            let mut state = held.lock().unwrap();
            edit_view(&mut state, owner.as_str(), |view| match field {
                0 => {
                    view.arguments = value.to_string();
                    view.inputs_changed();
                }
                1 => {
                    view.value = value.to_string();
                    let (amount, unit) = super::request_form::from_wei(&view.value);
                    view.value_amount = amount;
                    view.value_unit = unit as i32;
                    view.value_error.clear();
                    view.inputs_changed();
                }
                2 => {
                    view.slot = value.to_string();
                    view.storage_generation = view.storage_generation.wrapping_add(1);
                    view.storage_busy = false;
                }
                _ => view.attach_address = value.to_string(),
            });
            drop(state);
            super::paint(&weak, &held);
        };
        match field {
            0 => ui.global::<ContractLogic>().on_arguments_edited(callback),
            1 => ui.global::<ContractLogic>().on_value_edited(callback),
            2 => ui.global::<ContractLogic>().on_slot_edited(callback),
            _ => ui
                .global::<ContractLogic>()
                .on_attach_address_edited(callback),
        }
    }
    let held = state.clone();
    let weak = ui.as_weak();
    ui.global::<ContractLogic>().on_field_edited(move |owner, index, text| {
        if text.len() > 64 * 1024 {
            return;
        }
        let mut state = held.lock().unwrap();
        let Some(doc_index) = document_index(&state, owner.as_str()) else { return };
        let Some(function) = abi_function(&state, &state.documents[doc_index]) else { return };
        let mut values = super::request_form::split(&function, &state.documents[doc_index].contract_view.arguments);
        let Some(slot) = values.get_mut(index as usize) else { return };
        *slot = text.to_string();
        let joined = super::request_form::join(&function, &values);
        edit_view(&mut state, owner.as_str(), |view| {
            view.arguments = joined;
            view.inputs_changed();
        });
        drop(state);
        super::paint(&weak, &held);
    });
    let held = state.clone();
    let weak = ui.as_weak();
    ui.global::<ContractLogic>().on_open_wallet(move || {
        // The button sits in the tab this replaces. Switching during its own
        // click changes text in a detached tree, where Slint panics looking up
        // the window font; run it once the click has been handled.
        let weak = weak.clone();
        let held = held.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            let mut state = held.lock().unwrap();
            if state.transition_pending() {
                return;
            }
            state.open_wallet_doc();
            drop(state);
            super::panels::focus_current();
            super::paint(&weak, &held);
        });
    });
    let held = state.clone();
    let weak = ui.as_weak();
    ui.global::<ContractLogic>().on_field_ether(move |owner, index| {
        let mut state = held.lock().unwrap();
        let Some(doc_index) = document_index(&state, owner.as_str()) else { return };
        let Some(function) = abi_function(&state, &state.documents[doc_index]) else { return };
        let mut values = super::request_form::split(&function, &state.documents[doc_index].contract_view.arguments);
        let Some(slot) = values.get_mut(index as usize) else { return };
        let Ok(wei) = super::request_form::to_wei(slot, 2) else { return };
        *slot = wei;
        let joined = super::request_form::join(&function, &values);
        edit_view(&mut state, owner.as_str(), |view| {
            view.arguments = joined;
            view.inputs_changed();
        });
        drop(state);
        super::paint(&weak, &held);
    });
    let held = state.clone();
    let weak = ui.as_weak();
    ui.global::<ContractLogic>().on_amount_edited(move |owner, amount, unit| {
        if amount.len() > 100 {
            return;
        }
        let mut state = held.lock().unwrap();
        edit_view(&mut state, owner.as_str(), |view| {
            view.value_amount = amount.to_string();
            view.value_unit = unit.clamp(0, 2);
            match super::request_form::to_wei(&view.value_amount, view.value_unit as usize) {
                Ok(wei) => {
                    view.value = wei;
                    view.value_error.clear();
                }
                Err(error) => view.value_error = error,
            }
            view.inputs_changed();
        });
        drop(state);
        super::paint(&weak, &held);
    });
    let held = state.clone();
    ui.global::<ContractLogic>()
        .on_scroll_changed(move |owner, part, position| {
            if !position.is_finite()
                || !(-1_000_000.0..=0.0).contains(&position)
                || ![
                    "functions",
                    "request",
                    "details",
                    "result-simple",
                    "result-raw",
                    "result-trace",
                    "storage",
                ]
                .contains(&part.as_str())
            {
                return;
            }
            let Ok(mut state) = held.try_lock() else {
                return;
            };
            if state.transition_pending() {
                return;
            }
            if let Some(index) = document_index(&state, owner.as_str()) {
                state.documents[index]
                    .contract_view
                    .scroll
                    .insert(part.to_string(), position);
            }
        });
    let held = state.clone();
    let weak = ui.as_weak();
    ui.global::<ContractLogic>()
        .on_size_changed(move |owner, part, value| {
            if !value.is_finite() {
                return;
            }
            let mut state = held.lock().unwrap();
            if state.transition_pending() {
                return;
            }
            let Some(index) = document_index(&state, owner.as_str()) else {
                return;
            };
            let view = &mut state.documents[index].contract_view;
            match part.as_str() {
                "function-width" => view.function_width = value.clamp(160.0, 640.0),
                "result-height" => view.result_height = value.clamp(100.0, 1600.0),
                _ => return,
            }
            drop(state);
            super::paint(&weak, &held);
        });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_interact_view(move |owner, mode| {
        edit_view(&mut held.lock().unwrap(), owner.as_str(), |view| view.interact_view = mode.clamp(0, 1));
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>()
        .on_result_view(move |owner, mode| {
            edit_view(&mut held.lock().unwrap(), owner.as_str(), |view| {
                view.result_view = mode.clamp(0, 2)
            });
            super::paint(&weak, &held);
        });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>()
        .on_attach(move |owner, address| {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.send_busy || state.deploy_busy {
                return;
            }
            let Some(index) = document_index(&state, owner.as_str()) else {
                return;
            };
            match address.as_str().parse::<ethers::types::Address>() {
                Err(_) => {
                    state.notice = "Attach requires an exact 20-byte contract address.".into()
                }
                Ok(address) => {
                    let contract = state.documents[index]
                        .contract_name()
                        .unwrap_or_default()
                        .to_string();
                    let network_epoch = state.network_epoch;
                    let artifact_id = state.documents[index].artifact_id.clone();
                    let view = &mut state.documents[index].contract_view;
                    view.target = Some(Target {
                        artifact_id,
                        contract,
                        address: format!("{address:#x}"),
                        deployment_id: None,
                        network_epoch,
                    });
                    view.revision = view.revision.wrapping_add(1);
                    view.storage_generation = view.storage_generation.wrapping_add(1);
                    view.storage_busy = false;
                    view.variables_generation = view.variables_generation.wrapping_add(1);
                    view.variables_busy = false;
                    view.variables.clear();
                    view.variables_status.clear();
                    view.storage.clear();
                    view.storage_raw = None;
                    view.storage_status.clear();
                    view.mapping_result = None;
                    view.mapping_error.clear();
                    view.call_generation = view.call_generation.wrapping_add(1);
                    view.result = None;
                    view.reverted_call = None;
                    view.call_status.clear();
                    view.attach_address.clear();
                    view.proxy_note = "Checking whether this address is a proxy…".into();
                    let revision = view.revision;
                    state.view_revision = state.view_revision.wrapping_add(1);
                    state.restore_contract_view();
                    check_proxy(weak.clone(), held.clone(), rt.clone(), owner.to_string(), format!("{address:#x}"), revision, state.rpc.clone());
                }
            }
            drop(state);
            super::paint(&weak, &held);
        });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_deploy(move |owner| {
        let mut state = held.lock().unwrap();
        if state.transition_pending() {
            return;
        }
        let Some(index) = document_index(&state, owner.as_str()) else {
            return;
        };
        state.select_document(index as i32);
        state.open_inline_deploy();
        drop(state);
        super::panels::focus_current();
        super::paint(&weak, &held);
    });
    // The constructor form inside an unbound contract tab edits the same
    // per-tab draft the deploy job reads.
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_constructor_edited(move |owner, index, text| {
        if text.len() > 64 * 1024 {
            return;
        }
        let mut state = held.lock().unwrap();
        if state.transition_pending() || state.deploy_busy {
            return;
        }
        let Some(doc_index) = document_index(&state, owner.as_str()) else { return };
        state.select_document(doc_index as i32);
        if state.edit_constructor_argument(index, text.to_string()) {
            state.view_revision = state.view_revision.wrapping_add(1);
        }
        drop(state);
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_deploy_value_edited(move |owner, text| {
        if text.len() > 100 {
            return;
        }
        let mut state = held.lock().unwrap();
        if state.transition_pending() || state.deploy_busy {
            return;
        }
        let Some(doc_index) = document_index(&state, owner.as_str()) else { return };
        state.select_document(doc_index as i32);
        state.edit_deployment_value(text.to_string());
        state.view_revision = state.view_revision.wrapping_add(1);
        drop(state);
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_deploy_contract(move |owner| {
        {
            let mut state = held.lock().unwrap();
            if state.transition_pending() {
                return;
            }
            let Some(doc_index) = document_index(&state, owner.as_str()) else { return };
            if state.documents[doc_index].contract_view.target.is_some() {
                return;
            }
            state.select_document(doc_index as i32);
        }
        if let Some(ui) = weak.upgrade() {
            ui.global::<super::Logic>().invoke_deploy_contract();
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>().on_read(move |owner| {
        execute(
            weak.clone(),
            held.clone(),
            rt.clone(),
            owner.to_string(),
            false,
        )
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>().on_send(move |owner| {
        execute(
            weak.clone(),
            held.clone(),
            rt.clone(),
            owner.to_string(),
            true,
        )
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>().on_read_slot(move |owner| {
        read_storage(weak.clone(), held.clone(), rt.clone(), owner.to_string())
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>()
        .on_trace(move |owner| trace(weak.clone(), held.clone(), rt.clone(), owner.to_string()));
    for failed in [false, true] {
        let weak = ui.as_weak();
        let held = state.clone();
        let rt = runtime.clone();
        let callback = move |owner: slint::SharedString| {
            super::native_trace::load_owned(weak.clone(), held.clone(), rt.clone(), owner.to_string(), failed);
        };
        if failed {
            ui.global::<ContractLogic>().on_debug_call(callback);
        } else {
            ui.global::<ContractLogic>().on_debug_result(callback);
        }
    }
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>().on_refresh_variables(move |owner| {
        read_variables(weak.clone(), held.clone(), rt.clone(), owner.to_string())
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_mapping_edited(move |owner, variable, key| {
        if key.len() > 512 || variable.len() > 256 {
            return;
        }
        edit_view(&mut held.lock().unwrap(), owner.as_str(), |view| {
            view.mapping_variable = variable.to_string();
            view.mapping_keys = vec![key.to_string()];
            view.mapping_result = None;
            view.mapping_error.clear();
        });
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<ContractLogic>().on_mapping_key_edited(move |owner, variable, index, key| {
        let Ok(index) = usize::try_from(index) else { return };
        if key.len() > 512 || variable.len() > 256 || index >= 8 {
            return;
        }
        edit_view(&mut held.lock().unwrap(), owner.as_str(), |view| {
            if view.mapping_variable != variable.as_str() {
                view.mapping_variable = variable.to_string();
                view.mapping_keys.clear();
            }
            if view.mapping_keys.len() <= index {
                view.mapping_keys.resize(index + 1, String::new());
            }
            view.mapping_keys[index] = key.to_string();
            view.mapping_result = None;
            view.mapping_error.clear();
        });
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<ContractLogic>().on_read_mapping(move |owner| {
        let slot = {
            let mut state = held.lock().unwrap();
            let Some(index) = document_index(&state, owner.as_str()) else { return };
            let doc = &state.documents[index];
            if let Some(reason) = storage_identity_block_reason(&state, doc) {
                state.documents[index].contract_view.storage_status = reason.into();
                drop(state);
                super::paint(&weak, &held);
                return;
            }
            if doc.contract_view.storage_busy {
                return;
            }
            let variable = open_mapping(&state, doc).map(|(label, _)| label).unwrap_or_else(|| doc.contract_view.mapping_variable.clone());
            state.documents[index].contract_view.mapping_variable = variable;
            let doc = &state.documents[index];
            let view = &doc.contract_view;
            let layout = doc.contract_name().and_then(|name| state.storage_layouts.get(name)).map(super::storage_layout::Layout::from_json);
            let result = layout.map(|layout| layout.and_then(|layout| {
                let depth = layout.mapping_keys(&view.mapping_variable).len();
                // The control API sends all keys of an entry in one text.
                let keys = match view.mapping_keys.as_slice() {
                    [text] if depth > 1 && text.contains(',') => text.split(',').map(|key| key.trim().to_string()).collect(),
                    keys => keys.to_vec(),
                };
                if keys.len() > depth.max(1) {
                    return Err(format!("{} takes {depth} key(s).", view.mapping_variable));
                }
                let entry = layout.mapping_entry(&view.mapping_variable, &keys)?;
                Ok((entry, layout, keys))
            }));
            match result {
                Some(Ok((entry, layout, keys))) => {
                    let view = &mut state.documents[index].contract_view;
                    view.slot = format!("{:#x}", entry.slot);
                    view.mapping_keys = keys;
                    view.storage_generation = view.storage_generation.wrapping_add(1);
                    view.storage_busy = false;
                    view.target.clone().map(|target| (target, view.storage_generation, entry, layout))
                }
                Some(Err(error)) => {
                    let view = &mut state.documents[index].contract_view;
                    view.mapping_result = None;
                    view.mapping_error = error.clone();
                    view.storage_status = error;
                    None
                }
                None => {
                    state.documents[index].contract_view.storage_status = "No storage layout in this build.".into();
                    None
                }
            }
        };
        if let Some(expected) = slot {
            read_storage_for(weak.clone(), held.clone(), rt.clone(), owner.to_string(), Some(expected));
        } else {
            super::paint(&weak, &held);
        }
    });
    let weak = ui.as_weak();
    ui.global::<ContractLogic>().on_save_output(move |_, text| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<super::Logic>().invoke_save_output(text);
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<super::Logic>().on_open_storage(move || {
        edit_view(&mut held.lock().unwrap(), "", |view| view.section = 1);
        super::paint(&weak, &held);
    });
    // The old toolbar callbacks share the typed service, not a second cast/signing path.
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<super::Logic>().on_simulate_call(move || {
        execute(weak.clone(), held.clone(), rt.clone(), String::new(), false)
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<super::Logic>()
        .on_send_call(move || execute(weak.clone(), held.clone(), rt.clone(), String::new(), true));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<super::Logic>().on_read_storage(move || {
        read_storage(weak.clone(), held.clone(), rt.clone(), String::new())
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<super::Logic>()
        .on_trace(move || trace(weak.clone(), held.clone(), runtime.clone(), String::new()));
}

#[derive(Clone)]
struct CallStamp {
    document: String,
    target: Target,
    generation: u64,
    revision: u64,
}

fn call_is_current(view: &ContractView, stamp: &CallStamp) -> bool {
    view.call_generation == stamp.generation
        && view.revision == stamp.revision
        && view.target.as_ref() == Some(&stamp.target)
}

fn import_is_current(state: &DesktopState, workspace_epoch: u64, network_epoch: u64, chain: u64) -> bool {
    state.active && !state.transition_pending() && state.workspace_ready
        && state.workspace_epoch == workspace_epoch && state.network_epoch == network_epoch
        && state.fork_chain_id == Some(chain)
}

/// `contracts.import`: a verified contract by address, bound to a new tab.
pub fn import(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, address: String) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready {
            return;
        }
        match state.fork_chain_id {
            None => {
                state.notice = "Importing verified source needs a fork of a public chain. Set one in Compiler and libraries > Network.".into();
                None
            }
            Some(chain) => {
                state.notice = format!("Looking up {address} on Sourcify…");
                Some((state.workspace.clone(), state.rpc.clone(), chain, state.workspace_epoch, state.network_epoch))
            }
        }
    };
    super::paint(&weak, &held);
    let Some((workspace, rpc, chain, epoch, network_epoch)) = prepared else { return };
    runtime.spawn(async move {
        let result = super::contract_import::fetch(&workspace, &rpc, chain, &address).await;
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut state = held.lock().unwrap();
                if !import_is_current(&state, epoch, network_epoch, chain) {
                    return;
                }
                match result {
                    Ok(imported) => {
                        state.notice = format!("Imported {} from {}.", imported.contract.name, imported.origin);
                        state.open_import(imported);
                    }
                    Err(error) => state.notice = error,
                }
            }
            super::paint(&weak, &held);
        });
    });
}

/// Reads the proxy slots of a freshly attached address and records which
/// code it runs. Calls are not redirected; the note names the implementation.
pub fn check_proxy(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, owner: String, address: String, revision: u64, rpc: String) {
    runtime.spawn(async move {
        let result = super::proxy::detect(&rpc, &address, "latest").await;
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut state = held.lock().unwrap();
                let Some(index) = document_index(&state, &owner) else { return };
                let view = &mut state.documents[index].contract_view;
                if view.revision != revision || view.target.as_ref().map(|target| target.address.as_str()) != Some(address.as_str()) {
                    return;
                }
                view.proxy_note = match result {
                    Ok(Some(proxy)) => proxy.describe(&address),
                    Ok(None) => "Not a recognised proxy (EIP-1967, beacon, legacy OpenZeppelin or EIP-1167 clone).".into(),
                    Err(error) => format!("Could not check for a proxy: {error}"),
                };
                state.view_revision = state.view_revision.wrapping_add(1);
            }
            super::paint(&weak, &held);
        });
    });
}

fn functions_for<'a>(
    state: &'a DesktopState,
    doc: &Document,
) -> &'a [super::session::FunctionInfo] {
    state.document_artifact(doc).map(|contract| contract.functions.as_slice()).unwrap_or(&[])
}

/// Full ABI entry of the tab's selected function, for typed request fields.
fn abi_function(state: &DesktopState, doc: &Document) -> Option<ethers::abi::Function> {
    let selected = functions_for(state, doc).get(doc.contract_view.selected_function as usize)?;
    let signature = format!("{}({})", selected.name, selected.params.iter().map(|(_, kind)| kind.as_str()).collect::<Vec<_>>().join(","));
    let contract = state.document_artifact(doc)?;
    use ethers::abi::FunctionExt;
    contract.abi.functions().find(|function| function.abi_signature() == signature).cloned()
}

/// Why Send (or Simulate) cannot start for this document right now, or None.
/// The button, `contracts.view` and the executor all use this one check, so
/// "can send" never disagrees with what a click does.
pub fn call_block_reason(state: &DesktopState, doc: &Document, send: bool) -> Option<&'static str> {
    if state.transition_pending() || !state.workspace_ready {
        return Some("Wait for the workspace to finish loading or the pending confirmation.");
    }
    if state.send_busy || state.deploy_busy || state.wallet_busy {
        return Some("Wait for the current wallet, confirmation or transaction operation.");
    }
    if let Some(reason) = state.artifact_block_reason(doc.contract_name()) {
        return Some(reason);
    }
    if state.document_artifact(doc).is_none() {
        return Some("The document's artifact is missing or changed. Select the artifact and attach again.");
    }
    let view = &doc.contract_view;
    let Some(target) = view.target.as_ref() else {
        return Some("This tab has no deployment. Choose a deployment (deployments.select) or Attach an address in Details.");
    };
    if target.artifact_id.as_ref() != doc.artifact_id.as_ref() || target.contract != doc.contract_name().unwrap_or_default() {
        return Some("The attached target belongs to a different artifact. Attach it again.");
    }
    if target.network_epoch != state.network_epoch {
        return Some("This deployment belongs to an earlier network context. Deploy or attach it again.");
    }
    let Some(selected) = functions_for(state, doc).get(view.selected_function as usize) else {
        return Some("Select a function first.");
    };
    let read_only = ["view", "pure"].contains(&selected.mutability.as_str());
    if send {
        if read_only {
            return Some("Read-only functions use Read, not Send.");
        }
        match state.wallet_key.as_deref() {
            None => return Some("Unlock a local keystore or choose an Anvil development account before Send."),
            // A Source profile runs the real chain id: a keystore signature
            // would be valid on the real network, so only dev keys and
            // impersonation may send.
            Some(key) => {
                if let Some(reason) = state.signer_block_reason(key) {
                    return Some(reason);
                }
            }
        }
        if !state.owned_node.as_ref().is_some_and(|node| node.valid()) {
            return Some("The owned local Anvil node is unavailable; signing is disabled.");
        }
    }
    if state.known_execution_chain_id().is_none() {
        return Some("The node's chain id is not known yet. Wait for the workspace to finish loading before reading or sending.");
    }
    None
}

fn execute(
    weak: Weak<MainWindow>,
    held: State,
    runtime: tokio::runtime::Handle,
    owner: String,
    send: bool,
) {
    let prepared = (|| -> Result<_, String> {
        let mut state = held.lock().unwrap();
        let index = document_index(&state, &owner).ok_or("Open a contract document first.")?;
        let doc = &state.documents[index];
        if let Some(reason) = call_block_reason(&state, doc, send) {
            return Err(reason.into());
        }
        let view = &doc.contract_view;
        let target = view.target.clone().expect("checked by call_block_reason");
        let selected = functions_for(&state, doc).get(view.selected_function as usize).expect("checked by call_block_reason");
        let signature = format!(
            "{}({})",
            selected.name,
            selected
                .params
                .iter()
                .map(|(_, kind)| kind.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        let abi = state.document_artifact(doc)
            .ok_or("The document's artifact is missing or changed.")?
            .abi
            .clone();
        let request = super::contract_service::prepare(
            &target.contract,
            &target.address,
            &signature,
            &abi,
            &view.arguments,
            &view.value,
            &state.wallet_address,
            state.workspace_epoch,
            state.network_epoch,
            state.rpc.clone(),
            state.known_execution_chain_id().ok_or("The node's chain id is not known yet. Wait for the workspace to finish loading before reading or sending.")?,
        )?;
        let (key, owned, lease) = if send {
            let owned = state
                .owned_node
                .clone()
                .filter(|node| node.valid())
                .ok_or("The owned local Anvil node is unavailable; signing is disabled.")?;
            let key = state.wallet_key.clone().ok_or(
                "Unlock a local keystore or choose an Anvil development account before Send.",
            )?;
            let lease = state.mutation_gate.try_acquire().ok_or(
                "Another local chain mutation is in progress. Wait for it to finish before sending.",
            )?;
            (Some(key), Some(owned), Some(lease))
        } else {
            (None, None, None)
        };
        let doc = &mut state.documents[index];
        doc.contract_view.call_generation = doc.contract_view.call_generation.wrapping_add(1);
        doc.contract_view.call_status = if send {
            "Submitting transaction…"
        } else {
            "Reading pinned contract state…"
        }
        .into();
        let stamp = CallStamp {
            document: doc.id.clone(),
            target,
            generation: doc.contract_view.call_generation,
            revision: doc.contract_view.revision,
        };
        doc.contract_view.reverted_call = None;
        let token = state.begin_request(
            super::jobs::Operation::Call,
            if send { "send call" } else { "simulate call" },
            false,
        );
        if let Some(job) = state.jobs.iter_mut().find(|job| job.id == token.id) {
            job.document = Some(stamp.document.clone());
        }
        state.last_call_job = Some(token.id);
        state.send_busy = true;
        Ok((stamp, request, key, token, owned, lease))
    })();
    let (stamp, request, key, token, owned, lease) = match prepared {
        Ok(value) => value,
        Err(error) => {
            let mut state = held.lock().unwrap();
            state.last_call_job = None;
            state.last_call_rejection = Some(error.clone());
            state.notice = error;
            drop(state);
            super::paint(&weak, &held);
            return;
        }
    };
    super::paint(&weak, &held);
    // Replay as the signer: msg.sender changes which require fails. Only the
    // public address is copied, never the key.
    let mut replay = request.call.clone();
    // What History needs to repeat this call; filled in when it finishes.
    let record = {
        let state = held.lock().unwrap();
        history::Entry {
            time: history::now(),
            kind: if key.is_some() { "send" } else { "simulate" }.into(),
            contract: request.context.contract.clone(),
            address: request.context.address.clone(),
            function: request.context.signature.clone(),
            arguments: document_index(&state, &stamp.document).map(|index| state.documents[index].contract_view.arguments.clone()).unwrap_or_default(),
            value: request.call["value"].as_str().and_then(|hex| u128::from_str_radix(hex.trim_start_matches("0x"), 16).ok()).unwrap_or(0).to_string(),
            from: state.wallet_address.clone(),
            data: request.call["data"].as_str().unwrap_or("").to_string(),
            ..Default::default()
        }
    };
    let workspace = held.lock().unwrap().workspace.clone();
    if replay.get("from").is_none() {
        let from = held.lock().unwrap().wallet_address.clone();
        if !from.is_empty() {
            replay["from"] = Value::String(from);
        }
    }
    runtime.spawn(async move {
        let _lease = lease;
        let label = format!("before {}.{}", request.context.contract, request.context.signature);
        let point = if key.is_some() { super::chain_tools::snapshot(&request.rpc).await.ok() } else { None };
        let sent = key.is_some();
        let rpc = request.rpc.clone();
        let result = match key {
            Some(key) => super::contract_service::send(request, key, owned.unwrap()).await,
            None => super::contract_service::simulate(request).await,
        };
        let head = if sent { super::chain_tools::block_number(&rpc).await.ok() } else { None };
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            let summary = result.as_ref().map(|result| result.simple.clone()).map_err(Clone::clone);
            let tx = result.as_ref().ok().and_then(|result| result.context.request.get("transactionHash").and_then(Value::as_str).map(str::to_string));
            state.finish_request(&token, &summary, tx.clone());
            if let Some((id, block)) = point {
                let keys = state.current_deployment_keys();
                state.push_timeline(id, block, label, keys);
            }
            let mut record = record;
            record.tx = tx.clone().unwrap_or_default();
            record.network = state.network_identity.as_ref().map(|identity| identity.key());
            match &result {
                Ok(result) => {
                    record.status = match call_outcome(result) {
                        CallOutcome::Unknown => "unknown",
                        CallOutcome::Pending => "pending",
                        CallOutcome::Reverted => "reverted",
                        CallOutcome::RpcError => "failed",
                        CallOutcome::Simulation | CallOutcome::Confirmed => "ok",
                    }.into();
                    record.summary = history::summarize(&result.simple);
                }
                Err(error) => {
                    record.status = if error.starts_with(super::contract_service::REVERTED_BEFORE_SENDING) { "reverted" } else { "failed" }.into();
                    record.summary = history::summarize(error);
                }
            }
            if let Err(error) = history::append(&workspace, &record) {
                state.push_log(format!("Could not save history: {error}"));
            }
            if let Ok(result) = &result {
                let status = match call_outcome(result) {
                    CallOutcome::Unknown => Some("unknown"),
                    CallOutcome::Pending => Some("pending"),
                    CallOutcome::Reverted | CallOutcome::RpcError => Some("failed"),
                    CallOutcome::Simulation | CallOutcome::Confirmed => None,
                };
                if let Some(status) = status {
                    if let Some(job) = state.jobs.iter_mut().find(|job| job.id == token.id) { job.status = status.into(); }
                }
            }
            if state.workspace_epoch == token.workspace_epoch && state.network_epoch == token.network_epoch {
                state.send_busy = false;
                if let Some(block) = head { state.block_number = block; }
                state.status_left = format!("{} {}.{}: {}", if sent { "Send" } else { "Simulate" }, record.contract, record.function, record.status);
                if let Some(tx) = tx { state.last_tx = tx; }
                if state.active {
                    if let Some(doc) = state.documents.iter_mut().find(|doc| doc.id == stamp.document) {
                        if call_is_current(&doc.contract_view, &stamp) {
                            match result {
                                Ok(result) => {
                                    doc.contract_view.call_status = call_status(call_outcome(&result)).into();
                                    doc.contract_view.result = Some(result);
                                    doc.contract_view.result_generation = stamp.generation;
                                    doc.contract_view.result_revision = stamp.revision;
                                    doc.contract_view.result_view = 0;
                                    doc.contract_view.interact_view = 1;
                                }
                                Err(error) if error.starts_with(super::contract_service::REVERTED_BEFORE_SENDING) => {
                                    doc.contract_view.call_status = error;
                                    doc.contract_view.reverted_call = Some(replay);
                                }
                                Err(error) => doc.contract_view.call_status = format!("Last attempt failed: {error}\nPrevious completed result, if any, is unchanged."),
                            }
                        }
                    }
                    state.restore_contract_view();
                }
            }
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

fn storage_is_current(view: &ContractView, generation: u64, target: &Target, slot: &str) -> bool {
    view.storage_generation == generation
        && view.slot == slot
        && view.target.as_ref() == Some(target)
}

fn read_storage(
    weak: Weak<MainWindow>,
    held: State,
    runtime: tokio::runtime::Handle,
    owner: String,
) {
    read_storage_for(weak, held, runtime, owner, None);
}

fn read_storage_for(
    weak: Weak<MainWindow>,
    held: State,
    runtime: tokio::runtime::Handle,
    owner: String,
    mapping: Option<(Target, u64, super::storage_layout::MappingEntry, super::storage_layout::Layout)>,
) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready {
            return;
        }
        let Some(index) = document_index(&state, &owner) else {
            return;
        };
        if let Some(reason) = storage_identity_block_reason(&state, &state.documents[index]) {
            state.documents[index].contract_view.storage_status = reason.into();
            drop(state);
            super::paint(&weak, &held);
            return;
        }
        if mapping.as_ref().is_some_and(|(target, generation, ..)| {
            let view = &state.documents[index].contract_view;
            view.target.as_ref() != Some(target) || view.storage_generation != *generation
        }) {
            return;
        }
        let network = state.network_epoch;
        let epoch = state.workspace_epoch;
        let rpc = state.rpc.clone();
        let doc = &mut state.documents[index];
        let Some(target) = doc
            .contract_view
            .target
            .clone()
            .filter(|target| target.network_epoch == network)
        else {
            return;
        };
        let view = &mut doc.contract_view;
        if view.storage_busy { return; }
        view.storage_generation = view.storage_generation.wrapping_add(1);
        view.storage_busy = true;
        view.storage_status = "Reading the selected slot at a pinned block…".into();
        view.mapping_result = None;
        view.mapping_error.clear();
        (
            doc.id.clone(),
            epoch,
            network,
            rpc,
            target,
            view.slot.clone(),
            view.storage_generation,
        )
    };
    let (id, epoch, network, rpc, target, slot, generation) = prepared;
    super::paint(&weak, &held);
    runtime.spawn(async move {
        let result = super::contract_service::storage(&rpc, &target.address, &slot).await;
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if !state.active || state.workspace_epoch != epoch || state.network_epoch != network {
                return;
            }
            if let Some(index) = state.documents.iter().position(|doc| doc.id == id) {
                let reason = storage_identity_block_reason(&state, &state.documents[index]);
                let view = &mut state.documents[index].contract_view;
                if storage_is_current(view, generation, &target, &slot) {
                    view.storage_busy = false;
                    if let Some(reason) = reason {
                        view.storage.clear();
                        view.storage_raw = None;
                        view.storage_status = reason.into();
                    } else {
                        match result {
                            Ok((text, raw)) => {
                                view.mapping_result = mapping.and_then(|(_, _, entry, layout)| {
                                    let word = raw["data"]["value"].as_str()?.parse().ok()?;
                                    let (value, note) = layout.entry_value(&entry.type_id, word);
                                    Some((entry.path, value, note))
                                });
                                view.storage = text;
                                view.storage_raw = Some(raw);
                                view.storage_status = "Pinned slot read complete.".into();
                            }
                            Err(error) => {
                                view.storage_status = format!("Slot read failed: {error}");
                                if mapping.is_some() {
                                    view.mapping_error = view.storage_status.clone();
                                }
                            }
                        }
                    }
                }
            }
            state.restore_contract_view();
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

/// Read every base slot named in the storage layout, then dynamic array
/// elements, at one block; decode by type into the variable list.
pub(super) fn read_variables(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, owner: String) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready {
            return;
        }
        let Some(index) = document_index(&state, &owner) else { return };
        let network = state.network_epoch;
        let epoch = state.workspace_epoch;
        let rpc = state.rpc.clone();
        if let Some(reason) = storage_identity_block_reason(&state, &state.documents[index]) {
            let view = &mut state.documents[index].contract_view;
            view.variables_generation = view.variables_generation.wrapping_add(1);
            view.variables_busy = false;
            view.variables.clear();
            view.variables_status = reason.into();
            drop(state);
            super::paint(&weak, &held);
            return;
        }
        let raw_layout = state.documents[index]
            .contract_name()
            .and_then(|name| state.storage_layouts.get(name)).cloned();
        let layout = raw_layout.as_ref().map(super::storage_layout::Layout::from_json);
        let doc = &mut state.documents[index];
        let Some(target) = doc.contract_view.target.clone().filter(|target| target.network_epoch == network) else { return };
        let view = &mut doc.contract_view;
        if view.variables_busy {
            return;
        }
        let layout = match layout {
            Some(Ok(layout)) if !layout.is_empty() => layout,
            Some(Ok(_)) => {
                view.variables_status = "This contract declares no state variables.".into();
                view.variables.clear();
                return;
            }
            _ => {
                view.variables_status = "No storage layout in this build. Recompile, then refresh.".into();
                return;
            }
        };
        view.variables_generation = view.variables_generation.wrapping_add(1);
        view.variables_busy = true;
        view.variables_status = "Reading state variables…".into();
        (doc.id.clone(), rpc, target, layout, raw_layout.expect("parsed layout"), view.variables_generation, epoch, network)
    };
    let (id, rpc, target, layout, raw_layout, generation, epoch, network) = prepared;
    super::paint(&weak, &held);
    runtime.spawn(async move {
        let result = super::contract_service::storage_words(&rpc, &target.address, &layout).await;
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if !state.active || state.workspace_epoch != epoch || state.network_epoch != network {
                return;
            }
            if let Some(index) = state.documents.iter().position(|doc| doc.id == id) {
                let current = variables_read_is_current(&state, &state.documents[index], generation, &target, &raw_layout);
                let view = &mut state.documents[index].contract_view;
                if view.variables_generation == generation && view.target.as_ref() == Some(&target) {
                    view.variables_busy = false;
                    if !current {
                        view.variables.clear();
                        view.variables_status = "The artifact or storage layout changed. Select the artifact and refresh again.".into();
                    } else {
                        match result {
                            Ok((words, block)) => {
                                let read = |slot: ethers::types::U256| words.get(&slot).copied();
                                view.variables = layout.decode(&read);
                                view.variables_status = format!("{} variable(s) at block {block}.", view.variables.len());
                            }
                            Err(error) => view.variables_status = format!("Storage read failed: {error}"),
                        }
                    }
                }
            }
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

fn trace(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, owner: String) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready {
            return;
        }
        let Some(index) = document_index(&state, &owner) else {
            return;
        };
        let rpc = state.rpc.clone();
        let epoch = state.workspace_epoch;
        let network = state.network_epoch;
        let doc = &mut state.documents[index];
        let generation = doc.contract_view.result_generation;
        let Some(result) = doc.contract_view.result.as_mut() else {
            return;
        };
        if matches!(result.trace, TraceState::Loading) {
            return;
        }
        result.trace = TraceState::Loading;
        (
            doc.id.clone(),
            epoch,
            network,
            rpc,
            result.clone(),
            generation,
        )
    };
    let (id, epoch, network, rpc, result, generation) = prepared;
    super::paint(&weak, &held);
    runtime.spawn(async move {
        let trace = super::contract_service::trace(&rpc, &result).await;
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if !state.active || state.workspace_epoch != epoch || state.network_epoch != network {
                return;
            }
            if let Some(view) = state
                .documents
                .iter_mut()
                .find(|doc| doc.id == id)
                .map(|doc| &mut doc.contract_view)
            {
                if view.result_generation == generation {
                    if let Some(current) = view.result.as_mut() {
                        current.trace = match trace {
                            Ok(text) => TraceState::Ready(text),
                            Err(reason) => TraceState::Unavailable(reason),
                        };
                    }
                }
            }
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

/// The mapping whose key fields are open, and its key types: the chosen one, or
/// the only one there is.
fn open_mapping(state: &DesktopState, doc: &Document) -> Option<(String, Vec<String>)> {
    let view = &doc.contract_view;
    let mut mappings = view.variables.iter().filter(|variable| variable.type_label.starts_with("mapping("));
    let label = if view.mapping_variable.is_empty() {
        let only = mappings.next()?.label.clone();
        mappings.next().is_none().then_some(only)?
    } else {
        view.mapping_variable.clone()
    };
    let layout = super::storage_layout::Layout::from_json(state.storage_layouts.get(doc.contract_name()?)?).ok()?;
    let kinds = layout.mapping_keys(&label);
    (!kinds.is_empty()).then_some((label, kinds))
}

pub fn presentation(state: &DesktopState, doc: &Document) -> ContractViewData {
    let view = &doc.contract_view;
    let (mapping_variable, mapping_kinds) = open_mapping(state, doc).unwrap_or_default();
    let mapping_keys = mapping_kinds
        .into_iter()
        .enumerate()
        .map(|(index, kind)| super::MappingKey { kind: kind.into(), value: view.mapping_keys.get(index).cloned().unwrap_or_default().into() })
        .collect();
    let functions = functions_for(state, doc);
    let function = functions.get(view.selected_function as usize);
    let storage_reason = storage_identity_block_reason(state, doc);
    let mapping_result = view.mapping_result.as_ref().filter(|_| storage_reason.is_none());
    let ready = state.workspace_ready
        && !state.transition_pending()
        && !state.send_busy
        && !state.deploy_busy;
    let mut data = ContractViewData {
        contract_name: doc.contract_name().unwrap_or(&doc.title).into(),
        functions: super::model(
            functions
                .iter()
                .map(|function| ContractFunction {
                    name: function.name.clone().into(),
                    inputs: function.inputs.clone().into(),
                    mutability: function.mutability.clone().into(),
                })
                .collect(),
        ),
        selected_function: view.selected_function,
        selected_name: function
            .map(|function| format!("{}({})", function.name, function.inputs))
            .unwrap_or_default()
            .into(),
        mutability: function
            .map(|function| function.mutability.as_str())
            .unwrap_or_default()
            .into(),
        call_busy: state.send_busy,
        has_result: view.result.is_some(),
        can_debug_call: view.reverted_call.is_some(),
        storage_busy: view.storage_busy,
        can_read_storage: ready && storage_reason.is_none(),
        call_status: view.call_status.clone().into(),
        call_note: view.call_status.clone().into(),
        signer: signer_label(state).into(),
        read_reason: call_block_reason(state, doc, false).unwrap_or_default().into(),
        send_reason: call_block_reason(state, doc, true).unwrap_or_default().into(),
        storage_status: storage_reason.unwrap_or(&view.storage_status).into(),
        can_read: call_block_reason(state, doc, false).is_none(),
        send_enabled: call_block_reason(state, doc, true).is_none(),
        section: view.section,
        result_view: view.result_view,
        interact_view: view.interact_view,
        target_bound: view.target.is_some(),
        address: view
            .target
            .as_ref()
            .map(|target| target.address.as_str())
            .unwrap_or_default()
            .into(),
        target_note: if view.target.is_some() {
            "Target is bound to this tab. Details holds the full address."
        } else {
            "Choose a deployment, or attach an address in Details."
        }
        .into(),
        arguments: view.arguments.clone().into(),
        value: view.value.clone().into(),
        value_amount: view.value_amount.clone().into(),
        value_unit: view.value_unit,
        value_error: view.value_error.clone().into(),
        fields: super::model(
            abi_function(state, doc)
                .map(|function| super::request_form::fields(&function, &view.arguments))
                .unwrap_or_default()
                .into_iter()
                .map(|field| super::RequestField {
                    amount: field.amount,
                    name: field.name.into(),
                    kind: field.kind.into(),
                    value: field.value.into(),
                    hint: field.hint.into(),
                    placeholder: field.placeholder.into(),
                    error: field.error.into(),
                })
                .collect(),
        ),
        slot: view.slot.clone().into(),
        attach_address: view.attach_address.clone().into(),
        storage_output: if storage_reason.is_none() { view.storage.clone() } else { String::new() }.into(),
        variables: super::model(
            view.variables
                .iter()
                .filter(|_| storage_reason.is_none())
                .map(|variable| super::StorageVariable {
                    label: variable.label.clone().into(),
                    kind: variable.type_label.clone().into(),
                    slot: if variable.offset > 0 { format!("{}+{}", variable.slot, variable.offset) } else { variable.slot.clone() }.into(),
                    value: super::address_book::annotate(&variable.value, &super::address_book::labels(state)).into(),
                    note: variable.note.clone().into(),
                    mapping: variable.type_label.starts_with("mapping("),
                })
                .collect(),
        ),
        variables_busy: view.variables_busy,
        variables_status: if let Some(reason) = storage_reason {
            reason.into()
        } else if view.variables.is_empty() && view.variables_status.is_empty() {
            "Open this tab to read every state variable.".into()
        } else {
            view.variables_status.clone()
        }
        .into(),
        mapping_keys: super::model(mapping_keys),
        mapping_variable: mapping_variable.into(),
        mapping_path: mapping_result.map(|(path, ..)| path.as_str()).unwrap_or_default().into(),
        mapping_value: mapping_result.map(|(_, value, _)| super::address_book::annotate(value, &super::address_book::labels(state))).unwrap_or_default().into(),
        mapping_note: mapping_result.map(|(.., note)| note.as_str()).unwrap_or_default().into(),
        mapping_error: view.mapping_error.clone().into(),
        functions_scroll_y: view.scroll.get("functions").copied().unwrap_or(0.0),
        request_scroll_y: view.scroll.get("request").copied().unwrap_or(0.0),
        details_scroll_y: view.scroll.get("details").copied().unwrap_or(0.0),
        result_scroll_y: view
            .scroll
            .get(match view.result_view {
                1 => "result-raw",
                2 => "result-trace",
                _ => "result-simple",
            })
            .copied()
            .unwrap_or(0.0),
        storage_scroll_y: view.scroll.get("storage").copied().unwrap_or(0.0),
        function_width: view.function_width,
        result_height: view.result_height,
        details: format!(
            "Contract: {}\nAddress: {}\nNetwork epoch: {}\nDocument: {}{}{}",
            doc.contract_name().unwrap_or(&doc.title),
            view.target
                .as_ref()
                .map(|target| target.address.as_str())
                .unwrap_or("not attached"),
            view.target
                .as_ref()
                .map(|target| target.network_epoch)
                .unwrap_or(state.network_epoch),
            doc.id,
            if view.abi_origin.is_empty() { String::new() } else { format!("\nABI: {}", view.abi_origin) },
            if view.proxy_note.is_empty() { String::new() } else { format!("\nProxy: {}", view.proxy_note) },
        )
        .into(),
        ..Default::default()
    };
    if view.target.is_none() {
        let deploy = super::deployment_presentation(state, doc);
        data.constructor_fields = super::model(
            (0..slint::Model::row_count(&deploy.fields))
                .filter_map(|index| slint::Model::row_data(&deploy.fields, index))
                .map(|field| super::RequestField {
                    name: field.name,
                    kind: field.kind,
                    value: field.value,
                    hint: field.hint,
                    placeholder: field.placeholder,
                    error: field.error,
                    amount: false,
                })
                .collect(),
        );
        // Field errors already sit under each field; one line says what is left.
        let incomplete = (0..slint::Model::row_count(&data.constructor_fields))
            .filter_map(|index| slint::Model::row_data(&data.constructor_fields, index))
            .any(|field| field.value.is_empty() || !field.error.is_empty());
        data.deploy_reason = if !deploy.ready && incomplete {
            if (0..slint::Model::row_count(&data.constructor_fields))
                .filter_map(|index| slint::Model::row_data(&data.constructor_fields, index))
                .any(|field| !field.error.is_empty())
            {
                "Correct the constructor argument marked in red to deploy.".into()
            } else {
                "Fill in each constructor argument to deploy.".into()
            }
        } else {
            deploy.block_reason
        };
        data.deploy_note = deploy.note;
        data.deploy_ready = deploy.ready;
        data.deploy_busy = deploy.busy;
        data.deploy_value = deploy.value;
        data.deploy_value_error = deploy.value_error;
        data.deploy_payable = doc
            .contract_name()
            .and_then(|name| state.contracts.iter().find(|item| item.name == name))
            .and_then(|item| item.constructor.as_ref())
            .is_some_and(|spec| spec.payable);
    }
    let labels = super::address_book::labels(state);
    if let Some(result) = &view.result {
        let block = &result.context.source["block"]["number"];
        let block = block.as_str().map(str::to_string)
            .unwrap_or_else(|| if block.is_null() { "unavailable".into() } else { block.to_string() });
        data.result_context = format!(
            "Last result{} · {} · {}\nTarget: {} · Pinned block: {}",
            if view.result_revision == view.revision { "" } else { " (inputs changed since)" },
            result.context.contract,
            result.context.signature,
            result.context.address,
            block,
        ).into();
        let outcome = call_outcome(result);
        let read_only = {
            use ethers::abi::{FunctionExt, StateMutability};
            result.abi.functions().any(|function| function.abi_signature() == result.context.signature && matches!(function.state_mutability, StateMutability::View | StateMutability::Pure))
        };
        let (status, tone) = match outcome {
            CallOutcome::Simulation if read_only => ("Value read", 1),
            CallOutcome::Simulation => ("It would succeed. Nothing was sent.", 1),
            CallOutcome::Confirmed => ("Transaction confirmed", 1),
            CallOutcome::Reverted => ("Transaction reverted", 2),
            CallOutcome::Pending => ("Sent, not in a block yet", 0),
            CallOutcome::Unknown => ("Outcome unknown. Check the chain before sending again.", 2),
            CallOutcome::RpcError => ("The call failed", 2),
        };
        data.result_status = status.into();
        data.result_tone = tone;
        let height = block.strip_prefix("0x").and_then(|hex| u64::from_str_radix(hex, 16).ok()).map(|number| number.to_string()).unwrap_or(block.clone());
        // A receipt names its own block; a call ran on the pinned one.
        data.result_caption = format!(
            "{}.{}{}{}",
            result.context.contract,
            result.context.signature,
            if outcome == CallOutcome::Simulation { format!(" at block {height}") } else { String::new() },
            if view.result_revision == view.revision { "" } else { " (inputs changed since)" },
        ).into();
        let said = result.simple.split_once('\n').filter(|(first, _)| first.starts_with("Transaction status: ")).map_or(result.simple.as_str(), |(_, rest)| rest);
        data.result_body = super::address_book::annotate(said, &labels).into();
        // The result says this already, right beside it.
        if view.call_status == call_status(outcome) {
            data.call_note = "".into();
        }
        data.simple_output = super::address_book::annotate(
            &format!(
                "{}\n{}\nFunction: {}\nPinned block: {}\n\n{}",
                result.context.contract,
                result.context.address,
                result.context.signature,
                block,
                result.simple
            ),
            &labels,
        )
        .into();
        data.raw_output = serde_json::to_string_pretty(&serde_json::json!({"context":{"contract":result.context.contract,"address":result.context.address,"function":result.context.signature,"workspaceEpoch":result.context.workspace_epoch,"networkEpoch":result.context.network_epoch,"source":result.context.source},"request":result.context.request,"response":result.raw})).unwrap_or_default().into();
        data.trace_busy = matches!(result.trace, TraceState::Loading);
        data.trace_output = match &result.trace {
            TraceState::Empty => {
                "Trace is loaded on demand for this captured result. No transaction is sent.".into()
            }
            TraceState::Loading => "Tracing the captured context…".into(),
            TraceState::Ready(text) | TraceState::Unavailable(text) => {
                super::address_book::annotate(text, &labels).into()
            }
        };
    } else {
        data.simple_output = "No call result yet. Read or simulate a function.".into();
        data.raw_output = "No RPC result captured.".into();
        data.trace_output = "No captured call or transaction to trace.".into();
    }
    data
}

pub fn render_document(ui: &MainWindow, state: &DesktopState, doc: &Document) {
    let view = presentation(state, doc);
    project_legacy(ui, &view);
}

pub fn render(ui: &MainWindow, state: &DesktopState) {
    if let Some(index) = document_index(state, "") {
        render_document(ui, state, &state.documents[index]);
    } else {
        project_legacy(
            ui,
            &ContractViewData {
                selected_function: -1,
                ..Default::default()
            },
        );
    }
}

fn project_legacy(ui: &MainWindow, view: &ContractViewData) {
    let data = ui.global::<ContractData>();
    data.set_contract_name(view.contract_name.clone());
    data.set_functions(view.functions.clone());
    data.set_selected_function(view.selected_function);
    data.set_selected_name(view.selected_name.clone());
    data.set_mutability(view.mutability.clone());
    data.set_call_busy(view.call_busy);
    data.set_call_status(view.call_status.clone());
    data.set_storage_status(view.storage_status.clone());
    data.set_can_read(view.can_read);
    data.set_send_enabled(view.send_enabled);
    data.set_section(view.section);
    data.set_result_view(view.result_view);
    data.set_address(view.address.clone());
    data.set_target_bound(view.target_bound);
    data.set_target_note(view.target_note.clone());
    data.set_arguments(view.arguments.clone());
    data.set_value(view.value.clone());
    data.set_slot(view.slot.clone());
    data.set_attach_address(view.attach_address.clone());
    data.set_storage_output(view.storage_output.clone());
    data.set_details(view.details.clone());
    data.set_simple_output(view.simple_output.clone());
    data.set_raw_output(view.raw_output.clone());
    data.set_trace_output(view.trace_output.clone());
    data.set_trace_busy(view.trace_busy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_completion_requires_the_original_network_and_workspace() {
        let mut state = DesktopState::new(std::path::PathBuf::from("."), 1.0);
        state.active = true;
        state.workspace_ready = true;
        state.fork_chain_id = Some(1);
        let workspace_epoch = state.workspace_epoch;
        let network_epoch = state.network_epoch;
        assert!(import_is_current(&state, workspace_epoch, network_epoch, 1));
        state.network_epoch += 1;
        assert!(!import_is_current(&state, workspace_epoch, network_epoch, 1));
        state.network_epoch = network_epoch;
        state.fork_chain_id = Some(2);
        assert!(!import_is_current(&state, workspace_epoch, network_epoch, 1));
        state.fork_chain_id = Some(1);
        state.workspace_epoch += 1;
        assert!(!import_is_current(&state, workspace_epoch, network_epoch, 1));
    }

    #[test]
    fn call_status_keeps_unknown_and_pending_distinct_from_success() {
        use super::super::call_result::{CallResult, ResultContext, TraceState};
        let result = |request: Value, raw: Value| CallResult {
            context: ResultContext {
                contract: "Fixture".into(), address: "fixture".into(), signature: "f()".into(),
                request, workspace_epoch: 1, network_epoch: 1, source: Value::Null,
            },
            raw, abi: Default::default(), simple: String::new(), trace: TraceState::Empty,
        };
        let cases = [
            (serde_json::json!({"method":"eth_call"}), serde_json::json!({"result":"0x"}), CallOutcome::Simulation),
            (serde_json::json!({"submissionState":"confirmed"}), serde_json::json!({"result":{"status":"0x1"}}), CallOutcome::Confirmed),
            (serde_json::json!({"submissionState":"confirmed"}), serde_json::json!({"result":{"status":"0x0"}}), CallOutcome::Reverted),
            (serde_json::json!({"submissionState":"pending"}), Value::Null, CallOutcome::Pending),
            (serde_json::json!({"submissionState":"unknown"}), Value::Null, CallOutcome::Unknown),
            (serde_json::json!({"submissionState":"confirmed"}), serde_json::json!({"result":{}}), CallOutcome::Unknown),
            (serde_json::json!({"method":"eth_call"}), serde_json::json!({"error":{"code":-1}}), CallOutcome::RpcError),
        ];
        for (request, raw, expected) in cases {
            assert_eq!(call_outcome(&result(request, raw)), expected);
        }
        assert!(call_status(CallOutcome::Unknown).contains("before retrying"));
        assert!(call_status(CallOutcome::Pending).contains("pending"));
        assert!(call_status(CallOutcome::Simulation).contains("No transaction"));
    }

    #[test]
    fn result_presentation_keeps_original_owner_context() {
        use super::super::call_result::{CallResult, ResultContext, TraceState};
        let state = DesktopState::new(std::path::PathBuf::new(), 1.0);
        let mut doc = Document::new("Bank".into(), String::new(), 0);
        doc.contract_view.result = Some(CallResult {
            context: ResultContext {
                contract: "OriginalBank".into(), address: "0x1111111111111111111111111111111111111111".into(),
                signature: "balanceOf(address)".into(), request: serde_json::json!({"method":"eth_call"}),
                workspace_epoch: 1, network_epoch: 1, source: serde_json::json!({"block":{"number":"0x2"}}),
            },
            raw: serde_json::json!({"result":"0x"}), abi: Default::default(), simple: "fixture".into(), trace: TraceState::Empty,
        });
        let view = presentation(&state, &doc);
        let context = view.result_context.as_str();
        assert!(context.contains("Last result"));
        assert!(context.contains("OriginalBank"));
        assert!(context.contains("balanceOf(address)"));
        assert!(context.contains("0x1111111111111111111111111111111111111111"));
        assert!(context.contains("0x2"));
        assert!(view.simple_output.as_str().contains("Pinned block: 0x2"));
        assert!(!view.simple_output.as_str().contains("Pinned block: \"0x2\""));
    }

    fn target(address: &str) -> Target {
        Target {
            artifact_id: Some(super::super::contract_state::ArtifactId("bank".into())),
            contract: "Bank".into(),
            address: address.into(),
            deployment_id: Some(address.into()),
            network_epoch: 1,
        }
    }

    #[test]
    fn call_and_storage_completion_require_exact_owner_request_and_target() {
        let mut view = ContractView::new(Some(target("A")));
        view.call_generation = 2;
        view.revision = 4;
        let stamp = CallStamp {
            document: "bank-A".into(),
            target: target("A"),
            generation: 2,
            revision: 4,
        };
        assert!(call_is_current(&view, &stamp));
        view.target = Some(target("B"));
        assert!(!call_is_current(&view, &stamp));
        view.target = Some(target("A"));
        view.call_generation += 1;
        assert!(!call_is_current(&view, &stamp));
        view.storage_generation = 3;
        assert!(storage_is_current(&view, 3, &target("A"), "0"));
        view.slot = "1".into();
        assert!(!storage_is_current(&view, 3, &target("A"), "0"));
        assert!(!storage_is_current(&view, 2, &target("A"), "1"));
        assert!(!storage_is_current(&view, 3, &target("B"), "1"));
    }

    #[test]
    fn send_readiness_names_what_is_missing() {
        let mut state = DesktopState::new(std::path::PathBuf::from("."), 1.0);
        state.active = true;
        state.workspace_ready = true;
        state.build_state = super::super::session::BuildState::Ready;
        state.network_epoch = 1;
        state.contracts = vec![super::super::session::ContractItem {
            artifact_id: Some(super::super::contract_state::ArtifactId("bank".into())),
            abi: Default::default(),
            name: "Bank".into(),
            kind: "src".into(),
            functions: vec![
                super::super::session::FunctionInfo { name: "deposit".into(), inputs: String::new(), mutability: "payable".into(), params: Vec::new() },
                super::super::session::FunctionInfo { name: "owner".into(), inputs: String::new(), mutability: "view".into(), params: Vec::new() },
            ],
            bytecode: "0x6000".into(),
            constructor_sig: String::new(),
            constructor: None,
            constructor_error: None,
        }];
        let mut doc = Document::new("Bank".into(), "".into(), 0);
        doc.artifact_id = state.contracts[0].artifact_id.clone();
        doc.contract_view.selected_function = 0;
        // An artifact tab with a writable function but no deployment.
        assert!(call_block_reason(&state, &doc, true).unwrap().contains("no deployment"));
        assert!(call_block_reason(&state, &doc, false).unwrap().contains("no deployment"));
        let mut old = target("0x00000000000000000000000000000000000000aa");
        old.network_epoch = 0;
        doc.contract_view.target = Some(old);
        assert!(call_block_reason(&state, &doc, true).unwrap().contains("earlier network"));
        doc.contract_view.target = Some(target("0x00000000000000000000000000000000000000aa"));
        assert!(call_block_reason(&state, &doc, false).unwrap().contains("chain id"));
        state.network_identity = Some(super::super::network::NetworkIdentity {
            profile_id: String::new(), source_chain_id: None, fork_block: None,
            anchor_hash: None, execution_chain_id: 31337,
        });
        assert!(call_block_reason(&state, &doc, false).is_none(), "a bound tab can simulate when the node identity is known");
        let layout = serde_json::json!({"storage":[],"types":{}});
        state.storage_layouts.insert("Bank".into(), layout.clone());
        let captured = doc.contract_view.target.clone().unwrap();
        let generation = doc.contract_view.variables_generation;
        assert!(variables_read_is_current(&state, &doc, generation, &captured, &layout));
        state.storage_layouts.insert("Bank".into(), serde_json::json!({"storage":[{"label":"changed"}],"types":{}}));
        assert!(!variables_read_is_current(&state, &doc, generation, &captured, &layout));
        state.storage_layouts.insert("Bank".into(), layout.clone());
        doc.contract_view.target.as_mut().unwrap().artifact_id = None;
        assert!(storage_identity_block_reason(&state, &doc).is_some());
        assert!(!variables_read_is_current(&state, &doc, generation, &captured, &layout));
        assert!(call_block_reason(&state, &doc, false).unwrap().contains("different artifact"));
        doc.contract_view.target.as_mut().unwrap().artifact_id = doc.artifact_id.clone();
        state.contracts[0].artifact_id = Some(super::super::contract_state::ArtifactId("new-build".into()));
        assert!(call_block_reason(&state, &doc, false).unwrap().contains("missing or changed"));
        assert!(storage_identity_block_reason(&state, &doc).is_some());
        assert!(!variables_read_is_current(&state, &doc, generation, &captured, &layout));
        state.contracts[0].artifact_id = doc.artifact_id.clone();
        assert!(call_block_reason(&state, &doc, true).unwrap().contains("keystore"), "Send needs a signer");
        state.wallet_key = Some("not-a-real-key".into());
        assert!(call_block_reason(&state, &doc, true).unwrap().contains("owned local Anvil"));
        doc.contract_view.selected_function = 1;
        assert!(call_block_reason(&state, &doc, true).unwrap().contains("Read-only"));
        doc.contract_view.selected_function = -1;
        assert!(call_block_reason(&state, &doc, false).unwrap().contains("Select a function"));
        state.send_busy = true;
        assert!(call_block_reason(&state, &doc, false).unwrap().contains("Wait for the current"));
    }

    #[test]
    fn qualified_owner_never_falls_back_to_active_document() {
        let mut state = DesktopState::welcome();
        state
            .documents
            .push(Document::new("Bank".into(), "".into(), 0));
        state
            .documents
            .push(Document::new("Bank 2".into(), "".into(), 0));
        state.active_document = 1;
        assert_eq!(document_index(&state, &state.documents[0].id), Some(0));
        assert_eq!(document_index(&state, "missing"), None);
        assert_eq!(state.active_document, 1);
    }
}
