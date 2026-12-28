use super::debug_session::{Acceptance, DebugSession, Envelope, Phase, Ticket};
use super::session::{self, DesktopState};
use super::{CodeRow, DebugData, DebugLogic, ExecStat, MainWindow};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type State = Arc<Mutex<DesktopState>>;

#[cfg(all(test, windows))]
#[path = "native_debugger_gui_e2e.rs"]
mod gui_e2e;

const MAX_DRAFT_BYTES: usize = 4096;
const DRAFT_FIELDS: [&str; 6] = [
    "run-to",
    "evaluate-input",
    "memory-offset",
    "storage-slots",
    "source-start",
    "around-pc",
];

/// Updates one debugger input shared by all pane hosts.
pub fn edit_draft(state: &mut DesktopState, field: &str, value: &str) -> bool {
    if state.transition_pending()
        || !state.workspace_ready
        || !DRAFT_FIELDS.contains(&field)
        || value.len() > MAX_DRAFT_BYTES
    {
        return false;
    }
    state
        .debug_drafts
        .insert(field.to_string(), value.to_string());
    true
}

fn draft<'a>(state: &'a DesktopState, field: &str) -> &'a str {
    state
        .debug_drafts
        .get(field)
        .map(String::as_str)
        .unwrap_or("")
}

#[derive(Clone)]
struct Client {
    http: reqwest::Client,
    authority: super::debug_transport::DebuggerAuthority,
    csrf: String,
    workspace_epoch: u64,
}

