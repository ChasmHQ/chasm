//! Copies the application state into the window's properties.
use super::*;

/// Host part of an RPC URL, without credentials or path (keys often sit in the path).
pub(super) fn fork_host(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_string)).unwrap_or_else(|| "remote".into())
}

/// Test hook: compile a folder as the desktop would; returns the contract count.
#[cfg(test)]
pub fn compile_workspace_probe(root: &std::path::Path) -> Result<usize, String> {
    compile_workspace_report(root).map(|report| report.contracts.len())
}

pub(super) fn paint(weak: &Weak<MainWindow>, state: &Arc<Mutex<DesktopState>>) {
    {
        let state = state.lock().unwrap();
        if !state.active || state.workspace_busy { return; }
        if let Some(ui) = weak.upgrade() {render(&ui, &state);}
    }
    panels::refresh_all();
}

pub(super) fn render(ui: &MainWindow, state: &DesktopState) {
    ui.global::<Theme>().set_zoom(state.zoom);
    let data = ui.global::<AppData>();
    data.set_zoom_percent((state.zoom * 100.0).round() as i32);
    data.set_activity(state.activity);
    data.set_debugger_mode(state.debugger_mode);
    data.set_workspace_path(state.workspace.display().to_string().trim_start_matches("\\\\?\\").into());
    data.set_workspace_ready(state.workspace_ready);
    data.set_startup_screen(state.startup_screen);
    data.set_project_opening(state.project_opening);
    data.set_workspace_busy(state.workspace_busy);
    data.set_folder_picker_busy(state.folder_picker_busy);
    data.set_pending_workspace(state.pending_workspace.as_ref().map(|path| path.display().to_string().trim_start_matches(r"\\?\").to_string()).unwrap_or_default().into());
    data.set_wallet_busy(state.wallet_busy);
    data.set_keystore_error(state.keystore_error.clone().into());
    data.set_keystore_folder(state.keystore_root.as_ref().map(|path| path.display().to_string()).unwrap_or_default().into());
    data.set_pending_keystore_delete(state.pending_keystore_delete.as_ref().map(|pending| pending.name().to_string()).unwrap_or_default().into());
    data.set_pending_keystore_path(state.pending_keystore_delete.as_ref().map(|pending| pending.path().display().to_string().trim_start_matches(r"\\?\").to_string()).unwrap_or_default().into());
    data.set_sidebar_width(state.sidebar_width);
    data.set_sidebar_shown(panels::sidebar_shown(state));
    data.set_call_status(state.operation_status(Operation::Call).into());
    data.set_storage_status(state.operation_status(Operation::Storage).into());
    data.set_explorer_status(state.operation_status(Operation::Explorer).into());
    data.set_job_output(state.selected_job_output().into());
    if data.get_converter_input().as_str() != state.converter_input { data.set_converter_input(state.converter_input.clone().into()); }
    if data.get_explorer_input().as_str() != state.explorer_input { data.set_explorer_input(state.explorer_input.clone().into()); }
    data.set_converter_tool(state.converter_tool);
    data.set_converter_mode(state.converter_mode);
    data.set_converter_modes(model(converter::modes(state.converter_tool).into_iter().map(slint::SharedString::from).collect()));
    data.set_converter_hint(converter::hint(state.converter_tool, state.converter_mode).into());
    data.set_converter_error(state.converter_error.clone().into());
    data.set_menu_open(state.menu_open);
    data.set_deployment_menu(state.deployment_menu);
    data.set_mode_label(if state.network.is_local() {
        "Local".into()
    } else {
        let block = state.network_identity.as_ref().and_then(|identity| identity.fork_block).map(|block| format!(" @ {block}")).unwrap_or_default();
        // A fork whose source chain id never loaded says so right in the bar.
        let chain = state.fork_chain_id.map(toolchain::chain_name).unwrap_or_else(|| format!("source chain unknown ({})", fork_host(&state.network.fork_url)));
        let profile = if state.network.profile_id.is_empty() { String::new() } else { format!("{} · ", state.network.profile_id) };
        format!("{profile}Fork of {chain}{block}").into()
    });
    // Local mode signs on 31337, so nothing is valid on the real chain.
    // Source mode reports the forked chain's own id and blocks keystores.
    let source_mode = state.source_chain_id_mode();
    let keystores_blocked = state.keystores_blocked();
    data.set_chain_label(if state.network.is_local() {
        "31337".into()
    } else {
        format!("signs as {}", state.execution_chain_id()).into()
    });
    data.set_chain_warning(if keystores_blocked && source_mode {
        "Source chain id: the node runs the forked chain's real id. Keystores are blocked; only Anvil dev keys and Act as an address may send, because a keystore signature would be valid on the real network.".into()
    } else if keystores_blocked {
        format!("This fork's source chain uses chain id 31337, the same id the local node reports. Keystores are blocked because a signature would be valid upstream; only Anvil dev keys and Act as an address may send.").into()
    } else {
        String::new().into()
    });
    data.set_block_label(format!("block {}", state.block_number).into());
    data.set_compile_label(state.compile_label.clone().into());
    data.set_debugger_label(state.debugger_label.clone().into());
    data.set_debugger_tint(if state.debugger_label.contains("ready") {
        brush(0x89, 0xb4, 0x82)
    } else if state.debugger_label.contains("unavailable") || state.debugger_label.contains("failed") {
        brush(0xf0, 0x80, 0x80)
    } else {
        brush(0xa6, 0xa6, 0xa6)
    });
    data.set_status_left(state.status_left.clone().into());
    data.set_heading(state.heading().into());
    data.set_notice(state.notice.clone().into());
    let (label, action) = notice_action::suggest(&state.notice).unwrap_or(("", ""));
    data.set_notice_action_label(label.into());
    data.set_notice_action(action.into());
    data.set_show_logs(state.show_logs);
    data.set_dock_tab(state.dock_tab);
    data.set_doc_kind(state.current_doc_kind());
    data.set_selected_contract(state.selected_contract.clone().unwrap_or_default().into());
    data.set_selected_function(state.selected_function);
    data.set_selected_keystore(state.selected_keystore.clone().into());
    data.set_wallet_address(state.wallet_address.clone().into());
    data.set_wallet_impersonated(state.impersonating());
    wallet_balance::render(ui, state);
    data.set_deploy_output(state.deploy_output.clone().into());
    data.set_call_output(state.call_output.clone().into());
    data.set_storage_output(state.storage_output.clone().into());
    data.set_converter_output(state.converter_output.clone().into());
    let labels = address_book::labels(state);
    let selectors = address_book::selectors(state);
    let mut explorer = address_book::annotate(&state.explorer_result, &labels);
    // Name the selector line of a transaction lookup.
    if let Some(line) = explorer.lines().find(|line| line.starts_with("Selector  0x")).map(str::to_string) {
        if let Some(name) = selectors.get(line.trim_start_matches("Selector  ").trim()) {
            explorer = explorer.replacen(&line, &format!("{line}  {name}"), 1);
        }
    }
    data.set_explorer_result(explorer.into());
    data.set_recent_blocks(model(state.recent_blocks.iter().map(|item| ChainItem {
        title: item.title.clone().into(),
        detail: item.detail.clone().into(),
        query: item.query.clone().into(),
    }).collect()));
    data.set_recent_transactions(model(state.recent_transactions.iter().map(|item| ChainItem {
        title: item.title.clone().into(),
        detail: address_book::transaction_detail(item, &labels, &selectors).into(),
        query: item.query.clone().into(),
    }).collect()));
    data.set_document_body(state.document_body().into());
    data.set_debugger_live(state.debugger_live);
    native_macro::render(ui, state);
    native_macro::project_call(ui, state);
    native_debugger::render(ui, state);
    native_trace::render(ui, state);
    native_history::render(ui, state);
    native_chain::render(ui, state);
    native_toolchain::render(ui, state);
    native_palette::render(ui, state);
    native_contract::render(ui, state);
    native_live_wallet::render(ui, state);
    data.set_active_document(state.active_document);
    render_deployment_form(ui, state);

    // Inputs that host may override (never the text the user is typing, except
    // address after a deploy, which is intentionally host-authored).
    data.set_address_input(state.address_input.clone().into());

    let (name, params) = state.selected_function_detail();
    data.set_selected_name(name.into());
    data.set_function_inputs(model(params.iter().map(|(param_name, kind)| InputRow { name: param_name.clone().into(), kind: kind.clone().into() }).collect()));

    data.set_contracts(model(state.visible_contracts().into_iter().map(|item| ContractRow { name: item.name.into(), kind: item.kind.into() }).collect()));
    data.set_functions(model(state.selected_contract_functions().iter().map(|item| FunctionRow {
        name: item.name.clone().into(),
        inputs: item.inputs.clone().into(),
        mutability: item.mutability.clone().into(),
    }).collect()));
    data.set_deployments(model(state.deployments.iter().map(|item| DeploymentRow { name: item.name.clone().into(), address: item.address.clone().into() }).collect()));
    data.set_instance_rows(model(instance_rows(state)));
    data.set_open_rows(model(open_rows(state)));
    data.set_contract_bound(state.current_contract_view().is_some_and(|view| view.target.is_some()));
    data.set_keystores(model(state.keystores.iter().map(|item| TextRow { text: item.clone().into() }).collect()));
    data.set_documents(model(state.documents.iter().map(|doc| DocTab { title: doc.title.clone().into(), kind: doc.kind }).collect()));
    let filter = state.log_filter.to_lowercase();
    let filtered_logs: Vec<_> = state.logs.iter().filter(|line| line.to_lowercase().contains(&filter)).collect();
    let log_text = filtered_logs.iter().map(|line| line.as_str()).collect::<Vec<_>>().join("\n");
    if data.get_log_text().as_str() != log_text { data.set_log_text(log_text.into()); }
    data.set_logs(model(filtered_logs.into_iter().map(|line| LogLine { text: line.clone().into() }).collect()));
    data.set_jobs(model(state.jobs.iter().map(|job| JobRow { id: job.id.0.to_string().into(), name: format!("#{} {}", job.id.0, job.name).into(), status: job.status.clone().into() }).collect()));
}

/// Whether the sidebar's row for this deployment opens the tab `doc`.
fn opens(state: &DesktopState, index: usize, doc: &session::Document) -> bool {
    let Some(target) = doc.contract_view.target.as_ref() else { return false };
    target.deployment_id.is_some()
        && target.deployment_id == state.deployment_id(index)
        && target.network_epoch == state.network_epoch
        && state.contracts.iter().filter(|item| item.name == state.deployments[index].name).count() <= 1
}

/// Open contract tabs that neither a deployment nor the Contracts list leads
/// to: an address attached in Details, or a tab whose contract changed.
fn other_tabs(state: &DesktopState) -> Vec<usize> {
    let contracts = state.visible_contracts();
    (0..state.documents.len())
        .filter(|&at| {
            let doc = &state.documents[at];
            if doc.kind != 0 {
                return false;
            }
            if doc.contract_view.target.is_some() {
                return !(0..state.deployments.len()).any(|index| opens(state, index, doc));
            }
            let same = |other: &session::Document| other.kind == 0 && other.contract_view.target.is_none() && other.contract_name() == doc.contract_name() && other.artifact_id == doc.artifact_id;
            let first = state.documents.iter().position(same) == Some(at);
            !(first && doc.artifact_id.is_some() && contracts.iter().filter(|item| Some(item.name.as_str()) == doc.contract_name() && item.artifact_id == doc.artifact_id).count() == 1)
        })
        .collect()
}

/// Rows of the sidebar are deployments (0, 1, …) or open tabs (-1, -2, …).
pub(super) fn tab_of_row(row: i32) -> Option<usize> {
    (row < 0).then(|| (-1 - row) as usize)
}

/// What a row's open or closed state is remembered by.
fn row_key(state: &DesktopState, row: i32) -> Option<String> {
    match tab_of_row(row) {
        Some(tab) => state.documents.get(tab).map(|doc| doc.id.clone()),
        None => state.deployments.get(row as usize).map(|item| item.address.to_lowercase()),
    }
}

fn row_active(state: &DesktopState, row: i32) -> bool {
    match tab_of_row(row) {
        Some(tab) => state.active_document == tab as i32,
        None => usize::try_from(state.active_document).ok().and_then(|at| state.documents.get(at)).is_some_and(|doc| opens(state, row as usize, doc)),
    }
}

fn row_expanded(state: &DesktopState, row: i32) -> bool {
    let Some(key) = row_key(state, row) else { return false };
    // With many deployments only the instance in use stays open by default.
    let crowded = state.deployments.len() > 3;
    !state.collapsed_instances.contains(&key) && (!crowded || row_active(state, row) || state.expanded_instances.contains(&key))
}

pub(super) fn toggle_row(state: &mut DesktopState, row: i32) {
    let Some(key) = row_key(state, row) else { return };
    if row_expanded(state, row) {
        state.expanded_instances.remove(&key);
        state.collapsed_instances.insert(key);
    } else {
        state.collapsed_instances.remove(&key);
        state.expanded_instances.insert(key);
    }
}

/// A contract row and its functions, so a call is one click from the sidebar.
fn contract_rows(state: &DesktopState, row: i32, name: &str, address: String, functions: &[session::FunctionInfo]) -> Vec<InstanceRow> {
    let active = row_active(state, row).then(|| state.current_contract_view().map_or(-1, |view| view.selected_function));
    let expanded = row_expanded(state, row);
    let mut rows = vec![InstanceRow {
        deployment: row,
        function: -1,
        label: name.into(),
        tag: "".into(),
        address: address.into(),
        selected: active == Some(-1),
        expanded,
        count: functions.len() as i32,
    }];
    rows.extend(functions.iter().enumerate().filter(|_| expanded).map(|(position, function)| InstanceRow {
        deployment: row,
        function: position as i32,
        label: function.name.clone().into(),
        tag: match function.mutability.as_str() {
            "view" | "pure" => "VIEW",
            "payable" => "PAY",
            _ => "TX",
        }
        .into(),
        address: "".into(),
        selected: active == Some(position as i32),
        expanded: true,
        count: 0,
    }));
    rows
}

fn instance_rows(state: &DesktopState) -> Vec<InstanceRow> {
    state
        .deployments
        .iter()
        .enumerate()
        .flat_map(|(index, deployment)| {
            let mut contracts = state.contracts.iter().filter(|item| item.name == deployment.name);
            let contract = contracts.next().filter(|_| contracts.next().is_none());
            let functions = contract.map(|contract| contract.functions.as_slice()).unwrap_or_default();
            contract_rows(state, index as i32, &deployment.name, short_address(&deployment.address), functions)
        })
        .collect()
}

fn open_rows(state: &DesktopState) -> Vec<InstanceRow> {
    other_tabs(state)
        .into_iter()
        .flat_map(|at| {
            let doc = &state.documents[at];
            let address = doc.contract_view.target.as_ref().map(|target| short_address(&target.address)).unwrap_or_else(|| "not deployed".into());
            let functions = state.document_artifact(doc).map(|contract| contract.functions.as_slice()).unwrap_or_default();
            contract_rows(state, -1 - at as i32, doc.contract_name().unwrap_or(&doc.title), address, functions)
        })
        .collect()
}

pub(super) fn short_address(address: &str) -> String {
    if address.len() > 12 { format!("{}…{}", &address[..6], &address[address.len() - 4..]) } else { address.to_string() }
}

fn brush(r: u8, g: u8, b: u8) -> slint::Brush {
    slint::Brush::from(slint::Color::from_rgb_u8(r, g, b))
}

pub(super) fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// A fresh model makes Slint rebuild every row element, which drops keyboard
/// focus from a LineEdit after each keystroke. Keep the shown model when every
/// row has the same identity (`same`) and update only the rows that differ.
pub(super) fn keep_rows<T: Clone + PartialEq + 'static>(shown: ModelRc<T>, next: ModelRc<T>, same: impl Fn(&T, &T) -> bool) -> ModelRc<T> {
    let count = next.row_count();
    let stable = count > 0
        && shown.row_count() == count
        && (0..count).all(|index| matches!((shown.row_data(index), next.row_data(index)), (Some(old), Some(new)) if same(&old, &new)));
    if !stable {
        return next;
    }
    for index in 0..count {
        let row = next.row_data(index).unwrap();
        if shown.row_data(index).as_ref() != Some(&row) {
            shown.set_row_data(index, row);
        }
    }
    shown
}

#[cfg(test)]
mod row_tests {
    use super::*;

    /// Without document tabs the sidebar is the only way back to a contract.
    #[test]
    fn every_open_contract_is_in_the_sidebar_once() {
        let raw = r#"{"type":"compile_success","contracts":[{"name":"Bank","source_type":"src","artifact":{"bytecode":{"object":"6000"},"abi":[{"type":"function","name":"withdraw","stateMutability":"nonpayable","inputs":[],"outputs":[]}]}}]}"#;
        let mut state = DesktopState::new("workspace".into(), 1.0);
        state.workspace_ready = true;
        state.contracts = session::contracts_from_compile(raw).unwrap();
        state.select_contract(0);
        assert!(open_rows(&state).is_empty(), "the Contracts list leads to an undeployed tab");
        let mut attached = state.documents[0].clone();
        attached.id = "attached".into();
        attached.contract_view.target = Some(contract_state::Target {
            artifact_id: attached.artifact_id.clone(),
            contract: "Bank".into(),
            address: "0x5fbdb2315678afecb367f032d93f642f64180aa3".into(),
            deployment_id: None,
            network_epoch: state.network_epoch,
        });
        state.documents.push(attached);
        state.open_activity(1);
        let rows = open_rows(&state);
        assert_eq!(rows.iter().map(|row| (row.deployment, row.function, row.label.as_str())).collect::<Vec<_>>(), [(-2, -1, "Bank"), (-2, 0, "withdraw")]);
        assert_eq!(rows[0].address, "0x5fbd…0aa3");
        assert!(rows.iter().all(|row| !row.selected));
        state.select_document(tab_of_row(-2).unwrap() as i32);
        assert!(open_rows(&state)[0].selected);
        toggle_row(&mut state, -2);
        assert_eq!(open_rows(&state).len(), 1, "collapsed");
        toggle_row(&mut state, -2);
        assert_eq!(open_rows(&state).len(), 2);
        // Closing it stays on this page although Explorer is the next tab.
        state.close_document(1);
        assert_eq!((state.activity, state.current_doc_kind(), open_rows(&state).len()), (0, 0, 0));
    }
}