pub fn wire(ui: &MainWindow, state: &State, runtime: tokio::runtime::Handle) {
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>()
        .on_start(move || start(weak.clone(), held.clone(), rt.clone()));
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<DebugLogic>().on_launch_edited(move || {
        let Some(ui) = weak.upgrade() else { return };
        let data = ui.global::<DebugData>();
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.debug.can_start() {
            return;
        }
        state.debug_launch_mode = data.get_launch_mode().clamp(0, 2);
        let target = data.get_foundry_target().to_string();
        if state.debug_foundry_target != target {
            state.debug_tests = super::foundry_tests::names(&state.workspace, &target);
            state.debug_foundry_target = target;
        }
        state.debug_foundry_match = data.get_foundry_match().to_string();
        state.debug_foundry_trusted = data.get_foundry_trusted();
        state.debug_foundry_breakpoints = data.get_foundry_breakpoints().to_string();
        state.debug_foundry_run_to_break = data.get_foundry_run_to_break();
        state.debug_capture_id = data.get_capture_id().to_string();
        state.debug_build_info_id = data.get_build_info_id().to_string();
        state.debug_prepared_launch = None;
        state.debug_launch_summary = launch_request(&state)
            .and_then(|request| request.prepare().map(|_| launch_summary(&state)))
            .unwrap_or_else(|error| error);
        drop(state);
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_navigate(move |action| {
        command(
            weak.clone(),
            held.clone(),
            rt.clone(),
            "navigate",
            json!({"action":action.as_str()}),
        )
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>()
        .on_cancel(move || cancel(weak.clone(), held.clone(), rt.clone()));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>()
        .on_refresh(move || command(weak.clone(), held.clone(), rt.clone(), "refresh", json!({})));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_breakpoint_here(move || {
        let location = held
            .lock()
            .unwrap()
            .debug
            .snapshot
            .as_ref()
            .and_then(|snapshot| breakpoint_location(&snapshot.status));
        if let Some(location) = location {
            command(
                weak.clone(),
                held.clone(),
                rt.clone(),
                "breakpoint",
                json!({"action":"add","location":location}),
            );
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_run_to(move || {
        if let Some(ui) = weak.upgrade() {
            let location = ui.global::<DebugData>().get_run_to().to_string();
            command(
                weak.clone(),
                held.clone(),
                rt.clone(),
                "navigate",
                json!({"action":"run_to","location":location}),
            );
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_save_capture(move || save_capture(weak.clone(), held.clone(), rt.clone()));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_open_capture(move |name| open_capture(weak.clone(), held.clone(), rt.clone(), name.to_string()));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_evaluate(move || {
        if let Some(ui) = weak.upgrade() {
            let expression = ui.global::<DebugData>().get_evaluate_input().to_string();
            command(
                weak.clone(),
                held.clone(),
                rt.clone(),
                "evaluate",
                json!({"expression":expression,"keep":false}),
            );
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<DebugLogic>().on_read_window(move || {
        let Some(ui) = weak.upgrade() else { return };
        let data = ui.global::<DebugData>();
        let parsed = window_params(
            data.get_memory_offset().as_str(),
            data.get_storage_slots().as_str(),
            data.get_source_start().as_str(),
            data.get_around_pc().as_str(),
        );
        match parsed {
            Ok(params) => command(weak.clone(), held.clone(), rt.clone(), "snapshot", params),
            Err(error) => {
                let mut state = held.lock().unwrap();
                if state.transition_pending() || !state.workspace_ready {
                    return;
                }
                state.debug.notice = error;
                drop(state);
                super::paint(&weak, &held);
            }
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<DebugLogic>()
        .on_draft_edited(move |field, value| {
            edit_draft(&mut held.lock().unwrap(), field.as_str(), value.as_str());
            super::paint(&weak, &held);
        });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<DebugLogic>().on_code_mode(move |mode| {
        {
            let mut state = held.lock().unwrap();
            if state.transition_pending() {
                return;
            }
            state.debug.select_code(mode);
        }
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<DebugLogic>().on_inspector_tab(move |tab| {
        {
            let mut state = held.lock().unwrap();
            if state.transition_pending() {
                return;
            }
            state.debug.select_inspector(tab);
        }
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<DebugLogic>().on_inspect_tab(move |tab| {
        {
            let mut state = held.lock().unwrap();
            if state.transition_pending() {
                return;
            }
            state.debug.select_inspection(tab);
        }
        super::paint(&weak, &held);
    });
}

/// Exports the paused session's capture through the worker and saves it in
/// `.chasm/captures/`. Synthetic and Foundry runs have no replay baseline.
fn save_capture(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready {
            return;
        }
        if matches!(state.debug_launch_mode, 0 | 1) {
            state.debug_capture_status = "Only a replay of a chain transaction can be saved. The built-in example and Foundry tests have no chain state to replay.".into();
            drop(state);
            super::paint(&weak, &held);
            return;
        }
        let Some(envelope) = state.debug.envelope.clone().filter(|_| state.debug.can_command()) else {
            state.debug_capture_status = "Pause a debugger session first.".into();
            drop(state);
            super::paint(&weak, &held);
            return;
        };
        state.debug_capture_status = "Exporting the capture…".into();
        (client(&state), envelope, state.workspace.clone(), state.debug_capture_id.clone())
    };
    super::paint(&weak, &held);
    let (client, envelope, workspace, label) = prepared;
    runtime.spawn(async move {
        let sent = session::debugger_command(&client.http, client.authority, &client.csrf, &envelope.id, envelope.generation, envelope.revision, "export_capture", json!({})).await;
        let mut outcome = sent.map(|_| ());
        let started = tokio::time::Instant::now();
        let mut capture = Value::Null;
        while outcome.is_ok() && started.elapsed() < Duration::from_secs(60) {
            match session::debugger_snapshot(client.http.clone(), client.authority, &envelope.id).await {
                Ok(value) if value["busy"] == false && value["revision"].as_u64() > Some(envelope.revision) => {
                    if let Some(error) = value["error"].as_object() {
                        outcome = Err(error.get("message").and_then(Value::as_str).unwrap_or("The worker refused the export.").to_string());
                    }
                    capture = value["result"].clone();
                    break;
                }
                Ok(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                Err(error) => outcome = Err(error),
            }
        }
        let saved = outcome.and_then(|_| super::captures::save(&workspace, &label, &capture));
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if same_workspace(&state, &client) {
                state.debug_capture_status = match saved {
                    Ok(path) => format!("Saved {}", path.display().to_string().trim_start_matches(r"\\?\")),
                    Err(error) if error.contains("baseline") => "This session has no replay baseline to export. Only a replay of a chain transaction can be saved as a capture.".into(),
                    Err(error) => format!("Capture not saved: {error}"),
                };
            }
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

/// Uploads a saved capture as a gateway resource and selects it for an
/// Offline capture launch; Start then replays it without the network.
fn open_capture(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, name: String) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready || !state.debug.can_start() {
            return;
        }
        match super::captures::read(&state.workspace, &name) {
            Ok(content) => {
                state.debug_capture_status = format!("Uploading {name}…");
                Some((client(&state), content))
            }
            Err(error) => {
                state.debug_capture_status = error;
                None
            }
        }
    };
    super::paint(&weak, &held);
    let Some((mut client, content)) = prepared else { return };
    runtime.spawn(async move {
        if client.csrf.is_empty() {
            if let Ok(owner) = session::establish_debugger_at(&client.http, client.authority).await {
                client.csrf = owner.csrf;
            }
        }
        let uploaded = session::debugger_upload_capture(&client.http, client.authority, &client.csrf, &name, content).await;
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if same_workspace(&state, &client) {
                if !client.csrf.is_empty() {
                    state.csrf = client.csrf.clone();
                }
                match uploaded {
                    Ok(id) => {
                        state.debug_launch_mode = 2;
                        state.debug_capture_id = id;
                        state.debug_launch_summary = launch_summary(&state);
                        state.debug_capture_status = format!("{name} is ready. Press Start offline capture.");
                    }
                    Err(error) => state.debug_capture_status = format!("Could not open {name}: {error}"),
                }
            }
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

fn launch_request(state: &DesktopState) -> Result<super::debug_transport::DebugLaunchRequest, String> {
    match state.debug_launch_mode {
        0 => Ok(super::debug_transport::DebugLaunchRequest::Synthetic),
        1 => Ok(super::debug_transport::DebugLaunchRequest::Foundry {
            target: state.debug_foundry_target.clone(),
            r#match: (!state.debug_foundry_match.is_empty())
                .then(|| state.debug_foundry_match.clone()),
            trusted: state.debug_foundry_trusted,
            run_to_breakpoint: state.debug_foundry_run_to_break,
            breakpoints: launch_breakpoints(&state.debug_foundry_breakpoints),
        }),
        2 => Ok(super::debug_transport::DebugLaunchRequest::Offline {
            capture_id: state.debug_capture_id.clone(),
            build_info_id: (!state.debug_build_info_id.is_empty())
                .then(|| state.debug_build_info_id.clone()),
        }),
        _ => Err("Choose a debugger launch source.".into()),
    }
}

/// Breakpoints typed one per line or comma separated.
fn launch_breakpoints(text: &str) -> Vec<String> {
    text.split(['\n', ',']).map(str::trim).filter(|spec| !spec.is_empty()).map(str::to_string).collect()
}

fn launch_summary(state: &DesktopState) -> String {
    match state.debug_launch_mode {
        0 => "Built-in WorkshopVault example. It is not a replay of this project or a chain transaction.".into(),
        1 => {
            let breaks = launch_breakpoints(&state.debug_foundry_breakpoints);
            format!(
                "Trusted local Foundry target: {}{}{}{}",
                state.debug_foundry_target,
                if state.debug_foundry_match.is_empty() {
                    String::new()
                } else {
                    format!(" · match {}", state.debug_foundry_match)
                },
                if breaks.is_empty() { String::new() } else { format!(" · breakpoints {}", breaks.join(", ")) },
                if state.debug_foundry_run_to_break { " · runs to the first breakpoint" } else { " · pauses at the test's first line" }
            )
        }
        2 => format!(
            "Offline capture resource: {}{}",
            state.debug_capture_id,
            if state.debug_build_info_id.is_empty() {
                " · no build-info associated".into()
            } else {
                format!(" · build-info {}", state.debug_build_info_id)
            }
        ),
        _ => "Choose a debugger launch source.".into(),
    }
}

fn client(state: &DesktopState) -> Client {
    Client {
        http: state.client.clone(),
        authority: state.debug_authority,
        csrf: state.csrf.clone(),
        workspace_epoch: state.workspace_epoch,
    }
}
fn same_workspace(state: &DesktopState, client: &Client) -> bool {
    state.active
        && state.workspace_ready
        && !state.workspace_busy
        && state.workspace_epoch == client.workspace_epoch
        && state.debug_authority == client.authority
}

fn update_summary(state: &mut DesktopState) {
    let debug = &state.debug;
    state.debugger_live = matches!(
        debug.phase,
        Phase::Preparing | Phase::Running | Phase::Paused | Phase::Cancelling
    );
    state.debugger_label = format!("Debugger {}", debug.phase.label());
    if let Some(envelope) = &debug.envelope {
        state.session_id = Some(envelope.id.clone());
        state.generation = envelope.generation;
        state.revision = envelope.revision;
    }
}

fn start(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle) {
    // A failed run still holds its worker; close that one first.
    let again = {
        let mut state = held.lock().unwrap();
        let again = state.debug.phase == Phase::Failed && state.debug.can_cancel();
        state.debug_start_again = again;
        again
    };
    if again {
        cancel(weak, held, runtime);
        return;
    }
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready {
            return;
        }
        let request = match launch_request(&state).and_then(|request| request.prepare()) {
            Ok(request) => request,
            Err(error) => {
                state.debug.notice = error;
                drop(state);
                super::paint(&weak, &held);
                return;
            }
        };
        let Some(ticket) = state.debug.begin_start() else {
            return;
        };
        state.debug_launch_summary = launch_summary(&state);
        state
            .console
            .cancel_all_pending("Debugger session changed.");
        state.activity = 4;
        state.debugger_mode = 1;
        state.debug_prepared_launch = Some(request.clone());
        let synthetic = state.debug_launch_mode == 0;
        update_summary(&mut state);
        (client(&state), ticket, request, synthetic)
    };
    super::paint(&weak, &held);
    runtime.spawn(async move {
        let (mut client, ticket, request, synthetic) = prepared;
        let issued = client.csrf.clone();
        let result = super::debug_transport::start(&client.http, client.authority, &mut client.csrf, &request).await;
        if client.csrf != issued {
            let mut state = held.lock().unwrap();
            if same_workspace(&state, &client) {
                state.csrf = client.csrf.clone();
            }
        }
        match result {
            Ok(value) => {
                let id = value.get("id").and_then(Value::as_str).map(str::to_string);
                match deliver(&weak, &held, &client, &ticket, Ok(value)).await {
                    Acceptance::Accepted => {
                        if let Some(id) = id {
                            poll(weak, held, client, ticket, id, synthetic).await;
                        }
                    }
                    Acceptance::Cancel(id) => {
                        let result =
                            session::cancel_debugger(&client.http, client.authority, &client.csrf, &id).await;
                        let _ = slint::invoke_from_event_loop(move || {
                            let mut state = held.lock().unwrap();
                            if same_workspace(&state, &client)
                                && state.debug.phase == Phase::Cancelling
                                && (state
                                    .debug
                                    .envelope
                                    .as_ref()
                                    .is_some_and(|value| value.id == id)
                                    || state.debug.orphan_session.as_ref() == Some(&id))
                            {
                                let epoch = state.debug.cancel_epoch();
                                state.debug.cancelled(epoch, result);
                                update_summary(&mut state);
                            }
                            drop(state);
                            super::paint(&weak, &held);
                        });
                    }
                    Acceptance::Ignored => {}
                }
            }
            Err(error) => {
                let _ = slint::invoke_from_event_loop(move || {
                    let mut state = held.lock().unwrap();
                    if same_workspace(&state, &client) {
                        let request_id = error.request.request_id().to_owned();
                        state.debug_prepared_launch = error.ambiguous.then_some(error.request);
                        state
                            .debug
                            .launch_failed(request_id, error.message, error.ambiguous);
                        update_summary(&mut state);
                    }
                    drop(state);
                    super::paint(&weak, &held);
                });
            }
        }
    });
}

#[derive(Clone)]
struct ConsoleOperation {
    entry: u64,
    method: &'static str,
    params: Value,
    session_id: String,
    generation: u64,
    allow_generation_change: bool,
    revision: u64,
    sequence: u64,
}

impl ConsoleOperation {
    fn new(entry: u64, method: &'static str, params: Value, envelope: &Envelope) -> Self {
        Self {
            entry,
            method,
            allow_generation_change: method == "navigate"
                && params.get("action").and_then(Value::as_str) == Some("restart"),
            params,
            session_id: envelope.id.clone(),
            generation: envelope.generation,
            revision: envelope.revision,
            sequence: envelope.sequence,
        }
    }

    fn completion(&self, envelope: &Envelope) -> Option<Result<String, String>> {
        if envelope.id != self.session_id
            || envelope.busy
            || envelope.revision <= self.revision
            || envelope.sequence <= self.sequence
        {
            return None;
        }
        if envelope.generation != self.generation
            && (!self.allow_generation_change
                || self.generation.checked_add(1) != Some(envelope.generation))
        {
            return Some(Err(
                "Debugger generation changed before this command completed.".into(),
            ));
        }
        if let Some(error) = &envelope.error {
            return Some(Err(format!("{}: {}", error.code, error.message)));
        }
        if matches!(self.method, "navigate" | "snapshot") && envelope.result.is_some() {
            return Some(Err(
                "Unexpected result for this command; refresh before retrying.".into(),
            ));
        }
        if matches!(
            envelope.state,
            Phase::Failed | Phase::Cancelled | Phase::Cancelling
        ) {
            return Some(Err(format!(
                "Debugger {} without a command result.",
                envelope.state.label()
            )));
        }
        let output = match self.method {
            "evaluate" => envelope
                .result
                .as_ref()
                .and_then(|value| value.get("evaluation")),
            "breakpoint" => envelope.result.as_ref(),
            "snapshot" => envelope.snapshot.as_ref().map(|snapshot| {
                if self.params.get("memoryOffset").is_some() {
                    &snapshot.panes.memory
                } else if self.params.get("aroundPc").is_some() {
                    &snapshot.panes.disassembly
                } else if self.params.get("sourceStart").is_some() {
                    &snapshot.panes.source
                } else {
                    &snapshot.status
                }
            }),
            _ => None,
        };
        if self.method == "evaluate" && output.is_none() {
            return Some(Err(
                "Evaluation completed without an evaluation result.".into()
            ));
        }
        if self.method == "breakpoint" && output.is_none() {
            return Some(Err("Breakpoint completed without a result.".into()));
        }
        Some(Ok(output.map(|value| {
            match self.method {
                "evaluate" => console_evaluation(value),
                "breakpoint" => breakpoints_view(&value["breakpoints"]),
                _ => pretty(value),
            }
        }).unwrap_or_else(|| format!("Debugger {}.", envelope.state.label()))))
    }
}

fn console_evaluation(value: &Value) -> String {
    match (value.get("display").and_then(Value::as_str), value.get("type").and_then(Value::as_str), value.get("kept").and_then(Value::as_bool)) {
        (Some(display), Some(kind), Some(false)) => format!("{kind}: {display} (effects discarded, kept=false)"),
        _ => pretty(value),
    }
}

fn begin_console_command(
    debug: &mut DebugSession,
    method: &str,
    params: &Value,
) -> Result<Ticket, String> {
    debug.begin_command(method, params.get("action").and_then(Value::as_str)).ok_or_else(||
        "Debugger is busy, finished or not paused in a current context. Commands are not queued or retried.".into())
}

fn command(
    weak: Weak<MainWindow>,
    held: State,
    runtime: tokio::runtime::Handle,
    method: &'static str,
    params: Value,
) {
    command_tracked(weak, held, runtime, method, params, None);
}

fn command_tracked(
    weak: Weak<MainWindow>,
    held: State,
    runtime: tokio::runtime::Handle,
    method: &'static str,
    params: Value,
    console_entry: Option<u64>,
) {
    let prepared = {
        let mut state = held.lock().unwrap();
        let error = if state.transition_pending() || !state.workspace_ready {
            Some("A local confirmation or workspace transition is pending.".to_string())
        } else {
            allowed_command(&state.debug, method, &params).err()
        };
        if let Some(error) = error {
            if let Some(entry) = console_entry {
                state.console.finish(entry, Err(error.clone()));
            }
            state.debug.notice = error;
            drop(state);
            super::paint(&weak, &held);
            return;
        }
        let Some(envelope) = state.debug.envelope.clone() else {
            if let Some(entry) = console_entry {
                state
                    .console
                    .finish(entry, Err("No debugger session is available.".into()));
            }
            drop(state);
            super::paint(&weak, &held);
            return;
        };
        let ticket = match begin_console_command(&mut state.debug, method, &params) {
            Ok(ticket) => ticket,
            Err(error) => {
                if let Some(entry) = console_entry {
                    state.console.finish(entry, Err(error));
                }
                drop(state);
                super::paint(&weak, &held);
                return;
            }
        };
        let operation = console_entry.map(|entry| {
            let mut operation = ConsoleOperation::new(entry, method, params.clone(), &envelope);
            if method == "snapshot" && params.as_object().is_some_and(|object| object.is_empty()) {
                if let Some(command) = state
                    .console
                    .entries()
                    .iter()
                    .find(|item| item.id == entry)
                    .map(|item| item.command.as_str())
                {
                    match command.split_whitespace().next() {
                        Some("list" | "l") => operation.params["sourceStart"] = Value::Null,
                        Some("disassemble" | "disas") => operation.params["aroundPc"] = Value::Null,
                        _ => {}
                    }
                }
            }
            operation
        });
        (
            client(&state),
            ticket,
            envelope.id,
            envelope.generation,
            envelope.revision,
            operation,
        )
    };
    super::paint(&weak, &held);
    runtime.spawn(async move {
        let (client, ticket, id, generation, revision, operation) = prepared;
        let result = if method == "refresh" {
            session::debugger_snapshot(client.http.clone(), client.authority, &id).await
        } else {
            session::debugger_command(
                &client.http,
                client.authority,
                &client.csrf,
                &id,
                generation,
                revision,
                method,
                params,
            )
            .await
        };
        let accepted = deliver_command(
            &weak,
            &held,
            &client,
            &ticket,
            result,
            operation.as_ref(),
            method != "refresh",
        )
        .await;
        if accepted == Acceptance::Accepted && method != "refresh" {
            poll_command(weak, held, client, ticket, id, operation).await;
        }
    });
}

fn apply_delivery(
    state: &mut DesktopState,
    client: &Client,
    ticket: &Ticket,
    result: Result<Value, String>,
    operation: Option<&ConsoleOperation>,
    acknowledgement: bool,
) -> Acceptance {
    let accepted = if same_workspace(state, client) {
        match result {
            Ok(value) => {
                match state.debug.accept(ticket, &value) {
                    Ok(acceptance) => {
                        if matches!(acceptance, Acceptance::Cancel(_)) {
                            state.debug.track_cancelled_launch(&value);
                        }
                        match &acceptance {
                            Acceptance::Accepted if !acknowledgement => {
                                if let Some(operation) = operation {
                                    let completion = state
                                        .debug
                                        .envelope
                                        .as_ref()
                                        .and_then(|envelope| operation.completion(envelope));
                                    if let Some(result) = completion {
                                        state.console.finish(operation.entry, result);
                                    } else if state
                                        .debug
                                        .envelope
                                        .as_ref()
                                        .is_some_and(|envelope| !envelope.busy)
                                    {
                                        state.console.finish(operation.entry, Err("Could not attribute this debugger result to the command; refresh before retrying.".into()));
                                    }
                                }
                            }
                            Acceptance::Ignored | Acceptance::Cancel(_) => {
                                if state.debug.accepts(ticket) {
                                    let error = "Debugger returned an out-of-order or unexpected session response; refresh before retrying.".to_string();
                                    if let Some(operation) = operation {
                                        state.console.finish(operation.entry, Err(error.clone()));
                                    }
                                    state.debug.failure(ticket, error);
                                } else if let Some(operation) = operation {
                                    state.console.cancel(operation.entry, "Command was cancelled or superseded; late response ignored.");
                                }
                            }
                            _ => {}
                        }
                        acceptance
                    }
                    Err(error) => {
                        if let Some(id) = value
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| ticket.is_launch() && !id.is_empty() && id.len() <= 128)
                        {
                            state.debug.orphan(id.into());
                            Acceptance::Cancel(id.into())
                        } else {
                            if let Some(operation) = operation {
                                if state.debug.accepts(ticket) {
                                    state.console.finish(operation.entry, Err(error.clone()));
                                } else {
                                    state.console.cancel(operation.entry, "Command was cancelled or superseded; late response ignored.");
                                }
                            }
                            state.debug.failure(ticket, error);
                            Acceptance::Ignored
                        }
                    }
                }
            }
            Err(error) => {
                if let Some(operation) = operation {
                    if state.debug.accepts(ticket) {
                        state.console.finish(operation.entry, Err(error.clone()));
                    } else {
                        state.console.cancel(
                            operation.entry,
                            "Command was cancelled or superseded; late response ignored.",
                        );
                    }
                }
                state.debug.failure(ticket, error);
                Acceptance::Ignored
            }
        }
    } else {
        if state.workspace_epoch == client.workspace_epoch {
            if let Some(operation) = operation {
                state.console.cancel(
                    operation.entry,
                    "Workspace changed before command completion.",
                );
            }
        }
        if ticket.is_launch() {
            result
                .ok()
                .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_string))
                .map(Acceptance::Cancel)
                .unwrap_or(Acceptance::Ignored)
        } else {
            Acceptance::Ignored
        }
    };
    if same_workspace(state, client) {
        update_summary(state);
    }
    accepted
}

async fn deliver_command(
    weak: &Weak<MainWindow>,
    held: &State,
    client: &Client,
    ticket: &Ticket,
    result: Result<Value, String>,
    operation: Option<&ConsoleOperation>,
    acknowledgement: bool,
) -> Acceptance {
    let accepted = {
        let mut state = held.lock().unwrap();
        apply_delivery(
            &mut state,
            client,
            ticket,
            result,
            operation,
            acknowledgement,
        )
    };
    let weak = weak.clone();
    let held = held.clone();
    let _ = slint::invoke_from_event_loop(move || super::paint(&weak, &held));
    accepted
}

async fn deliver(
    weak: &Weak<MainWindow>,
    held: &State,
    client: &Client,
    ticket: &Ticket,
    result: Result<Value, String>,
) -> Acceptance {
    deliver_command(weak, held, client, ticket, result, None, false).await
}

async fn poll_command(
    weak: Weak<MainWindow>,
    held: State,
    client: Client,
    ticket: Ticket,
    id: String,
    operation: Option<ConsoleOperation>,
) {
    let started = tokio::time::Instant::now();
    loop {
        let current = {
            let mut state = held.lock().unwrap();
            let current = same_workspace(&state, &client) && state.debug.accepts(&ticket);
            if !current && state.workspace_epoch == client.workspace_epoch {
                if let Some(operation) = &operation {
                    state.console.cancel(
                        operation.entry,
                        "Command was cancelled or superseded; late response ignored.",
                    );
                }
            }
            current
        };
        if !current {
            let weak = weak.clone();
            let held = held.clone();
            let _ = slint::invoke_from_event_loop(move || super::paint(&weak, &held));
            return;
        }
        if started.elapsed() > Duration::from_secs(65) {
            let _ = deliver_command(
                &weak, &held, &client, &ticket,
                Err("Debugger is still busy. Use Refresh to reconcile or Cancel; commands are not retried.".into()),
                operation.as_ref(), false,
            ).await;
            return;
        }
        let result = session::debugger_snapshot(client.http.clone(), client.authority, &id).await;
        let settled = result
            .as_ref()
            .ok()
            .is_some_and(|value| value.get("busy") == Some(&json!(false)));
        let accepted = deliver_command(
            &weak,
            &held,
            &client,
            &ticket,
            result,
            operation.as_ref(),
            false,
        )
        .await;
        if let Acceptance::Cancel(orphan) = &accepted {
            let _ = session::cancel_debugger(&client.http, client.authority, &client.csrf, orphan).await;
            return;
        }
        if accepted != Acceptance::Accepted {
            return;
        }
        if settled {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn poll(
    weak: Weak<MainWindow>,
    held: State,
    client: Client,
    ticket: Ticket,
    id: String,
    preset: bool,
) {
    let started = tokio::time::Instant::now();
    loop {
        let ongoing = {
            let state = held.lock().unwrap();
            same_workspace(&state, &client) && state.debug.accepts(&ticket)
        };
        if !ongoing {
            return;
        }
        if started.elapsed() > Duration::from_secs(65) {
            let _=deliver(&weak,&held,&client,&ticket,Err("Debugger is still busy. Use Refresh to reconcile or Cancel; commands are not retried.".into())).await;
            return;
        }
        let result = session::debugger_snapshot(client.http.clone(), client.authority, &id).await;
        let settled = result
            .as_ref()
            .ok()
            .is_some_and(|value| value.get("busy") == Some(&json!(false)));
        let preset_version = result.as_ref().ok().and_then(|value| {
            if settled && preset && value.get("state").and_then(Value::as_str) == Some("paused") {
                Some((value["generation"].as_u64()?, value["revision"].as_u64()?))
            } else {
                None
            }
        });
        let accepted = deliver(&weak, &held, &client, &ticket, result).await;
        if let Acceptance::Cancel(orphan) = &accepted {
            let _ = session::cancel_debugger(&client.http, client.authority, &client.csrf, orphan).await;
            return;
        }
        if accepted != Acceptance::Accepted {
            return;
        }
        if let Some((generation, revision)) = preset_version {
            post_preset_breakpoint(weak, held, client, ticket, id, generation, revision).await;
            return;
        }
        if settled {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn post_preset_breakpoint(
    weak: Weak<MainWindow>,
    held: State,
    client: Client,
    ticket: Ticket,
    id: String,
    generation: u64,
    revision: u64,
) {
    {
        let state = held.lock().unwrap();
        if !same_workspace(&state, &client) || !state.debug.accepts(&ticket) {
            return;
        }
    }
    let result = session::debugger_command(
        &client.http,
        client.authority,
        &client.csrf,
        &id,
        generation,
        revision,
        "breakpoint",
        json!({"action":"add","location":"WorkshopVault.withdraw"}),
    )
    .await;
    if deliver(&weak, &held, &client, &ticket, result).await == Acceptance::Accepted {
        poll_simple(weak, held, client, ticket, id).await;
    }
}
async fn poll_simple(
    weak: Weak<MainWindow>,
    held: State,
    client: Client,
    ticket: Ticket,
    id: String,
) {
    for _ in 0..325 {
        {
            let state = held.lock().unwrap();
            if !same_workspace(&state, &client) || !state.debug.accepts(&ticket) {
                return;
            }
        }
        let result = session::debugger_snapshot(client.http.clone(), client.authority, &id).await;
        let settled = result
            .as_ref()
            .ok()
            .is_some_and(|value| value.get("busy") == Some(&json!(false)));
        let accepted = deliver(&weak, &held, &client, &ticket, result).await;
        if let Acceptance::Cancel(orphan) = &accepted {
            let _ = session::cancel_debugger(&client.http, client.authority, &client.csrf, orphan).await;
            return;
        }
        if accepted != Acceptance::Accepted || settled {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn cancel(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if !state.active || !state.workspace_ready || !state.debug.can_cancel() {
            return;
        }
        state
            .console
            .cancel_all_pending("Worker cancellation requested.");
        let (id, epoch) = state.debug.cancel();
        update_summary(&mut state);
        (
            client(&state),
            id,
            epoch,
            state.debug_prepared_launch.clone(),
        )
    };
    super::paint(&weak, &held);
    let next = runtime.clone();
    runtime.spawn(async move {
        let (client, id, epoch, recovery) = prepared;
        let result = match (id, recovery) {
            (Some(id), _) => session::cancel_debugger(&client.http, client.authority, &client.csrf, &id).await,
            (None, Some(request)) => {
                super::debug_transport::reconcile_cancel(&client.http, client.authority, &client.csrf, &request).await
            }
            (None, None) => return,
        };
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if !state.active
                || !state.workspace_ready
                || state.workspace_epoch != client.workspace_epoch
            {
                return;
            }
            state.debug.cancelled(epoch, result);
            if state.debug.phase == Phase::Cancelled {
                state.debug_prepared_launch = None;
            }
            update_summary(&mut state);
            let again = std::mem::take(&mut state.debug_start_again) && state.debug.can_start();
            drop(state);
            super::paint(&weak, &held);
            if again {
                start(weak, held, next);
            }
        });
    });
}

fn allowed_command(debug: &DebugSession, method: &str, params: &Value) -> Result<(), String> {
    let capabilities = debug.snapshot.as_ref().map(|value| &value.capabilities);
    match method {
        "navigate" => {
            let action = params
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if ![
                "continue",
                "step_opcode",
                "step_line",
                "next_line",
                "finish",
                "restart",
                "run_to",
            ]
            .contains(&action)
            {
                return Err("Unsupported navigation action.".into());
            }
            if ["step_line", "next_line"].contains(&action)
                && !capabilities.is_some_and(|value| value.source)
            {
                return Err("Source stepping is unavailable for this frame.".into());
            }
            if action == "run_to"
                && !params
                    .get("location")
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty() && value.len() <= 1024)
            {
                return Err("Enter a location such as File.sol:42 or *0x20.".into());
            }
        }
        "evaluate" => {
            if !capabilities.is_some_and(|value| value.solidity) {
                return Err("Solidity evaluation requires matching, supported build-info.".into());
            }
            if params.get("keep") != Some(&json!(false)) {
                return Err("Native evaluation discards effects; Keep is not exposed.".into());
            }
            if !params
                .get("expression")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty() && value.len() <= 4096)
            {
                return Err("Enter a bounded Solidity expression.".into());
            }
        }
        "breakpoint" => {
            let action = params["action"].as_str().unwrap_or_default();
            if !["add", "delete", "list", "opcode", "watch"].contains(&action) {
                return Err("Unsupported breakpoint action.".into());
            }
        }
        "snapshot" | "refresh" => {}
        "export_capture" => {}
        _ => return Err("Unsupported native debugger method.".into()),
    }
    Ok(())
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// `name  type = value` per line, names and types aligned.
fn values_view(rows: &Value, empty: &str) -> String {
    let rows: Vec<&Value> = rows.as_array().into_iter().flatten().collect();
    if rows.is_empty() {
        return empty.into();
    }
    let width = |key: &str| rows.iter().map(|row| text_of(&row[key]).chars().count()).max().unwrap_or(0).min(28);
    let (names, types) = (width("name").max(2), width("type"));
    rows.iter()
        .map(|row| {
            let name = Some(text_of(&row["name"])).filter(|name| !name.is_empty()).unwrap_or("_");
            let value = if row["available"] == false { format!("({})", text_of(&row["reason"])) } else { display(&row["value"]) };
            format!("{name:names$}  {:types$} = {value}", text_of(&row["type"]))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn locals_view(pane: &Value) -> String {
    unavailable(pane).unwrap_or_else(|| values_view(&pane["locals"], "No locals here."))
}

fn arguments_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    if pane["decoded"] == true {
        return format!("{}\n\n{}", text_of(&pane["signature"]), values_view(&pane["args"], "No arguments."));
    }
    match pane["calldata_hex"].as_str() {
        Some(data) => format!("Not decoded: the called contract's ABI is not known.\n\n{data}"),
        None => pretty(pane),
    }
}

/// One call per line, the current one first.
fn calls_view(pane: &Value) -> String {
    let Some(rows) = pane["frames"].as_array() else { return unavailable(pane).unwrap_or_else(|| pretty(pane)) };
    rows.iter()
        .map(|row| {
            let file = text_of(&row["file"]).rsplit(['/', '\\']).next().unwrap_or_default();
            let place = match row["line"].as_u64() {
                Some(line) if !file.is_empty() => format!("{file}:{line}"),
                _ => format!("pc {}", display(&row["pc"])),
            };
            format!("{}  {}  {place}", display(&row["index"]), text_of(&row["name"]))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One word per line, the top first.
fn stack_view(pane: &Value) -> String {
    let Some(rows) = pane["items"].as_array() else { return unavailable(pane).unwrap_or_else(|| pretty(pane)) };
    if rows.is_empty() {
        return "The stack is empty.".into();
    }
    rows.iter()
        .enumerate()
        .map(|(at, row)| {
            let word = row["hex"].as_str().or(row.as_str()).map_or_else(|| display(row), str::to_string);
            format!("{:>3}  {word}", row["index"].as_u64().unwrap_or(at as u64))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Why a pane has nothing to show, when the worker says so.
fn unavailable(pane: &Value) -> Option<String> {
    let reason = pane["error"]["message"].as_str().or_else(|| if pane["available"] == false { pane["reason"].as_str() } else { None });
    reason.map(|reason| format!("Not available here: {reason}")).or_else(|| pane.is_null().then(|| pretty(pane)))
}

fn hex_offset(value: &Value) -> String {
    value.as_u64().map_or_else(|| display(value), |offset| format!("0x{offset:02x}"))
}

/// A 32-byte word without its leading zeros, as the stack shows it.
fn short_word(word: &str) -> String {
    let digits = word.trim_start_matches("0x");
    if digits.len() < 64 {
        return format!("0x{digits}");
    }
    let short = digits.trim_start_matches('0');
    format!("0x{}", if short.is_empty() { "0" } else { short })
}

/// One word per line under the name of its region.
fn memory_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    let size = pane["memory_size"].as_u64().unwrap_or(0);
    let mut lines = Vec::new();
    let mut region = None;
    for row in pane["items"].as_array().into_iter().flatten().filter(|row| row["beyond"] != true) {
        let name = Some(text_of(&row["region"])).filter(|name| !name.is_empty()).unwrap_or("data");
        if region != Some(name) {
            lines.push(format!("# {name}"));
            region = Some(name);
        }
        lines.push(format!("{:>6}  {}", hex_offset(&row["offset"]), short_word(text_of(&row["hex"]))));
    }
    if lines.is_empty() {
        return format!("Nothing here: memory is {size} bytes long.");
    }
    lines.push(if pane["truncated"] == true { format!("(memory is {size} bytes long; read another offset for more)") } else { format!("(end of memory, {size} bytes)") });
    lines.join("\n")
}

fn storage_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    let rows: Vec<&Value> = pane["items"].as_array().into_iter().flatten().collect();
    let width = rows.iter().map(|row| display(&row["slot"]).len()).max().unwrap_or(0).min(8);
    let mut lines = vec![format!("Contract {}", text_of(&pane["address"])), String::new()];
    lines.extend(rows.iter().map(|row| {
        let slot = format!("slot {:<width$}", display(&row["slot"]));
        match row["name"].as_str() {
            Some(name) => format!("{slot}  {name} = {}  ({})", display(&row["value"]), text_of(&row["type"])),
            None => format!("{slot}  {}", display(&row["hex"])),
        }
    }));
    if pane["truncated"] == true {
        lines.push("(more variables are not shown; read their slots above)".into());
    }
    lines.join("\n")
}

/// The function, then its arguments as 32-byte words.
fn calldata_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    let total = pane["total"].as_u64().unwrap_or(0);
    if total == 0 {
        return "This call has no calldata.".into();
    }
    let data = text_of(&pane["hex"]).trim_start_matches("0x");
    let selector = pane["selector"].as_str();
    let mut lines = vec![match (pane["signature"].as_str(), selector) {
        (Some(signature), Some(selector)) => format!("{signature}  {selector}"),
        (None, Some(selector)) => format!("Unknown function  {selector}"),
        _ => "No function selector".into(),
    }];
    let skipped = if selector.is_some() { 4 } else { 0 };
    let words = data.as_bytes().get(skipped * 2..).unwrap_or_default().chunks(64);
    lines.extend(words.enumerate().map(|(at, word)| format!("{:>6}  {}", format!("0x{:02x}", skipped + at * 32), short_word(&String::from_utf8_lossy(word)))));
    lines.push(if pane["truncated"] == true { format!("(first {} of {total} bytes)", display(&pane["size"])) } else { format!("({total} bytes)") });
    lines.join("\n")
}

fn logs_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    let rows: Vec<&Value> = pane["logs"].as_array().into_iter().flatten().collect();
    if rows.is_empty() {
        return "No events were emitted yet.".into();
    }
    let mut lines = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let event = row["event"].as_str();
        lines.push(format!("{at}  {}  from {}", event.unwrap_or("Unknown event"), text_of(&row["address"])));
        // The first topic only repeats a known event's name.
        let topics = row["topics"].as_array().into_iter().flatten().enumerate().skip(usize::from(event.is_some()));
        lines.extend(topics.map(|(index, topic)| format!("   topic {index}  {}", display(topic))));
        if !matches!(text_of(&row["data"]), "" | "0x") {
            let cut = if row["truncated"] == true { format!("…  ({} bytes)", display(&row["data_size"])) } else { String::new() };
            lines.push(format!("   data     {}{cut}", text_of(&row["data"])));
        }
    }
    if pane["truncated"] == true {
        lines.push(format!("(first {} of {} events)", rows.len(), display(&pane["total"])));
    }
    lines.join("\n")
}

/// Most expensive first, by source line and by opcode.
fn gas_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    let mut lines = vec!["# by source line".to_string()];
    for row in pane["by_source_line"].as_array().into_iter().flatten() {
        let file = text_of(&row["file"]).rsplit(['/', '\\']).next().unwrap_or_default();
        let place = match row["line"].as_u64() {
            Some(line) if line > 0 => format!("{file}:{line}  {}", text_of(&row["text"])),
            _ => "(code without a source line)".into(),
        };
        lines.push(format!("{:>8}  {place}", display(&row["gas"])));
    }
    let mut opcodes: Vec<(&String, u64)> = pane["by_opcode"].as_object().into_iter().flatten().map(|(name, gas)| (name, gas.as_u64().unwrap_or(0))).collect();
    if opcodes.is_empty() && lines.len() == 1 {
        return "No gas was measured yet.".into();
    }
    opcodes.sort_by_key(|(_, gas)| std::cmp::Reverse(*gas));
    lines.extend([String::new(), "# by opcode".to_string()]);
    lines.extend(opcodes.iter().map(|(name, gas)| format!("{gas:>8}  {name}")));
    lines.join("\n")
}

/// What changed between the last two stops.
fn changes_view(pane: &Value) -> String {
    if let Some(reason) = unavailable(pane) {
        return reason;
    }
    let mut lines = vec!["Since the previous stop:".to_string(), format!("gas used     {}", display(&pane["gas_used"]))];
    for (key, name) in [("pc", "pc"), ("depth", "call depth"), ("memory_size", "memory bytes"), ("stack", "stack words")] {
        let (from, to) = (&pane[key]["from"], &pane[key]["to"]);
        if from.is_null() || to.is_null() {
            continue;
        }
        let show = |value| if key == "pc" { hex_offset(value) } else { display(value) };
        lines.push(if from == to { format!("{name:<12} {} (same)", show(to)) } else { format!("{name:<12} {} → {}", show(from), show(to)) });
    }
    for (key, name) in [("pushed", "pushed"), ("popped", "popped")] {
        lines.extend(pane["stack"][key].as_array().into_iter().flatten().map(|row| format!("  {name}  {}", display(&row["hex"]))));
    }
    lines.extend(pane["memory_changed"].as_array().into_iter().flatten().map(|row| {
        format!("  memory at {}, {} bytes: {}{}", hex_offset(&row["offset"]), display(&row["length"]), text_of(&row["new_hex"]), if row["length"].as_u64() > Some(32) { "…" } else { "" })
    }));
    lines.join("\n")
}

/// `1  function Vault.deposit, hit 2 times` per breakpoint.
fn breakpoints_view(pane: &Value) -> String {
    let rows = pane["breakpoints"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return "No breakpoints.".into();
    }
    rows.iter()
        .map(|row| {
            let words: Vec<&str> = text_of(&row["description"]).split_whitespace().collect();
            let condition = row["condition"].as_str().filter(|text| !text.is_empty()).map(|text| format!("  if {text}")).unwrap_or_default();
            let words = if words.first().is_some_and(|word| **word == display(&row["id"])) { &words[1..] } else { &words[..] };
            format!("{}  {}{condition}", display(&row["id"]), words.join(" "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn local_snapshot(debug: &DebugSession, pane: Option<&str>) -> String {
    let Some(snapshot) = &debug.snapshot else {
        return "No snapshot available.".into();
    };
    let value = match pane {
        None | Some("registers") => &snapshot.status,
        Some("frames") => &snapshot.panes.frames,
        Some("locals") => &snapshot.panes.locals,
        Some("arguments") => &snapshot.panes.arguments,
        Some("gas") => &snapshot.panes.gas,
        Some("logs") => &snapshot.panes.logs,
        Some("storage") => &snapshot.panes.storage,
        Some("breakpoints") => &snapshot.breakpoints,
        _ => &Value::Null,
    };
    let prefix = if debug.can_command() {
        ""
    } else {
        "Retained snapshot, not a live execution context:\n"
    };
    if pane.is_none() || pane == Some("registers") {
        let keys = ["pc", "opcode", "gas", "gas_remaining", "gas_used", "depth", "stopped", "finished", "location", "stack_size", "memory_size"];
        let public = value.as_object().map(|object| object.iter().filter(|(key, _)| keys.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect::<serde_json::Map<_, _>>()).unwrap_or_default();
        return format!("{prefix}{}\n{}", debug.phase.label(), pretty(&Value::Object(public)));
    }
    let text = match pane {
        Some("locals") => locals_view(value),
        Some("gas") => gas_view(value),
        Some("logs") => logs_view(value),
        Some("storage") => storage_view(value),
        Some("arguments") => arguments_view(value),
        Some("frames") => calls_view(value),
        Some("breakpoints") => breakpoints_view(value),
        _ => pretty(value),
    };
    format!("{prefix}{text}")
}

fn console_admitted(
    state: &DesktopState,
    action: &Result<super::console::ConsoleAction, String>,
) -> bool {
    state.active
        && state.workspace_ready
        && (!state.transition_pending()
            || matches!(action, Ok(super::console::ConsoleAction::Cancel)))
}

pub fn console(
    weak: Weak<MainWindow>,
    held: State,
    runtime: tokio::runtime::Handle,
    input: String,
) {
    use super::console::{ConsoleAction, LocalQuery};
    let action = super::console::parse(&input);
    let entry = {
        let mut state = held.lock().unwrap();
        if !console_admitted(&state, &action) {
            return;
        }
        state.console.submit(&input)
    };
    match action {
        Err(error) => {
            held.lock().unwrap().console.finish(entry, Err(error));
        }
        Ok(ConsoleAction::Cancel) => {
            let can_cancel = {
                let mut state = held.lock().unwrap();
                let can_cancel = state.active && state.workspace_ready && state.debug.can_cancel();
                let result = if can_cancel {
                    Ok("Cancelling the shared worker, not pausing it.".into())
                } else {
                    Err("No active debugger worker to cancel.".into())
                };
                state.console.finish(entry, result);
                can_cancel
            };
            if can_cancel {
                cancel(weak.clone(), held.clone(), runtime);
            }
        }
        Ok(ConsoleAction::Remote { method, params }) => {
            command_tracked(
                weak.clone(),
                held.clone(),
                runtime,
                method,
                params,
                Some(entry),
            );
        }
        Ok(ConsoleAction::Local(query)) => {
            let mut state = held.lock().unwrap();
            let output=match query {
                LocalQuery::Help=>"Commands: c/continue; s/step [count]; si/stepi [count]; n/next [count]; finish; until File.sol:line or *PC; run/reset (capability); p/print EXPR (discard); ptype EXPR; bt; info locals/args/storage/gas/logs/registers/breakpoints; list [line]; disas [PC]; x/32xb OFFSET (bounded64word window); b/break File.sol:line, Contract.function or *PC [if EXPR]; breakop OPCODE; watch EXPR; delete ID; history; clear; cancel. No shell, files, set, Keep, Yul/vm, frame selection, nexti or $N history.".into(),
                LocalQuery::History=>state.console.history().iter().enumerate().map(|(index,text)|format!("{} {text}",index+1)).collect::<Vec<_>>().join("\n"),
                LocalQuery::Clear=>{state.console.clear();"Transcript cleared; running commands were retained.".into()},
                LocalQuery::Status=>local_snapshot(&state.debug, None),
                LocalQuery::Pane(name)=>local_snapshot(&state.debug, Some(name)),
            };
            state.console.finish(entry, Ok(output));
        }
    }
    {
        let mut state = held.lock().unwrap();
        state.console.set_draft("");
        state.console_choices.close();
    }
    if let Some(ui) = weak.upgrade() {
        ui.global::<super::PanelData>().set_console_input("".into());
    }
    super::paint(&weak, &held);
}

pub fn render(ui: &MainWindow, state: &DesktopState) {
    let debug = &state.debug;
    let data = ui.global::<DebugData>();
    if data.get_launch_mode() != state.debug_launch_mode {
        data.set_launch_mode(state.debug_launch_mode);
    }
    macro_rules! project_launch {
        ($value:expr, $get:ident, $set:ident) => {
            if data.$get().as_str() != $value {
                data.$set($value.into());
            }
        };
    }
    project_launch!(state.debug_foundry_target.as_str(), get_foundry_target, set_foundry_target);
    project_launch!(state.debug_foundry_match.as_str(), get_foundry_match, set_foundry_match);
    project_launch!(state.debug_foundry_breakpoints.as_str(), get_foundry_breakpoints, set_foundry_breakpoints);
    if data.get_foundry_run_to_break() != state.debug_foundry_run_to_break {
        data.set_foundry_run_to_break(state.debug_foundry_run_to_break);
    }
    project_launch!(state.debug_capture_id.as_str(), get_capture_id, set_capture_id);
    project_launch!(state.debug_build_info_id.as_str(), get_build_info_id, set_build_info_id);
    project_launch!(state.debug_launch_summary.as_str(), get_launch_summary, set_launch_summary);
    project_launch!(state.debug_capture_status.as_str(), get_capture_status, set_capture_status);
    if state.debug_launch_mode == 2 {
        data.set_saved_captures(super::model(super::captures::list(&state.workspace).into_iter().map(Into::into).collect()));
    }
    if data.get_foundry_trusted() != state.debug_foundry_trusted {
        data.set_foundry_trusted(state.debug_foundry_trusted);
    }
    super::set_strings(&state.debug_test_files, &data.get_test_files(), |rows| data.set_test_files(rows));
    super::set_strings(&state.debug_tests, &data.get_tests(), |rows| data.set_tests(rows));
    data.set_start_block(start_block(state).into());
    data.set_launch_form(!debug.on_screen());
    data.set_headline(headline(debug).into());
    data.set_phase(debug.phase.label().into());
    data.set_status(
        if debug.pending() {
            format!(
                "{}: operation in flight, Cancel remains independent",
                debug.phase.label()
            )
        } else {
            format!("{}: local worker only, no broadcast", debug.phase.label())
        }
        .into(),
    );
    data.set_notice(debug.notice.clone().into());
    data.set_can_start(
        state.workspace_ready
            && !state.transition_pending()
            && debug.can_start(),
    );
    let commands_enabled = state.workspace_ready && !state.transition_pending();
    data.set_can_launch(commands_enabled && (debug.can_start() || debug.phase == Phase::Failed));
    data.set_launch_error(launch_error(debug).into());
    data.set_can_command(commands_enabled && debug.can_command());
    data.set_can_cancel(state.active && state.workspace_ready && debug.can_cancel());
    data.set_has_snapshot(debug.snapshot.is_some());
    data.set_can_refresh(commands_enabled && debug.can_refresh());
    let capabilities = debug
        .snapshot
        .as_ref()
        .map(|snapshot| &snapshot.capabilities);
    data.set_source_available(capabilities.is_some_and(|value| value.source));
    data.set_solidity_available(capabilities.is_some_and(|value| value.solidity));
    data.set_restart_available(commands_enabled && debug.can_restart());
    data.set_capability_reason(capabilities.map(|value| value.reason.clone()).unwrap_or_else(|| {
        match state.debug_launch_mode {
            0 => "Built-in example selected; source, locals and Solidity evaluation depend on its bundled build-info.",
            1 => "Foundry test selected; viaIR or optimized locals and Solidity evaluation may be unavailable.",
            _ => "Saved capture selected; capabilities depend on the capture and matching build-info resource.",
        }
        .into()
    }).into());
    data.set_code_mode(debug.code_mode);
    data.set_inspector_tab(debug.inspector_tab);
    data.set_inspect_tab(debug.inspect_tab);
    macro_rules! project_draft {
        ($key:literal, $get:ident, $set:ident) => {
            let value = draft(state, $key);
            if data.$get().as_str() != value {
                data.$set(value.into());
            }
        };
    }
    project_draft!("run-to", get_run_to, set_run_to);
    project_draft!("evaluate-input", get_evaluate_input, set_evaluate_input);
    project_draft!("memory-offset", get_memory_offset, set_memory_offset);
    project_draft!("storage-slots", get_storage_slots, set_storage_slots);
    project_draft!("source-start", get_source_start, set_source_start);
    project_draft!("around-pc", get_around_pc, set_around_pc);
    if let Some(snapshot) = &debug.snapshot {
        let status = &snapshot.status;
        let execution = execution_stats(status);
        if data.get_execution().row_count() != execution.len()
            || execution.iter().enumerate().any(|(index, stat)| data.get_execution().row_data(index).as_ref() != Some(stat))
        {
            data.set_execution(super::model(execution));
        }
        data.set_breakpoint_here(breakpoint_location(status).unwrap_or_default().into());
        data.set_location(
            format!(
                "PC {} · {} · {}:{}",
                display(&status["pc"]),
                display(&status["mnemonic"]),
                display(&status["location"]["file"]),
                display(&status["location"]["line"])
            )
            .into(),
        );
        let fork = &snapshot.fork;
        let baseline = fork
            .get("baseline")
            .or_else(|| status.get("baseline"))
            .cloned()
            .unwrap_or(Value::Null);
        data.set_baseline(
            if baseline.get("validated") == Some(&json!(true)) {
                "Captured receipt agreement, offline / may be synthetic"
            } else {
                "Not independently validated; synthetic offline fixture"
            }
            .into(),
        );
        let experiment = fork.get("experiment_result").unwrap_or(&Value::Null);
        data.set_outcome(evm_outcome_label(status, experiment).into());
        data.set_completion(
            if status.get("finished") == Some(&json!(true)) {
                "Worker completion: completed"
            } else {
                "Worker completion: not completed"
            }
            .into(),
        );
        data.set_divergence(
            if fork.get("diverged") == Some(&json!(true))
                || status.get("diverged") == Some(&json!(true))
            {
                "Local divergence reported"
            } else {
                "No local divergence reported"
            }
            .into(),
        );
        data.set_frames_text(pretty(&snapshot.panes.frames).into());
        data.set_locals_text(
            if snapshot.capabilities.locals {
                pretty(&snapshot.panes.locals)
            } else {
                format!("Locals unavailable: {}", snapshot.capabilities.reason)
            }
            .into(),
        );
        data.set_arguments_text(pretty(&snapshot.panes.arguments).into());
        macro_rules! pane_view {
            ($text:expr, $get:ident, $set:ident) => {{
                let text = $text;
                if data.$get().as_str() != text {
                    data.$set(text.into());
                }
            }};
        }
        pane_view!(locals_view(&snapshot.panes.locals), get_locals_view, set_locals_view);
        pane_view!(arguments_view(&snapshot.panes.arguments), get_arguments_view, set_arguments_view);
        pane_view!(calls_view(&snapshot.panes.frames), get_calls_view, set_calls_view);
        pane_view!(stack_view(&snapshot.panes.stack), get_stack_view, set_stack_view);
        pane_view!(memory_view(&snapshot.panes.memory), get_memory_view, set_memory_view);
        pane_view!(storage_view(&snapshot.panes.storage), get_storage_view, set_storage_view);
        pane_view!(calldata_view(&snapshot.panes.calldata), get_calldata_view, set_calldata_view);
        pane_view!(logs_view(&snapshot.panes.logs), get_logs_view, set_logs_view);
        pane_view!(gas_view(&snapshot.panes.gas), get_gas_view, set_gas_view);
        pane_view!(changes_view(&snapshot.panes.diff), get_diff_view, set_diff_view);
        let (title, rows) = code_rows(snapshot, debug.code_mode);
        data.set_code_title(title.into());
        let previous = data.get_code_rows();
        let same = previous.row_count() == rows.len()
            && rows
                .iter()
                .enumerate()
                .all(|(index, row)| previous.row_data(index).as_ref() == Some(row));
        if !same {
            data.set_current_code_index(
                rows.iter()
                    .position(|row| row.current)
                    .map(|index| index as i32)
                    .unwrap_or(-1),
            );
            data.set_code_rows(ModelRc::new(VecModel::from(rows)));
            data.set_code_revision(data.get_code_revision().wrapping_add(1));
        }
        let pane = match debug.inspect_tab {
            0 => &snapshot.panes.stack,
            1 => &snapshot.panes.memory,
            2 => &snapshot.panes.storage,
            3 => &snapshot.panes.calldata,
            4 => &snapshot.panes.logs,
            5 => &snapshot.panes.gas,
            _ => &snapshot.panes.diff,
        };
        let text = pretty(pane);
        if data.get_inspect_text().as_str() != text {
            data.set_inspect_text(text.into());
        }
        macro_rules! pane_text {
            ($value:expr,$get:ident,$set:ident) => {{
                let text = pretty($value);
                if data.$get().as_str() != text {
                    data.$set(text.into());
                }
            }};
        }
        pane_text!(&snapshot.panes.stack, get_stack_text, set_stack_text);
        pane_text!(&snapshot.panes.memory, get_memory_text, set_memory_text);
        pane_text!(&snapshot.panes.storage, get_storage_text, set_storage_text);
        pane_text!(
            &snapshot.panes.calldata,
            get_calldata_text,
            set_calldata_text
        );
        pane_text!(&snapshot.panes.logs, get_logs_text, set_logs_text);
        pane_text!(&snapshot.panes.gas, get_gas_text, set_gas_text);
        pane_text!(&snapshot.panes.diff, get_diff_text, set_diff_text);
        let output = output_text(&snapshot.panes.output);
        if data.get_output_text().as_str() != output {
            data.set_output_text(output.into());
        }
    } else {
        // A failed start has no snapshot; its error is the output.
        let output = debug.envelope.as_ref().and_then(|envelope| envelope.error.as_ref()).map(|error| format!("{}: {}", error.code, error.message)).unwrap_or_default();
        if data.get_output_text().as_str() != output {
            data.set_output_text(output.into());
        }
        data.set_location("No paused execution context".into());
        if data.get_execution().row_count() > 0 {
            data.set_execution(super::model(Vec::<ExecStat>::new()));
        }
        data.set_breakpoint_here("".into());
        data.set_baseline("No baseline supplied".into());
        data.set_outcome("EVM outcome: not reported".into());
        data.set_completion("Worker completion: not started".into());
        data.set_divergence("Local offline only".into());
        data.set_code_title("".into());
        if data.get_code_rows().row_count() > 0 {
            data.set_code_rows(super::model(Vec::<CodeRow>::new()));
        }
        data.set_current_code_index(-1);
        for setter in [
            DebugData::set_frames_text,
            DebugData::set_locals_view,
            DebugData::set_arguments_view,
            DebugData::set_calls_view,
            DebugData::set_stack_view,
            DebugData::set_memory_view,
            DebugData::set_storage_view,
            DebugData::set_calldata_view,
            DebugData::set_logs_view,
            DebugData::set_gas_view,
            DebugData::set_diff_view,
            DebugData::set_locals_text,
            DebugData::set_arguments_text,
            DebugData::set_inspect_text,
            DebugData::set_stack_text,
            DebugData::set_memory_text,
            DebugData::set_storage_text,
            DebugData::set_calldata_text,
            DebugData::set_logs_text,
            DebugData::set_gas_text,
            DebugData::set_diff_text,
        ] {
            setter(
                &data,
                "Nothing to show yet.".into(),
            );
        }
    }
    let result =
        debug.result.as_ref().map(pretty).unwrap_or_else(|| {
            "No evaluation result. Expressions discard effects by default.".into()
        });
    if data.get_result_text().as_str() != result {
        data.set_result_text(result.into());
    }
}

/// What the form still needs before Start, or nothing.
fn start_block(state: &DesktopState) -> &'static str {
    match state.debug_launch_mode {
        1 if state.debug_foundry_target.trim().is_empty() => "Choose a test file first.",
        1 if !state.debug_foundry_trusted => "Tick the box above to start.",
        2 if state.debug_capture_id.is_empty() => "Open a capture first.",
        _ => "",
    }
}

/// Why the last run did not start. Empty after a run that was simply closed.
fn launch_error(debug: &DebugSession) -> String {
    if debug.on_screen() || matches!(debug.phase, Phase::Preparing | Phase::Cancelling) {
        return String::new();
    }
    let reported = debug.envelope.as_ref().and_then(|envelope| envelope.error.as_ref()).map(|error| error.message.clone());
    reported.unwrap_or_else(|| if debug.notice == super::debug_session::CLOSED { String::new() } else { debug.notice.clone() })
}

/// Where the run stands, beside the step buttons.
fn headline(debug: &DebugSession) -> String {
    let location = debug.snapshot.as_ref().map(|snapshot| &snapshot.status["location"]);
    let file = location.and_then(|location| location["file"].as_str()).and_then(|file| file.rsplit(['/', '\\']).next());
    let line = location.and_then(|location| location["line"].as_u64());
    match (debug.phase, file, line) {
        (Phase::Paused, Some(file), Some(line)) => format!("Paused at {file}:{line}"),
        (Phase::Paused, ..) => "Paused, no source here".into(),
        (Phase::Running, ..) => "Running…".into(),
        (Phase::Preparing, ..) => "Starting…".into(),
        (Phase::Finished, ..) => "Finished".into(),
        (Phase::Failed, ..) => "Could not start".into(),
        (Phase::Cancelling, ..) => "Closing…".into(),
        _ => String::new(),
    }
}

/// The worker's output pane: compiler notices, launch breakpoints and how
/// the run ended, one per line.
fn output_text(pane: &Value) -> String {
    let lines: Vec<&str> = pane["lines"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let mut text = lines.join("\n");
    if pane["truncated"] == true {
        text.push_str("\n(earlier lines dropped)");
    }
    text
}

fn code_rows(snapshot: &super::debug_session::Snapshot, mode: i32) -> (String, Vec<CodeRow>) {
    let pane = if mode == 0 {
        &snapshot.panes.source
    } else {
        &snapshot.panes.disassembly
    };
    let rows = pane
        .get(if mode == 0 { "items" } else { "rows" })
        .and_then(Value::as_array);
    let title = if mode == 0 {
        format!(
            "{}{}",
            display(&pane["file"]),
            if pane["truncated"] == true { " · part of the file" } else { "" }
        )
    } else {
        "Instructions around the current one".into()
    };
    let rows = rows
        .map(|values| {
            values
                .iter()
                .take(1024)
                .map(|row| CodeRow {
                    position: display(&row[if mode == 0 { "line" } else { "pc" }]).into(),
                    text: if mode == 0 {
                        row["text"]
                            .as_str()
                            .unwrap_or("Invalid source row")
                            .to_string()
                    } else {
                        row.get("text")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                format!(
                                    "{} {}",
                                    display(&row["mnemonic"]),
                                    row.get("immediate")
                                        .or_else(|| row.get("operand"))
                                        .map(display)
                                        .unwrap_or_default()
                                )
                            })
                    }
                    .into(),
                    current: row["current"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_else(|| {
            vec![CodeRow {
                position: "".into(),
                text: pretty(pane).into(),
                current: false,
            }]
        });
    let rows = if mode == 0 { dedent(rows) } else { rows };
    (title, rows)
}

/// Drop the indentation every non-blank line of the window shares, so a
/// function deep inside a contract starts at the gutter. Relative
/// indentation between the lines is kept.
fn dedent(rows: Vec<CodeRow>) -> Vec<CodeRow> {
    let common = rows
        .iter()
        .filter(|row| !row.text.trim().is_empty())
        .map(|row| row.text.len() - row.text.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    if common == 0 {
        return rows;
    }
    rows.into_iter()
        .map(|row| {
            let text = row.text.as_str();
            let cut = text.len() - text.trim_start_matches([' ', '\t']).len();
            CodeRow { text: text[cut.min(common)..].into(), ..row }
        })
        .collect()
}
/// The at-a-glance execution card: PC, gas left, call depth, opcode and step.
fn execution_stats(status: &Value) -> Vec<ExecStat> {
    let pc = status["pc"]
        .as_u64()
        .map(|pc| format!("0x{pc:x}"))
        .unwrap_or_else(|| display(&status["pc"]));
    let gas = &status["gas"];
    let gas = gas["remaining"]
        .as_u64()
        .or_else(|| status["gas_remaining"].as_u64())
        .or_else(|| gas.as_u64())
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unavailable".into());
    let opcode = status["mnemonic"]
        .as_str()
        .or_else(|| status["opcode"].as_str())
        .unwrap_or("unavailable");
    [
        ("PC", pc),
        ("Gas left", gas),
        ("Depth", display(&status["depth"])),
        ("Opcode", opcode.into()),
        ("Step", display(&status["step"])),
    ]
    .into_iter()
    .map(|(label, value)| ExecStat { label: label.into(), value: value.into() })
    .collect()
}

fn evm_outcome_label(status: &Value, experiment: &Value) -> String {
    if status.get("stopped") == Some(&Value::Bool(true)) {
        return format!("EVM outcome: {}", display(&status["stop_reason"]));
    }
    let status_success = status.get("success").and_then(Value::as_bool);
    let experiment_success = experiment.get("success").and_then(Value::as_bool);
    if status_success.zip(experiment_success).is_some_and(|(status, experiment)| status != experiment) {
        return "EVM outcome: inconsistent result".into();
    }
    let success = experiment_success.or(status_success);
    if let Some(detail) = status.get("terminal_outcome").filter(|value| !value.is_null()) {
        if detail.get("schema").and_then(Value::as_str) != Some("chasm-execution/1") {
            return "EVM outcome: unknown".into();
        }
        let kind = detail.get("kind").and_then(Value::as_str);
        let halt_reason = detail.get("halt_reason");
        let out_of_gas = detail.get("out_of_gas");
        let valid_shape = match kind {
            Some("success" | "revert") => halt_reason == Some(&Value::Null) && out_of_gas == Some(&Value::Null),
            Some("halt") => halt_reason.and_then(Value::as_str).is_some()
                && out_of_gas.is_some_and(|value| value.is_null() || value.is_string()),
            _ => false,
        };
        if !valid_shape {
            return "EVM outcome: unknown".into();
        }
        if let Some(expected) = success {
            if matches!(kind, Some("success" | "revert" | "halt")) && (kind == Some("success")) != expected {
                return "EVM outcome: inconsistent result".into();
            }
        }
        return match kind {
            Some("success") => "EVM outcome: success".into(),
            Some("revert") => "EVM outcome: reverted".into(),
            Some("halt") => match detail.get("halt_reason").and_then(Value::as_str) {
                Some("out_of_gas") => "EVM outcome: out of gas".into(),
                Some("invalid_opcode" | "opcode_not_found") => "EVM outcome: invalid opcode".into(),
                Some("invalid_jump") => "EVM outcome: invalid jump".into(),
                Some("stack_underflow") => "EVM outcome: stack underflow".into(),
                Some("stack_overflow") => "EVM outcome: stack overflow".into(),
                Some("precompile_error") => "EVM outcome: precompile error".into(),
                _ => "EVM outcome: halted (reason unavailable)".into(),
            },
            _ => "EVM outcome: unknown".into(),
        };
    }
    match success {
        Some(true) => "EVM outcome: success".into(),
        Some(false) => "EVM outcome: failed (reason unavailable)".into(),
        None => format!("EVM outcome: {}", display(&status["stop_reason"])),
    }
}

/// `File.sol:LINE` for the paused source line, the location a breakpoint at
/// the current position uses. Opcode-only stops have no source location.
fn breakpoint_location(status: &Value) -> Option<String> {
    let location = &status["location"];
    let file = location["file"].as_str().filter(|file| !file.is_empty())?;
    let line = location["line"].as_u64()?;
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    Some(format!("{name}:{line}"))
}

fn display(value: &Value) -> String {
    match value {
        Value::Null => "unavailable".into(),
        Value::String(text) => text.clone(),
        _ => value.to_string(),
    }
}
fn pretty(value: &Value) -> String {
    if value.is_null() {
        "Unavailable at this state. Last-stop diff is not a complete trace or restorable checkpoint.".into()
    } else {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "Invalid pane data".into())
    }
}
fn window_params(memory: &str, slots: &str, source: &str, pc: &str) -> Result<Value, String> {
    let mut params = json!({});
    for (key, text, minimum, maximum) in [
        ("memoryOffset", memory, 0, 16 * 1024 * 1024u64),
        ("sourceStart", source, 1, 9_007_199_254_740_991u64),
        ("aroundPc", pc, 0, u32::MAX as u64),
    ] {
        if text.trim().is_empty() {
            continue;
        }
        let value = text
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("{key} must be an exact decimal integer."))?;
        if value < minimum || value > maximum {
            return Err(format!("{key} is outside its allowed window."));
        }
        params[key] = json!(value.to_string());
    }
    if !slots.trim().is_empty() {
        let values = slots.split(',').map(str::trim).collect::<Vec<_>>();
        if values.len() > 64
            || values.iter().any(|value| {
                value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                    || ethers::types::U256::from_dec_str(value).is_err()
            })
        {
            return Err(
                "Storage slots must be at most64 comma-separated uint256 decimal strings.".into(),
            );
        }
        params["storageSlots"] = json!(values);
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_outcome_distinguishes_revert_halt_and_caught_revert() {
        let detail = |kind: &str, reason: Value| json!({"schema":"chasm-execution/1", "kind":kind, "halt_reason":reason, "out_of_gas":null});
        let caught = json!({"success":true, "last_revert":"a caught revert", "terminal_outcome":detail("success", Value::Null)});
        assert_eq!(evm_outcome_label(&caught, &Value::Null), "EVM outcome: success");
        let revert = json!({"success":false, "terminal_outcome":detail("revert", Value::Null)});
        assert_eq!(evm_outcome_label(&revert, &Value::Null), "EVM outcome: reverted");
        let oog = json!({"success":false, "terminal_outcome":detail("halt", json!("out_of_gas"))});
        assert_eq!(evm_outcome_label(&oog, &Value::Null), "EVM outcome: out of gas");
        let invalid = json!({"success":false, "terminal_outcome":detail("halt", json!("invalid_opcode"))});
        assert_eq!(evm_outcome_label(&invalid, &Value::Null), "EVM outcome: invalid opcode");
        let inconsistent = json!({"success":true, "terminal_outcome":detail("revert", Value::Null)});
        assert_eq!(evm_outcome_label(&inconsistent, &Value::Null), "EVM outcome: inconsistent result");
        assert_eq!(evm_outcome_label(&caught, &json!({"success":false})), "EVM outcome: inconsistent result");
        let malformed = json!({"success":true, "terminal_outcome":{"schema":"chasm-execution/1", "kind":"success", "halt_reason":"invalid_opcode", "out_of_gas":null}});
        assert_eq!(evm_outcome_label(&malformed, &Value::Null), "EVM outcome: unknown");
        let legacy = json!({"success":false});
        assert_eq!(evm_outcome_label(&legacy, &Value::Null), "EVM outcome: failed (reason unavailable)");
        let unknown = json!({"success":false, "terminal_outcome":detail("future", Value::Null)});
        assert_eq!(evm_outcome_label(&unknown, &Value::Null), "EVM outcome: unknown");
        let paused = json!({"stopped":true, "stop_reason":"breakpoint", "terminal_outcome":null});
        assert_eq!(evm_outcome_label(&paused, &json!({"success":true})), "EVM outcome: breakpoint");
    }

    #[test]
    fn source_window_drops_only_shared_indentation() {
        let row = |text: &str| CodeRow { position: "1".into(), text: text.into(), current: false };
        let rows = dedent(vec![row("    function f() {"), row(""), row("        x = 1;"), row("    }")]);
        let texts: Vec<_> = rows.iter().map(|row| row.text.to_string()).collect();
        assert_eq!(texts, ["function f() {", "", "    x = 1;", "}"]);
        let flush = dedent(vec![row("contract A {"), row("    uint x;")]);
        assert_eq!(flush[1].text, "    uint x;");
    }

    #[test]
    fn execution_card_and_breakpoint_follow_the_paused_status() {
        let status = json!({
            "pc": 50, "mnemonic": "SSTORE", "depth": 1, "step": 812,
            "gas": {"remaining": 29_000_000u64, "used": 1000},
            "location": {"file": "src/contracts/WorkshopVault.sol", "line": 20}
        });
        let stats: Vec<_> = execution_stats(&status)
            .into_iter()
            .map(|stat| format!("{}={}", stat.label, stat.value))
            .collect();
        assert_eq!(stats, ["PC=0x32", "Gas left=29000000", "Depth=1", "Opcode=SSTORE", "Step=812"]);
        assert_eq!(breakpoint_location(&status).as_deref(), Some("WorkshopVault.sol:20"));
        // A bytecode-only stop offers no source breakpoint; the card still renders.
        let bytecode = json!({"pc": 7, "opcode": "0x5b"});
        assert_eq!(breakpoint_location(&bytecode), None);
        assert_eq!(execution_stats(&bytecode)[3].value, "0x5b");
        assert_eq!(execution_stats(&bytecode)[1].value, "unavailable");
    }

    #[test]
    fn panes_and_breakpoints_read_as_text() {
        let locals = json!([{"name":"fee","type":"uint256","value":"12","available":true}, {"name":"to","type":"address","value":"","available":false,"reason":"optimized out"}]);
        assert_eq!(values_view(&locals, "None."), "fee  uint256 = 12\nto   address = (optimized out)");
        assert_eq!(values_view(&json!([]), "None."), "None.");
        assert_eq!(calls_view(&json!({"frames":[{"index":0,"name":"Vault.withdraw","file":"src/Vault.sol","line":25,"pc":381}, {"index":1,"name":"","file":"","line":null,"pc":7}]})), "0  Vault.withdraw  Vault.sol:25\n1    pc 7");
        assert_eq!(stack_view(&json!({"items":[{"index":0,"hex":"0x3e8","decimal":"1000"}]})), "  0  0x3e8");
        assert_eq!(breakpoints_view(&json!({"breakpoints":[{"id":2,"description":"2   function Vault.withdraw hits 1","condition":"amount > 5"}]})), "2  function Vault.withdraw hits 1  if amount > 5");
        assert_eq!(breakpoints_view(&json!({})), "No breakpoints.");
        assert!(arguments_view(&json!({"decoded":false,"calldata_hex":"0x01"})).ends_with("0x01"));
    }

    #[test]
    fn state_panes_read_as_text() {
        let memory = json!({"memory_size":96,"truncated":false,"items":[
            {"offset":0,"hex":"0xaa","region":"scratch space"}, {"offset":32,"hex":"0xbb","region":"scratch space"},
            {"offset":64,"hex":"0x80","region":"free memory pointer"}, {"offset":96,"hex":"0x00","region":"zero slot","beyond":true}]});
        assert_eq!(memory_view(&memory), "# scratch space\n  0x00  0xaa\n  0x20  0xbb\n# free memory pointer\n  0x40  0x80\n(end of memory, 96 bytes)");
        assert_eq!(memory_view(&json!({"memory_size":64,"items":[{"offset":128,"hex":"0x00","beyond":true}]})), "Nothing here: memory is 64 bytes long.");

        let storage = json!({"address":"0xvault","truncated":false,"items":[{"slot":0,"name":"owner","type":"address","value":"0xabc"}, {"slot":10,"name":"fee","type":"uint96","value":"25"}, {"slot":7,"hex":"0x01"}]});
        assert_eq!(storage_view(&storage), "Contract 0xvault\n\nslot 0   owner = 0xabc  (address)\nslot 10  fee = 25  (uint96)\nslot 7   0x01");

        let word = "0".repeat(61) + "3e8";
        let calldata = json!({"hex":format!("0x2e1a7d4d{word}"),"selector":"0x2e1a7d4d","signature":"withdraw(uint256)","size":36,"total":36,"truncated":false});
        assert_eq!(calldata_view(&calldata), "withdraw(uint256)  0x2e1a7d4d\n  0x04  0x3e8\n(36 bytes)");
        assert_eq!(calldata_view(&json!({"hex":"0x","size":0,"total":0})), "This call has no calldata.");
        assert_eq!((short_word(&format!("0x{}", "0".repeat(64))), short_word("0x0001")), ("0x0".into(), "0x0001".into()), "a cut word keeps its zeros");

        let logs = json!({"total":2,"truncated":false,"logs":[{"address":"0xa","event":"Paid","topics":["0x01","0x02"],"data":"0x05"}, {"address":"0xb","event":null,"topics":["0x09"],"data":"0x"}]});
        assert_eq!(logs_view(&logs), "0  Paid  from 0xa\n   topic 1  0x02\n   data     0x05\n1  Unknown event  from 0xb\n   topic 0  0x09");
        assert_eq!(logs_view(&json!({"logs":[]})), "No events were emitted yet.");

        let gas = json!({"by_opcode":{"ADD":3,"SSTORE":2900},"by_source_line":[{"file":"file 2","line":0,"gas":40,"text":""}, {"file":"src/Vault.sol","line":27,"gas":31,"text":"total -= amount;"}]});
        assert_eq!(gas_view(&gas), "# by source line\n      40  (code without a source line)\n      31  Vault.sol:27  total -= amount;\n\n# by opcode\n    2900  SSTORE\n       3  ADD");

        let changes = json!({"available":true,"gas_used":12,"pc":{"from":1,"to":26},"depth":{"from":1,"to":1},"memory_size":{"from":0,"to":32},"stack":{"available":true,"from":1,"to":2,"pushed":[{"index":0,"hex":"0x05"}]},
            "memory_changed":[{"offset":0,"length":32,"new_hex":"0xff"}]});
        assert_eq!(changes_view(&changes), "Since the previous stop:\ngas used     12\npc           0x01 → 0x1a\ncall depth   1 (same)\nmemory bytes 0 → 32\nstack words  1 → 2\n  pushed  0x05\n  memory at 0x00, 32 bytes: 0xff");
        // A pane the worker could not read gives its reason, not a raw error or an empty list.
        for view in [memory_view, storage_view, calldata_view, logs_view, gas_view, changes_view, locals_view, stack_view, calls_view, arguments_view] {
            assert_eq!(view(&json!({"error":{"code":"pane_unavailable","message":"no stop"}})), "Not available here: no stop");
        }
        assert_eq!(changes_view(&json!({"available":false,"reason":"no previous stop"})), "Not available here: no previous stop");
    }

    #[test]
    fn the_form_says_what_is_missing() {
        let mut state = DesktopState::welcome();
        assert_eq!(start_block(&state), "Choose a test file first.");
        state.debug_foundry_target = "test/Vault.t.sol".into();
        assert_eq!(start_block(&state), "Tick the box above to start.");
        state.debug_foundry_trusted = true;
        assert_eq!(start_block(&state), "");
        state.debug_launch_mode = 2;
        assert_eq!(start_block(&state), "Open a capture first.");
        state.debug_launch_mode = 0;
        assert_eq!(start_block(&state), "");
    }

    #[test]
    fn rendering_reads_opcode_text_and_clears_previous_session_panes() {
        i_slint_backend_testing::init_no_event_loop();
        let root = tempfile::tempdir().unwrap();
        let ui = MainWindow::new().unwrap();
        let mut state = DesktopState::new(root.path().into(), 1.0);
        let ticket = state.debug.begin_start().unwrap();
        let envelope = json!({"id":"fixture","generation":1,"revision":1,"sequence":1,"state":"paused","busy":false,"snapshot":{"status":{"stopped":true,"pc":32},"capabilities":{"source":false},"panes":{"disassembly":{"rows":[{"pc":32,"text":"PUSH1 0x20","current":true}]},"frames":{"frames":[]}}},"error":null,"result":null});
        state.debug.accept(&ticket, &envelope).unwrap();
        state.debug.select_code(1);
        render(&ui, &state);
        assert_eq!(
            ui.global::<DebugData>()
                .get_code_rows()
                .row_data(0)
                .unwrap()
                .text,
            "PUSH1 0x20"
        );
        let (_, epoch) = state.debug.cancel();
        state.debug.cancelled(epoch, Ok(()));
        state.debug.begin_start().unwrap();
        render(&ui, &state);
        assert_eq!(ui.global::<DebugData>().get_code_rows().row_count(), 0);
        assert!(ui
            .global::<DebugData>()
            .get_frames_text()
            .contains("Nothing to show yet"));
    }

    #[test]
    fn console_summaries_keep_exact_values_and_discard_status_without_private_status_fields() {
        assert_eq!(console_evaluation(&json!({"display":"9007199254740993","type":"uint256","kept":false,"hex":"0x20000000000001"})), "uint256: 9007199254740993 (effects discarded, kept=false)");
        let (mut state, _) = fixture_state();
        state.debug.snapshot.as_mut().unwrap().status = json!({"pc":32,"stopped":true,"password":"synthetic-secret"});
        let status = local_snapshot(&state.debug, None);
        assert!(status.contains("32"));
        assert!(!status.contains("synthetic-secret"));
    }

    fn fixture_envelope(revision: u64, sequence: u64, busy: bool, result: Value) -> Value {
        json!({
            "id":"fixture", "generation":1, "revision":revision, "sequence":sequence,
            "state":if busy { "running" } else { "paused" }, "busy":busy,
            "snapshot":{
                "status":{"stopped":true,"pc":32},
                "capabilities":{"source":true,"solidity":true,"restart":true},
                "panes":{"source":{"items":[{"line":42}]},"memory":{"items":[{"offset":64}]}}
            },
            "error":null, "result":result
        })
    }

    fn fixture_state() -> (DesktopState, Client) {
        let mut state = DesktopState::new(std::path::PathBuf::from("fixture"), 1.0);
        state.active = true;
        state.workspace_ready = true;
        state.workspace_busy = false;
        let launch = state.debug.begin_start().unwrap();
        state
            .debug
            .accept(&launch, &fixture_envelope(1, 1, false, Value::Null))
            .unwrap();
        let client = client(&state);
        (state, client)
    }

    #[test]
    fn stale_non_console_delivery_requires_refresh_without_affecting_new_ticket() {
        let (mut state, client) = fixture_state();
        let command = state.debug.begin_command("navigate", Some("continue")).unwrap();
        assert_eq!(
            apply_delivery(&mut state, &client, &command, Ok(fixture_envelope(0, 0, false, Value::Null)), None, true),
            Acceptance::Ignored
        );
        assert!(!state.debug.pending());
        assert!(state.debug.snapshot.is_some());
        assert!(!state.debug.can_command());
        assert!(!state.debug.can_restart());
        assert!(state.debug.can_refresh());

        let refresh = state.debug.begin_command("refresh", None).unwrap();
        assert_eq!(
            apply_delivery(&mut state, &client, &command, Ok(fixture_envelope(2, 2, false, Value::Null)), None, false),
            Acceptance::Ignored
        );
        assert!(state.debug.pending());
        assert!(!state.debug.can_command());
        assert_eq!(state.debug.envelope.as_ref().unwrap().revision, 1);
        assert_eq!(
            apply_delivery(&mut state, &client, &refresh, Ok(fixture_envelope(2, 2, false, Value::Null)), None, false),
            Acceptance::Accepted
        );
        assert!(!state.debug.pending());
        assert!(state.debug.can_command());
    }

    #[test]
    fn console_restart_requires_exact_next_generation() {
        let (state, _) = fixture_state();
        let baseline = state.debug.envelope.as_ref().unwrap();
        let restart = ConsoleOperation::new(1, "navigate", json!({"action":"restart"}), baseline);
        let ordinary = ConsoleOperation::new(2, "navigate", json!({"action":"step_opcode"}), baseline);
        let mut next = baseline.clone();
        next.generation += 2;
        next.revision += 1;
        next.sequence += 1;
        assert!(restart.completion(&next).unwrap().is_err());
        next.generation -= 1;
        assert!(restart.completion(&next).unwrap().is_ok());
        assert!(ordinary.completion(&next).unwrap().is_err());
    }

    #[test]
    fn command_completion_uses_its_own_envelope_and_is_one_use() {
        use super::super::console::ConsoleStatus;
        let (mut state, client) = fixture_state();
        let entry = state.console.submit("p feeBps");
        let params = json!({"expression":"feeBps","keep":false});
        let operation = ConsoleOperation::new(
            entry,
            "evaluate",
            params.clone(),
            state.debug.envelope.as_ref().unwrap(),
        );
        let ticket = begin_console_command(&mut state.debug, "evaluate", &params).unwrap();
        assert_eq!(
            apply_delivery(
                &mut state,
                &client,
                &ticket,
                Ok(fixture_envelope(1, 2, true, Value::Null)),
                Some(&operation),
                true
            ),
            Acceptance::Accepted
        );
        assert_eq!(
            state.console.entries().back().unwrap().status,
            ConsoleStatus::Pending
        );
        let evaluation = fixture_envelope(
            2,
            3,
            false,
            json!({"evaluation":{"value":"old-evaluation"}}),
        );
        assert_eq!(
            apply_delivery(
                &mut state,
                &client,
                &ticket,
                Ok(evaluation.clone()),
                Some(&operation),
                false
            ),
            Acceptance::Accepted
        );
        assert!(state
            .console
            .entries()
            .back()
            .unwrap()
            .output
            .contains("old-evaluation"));
        apply_delivery(
            &mut state,
            &client,
            &ticket,
            Ok(evaluation),
            Some(&operation),
            false,
        );
        assert_eq!(
            state
                .console
                .entries()
                .iter()
                .filter(|row| row.id == entry)
                .count(),
            1
        );

        let entry = state.console.submit("step");
        let params = json!({"action":"step_line"});
        let operation = ConsoleOperation::new(
            entry,
            "navigate",
            params.clone(),
            state.debug.envelope.as_ref().unwrap(),
        );
        let ticket = begin_console_command(&mut state.debug, "navigate", &params).unwrap();
        apply_delivery(
            &mut state,
            &client,
            &ticket,
            Ok(fixture_envelope(2, 4, true, Value::Null)),
            Some(&operation),
            true,
        );
        apply_delivery(
            &mut state,
            &client,
            &ticket,
            Ok(fixture_envelope(3, 5, false, Value::Null)),
            Some(&operation),
            false,
        );
        let row = state.console.entries().back().unwrap();
        assert_eq!(row.status, ConsoleStatus::Ok);
        assert!(!row.output.contains("old-evaluation"));
        assert!(state
            .debug
            .result
            .as_ref()
            .unwrap()
            .to_string()
            .contains("old-evaluation"));
    }

    #[test]
    fn busy_rejection_and_cancellation_do_not_adopt_late_results() {
        use super::super::console::ConsoleStatus;
        let (mut state, client) = fixture_state();
        let first = state.console.submit("step");
        let params = json!({"action":"step_line"});
        let operation = ConsoleOperation::new(
            first,
            "navigate",
            params.clone(),
            state.debug.envelope.as_ref().unwrap(),
        );
        let ticket = begin_console_command(&mut state.debug, "navigate", &params).unwrap();
        let second = state.console.submit("next");
        let error =
            begin_console_command(&mut state.debug, "navigate", &json!({"action":"next_line"}))
                .unwrap_err();
        state.console.finish(second, Err(error));
        assert_eq!(
            state.console.entries().back().unwrap().status,
            ConsoleStatus::Error
        );
        state
            .console
            .cancel_all_pending("Worker cancellation requested.");
        state.debug.cancel();
        assert_eq!(
            apply_delivery(
                &mut state,
                &client,
                &ticket,
                Ok(fixture_envelope(2, 3, false, json!({"evaluation":"late"}))),
                Some(&operation),
                false
            ),
            Acceptance::Ignored
        );
        let row = state
            .console
            .entries()
            .iter()
            .find(|row| row.id == first)
            .unwrap();
        assert_eq!(row.status, ConsoleStatus::Cancelled);
        assert!(!row.output.contains("late"));
        // The step was in flight, so where execution stopped is unknown.
        assert_eq!(local_snapshot(&state.debug, Some("frames")), "No snapshot available.");

        let (mut idle, _) = fixture_state();
        idle.debug.cancel();
        assert!(local_snapshot(&idle.debug, Some("frames")).contains("Retained snapshot"));
    }

    #[test]
    fn old_workspace_delivery_cannot_cancel_a_new_workspace_entry() {
        use super::super::console::ConsoleStatus;
        let (mut old_state, old_client) = fixture_state();
        let old_entry = old_state.console.submit("step");
        let params = json!({"action":"step_line"});
        let operation = ConsoleOperation::new(
            old_entry,
            "navigate",
            params.clone(),
            old_state.debug.envelope.as_ref().unwrap(),
        );
        let ticket = begin_console_command(&mut old_state.debug, "navigate", &params).unwrap();
        let (mut new_state, _) = fixture_state();
        let new_entry = new_state.console.submit("step");
        assert_eq!(old_entry, new_entry);
        apply_delivery(
            &mut new_state,
            &old_client,
            &ticket,
            Err("late response".into()),
            Some(&operation),
            false,
        );
        assert_eq!(
            new_state.console.entries().back().unwrap().status,
            ConsoleStatus::Pending
        );
    }

    #[test]
    fn debug_drafts_are_allowlisted_bounded_and_blocked_during_transition() {
        let (mut state, _) = fixture_state();
        for field in DRAFT_FIELDS {
            assert!(edit_draft(&mut state, field, "value"));
            assert_eq!(draft(&state, field), "value");
        }
        assert!(!edit_draft(&mut state, "wallet-key", "not stored"));
        assert!(!edit_draft(&mut state, "run-to", &"界".repeat(1366)));
        assert_eq!(draft(&state, "run-to"), "value");
        state.workspace_busy = true;
        assert!(state.transition_pending());
        assert!(!edit_draft(&mut state, "run-to", "changed"));
        assert_eq!(draft(&state, "run-to"), "value");
    }

    #[test]
    fn pending_security_allows_only_console_cancel() {
        let (mut state, _) = fixture_state();
        state.security_confirmation = true;
        assert!(state.transition_pending());
        assert!(console_admitted(
            &state,
            &super::super::console::parse("cancel")
        ));
        assert!(!console_admitted(
            &state,
            &super::super::console::parse("status")
        ));
        assert!(!console_admitted(
            &state,
            &super::super::console::parse("step")
        ));
        assert!(!console_admitted(
            &state,
            &super::super::console::parse("cancel;step")
        ));
        state.active = false;
        assert!(!console_admitted(
            &state,
            &super::super::console::parse("cancel")
        ));
        state.active = true;
        state.workspace_ready = false;
        assert!(!console_admitted(
            &state,
            &super::super::console::parse("cancel")
        ));
    }

    #[test]
    fn render_projects_shared_debug_drafts_into_each_host() {
        i_slint_backend_testing::init_no_event_loop();
        let (mut state, _) = fixture_state();
        assert!(edit_draft(&mut state, "run-to", "Token.sol:42"));
        assert!(edit_draft(&mut state, "evaluate-input", "feeBps"));
        assert!(edit_draft(&mut state, "memory-offset", "64"));
        assert!(edit_draft(&mut state, "storage-slots", "1,2"));
        assert!(edit_draft(&mut state, "source-start", "42"));
        assert!(edit_draft(&mut state, "around-pc", "32"));
        let first = MainWindow::new().unwrap();
        let second = MainWindow::new().unwrap();
        for ui in [&first, &second] {
            render(ui, &state);
            let data = ui.global::<DebugData>();
            assert_eq!(data.get_run_to(), "Token.sol:42");
            assert_eq!(data.get_evaluate_input(), "feeBps");
            assert_eq!(data.get_memory_offset(), "64");
            assert_eq!(data.get_storage_slots(), "1,2");
            assert_eq!(data.get_source_start(), "42");
            assert_eq!(data.get_around_pc(), "32");
        }
        assert!(edit_draft(&mut state, "run-to", "Token.sol:50"));
        render(&second, &state);
        assert_eq!(second.global::<DebugData>().get_run_to(), "Token.sol:50");
        assert!(second.global::<DebugData>().get_can_command());
        state.security_confirmation = true;
        render(&second, &state);
        let data = second.global::<DebugData>();
        assert!(!data.get_can_command());
        assert!(!data.get_can_refresh());
        assert!(!data.get_restart_available());
        assert!(data.get_can_cancel());
    }

    #[test]
    fn source_and_memory_window_results_are_selected_from_current_snapshot() {
        let baseline: Envelope =
            serde_json::from_value(fixture_envelope(1, 1, false, Value::Null)).unwrap();
        let current: Envelope =
            serde_json::from_value(fixture_envelope(2, 3, false, Value::Null)).unwrap();
        let source = ConsoleOperation::new(1, "snapshot", json!({"sourceStart":"42"}), &baseline);
        let memory = ConsoleOperation::new(2, "snapshot", json!({"memoryOffset":"64"}), &baseline);
        assert!(source.completion(&current).unwrap().unwrap().contains("42"));
        assert!(memory.completion(&current).unwrap().unwrap().contains("64"));
        assert!(source.completion(&baseline).is_none());
    }

    #[test]
    fn window_quantities_are_exact_bounded_and_no_paths_or_rpc_fields_exist() {
        assert_eq!(
            window_params("32", "0,42", "1", "0").unwrap(),
            json!({"memoryOffset":"32","storageSlots":["0","42"],"sourceStart":"1","aroundPc":"0"})
        );
        assert!(window_params("-1", "", "", "").is_err());
        assert!(window_params("", "1e10", "", "").is_err());
        assert!(window_params("", "", "0", "").is_err());
    }
}
