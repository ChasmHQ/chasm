//! Native controller for the transaction/call step debugger.
use super::owned_node::verified_child_rpc::VerifiedChildRpc;
use super::session::DesktopState;
use super::trace_debug::{self, Program, Session};
use super::{MainWindow, TraceData, TraceLine, TraceLogic, TraceOp, TraceTarget, TraceValue};
use serde_json::{json, Value};
use slint::{ComponentHandle, Weak};
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type State = Arc<Mutex<DesktopState>>;

/// Opcodes shown around the cursor in the listing.
const OPS_WINDOW: usize = 400;

pub fn wire(ui: &MainWindow, state: &State, runtime: tokio::runtime::Handle) {
    set_runtime(runtime.clone());
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_refresh(move || super::paint(&weak, &held));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<TraceLogic>().on_load(move |input| load(weak.clone(), held.clone(), rt.clone(), input.trim().to_string()));
    let weak = ui.as_weak();
    let held = state.clone();
    let rt = runtime.clone();
    ui.global::<TraceLogic>().on_load_recent(move |index| {
        let query = weak.upgrade().and_then(|ui| {
            let targets = ui.global::<TraceData>().get_targets();
            slint::Model::row_data(&targets, index as usize).map(|target| target.query.to_string())
        });
        if let Some(query) = query {
            load(weak.clone(), held.clone(), rt.clone(), query);
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_navigate(move |action| {
        with_session(&weak, &held, matches!(action.as_str(), "op" | "op-back"), |session| {
            match action.as_str() {
                "continue" => session.resume(true),
                "back" => session.resume(false),
                "step" => session.step_line(true),
                "step-back" => session.step_line(false),
                "next" => session.next_line(true),
                "prev-next" => session.next_line(false),
                "finish" => session.finish(true),
                "finish-back" => session.finish(false),
                "op" => session.step_opcode(true),
                "op-back" => session.step_opcode(false),
                _ => false,
            };
        })
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_seek(move |index| with_session(&weak, &held, true, |session| { session.go(index.max(0) as usize); }));
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_toggle_breakpoint(move |line| with_session(&weak, &held, false, |session| session.toggle_breakpoint(line.max(0) as usize)));
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_next_opcode(move |opcode, forward| {
        let opcode = opcode.trim().to_string();
        let mut missing = false;
        with_session(&weak, &held, true, |session| missing = !session.next_opcode(&opcode, forward));
        if missing {
            held.lock().unwrap().trace_status = format!("No {} {} this step.", opcode.to_ascii_uppercase(), if forward { "after" } else { "before" });
            super::paint(&weak, &held);
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_select_frame({
        let weak = weak.clone();
        let held = held.clone();
        move |index| {
            {
                let mut state = held.lock().unwrap();
                if state.trace.as_ref().is_some_and(|session| session_has_stale_artifacts(&state, session)) { return; }
                let Some(session) = state.trace.as_mut() else { return };
                if let Some((frame, _)) = session.call_frames().get(index.max(0) as usize) {
                    let first = frame.first;
                    session.go(first);
                }
            }
            super::paint(&weak, &held);
        }
    });
    ui.global::<TraceLogic>().on_console_run(move |line| {
        let line = line.trim().to_string();
        if line.is_empty() || line.len() > 200 {
            return;
        }
        {
            let mut state = held.lock().unwrap();
            let stale = state.trace.as_ref().is_some_and(|session| session_has_stale_artifacts(&state, session));
            let output = if stale {
                "Source and decoded trace commands are unavailable while workspace artifacts are stale.".into()
            } else { match line.strip_prefix("compare").filter(|rest| rest.is_empty() || rest.starts_with(' ')) {
                Some(name) => compare_saved(&state, name.trim()),
                None => match state.trace.as_mut() {
                    Some(session) => super::trace_console::run(session, &line),
                    None => "No trace loaded. Debug a transaction or call first.".into(),
                },
            }};
            let entry = format!("(trace) {line}\n{output}\n");
            state.trace_console.push_str(&entry);
            // Keep the transcript bounded; drop whole lines from the start.
            if state.trace_console.len() > 64 * 1024 {
                let cut = state.trace_console.len() - 48 * 1024;
                let cut = state.trace_console.as_bytes()[cut..].iter().position(|&b| b == b'\n').map(|at| cut + at + 1).unwrap_or(state.trace_console.len());
                state.trace_console.drain(..cut);
            }
            if state.trace_history.last() != Some(&line) {
                state.trace_history.push(line);
                if state.trace_history.len() > 100 {
                    state.trace_history.remove(0);
                }
            }
            state.trace_history_at = state.trace_history.len();
            state.trace_choices.close();
        }
        if let Some(ui) = weak.upgrade() {
            ui.global::<TraceData>().set_console_input("".into());
        }
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_console_history(move |direction| {
        let text = {
            let mut state = held.lock().unwrap();
            let len = state.trace_history.len();
            let at = if direction < 0 { state.trace_history_at.saturating_sub(1) } else { (state.trace_history_at + 1).min(len) };
            state.trace_history_at = at;
            state.trace_history.get(at).cloned().unwrap_or_default()
        };
        if let Some(ui) = weak.upgrade() {
            ui.global::<TraceData>().set_console_input(text.into());
        }
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_console_key(move |key, line| {
        let (used, text) = {
            let mut state = held.lock().unwrap();
            let mut list = std::mem::take(&mut state.trace_choices);
            let result = list.key(&key, &line, trace_cursor(&state), &|line| console_choices(&state, line));
            state.trace_choices = list;
            result
        };
        if let (Some(ui), Some(text)) = (weak.upgrade(), text) {
            ui.global::<TraceData>().set_console_input(text.into());
        }
        if used {
            super::paint(&weak, &held);
        }
        used
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_console_pick(move |index| {
        let text = {
            let mut state = held.lock().unwrap();
            let mut list = std::mem::take(&mut state.trace_choices);
            let text = list.pick(index.max(0) as usize, &|line| console_choices(&state, line));
            state.trace_choices = list;
            text
        };
        if let (Some(ui), Some(text)) = (weak.upgrade(), text) {
            ui.global::<TraceData>().set_console_input(text.into());
        }
        super::paint(&weak, &held);
    });
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_open_saved(move |name| {
        {
            let mut state = held.lock().unwrap();
            if state.transition_pending() || state.trace_busy {
                return;
            }
            let result = saved_path(&state.workspace, name.as_str()).and_then(|path| {
                let bytes = std::fs::read(&path).map_err(|error| format!("Could not read {}: {error}", path.display()))?;
                let saved: SavedTrace = serde_json::from_slice(&bytes).map_err(|_| format!("{} is not a Chasm trace.", path.display()))?;
                if saved.format != TRACE_FORMAT {
                    return Err(format!("{} uses an unknown trace format.", path.display()));
                }
                let saved_network = saved.network.clone();
                let note = match &saved.network {
                    Some(network) if network.is_foreign(state.network_identity.as_ref()) => {
                        format!("Recorded on {}; read offline. ", network.describe())
                    }
                    _ => String::new(),
                };
                let mut known = programs(&state);
                // Verified source is looked up on the chain it was recorded
                // on, from the cache — not on the network that runs now.
                if let Some(chain) = saved.network.as_ref().map(|network| network.chain).flatten().or(state.fork_chain_id) {
                    let code = saved.code.iter().filter_map(|(address, code)| Some((address.clone(), ethers::utils::hex::decode(code.trim_start_matches("0x")).ok()?))).collect();
                    known.extend(load_verified(&state.workspace, chain, &code));
                }
                Ok((saved.session(known)?, path, note, saved_network))
            });
            match result {
                Ok((mut session, path, note, recorded_network)) => {
                    state.trace_status = format!("{note}Opened {}", shown_path(&path));
                    session.network = recorded_network;
                    session.abis = frame_abis(&state, &session);
                    if !session_has_stale_artifacts(&state, &session) {
                        if let Some(cause) = open_at_cause(&state, &mut session) {
                            state.trace_status = format!("{cause} {}", state.trace_status);
                        }
                    }
                    state.trace = Some(session);
                }
                Err(error) => state.trace_status = error,
            }
        }
        held.lock().unwrap().debugger_mode = 0;
        super::paint(&weak, &held);
    });
    for reveal in [true, false] {
        let weak = ui.as_weak();
        let held = state.clone();
        let rt = runtime.clone();
        let action = move |name: slint::SharedString| {
            let path = {
                let state = held.lock().unwrap();
                saved_path(&state.workspace, name.as_str())
            };
            let weak = weak.clone();
            let held = held.clone();
            rt.spawn(async move {
                let result = match path {
                    Ok(path) if reveal => tokio::task::spawn_blocking(move || super::platform::reveal_file(&path)).await.unwrap_or_else(|_| Err("Could not open File Explorer.".into())).map(|_| String::new()),
                    Ok(path) => std::fs::remove_file(&path).map(|_| format!("Deleted {}", shown_path(&path))).map_err(|error| format!("Could not delete {}: {error}", path.display())),
                    Err(error) => Err(error),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    {
                        let mut state = held.lock().unwrap();
                        match result {
                            Ok(message) if message.is_empty() => {}
                            Ok(message) | Err(message) => state.trace_status = message,
                        }
                    }
                    super::paint(&weak, &held);
                });
            });
        };
        if reveal {
            ui.global::<TraceLogic>().on_reveal_saved(action);
        } else {
            ui.global::<TraceLogic>().on_delete_saved(action);
        }
    }
    let weak = ui.as_weak();
    let held = state.clone();
    ui.global::<TraceLogic>().on_clear(move || {
        {
            let mut state = held.lock().unwrap();
            state.trace = None;
            state.trace_status.clear();
        }
        super::paint(&weak, &held);
    });
}

/// Trace and step that the console's suggestions belong to.
fn trace_cursor(state: &DesktopState) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if let Some(session) = &state.trace {
        (&session.title, &session.target, session.steps.len(), session.cursor, session_has_stale_artifacts(state, session)).hash(&mut hasher);
    }
    hasher.finish()
}

/// What Tab offers in the console. Stale artifacts leave only the commands, as when running one.
fn console_choices(state: &DesktopState, line: &str) -> super::complete::Choices {
    let session = state.trace.as_ref().filter(|session| !session_has_stale_artifacts(state, session));
    let saved = || saved_traces(&state.workspace).into_iter().map(|(file, label, detail)| (file, format!("{label}  ·  {detail}"))).collect();
    super::trace_console::complete(session, line, &super::address_book::labels(state), &saved)
}

/// `compare <file>`: the open trace against a saved one from `.chasm/traces/`.
fn compare_saved(state: &DesktopState, name: &str) -> String {
    let Some(session) = state.trace.as_ref() else { return "No trace loaded. Debug a transaction or call first.".into() };
    if session_has_stale_artifacts(state, session) {
        return "Comparison is unavailable while trace artifacts are stale or unverified.".into();
    }
    if name.is_empty() {
        let saved = saved_traces(&state.workspace);
        if saved.is_empty() {
            return "No saved traces yet. Each trace you open is saved in .chasm/traces/.".into();
        }
        return format!("compare <file>, one of:\n{}", saved.iter().take(20).map(|(file, label, _)| format!("  {file}  {label}")).collect::<Vec<_>>().join("\n"));
    }
    let path = match compare_path(&state.workspace, name) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let loaded = std::fs::read(&path)
        .map_err(|_| format!("No saved trace {name}."))
        .and_then(|bytes| serde_json::from_slice::<SavedTrace>(&bytes).map_err(|_| format!("{name} is not a Chasm trace.")))
        .and_then(|saved| {
            if saved.format != TRACE_FORMAT { return Err(format!("{name} uses an unknown trace format.")); }
            saved.session(programs(state))
        });
    match loaded {
        Ok(other) if session_has_stale_artifacts(state, &other) => "Comparison is unavailable while saved trace artifacts are stale or unverified.".into(),
        Ok(other) => super::trace_compare::compare(session, &other, path.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default().trim_end_matches(".json")),
        Err(error) => error,
    }
}

fn edit_session(state: &mut DesktopState, raw_safe: bool, edit: impl FnOnce(&mut Session)) {
    if !raw_safe && state.trace.as_ref().is_some_and(|session| session_has_stale_artifacts(state, session)) { return; }
    if let Some(session) = state.trace.as_mut() { edit(session); }
}

fn with_session(weak: &Weak<MainWindow>, held: &State, raw_safe: bool, edit: impl FnOnce(&mut Session)) {
    {
        let mut state = held.lock().unwrap();
        edit_session(&mut state, raw_safe, edit);
    }
    super::paint(weak, held);
}

/// Every ABI Chasm knows for decoding: workspace contracts, then the
/// programs in the trace (which include verified Sourcify contracts).
fn known_abis(state: &DesktopState, session: &Session) -> Vec<(String, ethers::abi::Abi)> {
    let mut abis: Vec<(String, ethers::abi::Abi)> = state.contracts.iter()
        .filter(|contract| state.artifact_block_reason(Some(&contract.name)).is_none())
        .map(|contract| (contract.name.clone(), contract.abi.clone())).collect();
    for program in &session.programs {
        if workspace_program_is_stale(state, program) {
            continue;
        }
        if let Some(abi) = &program.abi {
            if !abis.iter().any(|(name, _)| name == &program.name) {
                abis.push((program.name.clone(), abi.clone()));
            }
        }
    }
    abis
}

/// ABIs for frame decoding: contract tabs bound to an address (deployed or
/// attached), then every workspace contract by name. A trace recorded on
/// another network only trusts a bound tab when the code the frame ran
/// matches the contract's own runtime — the same address elsewhere runs
/// other code. A trace from this network (or an old untagged one) trusts
/// the tab, including an explicit `contracts.attach`.
fn frame_abis(state: &DesktopState, session: &Session) -> super::call_tree::Abis {
    let mut abis = super::call_tree::Abis { named: known_abis(state, session), ..Default::default() };
    let foreign = session.network.as_ref().is_some_and(|tag| tag.is_foreign(state.network_identity.as_ref()));
    let mut untrusted = std::collections::HashSet::new();
    for doc in &state.documents {
        let Some(target) = &doc.contract_view.target else { continue };
        let contract = state.document_artifact(doc).filter(|contract| {
            target.network_epoch == state.network_epoch
                && target.artifact_id.is_some()
                && target.artifact_id == doc.artifact_id
                && doc.contract_name() == Some(target.contract.as_str())
                && state.artifact_block_reason(Some(&target.contract)).is_none()
                && (!foreign || state.runtimes.get(&target.contract).and_then(|runtime| {
                    let recorded = session.code.get(&target.address.to_ascii_lowercase())?;
                    Some(trace_debug::same_code(&runtime.code, recorded))
                }).unwrap_or(false))
                && contract.name == target.contract
        });
        let address = target.address.to_ascii_lowercase();
        if let Some(contract) = contract {
            abis.by_address.insert(address, (contract.name.clone(), contract.abi.clone()));
        } else {
            untrusted.insert(address);
        }
    }
    if !untrusted.is_empty() {
        // Name fallback cannot exclude a particular address in call_tree::Abis.
        abis.named.clear();
        for address in untrusted {
            abis.by_address.remove(&address);
        }
    }
    abis
}

/// For a reverted trace: the cause as one line, with the cursor moved to it.
fn open_at_cause(state: &DesktopState, session: &mut Session) -> Option<String> {
    if !session.failed {
        return None;
    }
    let abis = frame_abis(state, session).named;
    let failure = super::revert_cause::explain(session, &abis)?;
    session.go(failure.step);
    Some(super::revert_cause::summary(&failure))
}

/// What to trace: a mined transaction hash, or (empty input) the newest
/// transaction or simulated call captured by the active contract tab.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Transaction(String),
    Call { title: String, call: Value, block: String, target: String },
}

fn pick_target(state: &DesktopState, input: &str) -> Result<Target, String> {
    if !input.is_empty() {
        let hash = input.to_ascii_lowercase();
        if !is_transaction_hash(&hash) {
            return Err("Enter a 32-byte 0x transaction hash.".into());
        }
        return Ok(Target::Transaction(hash));
    }
    if let Some(view) = state.current_contract_view() {
        if let Some(call) = &view.reverted_call {
            // A reverted creation has no address yet: the tab is still unbound.
            let name = state.documents.get(state.active_document as usize).and_then(|doc| doc.contract_name()).unwrap_or("contract").to_string();
            return Ok(match (&view.target, call.get("to")) {
                (Some(target), Some(_)) => Target::Call { title: format!("Reverted call {}", target.contract), call: call.clone(), block: "latest".into(), target: target.address.clone() },
                _ => Target::Call { title: format!("Reverted deploy {name}"), call: call.clone(), block: "latest".into(), target: String::new() },
            });
        }
    }
    let result = state.current_contract_view().and_then(|view| view.result.as_ref());
    if let Some(result) = result {
        if let Some(hash) = result.context.request["transactionHash"].as_str() {
            return Ok(Target::Transaction(hash.to_string()));
        }
        if result.context.request["method"] == "eth_call" {
            let params = &result.context.request["params"];
            return Ok(Target::Call {
                title: format!("Call {}.{}", result.context.contract, result.context.signature),
                call: params[0].clone(),
                block: params[1].as_str().unwrap_or("latest").to_string(),
                target: result.context.address.clone(),
            });
        }
    }
    if !state.last_tx.is_empty() {
        return Ok(Target::Transaction(state.last_tx.clone()));
    }
    Err("Nothing to debug yet. Send or simulate a call, or paste a transaction hash.".into())
}

#[derive(Clone, Debug)]
struct OwnedTarget {
    owner: String,
    failed: bool,
    generation: u64,
    workspace_epoch: u64,
    network_epoch: u64,
    artifact_id: Option<super::contract_state::ArtifactId>,
    resolved_artifact_id: Option<super::contract_state::ArtifactId>,
    bound_target: Option<super::contract_state::Target>,
    artifact_blocked: bool,
    view_revision: u64,
    target: Target,
}

fn pick_owned_target(state: &DesktopState, owner: &str, failed: bool) -> Result<OwnedTarget, String> {
    let doc = state.documents.iter().find(|doc| !owner.is_empty() && doc.id == owner && doc.kind == 0)
        .ok_or("The contract document is no longer available.")?;
    let view = &doc.contract_view;
    let target = if failed {
        let call = view.reverted_call.as_ref().ok_or("No failed call is available for this document.")?;
        let object = call.as_object().ok_or("The failed call is invalid.")?;
        let (title, target) = match (&view.target, object.get("to")) {
            (None, None) => (format!("Reverted deploy {}", doc.contract_name().unwrap_or("contract")), String::new()),
            (Some(bound), Some(Value::String(to)))
                if bound.network_epoch == state.network_epoch && to.eq_ignore_ascii_case(&bound.address) => {
                    (format!("Reverted call {}", bound.contract), bound.address.clone())
                }
            _ => return Err("The failed call does not match this document's current target.".into()),
        };
        Target::Call { title, call: call.clone(), block: "latest".into(), target }
    } else {
        let result = view.result.as_ref().ok_or("No result is available for this document.")?;
        if result.context.workspace_epoch != state.workspace_epoch || result.context.network_epoch != state.network_epoch {
            return Err("The result belongs to an earlier workspace or network context.".into());
        }
        if let Some(hash) = result.context.request["transactionHash"].as_str() {
            Target::Transaction(hash.to_string())
        } else if result.context.request["method"] == "eth_call" {
            let params = &result.context.request["params"];
            Target::Call {
                title: format!("Call {}.{}", result.context.contract, result.context.signature),
                call: params[0].clone(),
                block: params[1].as_str().unwrap_or("latest").to_string(),
                target: result.context.address.clone(),
            }
        } else {
            return Err("This result has no debuggable call or transaction.".into());
        }
    };
    Ok(OwnedTarget {
        owner: owner.into(), failed, generation: if failed { view.call_generation } else { view.result_generation },
        workspace_epoch: state.workspace_epoch, network_epoch: state.network_epoch,
        artifact_id: doc.artifact_id.clone(),
        resolved_artifact_id: state.document_artifact(doc).and_then(|contract| contract.artifact_id.clone()),
        bound_target: view.target.clone(),
        artifact_blocked: state.artifact_block_reason(doc.contract_name()).is_some(),
        view_revision: view.revision,
        target,
    })
}

fn owned_target_is_current(state: &DesktopState, captured: &OwnedTarget) -> bool {
    state.workspace_epoch == captured.workspace_epoch && state.network_epoch == captured.network_epoch
        && pick_owned_target(state, &captured.owner, captured.failed)
            .is_ok_and(|current| current.generation == captured.generation && current.target == captured.target
                && current.artifact_id == captured.artifact_id
                && current.resolved_artifact_id == captured.resolved_artifact_id
                && current.bound_target == captured.bound_target
                && current.artifact_blocked == captured.artifact_blocked
                && current.view_revision == captured.view_revision)
}

fn programs(state: &DesktopState) -> Vec<Program> {
    let mut programs = workspace_programs(state);
    programs.extend(super::foundry_import::all(&state.workspace).0.into_iter().filter(|program| !workspace_program_is_stale(state, program)));
    programs
}

// A program without independently recorded provenance is treated as workspace
// output when its name overlaps a workspace artifact.
fn workspace_name_is_stale(state: &DesktopState, name: &str) -> bool {
    (state.runtimes.contains_key(name) || state.contracts.iter().any(|contract| contract.name == name))
        && state.artifact_block_reason(Some(name)).is_some()
}

fn workspace_program_is_stale(state: &DesktopState, program: &Program) -> bool {
    workspace_name_is_stale(state, &program.name)
}

pub(super) fn workspace_artifact_stamp(state: &DesktopState) -> Option<Vec<(String, Option<super::contract_state::ArtifactId>)>> {
    if state.artifact_block_reason(None).is_some() {
        return None;
    }
    let mut artifacts = Vec::new();
    for contract in &state.contracts {
        let id = contract.artifact_id.as_ref().map(|id| {
            let runtime = state.runtimes.get(&contract.name);
            let data = json!({
                "domain": "chasm.trace-provenance.v2",
                "artifact": id.0,
                "abi": contract.abi,
                "runtime": runtime.map(|runtime| json!({
                    "code": runtime.code, "source_map": runtime.source_map,
                    "source_path": runtime.source_path, "source_snapshot": runtime.source_snapshot,
                    "source_unit": runtime.source_unit, "source_id": runtime.source_id,
                    "ast": runtime.ast, "variable": runtime.variable,
                })),
                "layout": state.storage_layouts.get(&contract.name),
            });
            super::contract_state::ArtifactId(ethers::utils::hex::encode(ethers::utils::keccak256(serde_json::to_vec(&data).expect("trace provenance is serializable"))))
        });
        artifacts.push((contract.name.clone(), id));
    }
    artifacts.sort_by(|a, b| a.0.cmp(&b.0));
    if artifacts.windows(2).any(|pair| pair[0].0 == pair[1].0)
        || state.runtimes.keys().any(|name| !artifacts.iter().any(|(artifact, _)| artifact == name)) {
        return None;
    }
    Some(artifacts)
}

fn session_has_stale_artifacts(state: &DesktopState, session: &Session) -> bool {
    if !session.program_snapshot_verified { return true; }
    let Some(stamp) = session.workspace_artifacts.as_ref() else { return true };
    if workspace_artifact_stamp(state).as_ref() != Some(stamp) {
        return true;
    }
    let untrusted = |name: &str| {
        let mut matching = stamp.iter().filter(|(artifact, _)| artifact == name);
        workspace_name_is_stale(state, name)
            || ((state.runtimes.contains_key(name) || state.contracts.iter().any(|contract| contract.name == name))
                && (!matches!(matching.next(), Some((_, Some(_)))) || matching.next().is_some()))
    };
    session.programs.iter().any(|program| untrusted(&program.name))
        || session.abis.named.iter().any(|(name, _)| untrusted(name))
        || session.abis.by_address.values().any(|(name, _)| untrusted(name))
}

fn workspace_programs(state: &DesktopState) -> Vec<Program> {
    state
        .runtimes
        .iter()
        .filter(|(name, runtime)| !runtime.code.is_empty() && !runtime.source_path.is_empty() && state.artifact_block_reason(Some(name)).is_none())
        .filter_map(|(name, runtime)| {
            let source = runtime.source_snapshot.clone()?;
            runtime.source_id?;
            runtime.source_unit.as_ref()?;
            let abi = state.contracts.iter().find(|contract| &contract.name == name).map(|contract| contract.abi.clone());
            Some(Program { name: name.clone(), runtime: runtime.code.clone(), source_map: runtime.source_map.clone(), source_path: runtime.source_path.clone(), source, source_id: runtime.source_id, layout: state.storage_layouts.get(name).cloned(), abi, ast: runtime.ast.clone(), variable: runtime.variable.clone() })
        })
        .collect()
}

/// Runtime the trace tasks spawn on. Every `wire` replaces it, so a reopened
/// project never spawns on the runtime of a closed one.
static RUNTIME: Mutex<Option<tokio::runtime::Handle>> = Mutex::new(None);

/// Store the runtime for the trace tasks that only receive state and UI.
pub fn set_runtime(runtime: tokio::runtime::Handle) {
    *RUNTIME.lock().unwrap() = Some(runtime);
}

fn runtime_handle() -> Option<tokio::runtime::Handle> {
    RUNTIME.lock().unwrap().clone()
}

/// Most transactions one scenario records.
pub const MAX_SCENARIO: usize = 16;

/// Records mined transactions in order as one session (a scenario). With no
/// hashes, the selected macro run's transactions are used.
pub fn load_scenario(weak: Weak<MainWindow>, held: State, hashes: Vec<String>) {
    let Some(runtime) = runtime_handle() else { return };
    let (hashes, title) = if hashes.is_empty() {
        (super::native_macro::selected_run_hashes(&held), "Macro run".to_string())
    } else {
        let count = hashes.len();
        (hashes, format!("Scenario of {count} transactions"))
    };
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready || state.trace_busy {
            return;
        }
        if hashes.is_empty() {
            state.trace_status = "No transactions to debug: run a macro that sends transactions and select its result, or pass hashes.".into();
            None
        } else if hashes.len() > MAX_SCENARIO {
            state.trace_status = format!("A scenario takes at most {MAX_SCENARIO} transactions.");
            None
        } else {
            state.trace_busy = true;
            state.trace_status = format!("Recording {} transactions…", hashes.len());
            Some((state.rpc.clone(), programs(&state), workspace_artifact_stamp(&state), state.workspace_epoch, state.network_epoch, state.network.clone(), state.fork_chain_id, state.fork_optimism))
        }
    };
    super::paint(&weak, &held);
    let Some((rpc, programs, artifact_stamp, epoch, network_epoch, settings, chain, optimism)) = prepared else { return };
    runtime.spawn(async move {
        let fork = ReplayFork { settings: &settings, chain, optimism };
        let mut parts = Vec::new();
        let mut error = None;
        for hash in &hashes {
            match record(&rpc, Target::Transaction(hash.clone()), programs.clone(), fork, None).await {
                Ok((session, saved, ..)) => parts.push((session, saved.prestate.unwrap_or_default())),
                Err(failure) => {
                    error = Some(format!("{}…: {failure}", hash.chars().take(10).collect::<String>()));
                    break;
                }
            }
        }
        let result = match error {
            Some(error) => Err(error),
            None => trace_debug::scenario(format!("{title} ({} transactions)", parts.len()), parts),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            // A revert or a reopened workspace invalidates the answer, as does
            // the network the run was recorded on.
            if !state.active || state.workspace_epoch != epoch || state.network_epoch != network_epoch {
                return;
            }
            state.trace_busy = false;
            match result {
                Ok(mut session) => {
                    session.network = state.network_identity.as_ref().map(|identity| identity.tag());
                    session.workspace_artifacts = artifact_stamp;
                    session.program_snapshot_verified = true;
                    session.abis = frame_abis(&state, &session);
                    state.trace_status = format!("{} transactions in one session; txs lists them, tx <n> jumps to one. Not saved.", session.parts.len());
                    if !session_has_stale_artifacts(&state, &session) {
                        if let Some(cause) = open_at_cause(&state, &mut session) {
                            state.trace_status = format!("{cause} {}", state.trace_status);
                        }
                    }
                    state.trace = Some(session);
                    state.open_debugger(0);
                }
                Err(error) => state.trace_status = error,
            }
            drop(state);
            super::paint(&weak, &held);
        });
    });
}

/// Traces an unsent call (from the control API). Nothing is signed or sent.
pub fn load_call(weak: Weak<MainWindow>, held: State, call: Value, block: String) {
    let Some(runtime) = runtime_handle() else { return };
    let target = call["to"].as_str().unwrap_or_default().to_string();
    let title = if target.is_empty() { "Creation call".to_string() } else { format!("Call to {}", short(&target)) };
    start(weak, held, runtime, Target::Call { title, call, block, target }, None);
}

pub fn load(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, input: String) {
    let target = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready || state.trace_busy {
            return;
        }
        match pick_target(&state, &input) {
            Ok(target) => target,
            Err(error) => {
                state.trace_status = error;
                drop(state);
                super::paint(&weak, &held);
                return;
            }
        }
    };
    start(weak, held, runtime, target, None);
}

pub fn load_owned(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, owner: String, failed: bool) {
    let captured = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready || state.trace_busy {
            state.notice = if state.trace_busy {
                "A trace is already being recorded. Wait for it to finish before starting another.".into()
            } else {
                "Wait for the workspace or pending confirmation before starting a trace.".into()
            };
            drop(state);
            super::paint(&weak, &held);
            return;
        }
        match pick_owned_target(&state, &owner, failed) {
            Ok(captured) => captured,
            Err(error) => {
                state.trace_status = error.clone();
                state.notice = error;
                drop(state);
                super::paint(&weak, &held);
                return;
            }
        }
    };
    start(weak, held, runtime, captured.target.clone(), Some(captured));
}

fn start(weak: Weak<MainWindow>, held: State, runtime: tokio::runtime::Handle, target: Target, owner: Option<OwnedTarget>) {
    let prepared = {
        let mut state = held.lock().unwrap();
        if state.transition_pending() || !state.workspace_ready || state.trace_busy {
            return;
        }
        if owner.as_ref().is_some_and(|captured| !owned_target_is_current(&state, captured)) {
            state.trace_status = "The selected document or result is no longer available.".into();
            state.notice = state.trace_status.clone();
            drop(state);
            super::paint(&weak, &held);
            return;
        }
        match Ok::<Target, String>(target) {
            Ok(target) => {
                state.trace_busy = true;
                state.trace_status = "Recording the execution…".into();
                let network = state.network_identity.as_ref().map(|identity| identity.tag()).unwrap_or(super::network::NetworkTag { profile: String::new(), chain: None, fork_block: None, session: None });
                Some((target, state.rpc.clone(), programs(&state), workspace_artifact_stamp(&state), state.workspace_epoch, state.network_epoch, state.network.clone(), state.fork_chain_id, state.fork_optimism, state.workspace.clone(), network))
            }
            Err(error) => {
                state.trace_status = error;
                None
            }
        }
    };
    super::paint(&weak, &held);
    let Some((target, rpc, programs, artifact_stamp, epoch, network_epoch, settings, chain, optimism, workspace, network)) = prepared else { return };
    runtime.spawn(async move {
        let fork = ReplayFork { settings: &settings, chain, optimism };
        let result = record(&rpc, target, programs, fork, Some(workspace.as_path())).await.and_then(|(session, mut saved, hash, note)| {
            saved.network = Some(network);
            saved.artifact_stamp = artifact_stamp.as_deref().map(|stamp| encode_artifact_stamp(stamp, &session.programs));
            let prepared = prepare_trace(&workspace, &saved, hash.as_deref());
            let state = held.lock().unwrap();
            let path = commit_current_trace(&state, epoch, network_epoch, owner.as_ref(), prepared)?;
            Ok((session, path, note))
        });
        let _ = slint::invoke_from_event_loop(move || {
            let mut state = held.lock().unwrap();
            if !state.active || state.workspace_epoch != epoch || state.network_epoch != network_epoch {
                return;
            }
            state.trace_busy = false;
            if owner.as_ref().is_some_and(|captured| !owned_target_is_current(&state, captured)) {
                state.trace_status = "The selected document or result changed while recording; trace discarded.".into();
                state.notice = state.trace_status.clone();
                drop(state);
                super::paint(&weak, &held);
                return;
            }
            match result {
                Ok((mut session, path, note)) => {
                    session.network = state.network_identity.as_ref().map(|identity| identity.tag());
                    state.trace_status = match path {
                        Ok(path) => format!("Saved to {}", shown_path(&path)),
                        Err(error) => format!("Not saved: {error}"),
                    };
                    if !note.is_empty() {
                        state.trace_status = format!("{note} {}", state.trace_status);
                    }
                    session.workspace_artifacts = artifact_stamp;
                    session.program_snapshot_verified = true;
                    session.abis = frame_abis(&state, &session);
                    if !session_has_stale_artifacts(&state, &session) {
                        if let Some(cause) = open_at_cause(&state, &mut session) {
                            state.trace_status = format!("{cause} {}", state.trace_status);
                        }
                    }
                    state.trace = Some(session);
                    state.open_debugger(0);
                }
                Err(error) => {
                    state.trace_status = error.clone();
                    if owner.is_some() { state.notice = error; }
                }
            }
            drop(state);
            super::panels::focus_current();
            super::paint(&weak, &held);
        });
    });
}

/// A recorded execution as saved under `.chasm/traces/`: the node's raw
/// struct-logger trace and the code at each address it entered, so the
/// session rebuilds without the node. Source is read again from the workspace.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedTrace {
    pub format: String,
    pub title: String,
    pub target: String,
    pub block: String,
    pub trace: Value,
    /// address -> 0x runtime code
    pub code: HashMap<String, String>,
    /// 0x calldata of the outermost call.
    #[serde(default)]
    pub input: String,
    /// Written slots and balances before (and, for a mined transaction,
    /// after) the execution, read when it was recorded.
    #[serde(default)]
    pub prestate: Option<trace_debug::Prestate>,
    /// The network the trace was recorded on. Untagged traces predate
    /// network profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<super::network::NetworkTag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_stamp: Option<Value>,
}

pub const TRACE_FORMAT: &str = "chasm-trace/1";

fn program_snapshot_digest(programs: &[Program]) -> String {
    let programs: Vec<_> = programs.iter().map(|program| json!({
        "name": program.name, "runtime": program.runtime, "source_map": program.source_map,
        "source_path": program.source_path, "source": program.source, "source_id": program.source_id,
        "layout": program.layout, "abi": program.abi, "ast": program.ast, "variable": program.variable,
    })).collect();
    let bytes = serde_json::to_vec(&programs).expect("trace programs are serializable");
    ethers::utils::hex::encode(ethers::utils::keccak256(bytes))
}

fn encode_artifact_stamp(stamp: &[(String, Option<super::contract_state::ArtifactId>)], programs: &[Program]) -> Value {
    let artifacts: Vec<_> = stamp.iter().map(|(name, id)| (name, id.as_ref().map(|id| &id.0))).collect();
    json!({"schema": "chasm.trace-artifacts.v3", "artifacts": artifacts, "programs_digest": program_snapshot_digest(programs)})
}

fn decode_artifact_stamp(value: Option<&Value>) -> Option<Vec<(String, Option<super::contract_state::ArtifactId>)>> {
    let value = value?;
    if value.get("schema")?.as_str()? != "chasm.trace-artifacts.v3" { return None; }
    let digest = value.get("programs_digest")?.as_str()?;
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
    let artifacts: Vec<(String, Option<String>)> = serde_json::from_value(value.get("artifacts")?.clone()).ok()?;
    if artifacts.iter().any(|(name, id)| name.is_empty() || id.as_ref().is_some_and(|id| id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit())))
        || artifacts.windows(2).any(|pair| pair[0].0 >= pair[1].0) { return None; }
    Some(artifacts.into_iter().map(|(name, id)| (name, id.map(super::contract_state::ArtifactId))).collect())
}

impl SavedTrace {
    fn session(&self, programs: Vec<Program>) -> Result<Session, String> {
        let code = self
            .code
            .iter()
            .filter_map(|(address, code)| Some((address.clone(), ethers::utils::hex::decode(code.trim_start_matches("0x")).ok()?)))
            .collect();
        let mut session = trace_debug::from_trace(self.title.clone(), &self.target, &self.trace, programs, &code)?;
        session.workspace_artifacts = decode_artifact_stamp(self.artifact_stamp.as_ref());
        session.program_snapshot_verified = session.workspace_artifacts.is_some()
            && self.artifact_stamp.as_ref().and_then(|stamp| stamp.get("programs_digest")).and_then(Value::as_str)
                == Some(program_snapshot_digest(&session.programs).as_str());
        session.calldata = ethers::utils::hex::decode(self.input.trim_start_matches("0x")).unwrap_or_default();
        if let Some(prestate) = &self.prestate {
            session.set_prestate(prestate);
        }
        Ok(session)
    }
}

/// Path as the user knows it, without the Windows `\\?\` verbatim prefix.
fn shown_path(path: &std::path::Path) -> String {
    path.display().to_string().trim_start_matches(r"\\?\").to_string()
}

/// Folder for saved traces in the project.
pub fn traces_dir(workspace: &std::path::Path) -> std::path::PathBuf {
    workspace.join(".chasm").join("traces")
}

/// Preferred name for the first recording of a transaction or timestamped call.
fn trace_file_name(saved: &SavedTrace, hash: Option<&str>) -> String {
    let prefix = saved.network.as_ref().map(|tag| format!("{}-", tag.slug())).unwrap_or_default();
    match hash {
        Some(hash) => format!("{prefix}{hash}.json"),
        None => {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or(0);
            let label: String = saved.title.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
            let label = label.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
            format!("{prefix}{stamp}-{}.json", &label[..label.len().min(48)])
        }
    }
}

fn commit_current_trace(
    state: &DesktopState,
    epoch: u64,
    network_epoch: u64,
    owner: Option<&OwnedTarget>,
    prepared: Result<PreparedTrace, String>,
) -> Result<Result<PathBuf, String>, String> {
    if !state.active || state.workspace_epoch != epoch || state.network_epoch != network_epoch
        || owner.is_some_and(|captured| !owned_target_is_current(state, captured)) {
        return Err("The selected document or result changed while recording; trace discarded.".into());
    }
    Ok(prepared.and_then(commit_trace))
}

struct PreparedTrace {
    dir: PathBuf,
    name: String,
    path: PathBuf,
    temp: tempfile::NamedTempFile,
}

fn prepare_trace(workspace: &Path, saved: &SavedTrace, hash: Option<&str>) -> Result<PreparedTrace, String> {
    let dir = traces_dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|error| format!("Could not create {}: {error}", dir.display()))?;
    let name = trace_file_name(saved, hash);
    let path = saved_path(workspace, &name)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|error| format!("Could not create a trace in {}: {error}", dir.display()))?;
    let bytes = serde_json::to_vec(saved).map_err(|error| error.to_string())?;
    temp.write_all(&bytes).map_err(|error| format!("Could not write {}: {error}", path.display()))?;
    Ok(PreparedTrace { dir, name, path, temp })
}

fn commit_trace(prepared: PreparedTrace) -> Result<PathBuf, String> {
    let PreparedTrace { dir, name, mut path, mut temp } = prepared;
    let mut copy = 1u64;
    loop {
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                temp = error.file;
                copy += 1;
                path = dir.join(format!("{}~{copy}.json", name.trim_end_matches(".json")));
            }
            Err(error) => return Err(format!("Could not save {}: {error}", path.display())),
        }
    }
}

#[cfg(test)]
fn save_trace(workspace: &Path, saved: &SavedTrace, hash: Option<&str>) -> Result<PathBuf, String> {
    commit_trace(prepare_trace(workspace, saved, hash)?)
}

fn is_transaction_hash(hash: &str) -> bool {
    hash.len() == 66 && hash.starts_with("0x") && hash[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn transaction_hash(stem: &str) -> Option<&str> {
    let stem = stem.rsplit_once('~').filter(|(_, copy)| !copy.is_empty() && copy.bytes().all(|b| b.is_ascii_digit())).map_or(stem, |(base, _)| base);
    stem.rsplit('-').next().filter(|hash| is_transaction_hash(hash))
}

fn compare_path(workspace: &Path, name: &str) -> Result<PathBuf, String> {
    if let Ok(path) = saved_path(workspace, name) {
        if path.is_file() {
            return Ok(path);
        }
    }
    let hash = name.strip_suffix(".json").unwrap_or(name);
    let missing = || format!("No saved trace {name}.");
    if !is_transaction_hash(hash) {
        return Err(missing());
    }
    let dir = traces_dir(workspace);
    let entries = std::fs::read_dir(&dir).map_err(|error| if error.kind() == ErrorKind::NotFound { missing() } else { format!("Could not list {}: {error}", dir.display()) })?;
    let mut found = None;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Could not list {}: {error}", dir.display()))?;
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        if file.strip_suffix(".json").and_then(transaction_hash).is_some_and(|candidate| candidate.eq_ignore_ascii_case(hash)) {
            let Ok(path) = saved_path(workspace, file) else { continue };
            if path.is_file() {
                if let Some(first) = &found {
                    return Err(format!("Ambiguous transaction hash {hash}. Use a full filename, such as {first} or {file}."));
                }
                found = Some(file.to_string());
            }
        }
    }
    found.map(|file| dir.join(file)).ok_or_else(missing)
}

/// Saved traces, newest first: (file name, title line, detail line).
pub fn saved_traces(workspace: &std::path::Path) -> Vec<(String, String, String)> {
    let Ok(entries) = std::fs::read_dir(traces_dir(workspace)) else { return Vec::new() };
    let mut items: Vec<(std::time::SystemTime, String, u64)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some((meta.modified().ok()?, entry.file_name().to_string_lossy().to_string(), meta.len()))
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items
        .into_iter()
        .take(100)
        .map(|(modified, name, size)| {
            let stem = name.trim_end_matches(".json");
            let label = if let Some(hash) = transaction_hash(stem) {
                format!("Transaction {}…{}", &hash[..10], &hash[hash.len() - 6..])
            } else {
                let rest = match stem.split_once('-') {
                    Some((head, rest)) if !head.chars().all(|c| c.is_ascii_digit()) => rest,
                    _ => stem,
                };
                let title = match rest.split_once('-') {
                    Some((stamp, title)) if stamp.chars().all(|c| c.is_ascii_digit()) => title,
                    _ => rest,
                }
                .replace('-', " ");
                let mut chars = title.chars();
                chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
            };
            (name, label, format!("{}  ·  {} KiB", age(modified), size.div_ceil(1024)))
        })
        .collect()
}

fn age(time: std::time::SystemTime) -> String {
    let seconds = time.elapsed().map(|elapsed| elapsed.as_secs()).unwrap_or(0);
    match seconds {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

/// A saved trace's file name must be a plain name inside `.chasm/traces`.
fn saved_path(workspace: &std::path::Path, name: &str) -> Result<std::path::PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.') || !name.ends_with(".json") {
        return Err("Choose a saved trace from the list.".into());
    }
    Ok(traces_dir(workspace).join(name))
}

/// Records a trace. Returns the session, its saved form, the transaction
/// hash (for the file name) and a note to show when the replay is approximate.
/// On a fork, `verified` (workspace, chain id) adds Sourcify source for
/// contracts that are not in the workspace.
#[derive(Clone, Copy)]
struct ReplayFork<'a> {
    settings: &'a crate::config::NetworkSettings,
    chain: Option<u64>,
    optimism: bool,
}

#[derive(Clone, Copy)]
enum TraceRpc<'a> {
    Workspace { client: &'a reqwest::Client, url: &'a str },
    Replay(&'a VerifiedChildRpc),
}

impl TraceRpc<'_> {
    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        match self {
            Self::Workspace { client, url } => rpc_call(client, url, method, params).await,
            Self::Replay(rpc) => rpc.call(method, params).await.map_err(str::to_string),
        }
    }

    fn requires_verified_reads(&self) -> bool {
        matches!(self, Self::Replay(_))
    }
}

fn preceding_deposits(block: &Value, hash: &str, position: usize) -> usize {
    let Some(txs) = block["transactions"].as_array() else { return 0 };
    if txs.get(position).and_then(|tx| tx["hash"].as_str()) != Some(hash) {
        return 0;
    }
    txs[..position].iter().filter(|tx| tx["type"].as_str().is_some_and(|kind| kind.eq_ignore_ascii_case("0x7e"))).count()
}

fn arbos_precompile(address: &str) -> Option<&'static str> {
    match address.strip_prefix("0x")?.trim_start_matches('0') {
        "64" => Some("ArbSys (0x64)"),
        "6c" => Some("ArbGasInfo (0x6c)"),
        "c8" => Some("NodeInterface (0xc8)"),
        _ => None,
    }
}

async fn record(rpc: &str, target: Target, mut programs: Vec<Program>, fork: ReplayFork<'_>, workspace: Option<&std::path::Path>) -> Result<(Session, SavedTrace, Option<String>, String), String> {
    let fork_url = &fork.settings.fork_url;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .no_proxy()
        .build()
        .map_err(|error| error.to_string())?;
    let call = |method: &'static str, params: Value| {
        let client = client.clone();
        async move {
            let value: Value = client
                .post(rpc)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
                .send()
                .await
                .map_err(|_| "Could not reach the node (endpoint details redacted).".to_string())?
                .json()
                .await
                .map_err(|error| format!("The node returned invalid JSON: {error}"))?;
            if let Some(error) = value.get("error") {
                return Err(format!("The node refused {method}: {}", error["message"].as_str().unwrap_or("unknown error")));
            }
            Ok::<Value, String>(value["result"].clone())
        }
    };
    let hash = match &target {
        Target::Transaction(hash) if !is_transaction_hash(hash) => return Err("Enter a 32-byte 0x transaction hash.".into()),
        Target::Transaction(hash) => Some(hash.clone()),
        Target::Call { .. } => None,
    };
    let input;
    let mut replay_note = String::new();
    // A forked-chain transaction runs on a replay node; code is read there too.
    let mut replay_node: Option<crate::anvil::AnvilNode> = None;
    let mut replay_rpc: Option<VerifiedChildRpc> = None;
    let mut code_block = String::new();
    // The mined block of a forked-chain transaction, read from the remote chain.
    let fork_block = |tx: &Value| {
        let number = tx["blockNumber"].clone();
        let url = fork_url.to_string();
        async move {
            let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build().map_err(|error| error.to_string())?;
            let body = json!({"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":[number, fork.optimism]});
            let value: Value = super::retry::send(|| client.post(&url).json(&body)).await.map_err(|error| error.to_string())?.json().await.map_err(|error| error.to_string())?;
            Ok::<Value, String>(value["result"].clone())
        }
    };
    let (title, trace, target_address, block) = match target {
        Target::Transaction(hash) => {
            let tx = call("eth_getTransactionByHash", json!([hash])).await?;
            if tx.is_null() {
                return Err("This node has no transaction with that hash. A chain revert or a node restart removes later transactions; send it again to debug it.".into());
            }
            let receipt = call("eth_getTransactionReceipt", json!([hash])).await?;
            let to = tx["to"].as_str().map(str::to_string).or_else(|| receipt["contractAddress"].as_str().map(str::to_string)).unwrap_or_default();
            let block = tx["blockNumber"].as_str().unwrap_or("latest").to_string();
            let trace = match call("debug_traceTransaction", json!([hash, trace_debug::trace_options()])).await {
                Ok(trace) => trace,
                // A transaction from the forked chain, not mined on this node:
                // replay it as a call on a fork of its parent block.
                Err(error) if !fork_url.is_empty() && (error.contains("does not exist") || error.contains("not available") || error.contains("not found")) => {
                    let number = u64::from_str_radix(block.trim_start_matches("0x"), 16).unwrap_or(0);
                    if number == 0 {
                        return Err("This transaction has no block number yet; debug it once it is mined.".into());
                    }
                    let (node, verified_rpc) = start_replay_node(fork, number - 1).await?;
                    replay_node = Some(node);
                    replay_rpc = Some(verified_rpc);
                    code_block = "latest".into();
                    // Run it in its own block's context: contracts read block.timestamp,
                    // block.number, basefee and coinbase, and the parent's values send them
                    // down another path.
                    let mined = fork_block(&tx).await.unwrap_or(Value::Null);
                    let mut request = json!({"from": tx["from"], "to": tx["to"], "data": tx["input"], "value": tx["value"], "gas": tx["gas"]});
                    for key in ["maxFeePerGas", "maxPriorityFeePerGas", "gasPrice", "accessList"] {
                        if !tx[key].is_null() {
                            request[key] = tx[key].clone();
                        }
                    }
                    let mut options = trace_debug::trace_options();
                    if mined.is_object() {
                        options["blockOverrides"] = json!({"number": mined["number"], "time": mined["timestamp"], "coinbase": mined["miner"], "baseFee": mined["baseFeePerGas"], "gasLimit": mined["gasLimit"], "random": mined["mixHash"]});
                    }
                    let position = tx["transactionIndex"].as_str().and_then(|text| usize::from_str_radix(text.trim_start_matches("0x"), 16).ok());
                    let trace = replay_rpc.as_ref().ok_or("Replay RPC capability unavailable.")?
                        .call("debug_traceCall", json!([request, "latest", options])).await.map_err(str::to_string)?;
                    replay_note = format!("Replayed on a fork of block {} with the chain's own id.", number - 1);
                    if let Some(position) = position.filter(|position| *position > 0) {
                        let block_matches = tx["blockHash"].as_str().is_some_and(|hash| mined["hash"].as_str() == Some(hash));
                        let deposits = if fork.optimism && block_matches { preceding_deposits(&mined, &hash, position) } else { 0 };
                        let earlier = position - deposits;
                        if earlier > 0 {
                            replay_note.push_str(&format!(" {earlier} earlier transaction(s) did not run first; storage they changed may differ."));
                        }
                        if deposits > 0 {
                            replay_note.push_str(&format!(" {deposits} preceding OP deposit transaction(s) were not replayed; their effects are not included."));
                        }
                    }
                    trace
                }
                Err(error) => return Err(error),
            };
            input = tx["input"].as_str().unwrap_or("").to_string();
            let short = format!("{}…{}", &hash[..10], &hash[hash.len() - 6..]);
            (format!("Transaction {short}"), trace, to, block)
        }
        Target::Call { title, call: request, block, target } => {
            input = request["data"].as_str().unwrap_or("").to_string();
            let trace = call("debug_traceCall", json!([request, block, trace_debug::trace_options()])).await?;
            (title, trace, target, block)
        }
    };
    if trace["structLogs"].as_array().is_some_and(Vec::is_empty) && trace["gas"].as_u64().unwrap_or(0) > 21_000 {
        return Err("The node did not record opcode steps for this transaction. It was mined before step recording was enabled; restart the project and send it again.".into());
    }
    // Code at every address the trace may enter, for source mapping.
    let arbitrum = fork.chain.is_some_and(|id| super::toolchain::chain_info(id).kind == "arbitrum");
    let mut arbos_calls = Vec::new();
    let mut addresses = vec![target_address.to_ascii_lowercase()];
    if arbitrum {
        arbos_calls.extend(arbos_precompile(&addresses[0]));
    }
    for log in trace["structLogs"].as_array().into_iter().flatten() {
        if matches!(log["op"].as_str(), Some("CALL" | "STATICCALL" | "DELEGATECALL" | "CALLCODE")) {
            if let Some(word) = log["stack"].as_array().and_then(|stack| stack.get(stack.len().wrapping_sub(2))).and_then(Value::as_str).filter(|word| word.is_ascii()) {
                let digits = format!("{:0>40}", word.trim_start_matches("0x"));
                let address = format!("0x{}", &digits[digits.len() - 40..]).to_ascii_lowercase();
                if arbitrum {
                    if let Some(name) = arbos_precompile(&address).filter(|name| !arbos_calls.contains(name)) {
                        arbos_calls.push(name);
                    }
                }
                if !addresses.contains(&address) && addresses.len() < 64 {
                    addresses.push(address);
                }
            }
        }
    }
    let code_rpc = match replay_rpc.as_ref() {
        Some(rpc) => TraceRpc::Replay(rpc),
        None => TraceRpc::Workspace { client: &client, url: rpc },
    };
    let mut code_at = HashMap::new();
    let code_block = if code_block.is_empty() { block.clone() } else { code_block };
    for address in addresses.into_iter().filter(|address| address.len() == 42) {
        match code_rpc.call("eth_getCode", json!([address, code_block])).await {
            Ok(code) => {
                if let Some(bytes) = code.as_str().and_then(|text| ethers::utils::hex::decode(text.trim_start_matches("0x")).ok()) {
                    code_at.insert(address, bytes);
                } else if code_rpc.requires_verified_reads() {
                    return Err("Replay node returned invalid code data.".into());
                }
            }
            Err(error) if code_rpc.requires_verified_reads() => return Err(error),
            Err(_) => {}
        }
    }
    let mut saved = SavedTrace {
        format: TRACE_FORMAT.into(),
        title,
        target: target_address,
        block,
        trace,
        code: code_at.iter().map(|(address, code)| (address.clone(), format!("0x{}", ethers::utils::hex::encode(code)))).collect(),
        input,
        prestate: None,
        network: None, artifact_stamp: None,
    };
    // State before the execution: the parent block of a mined transaction,
    // the replay node's own block, or the block a call ran on.
    let (before, after) = if replay_node.is_some() {
        ("latest".to_string(), None)
    } else if hash.is_some() {
        match u64::from_str_radix(saved.block.trim_start_matches("0x"), 16) {
            Ok(number) if number > 0 => (format!("{:#x}", number - 1), Some(saved.block.clone())),
            _ => (String::new(), None),
        }
    } else {
        (saved.block.clone(), None)
    };
    if !before.is_empty() {
        match saved.session(programs.clone()) {
            Ok(session) => saved.prestate = Some(prestate(code_rpc, &session, &before, after.as_deref()).await?),
            Err(_) if code_rpc.requires_verified_reads() => return Err("Could not prepare replay prestate.".into()),
            Err(_) => {}
        }
    }
    if let Some(chain) = fork.chain {
        if let Some(warning) = super::toolchain::chain_warning(chain) {
            if !replay_note.is_empty() { replay_note.push(' '); }
            replay_note.push_str(warning);
        }
    }
    if !arbos_calls.is_empty() {
        if !replay_note.is_empty() { replay_note.push(' '); }
        replay_note.push_str(&format!("This trace calls {}. Anvil does not implement these ArbOS interfaces.", arbos_calls.join(", ")));
    }
    drop(replay_rpc);
    if let Some(mut node) = replay_node {
        node.stop().map_err(|_| "Replay node cleanup unconfirmed.".to_string())?;
    }
    if let Some((workspace, chain)) = workspace.zip(fork.chain) {
        let (found, missing) = verified_programs(workspace, chain, &code_at, &programs).await;
        if found > 0 || missing > 0 {
            let note = format!("Source from Sourcify for {found} verified contract(s){}.", if missing > 0 { format!("; {missing} unverified show opcodes only") } else { String::new() });
            replay_note = if replay_note.is_empty() { note } else { format!("{replay_note} {note}") };
        }
        programs.extend(load_verified(workspace, chain, &code_at));
    }
    let session = saved.session(programs)?;
    Ok((session, saved, hash, replay_note))
}

/// Slots the trace wrote and balances of the accounts that ran, read at
/// `before` (and `after`). At most 256 slots; unread ones stay unknown.
async fn prestate(rpc: TraceRpc<'_>, session: &Session, before: &str, after: Option<&str>) -> Result<trace_debug::Prestate, String> {
    let mut out = trace_debug::Prestate::default();
    let mut budget = 256usize;
    let mut fetch = |slots: Vec<(String, ethers::types::U256)>, out: &mut trace_debug::Prestate| {
        let todo: Vec<(String, ethers::types::U256)> = slots
            .into_iter()
            .filter(|(account, slot)| !out.storage.get(account).is_some_and(|known| known.contains_key(&format!("{slot:#x}"))))
            .take(budget)
            .collect();
        budget -= todo.len();
        todo
    };
    // Written slots first, then what `p` reads without the execution touching
    // it: each variable's base slot, array elements, and mapping entries keyed
    // by an address or argument in the trace.
    let views: Vec<(String, super::storage_layout::Layout, HashMap<ethers::types::U256, Vec<u8>>)> = session
        .storage_views()
        .into_iter()
        .filter_map(|(account, address)| {
            let layout = session.layout_at(&address)?;
            let preimages = session.naming_preimages(&layout);
            Some((account, layout, preimages))
        })
        .collect();
    let mut passes: Vec<Vec<(String, ethers::types::U256)>> = vec![session.written_slots()];
    passes.push(views.iter().flat_map(|(account, layout, _)| layout.base_slots().into_iter().map(move |slot| (account.clone(), slot))).collect());
    for pass in 0..3 {
        let slots = if pass < passes.len() {
            std::mem::take(&mut passes[pass])
        } else {
            // Array elements, once the lengths are known, and mapping entries.
            let mut slots = Vec::new();
            for (account, layout, preimages) in &views {
                let known = out.storage.get(account).cloned().unwrap_or_default();
                let read = |slot: ethers::types::U256| known.get(&format!("{slot:#x}")).and_then(|value| ethers::utils::hex::decode(format!("{:0>64}", value.trim_start_matches("0x"))).ok()).filter(|bytes| bytes.len() == 32).map(|bytes| ethers::types::H256::from_slice(&bytes));
                slots.extend(layout.array_slots(&read).into_iter().map(|slot| (account.clone(), slot)));
                // Top-level entries only: nested guesses (allowances) are too many.
                let bases = layout.base_slots();
                slots.extend(
                    preimages
                        .iter()
                        .filter(|(slot, bytes)| !session.preimages.contains_key(slot) && bytes.len() == 64 && bases.contains(&ethers::types::U256::from_big_endian(&bytes[32..])))
                        .map(|(slot, _)| (account.clone(), *slot)),
                );
            }
            slots
        };
        for (account, slot) in fetch(slots, &mut out) {
            match rpc.call("eth_getStorageAt", json!([account, format!("{slot:#x}"), before])).await {
                Ok(value) => {
                    if let Some(value) = value.as_str() {
                        out.storage.entry(account).or_default().insert(format!("{slot:#x}"), value.to_string());
                    } else if rpc.requires_verified_reads() {
                        return Err("Replay node returned invalid storage data.".into());
                    }
                }
                Err(error) if rpc.requires_verified_reads() => return Err(error),
                Err(_) => {}
            }
        }
    }
    if let Some(after) = after {
        for account in session.accounts().into_iter().take(32) {
            let old = rpc.call("eth_getBalance", json!([account, before])).await;
            let new = rpc.call("eth_getBalance", json!([account, after])).await;
            match (old, new) {
                (Ok(old), Ok(new)) => {
                    if let (Some(old), Some(new)) = (old.as_str(), new.as_str()) {
                        out.balances.insert(account.clone(), (old.to_string(), new.to_string()));
                    } else if rpc.requires_verified_reads() {
                        return Err("Replay node returned invalid balance data.".into());
                    }
                }
                (Err(error), _) | (_, Err(error)) if rpc.requires_verified_reads() => return Err(error),
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Looks up every traced address whose code no workspace program matches.
/// Returns (verified, unverified) counts; answers land in the cache.
async fn verified_programs(workspace: &std::path::Path, chain: u64, code_at: &HashMap<String, Vec<u8>>, programs: &[Program]) -> (usize, usize) {
    let Ok(client) = reqwest::Client::builder().timeout(std::time::Duration::from_secs(20)).build() else { return (0, 0) };
    let (mut found, mut missing) = (0, 0);
    let unknown = code_at
        .iter()
        .filter(|(_, code)| !code.is_empty() && !programs.iter().any(|program| trace_debug::program_matches(program, code)))
        .take(super::sourcify::MAX_LOOKUPS);
    for (address, _) in unknown {
        match super::sourcify::lookup(&client, workspace, chain, address).await {
            Ok(value) if value["verified"] == true => found += 1,
            Ok(_) => missing += 1,
            Err(_) => {}
        }
    }
    (found, missing)
}

/// Programs for traced addresses already answered by Sourcify (cache only),
/// so a saved trace reopens with source and without the network.
fn load_verified(workspace: &std::path::Path, chain: u64, code_at: &HashMap<String, Vec<u8>>) -> Vec<Program> {
    code_at
        .keys()
        .filter_map(|address| {
            let path = workspace.join(".chasm").join("sources").join(chain.to_string()).join(format!("{}.json", address.to_ascii_lowercase()));
            let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            super::sourcify::program(&value)
        })
        .collect()
}

async fn rpc_call(client: &reqwest::Client, url: &str, method: &str, params: Value) -> Result<Value, String> {
    let value: Value = client
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .map_err(|_| "Could not reach the node (endpoint details redacted).".to_string())?
        .json()
        .await
        .map_err(|error| format!("The node returned invalid JSON: {error}"))?;
    if let Some(error) = value.get("error") {
        return Err(format!("The node refused {method}: {}", error["message"].as_str().unwrap_or("unknown error")));
    }
    Ok(value["result"].clone())
}

/// Integration hook: only start replay after both local RPC and the downstream debugger
/// worker use the same owned-child capability for their entire request lifetime.
/// The verified local transport alone cannot secure the worker handoff.
async fn start_replay_node(_fork: ReplayFork<'_>, _block: u64) -> Result<(crate::anvil::AnvilNode, VerifiedChildRpc), String> {
    Err("Replay node unavailable: downstream worker handoff is not yet ownership-verified. No replay node was started.".into())
}

fn recent_targets(state: &DesktopState) -> Vec<TraceTarget> {
    state
        .recent_transactions
        .iter()
        .take(30)
        .map(|row| TraceTarget { label: row.title.clone().into(), detail: row.detail.clone().into(), query: row.query.clone().into() })
        .collect()
}

pub fn render(ui: &MainWindow, state: &DesktopState) {
    let data = ui.global::<TraceData>();
    let stale = state.trace.as_ref().is_some_and(|session| session_has_stale_artifacts(state, session));
    data.set_busy(state.trace_busy);
    data.set_status(if stale { "Workspace artifacts are stale; showing raw trace only.".into() } else { state.trace_status.clone().into() });
    let console = if stale { "" } else { state.trace_console.as_str() };
    if data.get_console_text().as_str() != console {
        data.set_console_text(console.into());
        data.set_console_lines(super::model(console.lines().map(Into::into).collect()));
    }
    super::set_choices(state.trace_choices.items(trace_cursor(state)), &data.get_choices(), |choices| data.set_choices(choices));
    data.set_choice(state.trace_choices.selected as i32);
    data.set_choice_note(state.trace_choices.note().into());
    data.set_targets(super::model(recent_targets(state)));
    data.set_saved(super::model(
        saved_traces(&state.workspace)
            .into_iter()
            .map(|(name, label, detail)| TraceTarget { label: label.into(), detail: detail.into(), query: name.into() })
            .collect(),
    ));
    data.set_saved_folder(shown_path(&traces_dir(&state.workspace)).into());
    let Some(session) = state.trace.as_ref().filter(|session| !session.is_empty()) else {
        data.set_loaded(false);
        return;
    };
    data.set_loaded(true);
    data.set_title(session.title.clone().into());
    data.set_total(session.steps.len() as i32);
    data.set_cursor(session.cursor as i32);
    data.set_failed(session.failed);
    let step = session.current().cloned().unwrap_or_else(|| session.steps[0].clone());
    // A session can outlive the build that supplied its mappings and ABIs.
    // Keep raw machine state visible, but do not expose stale decoded data.
    let location = if stale { None } else { session.location(session.cursor) };
    data.set_location(match &location {
        Some(location) => format!("{}:{}  pc {}  {}", location.file, location.line, step.pc, step.op),
        None => format!("pc {}  {}  (no source for {})", step.pc, step.op, short(&step.address)),
    }.into());
    data.set_place(match &location {
        Some(location) => format!("{}:{}", location.file, location.line),
        None => format!("no source for {}", short(&step.address)),
    }.into());
    data.set_summary(format!(
        "{}  gas used {}  {} steps{}{}",
        if session.failed { "REVERTED" } else { "success" },
        session.gas_used,
        session.steps.len(),
        if session.truncated { " (cut at the step limit)" } else { "" },
        if stale || state.trace_status.is_empty() { String::new() } else { format!("  {}", state.trace_status) },
    ).into());

    // Source listing with per-line hit counts.
    match if stale { None } else { session.source_lines(session.cursor) } {
        Some((file, lines)) => {
            let current = location.as_ref().map(|location| location.line).unwrap_or(0);
            data.set_file(file.into());
            data.set_source_current(current as i32 - 1);
            data.set_source(super::model(
                lines
                    .iter()
                    .enumerate()
                    .map(|(index, text)| TraceLine {
                        number: index as i32 + 1,
                        text: text.replace('\t', "    ").into(),
                        current: index + 1 == current,
                        breakpoint: session.breakpoints.contains(&(index + 1)),
                        hits: session.line_hits(&step.address, index + 1),
                    })
                    .collect(),
            ));
        }
        None => {
            data.set_file("".into());
            data.set_source_current(-1);
            data.set_source(super::model(Vec::new()));
        }
    }

    // Opcode window around the cursor.
    let start = session.cursor.saturating_sub(OPS_WINDOW / 2);
    let end = (start + OPS_WINDOW).min(session.steps.len());
    data.set_ops(super::model(
        (start..end)
            .map(|index| {
                let item = &session.steps[index];
                TraceOp { index: index as i32, pc: item.pc.to_string().into(), op: item.op.clone().into(), gas: item.gas.to_string().into(), depth: item.depth as i32, current: index == session.cursor }
            })
            .collect(),
    ));
    data.set_ops_current((session.cursor - start) as i32);

    let labels = super::address_book::labels(state);
    // Machine state, with values changed by the previous step highlighted.
    let previous = session.cursor.checked_sub(1).and_then(|index| session.steps.get(index));
    let stack_len = step.stack.len();
    data.set_stack(super::model(
        step.stack
            .iter()
            .rev()
            .enumerate()
            .map(|(depth, word)| {
                // Highlight only words this step pushed or rewrote.
                let position = stack_len - 1 - depth;
                let changed = previous.is_some_and(|prev| prev.stack.get(position) != Some(word));
                let value = match super::address_book::word_label(word, &labels) {
                    Some(label) => format!("{}  ({label})", trace_debug::describe_word(word)),
                    None => trace_debug::describe_word(word),
                };
                TraceValue { label: if depth == 0 { "top".into() } else { format!("[{depth}]").into() }, value: value.into(), changed }
            })
            .collect(),
    ));
    data.set_memory(super::model(
        step.memory
            .iter()
            .enumerate()
            .map(|(index, word)| TraceValue {
                label: format!("{:#06x}", index * 32).into(),
                value: format!("{}  {}", word, printable(word)).into(),
                changed: previous.is_some_and(|prev| prev.memory.get(index) != Some(word)),
            })
            .collect(),
    ));
    data.set_storage(super::model(
        step.storage
            .iter()
            .map(|(slot, value)| TraceValue {
                label: short_word(slot).into(),
                value: format!(
                    "slot 0x{}\n{}{}",
                    slot.trim_start_matches("0x"),
                    trace_debug::describe_word(&compact_word(value)),
                    super::address_book::word_label(value, &labels).map(|label| format!("  ({label})")).unwrap_or_default()
                )
                .into(),
                changed: previous.is_some_and(|prev| !prev.storage.iter().any(|(old_slot, old)| old_slot == slot && old == value)),
            })
            .collect(),
    ));
    // Locals replay the frame up to the cursor, so they are built only while shown.
    if data.get_state_tab() == 4 {
        data.set_variables(super::model(if stale { Vec::new() } else { variables(session, &labels) }));
    }
    // The profile walks every step, so it is built only while its tab shows.
    if data.get_state_tab() == 5 {
        let rows = |rows: Vec<super::gas_profile::Row>, limit: usize| {
            let total: u64 = rows.iter().map(|row| row.gas).sum::<u64>().max(1);
            super::model(
                rows.into_iter()
                    .take(limit)
                    .map(|row| TraceValue {
                        label: super::address_book::annotate(&row.label, &labels).into(),
                        value: format!("{} gas  {:.1}%  {} steps", row.gas, row.gas as f64 * 100.0 / total as f64, row.steps).into(),
                        changed: false,
                    })
                    .collect(),
            )
        };
        data.set_gas_calls(rows(if stale { Vec::new() } else { super::gas_profile::by_call(session) }, 30));
        data.set_gas_lines(rows(if stale { Vec::new() } else { super::gas_profile::by_line(session) }, 50));
    }
    // The call tree only while the Calls tab shows: it walks every step.
    if data.get_state_tab() == 3 {
        let frames = if stale { Vec::new() } else { session.call_frames() };
        let plain: Vec<super::call_tree::Frame> = frames.iter().map(|(frame, _)| frame.clone()).collect();
        let here = super::call_tree::frame_at(&plain, session.cursor);
        data.set_call_rows(super::model(
            frames
                .iter()
                .enumerate()
                .take(500)
                .map(|(index, (frame, text))| TraceTarget {
                    label: format!("{}{}", "  ".repeat(frame.depth.saturating_sub(1) as usize), super::address_book::annotate(text, &labels)).into(),
                    detail: if Some(index) == here { "cursor is in this frame".into() } else { super::address_book::annotate(&frame.address, &labels).into() },
                    query: index.to_string().into(),
                })
                .collect(),
        ));
    }
    data.set_step_info(super::model(vec![
        TraceValue { label: "opcode".into(), value: format!("{}  at pc {}", step.op, step.pc).into(), changed: false },
        TraceValue { label: "gas".into(), value: format!("{} left, costs {}", step.gas, step.gas_cost).into(), changed: false },
        TraceValue { label: "depth".into(), value: step.depth.to_string().into(), changed: false },
        TraceValue { label: "code".into(), value: format!("{}  {}", if stale { "source unavailable" } else { session.mapped.get(&step.address).map(|program| session.programs[*program].name.as_str()).unwrap_or("not a workspace contract") }, step.address).into(), changed: false },
        TraceValue { label: "return".into(), value: if session.return_value.is_empty() { "none".into() } else { session.return_value.clone().into() }, changed: false },
    ]));
}

/// Arguments of the outermost call, then every storage write up to the cursor
/// by variable name with its old and new value. Writes after the cursor are
/// listed dimmed as "later", so the whole effect of the call is visible.
fn variables(session: &Session, labels: &HashMap<String, String>) -> Vec<TraceValue> {
    let mut rows = Vec::new();
    // Locals of the function at the cursor, then the call's arguments and writes.
    if let Some(locals) = session.locals().filter(|locals| !locals.is_empty()) {
        rows.push(TraceValue { label: "locals".into(), value: "in the function at the cursor".into(), changed: false });
        for (name, type_label, value) in locals {
            rows.push(TraceValue { label: format!("{name}  ({type_label})").into(), value: super::address_book::annotate(&value, labels).into(), changed: false });
        }
    }
    if let Some((function, args)) = session.call_arguments() {
        rows.push(TraceValue { label: "call".into(), value: function.into(), changed: false });
        for (name, value) in args {
            let value = super::address_book::annotate(&value, labels);
            rows.push(TraceValue { label: name.into(), value: value.into(), changed: false });
        }
    }
    let mut layouts: HashMap<String, Option<(super::storage_layout::Layout, HashMap<ethers::types::U256, Vec<u8>>)>> = HashMap::new();
    for write in &session.writes {
        let layout = layouts.entry(write.address.clone()).or_insert_with(|| {
            let layout = session.layout_at(&write.address)?;
            let preimages = session.naming_preimages(&layout);
            Some((layout, preimages))
        });
        let named = layout.as_ref().and_then(|(layout, preimages)| layout.name_slot(write.slot, preimages));
        let later = write.step > session.cursor;
        let fields = named.unwrap_or_else(|| vec![super::storage_layout::SlotField { path: format!("slot {:#x}", write.slot), type_label: "bytes32".into(), offset: 0, size: 32 }]);
        for field in fields {
            let before = super::storage_layout::scalar(&field.type_label, write.before, field.offset, field.size);
            let after = super::storage_layout::scalar(&field.type_label, write.after, field.offset, field.size);
            if before == after && field.size < 32 {
                continue; // another variable packed in the same slot changed
            }
            let mut value = format!("{before} → {after}");
            // Wei amounts are easier to read in ether.
            if field.type_label.starts_with("uint") {
                if let Some(ether) = as_ether(&after) {
                    value.push_str(&format!("  ({ether} ether)"));
                }
            }
            if let Some(label) = labels.get(&after.to_ascii_lowercase()) {
                value.push_str(&format!("  ({label})"));
            }
            if later {
                value.push_str("  (later, step ");
                value.push_str(&(write.step + 1).to_string());
                value.push(')');
            }
            if write.undone_at.is_some() {
                value.push_str("  (undone by a revert)");
            }
            rows.push(TraceValue { label: super::address_book::annotate(&field.path, labels).into(), value: value.into(), changed: !later && write.step + 1 >= session.cursor && write.step <= session.cursor });
        }
    }
    rows
}

/// `value` in ether when it is at least 0.001 ether, with trailing zeros trimmed.
fn as_ether(value: &str) -> Option<String> {
    let wei = ethers::types::U256::from_dec_str(value).ok()?;
    if wei < ethers::types::U256::exp10(15) {
        return None;
    }
    let unit = ethers::types::U256::exp10(18);
    let fraction = format!("{:018}", (wei % unit).as_u64());
    let fraction = fraction.trim_end_matches('0');
    Some(if fraction.is_empty() { (wei / unit).to_string() } else { format!("{}.{fraction}", wei / unit) })
}

fn compact_word(word: &str) -> String {
    let digits = word.trim_start_matches("0x").trim_start_matches('0');
    format!("0x{}", if digits.is_empty() { "0" } else { digits })
}

fn short(address: &str) -> String {
    if address.is_ascii() && address.len() > 12 { format!("{}…{}", &address[..6], &address[address.len() - 4..]) } else { address.to_string() }
}

fn short_word(word: &str) -> String {
    let digits = word.trim_start_matches("0x").trim_start_matches('0');
    if digits.len() <= 8 { format!("0x{}", if digits.is_empty() { "0" } else { digits }) } else { format!("0x{}…", digits.chars().take(6).collect::<String>()) }
}

/// ASCII view of a 32-byte memory word, dots for non-printable bytes.
fn printable(word: &str) -> String {
    ethers::utils::hex::decode(word.trim_start_matches("0x"))
        .map(|bytes| bytes.iter().map(|byte| if byte.is_ascii_graphic() || *byte == b' ' { *byte as char } else { '.' }).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ethers::abi::FunctionExt;

    #[test]
    fn owned_debug_uses_the_requested_document_and_rejects_stale_targets() {
        use super::super::call_result::{CallResult, ResultContext, TraceState};
        use super::super::contract_state::Target as ContractTarget;
        use super::super::session::Document;

        let mut state = DesktopState::welcome();
        state.workspace_epoch = 10;
        state.network_epoch = 20;
        for (name, hash) in [("A", "0xaaaa"), ("B", "0xbbbb")] {
            let mut doc = Document::new(name.into(), "".into(), 0);
            doc.contract_view.target = Some(ContractTarget { artifact_id: None, contract: name.into(), address: name.into(), deployment_id: None, network_epoch: 20 });
            doc.contract_view.result_generation = 1;
            doc.contract_view.result = Some(CallResult {
                context: ResultContext { contract: name.into(), address: name.into(), signature: "f()".into(), request: json!({"transactionHash": hash}), workspace_epoch: 10, network_epoch: 20, source: json!({}) },
                raw: json!({}), abi: Default::default(), simple: String::new(), trace: TraceState::Empty,
            });
            state.documents.push(doc);
        }
        let a = state.documents[state.documents.len() - 2].id.clone();
        let b = state.documents[state.documents.len() - 1].id.clone();
        state.active_document = (state.documents.len() - 1) as i32;
        state.last_tx = "0xlast".into();
        let captured = pick_owned_target(&state, &a, false).unwrap();
        assert_eq!(captured.target, Target::Transaction("0xaaaa".into()));
        assert_eq!(pick_owned_target(&state, &b, false).unwrap().target, Target::Transaction("0xbbbb".into()));
        assert!(pick_owned_target(&state, "missing", false).is_err());
        assert!(pick_owned_target(&state, "", false).is_err());
        assert!(owned_target_is_current(&state, &captured));
        let index = state.documents.iter().position(|doc| doc.id == a).unwrap();
        state.documents[index].contract_view.result_generation += 1;
        assert!(!owned_target_is_current(&state, &captured));
        state.documents[index].contract_view.result.as_mut().unwrap().context.network_epoch = 19;
        assert!(pick_owned_target(&state, &a, false).is_err());
        state.documents.remove(index);
        assert!(!owned_target_is_current(&state, &captured));
    }

    #[test]
    fn owned_failed_call_does_not_fall_back_to_result_or_last_transaction() {
        use super::super::contract_state::Target as ContractTarget;
        use super::super::session::Document;

        let mut state = DesktopState::welcome();
        state.network_epoch = 7;
        state.last_tx = "0xlast".into();
        let mut doc = Document::new("A".into(), "".into(), 0);
        doc.contract_view.target = Some(ContractTarget { artifact_id: None, contract: "A".into(), address: "address-A".into(), deployment_id: None, network_epoch: 7 });
        doc.contract_view.reverted_call = Some(json!({"to": "address-A", "data": "0x01"}));
        let owner = doc.id.clone();
        state.documents.push(doc);
        let captured = pick_owned_target(&state, &owner, true).unwrap();
        assert!(matches!(&captured.target, Target::Call { call, target, .. } if call["data"] == "0x01" && target == "address-A"));
        assert!(pick_owned_target(&state, &owner, false).is_err());
        let index = state.documents.iter().position(|doc| doc.id == owner).unwrap();
        state.documents[index].contract_view.reverted_call = None;
        assert!(!owned_target_is_current(&state, &captured));
        assert!(pick_owned_target(&state, &owner, true).is_err());
        state.documents[index].contract_view.reverted_call = Some(json!({"to": "address-A"}));
        state.network_epoch += 1;
        assert!(pick_owned_target(&state, &owner, true).is_err());
    }

    #[test]
    fn owned_reverted_creation_requires_an_unbound_document_and_no_to_field() {
        use super::super::contract_state::Target as ContractTarget;
        use super::super::session::Document;

        let mut state = DesktopState::welcome();
        state.workspace_epoch = 3;
        state.network_epoch = 7;
        let mut creation = Document::new("Factory".into(), "".into(), 0);
        creation.contract_view.reverted_call = Some(json!({"data": "0x6000"}));
        creation.contract_view.call_generation = 4;
        let owner = creation.id.clone();
        state.documents.push(creation);
        state.documents.push(Document::new("Other".into(), "".into(), 0));
        state.active_document = (state.documents.len() - 1) as i32;
        let captured = pick_owned_target(&state, &owner, true).unwrap();
        assert!(matches!(&captured.target, Target::Call { title, target, call, .. } if title == "Reverted deploy Factory" && target.is_empty() && call.get("to").is_none()));
        assert!(pick_owned_target(&state, &state.documents.last().unwrap().id, true).is_err());
        let index = state.documents.iter().position(|doc| doc.id == owner).unwrap();
        state.documents[index].contract_view.call_generation += 1;
        assert!(!owned_target_is_current(&state, &captured));
        state.documents[index].contract_view.reverted_call = Some(json!({"to": null, "data": "0x6000"}));
        assert!(pick_owned_target(&state, &owner, true).is_err());
        state.documents[index].contract_view.reverted_call = Some(json!({"to": "address-B"}));
        assert!(pick_owned_target(&state, &owner, true).is_err());
        state.documents[index].contract_view.target = Some(ContractTarget { artifact_id: None, contract: "Factory".into(), address: "address-A".into(), deployment_id: None, network_epoch: 7 });
        assert!(pick_owned_target(&state, &owner, true).is_err());
        state.documents[index].contract_view.reverted_call = Some(json!({"data": "0x6000"}));
        assert!(pick_owned_target(&state, &owner, true).is_err());
        state.documents[index].contract_view.target = None;
        let captured = pick_owned_target(&state, &owner, true).unwrap();
        state.workspace_epoch += 1;
        assert!(!owned_target_is_current(&state, &captured));
        state.documents.remove(index);
        assert!(pick_owned_target(&state, &owner, true).is_err());
    }

    #[test]
    fn stale_workspace_abis_are_excluded_but_independent_programs_remain() {
        use super::super::session::{BuildState, ContractItem};

        let mut state = DesktopState::welcome();
        state.contracts.push(ContractItem { artifact_id: None, abi: Default::default(), name: "Workspace".into(), kind: "src".into(), functions: Vec::new(), bytecode: String::new(), constructor_sig: String::new(), constructor: None, constructor_error: None });
        let program = |name: &str| Program { name: name.into(), runtime: vec![0x60], source_map: String::new(), source_path: "synthetic".into(), source: String::new(), source_id: None, layout: None, abi: Some(Default::default()), ast: None, variable: Vec::new() };
        let mut session = Session::default();
        session.programs = vec![program("Workspace"), program("Verified")];
        for build in [BuildState::Failed, BuildState::Compiling] {
            state.build_state = build;
            assert!(workspace_program_is_stale(&state, &session.programs[0]));
            assert!(!workspace_program_is_stale(&state, &session.programs[1]));
            let abis = known_abis(&state, &session);
            assert!(!abis.iter().any(|(name, _)| name == "Workspace"));
            assert!(abis.iter().any(|(name, _)| name == "Verified"));
            assert!(session_has_stale_artifacts(&state, &session));
            assert!(frame_abis(&state, &session).named.iter().all(|(name, _)| name != "Workspace"));
        }
    }

    #[test]
    fn loaded_trace_hides_artifacts_after_a_successful_recompile_without_losing_raw_steps() {
        use super::super::contract_state::ArtifactId;
        use super::super::session::{BuildState, ContractItem};
        let mut state = DesktopState::welcome();
        state.build_state = BuildState::Ready;
        state.contracts.push(ContractItem { artifact_id: Some(ArtifactId("build-a".into())), abi: Default::default(), name: "Bank".into(), kind: "src".into(), functions: Vec::new(), bytecode: String::new(), constructor_sig: String::new(), constructor: None, constructor_error: None });
        let trace = json!({"structLogs":[{"pc":0,"op":"STOP","gas":1,"gasCost":0,"depth":1,"stack":[],"memory":[]}]});
        let mut session = trace_debug::from_trace("recorded".into(), "0x01", &trace, Vec::new(), &HashMap::new()).unwrap();
        session.workspace_artifacts = workspace_artifact_stamp(&state);
        session.program_snapshot_verified = true;
        assert!(!session_has_stale_artifacts(&state, &session));
        state.build_state = BuildState::Compiling;
        assert!(session_has_stale_artifacts(&state, &session));
        state.contracts[0].artifact_id = Some(ArtifactId("build-b".into()));
        state.build_state = BuildState::Ready;
        assert!(session_has_stale_artifacts(&state, &session));
        assert_eq!(session.steps.len(), 1);
        assert_eq!(session.steps[0].op, "STOP");
        session.workspace_artifacts = workspace_artifact_stamp(&state);
        session.program_snapshot_verified = true;
        assert!(!session_has_stale_artifacts(&state, &session));
    }

    #[test]
    fn saved_trace_stamp_controls_reopen_and_comparison_without_blocking_raw_navigation() {
        use super::super::contract_state::ArtifactId;
        use super::super::session::{BuildState, ContractItem};
        let workspace = tempfile::tempdir().unwrap();
        let mut state = DesktopState::new(workspace.path().to_path_buf(), 1.0);
        state.build_state = BuildState::Ready;
        state.contracts.push(ContractItem { artifact_id: Some(ArtifactId("build-a".into())), abi: Default::default(), name: "Bank".into(), kind: "src".into(), functions: Vec::new(), bytecode: String::new(), constructor_sig: String::new(), constructor: None, constructor_error: None });
        let trace = json!({"structLogs":[{"pc":0,"op":"PUSH1","gas":2,"gasCost":1,"depth":1,"stack":[],"memory":[]},{"pc":2,"op":"STOP","gas":1,"gasCost":0,"depth":1,"stack":[],"memory":[]}]});
        let stamp = workspace_artifact_stamp(&state).unwrap();
        let mut saved = SavedTrace { format: TRACE_FORMAT.into(), title: "call".into(), target: "0x01".into(), block: "latest".into(), trace, code: HashMap::new(), input: String::new(), prestate: None, network: None, artifact_stamp: Some(encode_artifact_stamp(&stamp, &[])) };
        let bytes = serde_json::to_vec(&saved).unwrap();
        let reopened: SavedTrace = serde_json::from_slice(&bytes).unwrap();
        let session = reopened.session(Vec::new()).unwrap();
        assert_eq!(session.workspace_artifacts, Some(stamp));
        assert!(!session_has_stale_artifacts(&state, &session));
        state.trace = Some(session);
        let path = save_trace(workspace.path(), &saved, None).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(!compare_saved(&state, name).contains("unverified"));

        state.contracts[0].artifact_id = Some(ArtifactId("build-b".into()));
        assert!(session_has_stale_artifacts(&state, state.trace.as_ref().unwrap()));
        edit_session(&mut state, false, |session| { session.go(1); });
        assert_eq!(state.trace.as_ref().unwrap().cursor, 0);
        edit_session(&mut state, true, |session| { session.step_opcode(true); });
        assert_eq!(state.trace.as_ref().unwrap().cursor, 1);
        edit_session(&mut state, true, |session| { session.go(0); });
        edit_session(&mut state, true, |session| { session.next_opcode("STOP", true); });
        assert_eq!(state.trace.as_ref().unwrap().cursor, 1);
        assert_eq!(state.trace.as_ref().unwrap().steps[1].op, "STOP");
        let stale = reopened.session(Vec::new()).unwrap();
        assert!(session_has_stale_artifacts(&state, &stale));
        saved.artifact_stamp = None;
        let legacy: SavedTrace = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(session_has_stale_artifacts(&state, &legacy.session(Vec::new()).unwrap()));
        saved.artifact_stamp = Some(json!({"schema":"unknown","artifacts":[]}));
        assert!(session_has_stale_artifacts(&state, &saved.session(Vec::new()).unwrap()));

        let current_stamp = workspace_artifact_stamp(&state);
        state.trace.as_mut().unwrap().workspace_artifacts = current_stamp;
        assert!(compare_saved(&state, name).contains("unverified"));
    }

    #[test]
    fn saved_trace_rejects_changed_external_program_snapshot_but_keeps_raw_steps() {
        use super::super::session::BuildState;
        let mut state = DesktopState::welcome();
        state.build_state = BuildState::Ready;
        let stamp = workspace_artifact_stamp(&state).unwrap();
        let program = Program { name: "Verified".into(), runtime: vec![0x00], source_map: "0:1:0".into(), source_path: "External.sol".into(), source: "A".into(), source_id: Some(0), layout: Some(json!({"storage":[]})), abi: Some(Default::default()), ast: None, variable: Vec::new() };
        let saved = SavedTrace { format: TRACE_FORMAT.into(), title: "call".into(), target: "0x01".into(), block: "latest".into(), trace: json!({"structLogs":[{"pc":0,"op":"STOP","gas":1,"gasCost":0,"depth":1,"stack":[],"memory":[]}]}), code: HashMap::from([("0x01".into(), "0x00".into())]), input: String::new(), prestate: None, network: None, artifact_stamp: Some(encode_artifact_stamp(&stamp, &[program.clone()])) };
        let reopened: SavedTrace = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(!session_has_stale_artifacts(&state, &reopened.session(vec![program.clone()]).unwrap()));
        for field in 0..6 {
            let mut changed = program.clone();
            match field {
                0 => changed.source = "B".into(),
                1 => changed.source_map = "1:1:0".into(),
                2 => changed.layout = Some(json!({"storage":[{"slot":"1"}]})),
                3 => changed.ast = Some(json!({"nodeType":"SourceUnit"})),
                4 => changed.abi = None,
                _ => changed.variable.push((0, 1)),
            }
            let session = reopened.session(vec![changed]).unwrap();
            assert!(session_has_stale_artifacts(&state, &session));
            assert_eq!(session.steps[0].op, "STOP");
        }
        assert!(session_has_stale_artifacts(&state, &reopened.session(Vec::new()).unwrap()));
        let mut legacy = reopened;
        legacy.artifact_stamp.as_mut().unwrap()["schema"] = json!("chasm.trace-artifacts.v2");
        assert!(session_has_stale_artifacts(&state, &legacy.session(vec![program]).unwrap()));
    }

    #[test]
    fn frame_abis_fail_closed_for_old_or_unidentified_bindings() {
        use super::super::contract_state::{ArtifactId, Target as ContractTarget};
        use super::super::session::{BuildState, ContractItem, Document};

        let mut state = DesktopState::welcome();
        state.build_state = BuildState::Ready;
        let id = ArtifactId("build-a".into());
        let abi: ethers::abi::Abi = serde_json::from_value(json!([{"type":"function","name":"read","inputs":[],"outputs":[],"stateMutability":"view"}])).unwrap();
        let selector = abi.function("read").unwrap().selector();
        state.contracts.push(ContractItem { artifact_id: Some(id.clone()), abi, name: "Bank".into(), kind: "src".into(), functions: Vec::new(), bytecode: String::new(), constructor_sig: String::new(), constructor: None, constructor_error: None });
        let mut doc = Document::new("Bank".into(), String::new(), 0);
        doc.artifact_id = Some(id.clone());
        doc.contract_view.target = Some(ContractTarget { artifact_id: Some(id), contract: "Bank".into(), address: "0xabc".into(), deployment_id: None, network_epoch: state.network_epoch });
        state.documents.push(doc);
        let session = Session::default();
        assert!(frame_abis(&state, &session).function("0xabc", &selector).is_some());

        state.contracts[0].artifact_id = Some(ArtifactId("build-b".into()));
        let abis = frame_abis(&state, &session);
        assert!(abis.by_address.is_empty());
        assert!(abis.named.is_empty());
        assert!(abis.function("0xabc", &selector).is_none());
        state.documents.last_mut().unwrap().artifact_id = state.contracts[0].artifact_id.clone();
        assert!(frame_abis(&state, &session).function("0xabc", &selector).is_none());
        state.documents.last_mut().unwrap().contract_view.target.as_mut().unwrap().artifact_id = state.contracts[0].artifact_id.clone();
        assert!(frame_abis(&state, &session).function("0xabc", &selector).is_some());
        state.documents.last_mut().unwrap().contract_view.target.as_mut().unwrap().artifact_id = None;
        assert!(frame_abis(&state, &session).function("0xabc", &selector).is_none());
    }

    #[test]
    fn owned_trace_commit_rejects_artifact_changes_and_cleans_temp() {
        use super::super::contract_state::ArtifactId;
        use super::super::session::{BuildState, ContractItem, Document};
        let workspace = tempfile::tempdir().unwrap();
        let mut state = DesktopState::new(workspace.path().to_path_buf(), 1.0);
        state.active = true;
        state.build_state = BuildState::Ready;
        let id = ArtifactId("build-a".into());
        state.contracts.push(ContractItem { artifact_id: Some(id.clone()), abi: Default::default(), name: "Bank".into(), kind: "src".into(), functions: Vec::new(), bytecode: String::new(), constructor_sig: String::new(), constructor: None, constructor_error: None });
        let mut doc = Document::new("Bank".into(), String::new(), 0);
        doc.artifact_id = Some(id);
        doc.contract_view.reverted_call = Some(json!({"data":"0x6000"}));
        let owner = doc.id.clone();
        state.documents.push(doc);
        let captured = pick_owned_target(&state, &owner, true).unwrap();
        let saved = SavedTrace { format: TRACE_FORMAT.into(), title: "call".into(), target: String::new(), block: "latest".into(), trace: json!({}), code: HashMap::new(), input: String::new(), prestate: None, network: None, artifact_stamp: None };
        let prepared = prepare_trace(workspace.path(), &saved, None).unwrap();
        let temp = prepared.temp.path().to_path_buf();
        state.contracts[0].artifact_id = Some(ArtifactId("build-b".into()));
        assert!(!owned_target_is_current(&state, &captured));
        assert!(commit_current_trace(&state, captured.workspace_epoch, captured.network_epoch, Some(&captured), Ok(prepared)).is_err());
        assert!(!temp.exists());
        assert_eq!(std::fs::read_dir(traces_dir(workspace.path())).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn replay_reads_require_a_live_owned_capability() {
        let node = super::super::owned_node::OwnedNode::from_child_handle(0, 0);
        let verified = VerifiedChildRpc::new(node);
        let rpc = TraceRpc::Replay(&verified);
        assert!(rpc.requires_verified_reads());
        assert!(rpc.call("eth_getCode", json!(["0x0000000000000000000000000000000000000000", "latest"])).await.is_err());
    }

    fn prestate_session(logs: Vec<Value>) -> Session {
        let saved = SavedTrace {
            format: TRACE_FORMAT.into(),
            title: "Synthetic trace".into(),
            target: "0x00000000000000000000000000000000000000aa".into(),
            block: "latest".into(),
            trace: json!({"failed":false,"gas":21000,"returnValue":"","structLogs":logs}),
            code: HashMap::new(),
            input: String::new(),
            prestate: None,
            network: None, artifact_stamp: None,
        };
        saved.session(Vec::new()).unwrap()
    }

    #[tokio::test]
    async fn replay_prestate_propagates_storage_read_failure() {
        let session = prestate_session(vec![json!({"pc":0,"op":"SSTORE","depth":1,"stack":["0x2","0x1"]})]);
        assert_eq!(session.written_slots(), vec![(session.target.clone(), ethers::types::U256::from(1))]);
        let node = super::super::owned_node::OwnedNode::from_child_handle(0, 0);
        let verified = VerifiedChildRpc::new(node);
        let error = prestate(TraceRpc::Replay(&verified), &session, "latest", None).await.unwrap_err();
        assert!(error.contains("Child RPC"), "{error}");
    }

    #[tokio::test]
    async fn replay_prestate_propagates_balance_read_failure() {
        let session = prestate_session(vec![json!({"pc":0,"op":"STOP","depth":1,"stack":[]})]);
        assert!(session.written_slots().is_empty());
        assert_eq!(session.accounts(), vec![session.target.clone()]);
        let node = super::super::owned_node::OwnedNode::from_child_handle(0, 0);
        let verified = VerifiedChildRpc::new(node);
        let error = prestate(TraceRpc::Replay(&verified), &session, "0x1", Some("0x2")).await.unwrap_err();
        assert!(error.contains("Child RPC"), "{error}");
    }

    #[tokio::test]
    async fn replay_node_fails_closed_without_downstream_worker_handoff() {
        let settings = crate::config::NetworkSettings::default();
        let fork = ReplayFork { settings: &settings, chain: None, optimism: false };
        let error = match start_replay_node(fork, 1).await {
            Ok(_) => panic!("unverified replay node was started"),
            Err(error) => error,
        };
        assert!(error.contains("downstream worker handoff"));
        assert!(error.contains("No replay node was started"));
    }

    #[test]
    fn op_deposits_are_counted_only_before_the_matching_transaction() {
        let block = json!({"transactions":[
            {"hash":"deposit","type":"0x7e"},
            {"hash":"user","type":"0x2"},
            {"hash":"target","type":"0x2"},
            {"hash":"later","type":"0x7e"}
        ]});
        assert_eq!(preceding_deposits(&block, "target", 2), 1);
        assert_eq!(preceding_deposits(&block, "other", 2), 0);
        assert_eq!(preceding_deposits(&block, "target", 100), 0);
        assert_eq!(preceding_deposits(&json!({"transactions":["target"]}), "target", 0), 0);
    }

    #[test]
    fn arbos_addresses_are_distinguished_from_standard_precompiles() {
        assert_eq!(arbos_precompile("0x0000000000000000000000000000000000000064"), Some("ArbSys (0x64)"));
        assert_eq!(arbos_precompile("0x0000000000000000000000000000000000000001"), None);
    }

    #[test]
    fn saved_traces_round_trip_and_reject_paths_outside_the_folder() {
        let workspace = tempfile::tempdir().unwrap();
        let logs = vec![json!({"pc":0,"op":"STOP","gas":1,"gasCost":0,"depth":1,"stack":[],"memory":[]})];
        let saved = SavedTrace {
            format: TRACE_FORMAT.into(),
            title: "Call Bank.withdraw(uint256)".into(),
            target: "0x00000000000000000000000000000000000000aa".into(),
            block: "latest".into(),
            trace: json!({"failed":true,"gas":21000,"returnValue":"","structLogs":logs}),
            code: HashMap::from([("0x00000000000000000000000000000000000000aa".to_string(), "0x00".to_string())]),
            input: String::new(),
            prestate: None,
            network: None, artifact_stamp: None,
        };
        let hash = format!("0x{}", "ab".repeat(32));
        let path = save_trace(workspace.path(), &saved, Some(&hash)).unwrap();
        assert_eq!(path, traces_dir(workspace.path()).join(format!("{hash}.json")));
        let call = save_trace(workspace.path(), &saved, None).unwrap();
        assert!(call.file_name().unwrap().to_string_lossy().ends_with("-call-bank-withdraw-uint256.json"));
        let listed = saved_traces(workspace.path());
        assert_eq!(listed.len(), 2);
        let reopened: SavedTrace = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let session = reopened.session(Vec::new()).unwrap();
        assert!(session.failed);
        assert_eq!(session.steps.len(), 1);
        for bad in ["../x.json", "a/b.json", "C:x.json", ".hidden.json", "x.txt", ""] {
            assert!(saved_path(workspace.path(), bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn duplicate_names_never_publish_runtime_or_layout() {
        use super::super::session::contracts_from_compile_report;
        let valid = json!({"name":"A", "source_path":"A.sol", "source_snapshot":"original", "source_unit":"0".repeat(64),
            "artifact":{"abi":[], "deployedBytecode":{"object":"00", "sourceMap":"0:1:0"}, "storageLayout":{"storage":[]}, "id":0}});
        let invalid = json!({"name":"A", "source_path":"B.sol", "source_snapshot":"other", "source_unit":"1".repeat(64),
            "artifact":{"abi":"invalid", "deployedBytecode":{"object":"01"}, "storageLayout":{"storage":[]}, "id":1}});
        for items in [vec![valid.clone(), invalid.clone()], vec![invalid.clone(), valid.clone()], vec![valid.clone(), valid.clone()]] {
            let report = contracts_from_compile_report(&json!({"type":"compile_success", "contracts":items}).to_string()).unwrap();
            assert!(!report.runtimes.contains_key("A"));
            assert!(!report.layouts.contains_key("A"));
        }
        let report = contracts_from_compile_report(&json!({"type":"compile_success", "contracts":[valid]}).to_string()).unwrap();
        assert!(report.runtimes.contains_key("A"));
        assert!(report.layouts.contains_key("A"));
        assert!(report.runtimes["A"].source_snapshot.is_none());
        assert!(report.runtimes["A"].source_unit.is_none());
        let mut state = DesktopState::welcome();
        state.build_state = super::super::session::BuildState::Ready;
        state.contracts = report.contracts;
        state.runtimes = report.runtimes;
        assert!(workspace_programs(&state).is_empty());
    }

    #[test]
    fn trace_stamp_changes_with_provenance_even_when_runtime_is_unchanged() {
        use super::super::session::{BuildState, contracts_from_compile_report};
        let item = json!({"name":"A", "source_path":"A.sol", "source_snapshot":"original", "source_unit":"0".repeat(64),
            "artifact":{"abi":[], "deployedBytecode":{"object":"00", "sourceMap":"0:1:0"}, "storageLayout":{"storage":[]}, "id":0}});
        let report = contracts_from_compile_report(&json!({"type":"compile_success", "contracts":[item]}).to_string()).unwrap();
        let mut state = DesktopState::welcome();
        state.build_state = BuildState::Ready;
        state.contracts = report.contracts;
        state.runtimes = report.runtimes;
        state.storage_layouts = report.layouts;
        let stamp = workspace_artifact_stamp(&state).unwrap();
        let mut session = Session::default();
        session.workspace_artifacts = Some(stamp.clone());
        session.program_snapshot_verified = true;
        assert!(!session_has_stale_artifacts(&state, &session));
        let original = state.runtimes["A"].clone();
        for field in 0..6 {
            let runtime = state.runtimes.get_mut("A").unwrap();
            *runtime = original.clone();
            match field {
                0 => runtime.source_snapshot = Some("edited".into()),
                1 => runtime.source_unit = Some("1".repeat(64)),
                2 => runtime.source_map = "1:1:0".into(),
                3 => runtime.ast = Some(json!({"nodeType":"SourceUnit"})),
                4 => runtime.variable.push((0, 1)),
                _ => runtime.source_id = Some(1),
            }
            assert!(session_has_stale_artifacts(&state, &session));
        }
        state.runtimes.insert("A".into(), original);
        state.storage_layouts.insert("A".into(), json!({"storage":[{"slot":"1"}]}));
        assert!(session_has_stale_artifacts(&state, &session));
        assert!(decode_artifact_stamp(Some(&json!({"schema":"chasm.trace-artifacts.v1", "artifacts":[]}))).is_none());
        assert_eq!(decode_artifact_stamp(Some(&encode_artifact_stamp(&stamp, &[]))), Some(stamp));
    }

    #[test]
    fn workspace_sources_use_the_compiler_snapshot_after_disk_changes() {
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("A.sol");
        std::fs::write(&path, "line one\nline two\n").unwrap();
        let mut state = DesktopState::new(workspace.path().to_path_buf(), 1.0);
        state.build_state = super::super::session::BuildState::Ready;
        state.runtimes.insert("A".into(), super::super::session::RuntimeInfo { code: vec![0x00], source_map: "9:8:0".into(), source_path: "A.sol".into(), source_snapshot: Some("line one\nline two\n".into()), source_unit: Some("0".repeat(64)), source_id: Some(0), ast: None, variable: Vec::new() });
        std::fs::write(&path, "changed after compile\r\n").unwrap();
        let programs = workspace_programs(&state);
        assert_eq!(programs.len(), 1);
        assert_eq!(&programs[0].source[9..17], "line two");
        state.runtimes.get_mut("A").unwrap().source_snapshot = None;
        assert!(workspace_programs(&state).is_empty());
    }

    /// A trace records its network, the file name carries it, and the list
    /// labels stay readable for prefixed names.
    #[test]
    fn traces_carry_their_network_in_name_and_file() {
        let mainnet = super::super::network::NetworkTag { profile: "mainnet".into(), chain: Some(1), fork_block: Some(21_000_000), session: None };
        let mut saved = SavedTrace { format: TRACE_FORMAT.into(), title: "Transaction 0xabc".into(), target: "0x00000000000000000000000000000000000000aa".into(), block: "latest".into(), trace: json!({"failed":false,"gas":21000,"returnValue":"","structLogs":[]}), code: HashMap::new(), input: String::new(), prestate: None, network: Some(mainnet.clone()), artifact_stamp: None };
        let hash = format!("0x{}", "ab".repeat(32));
        assert_eq!(trace_file_name(&saved, Some(&hash)), format!("mainnet-21000000-{hash}.json"));
        let call_name = trace_file_name(&saved, None);
        assert!(call_name.starts_with("mainnet-21000000-"), "{call_name}");
        // No network: the old unprefixed names.
        saved.network = None;
        assert_eq!(trace_file_name(&saved, Some(&hash)), format!("{hash}.json"));
        // The saved list strips the prefix and recognizes the hash.
        let workspace = tempfile::tempdir().unwrap();
        let dir = traces_dir(workspace.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("mainnet-21000000-{hash}.json")), b"{}").unwrap();
        let listed = saved_traces(workspace.path());
        assert_eq!(listed.len(), 1);
        assert!(listed[0].0.starts_with("mainnet-21000000-"), "the file name keeps the network");
        assert!(listed[0].1.starts_with("Transaction 0xab"), "{}", listed[0].1);
    }

    #[test]
    fn repeated_local_recordings_keep_each_file_and_require_an_explicit_choice() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace = workspace.path();
        let tag = super::super::network::NetworkTag { profile: String::new(), chain: None, fork_block: None, session: Some("1234abcd".into()) };
        let mut saved = SavedTrace { format: TRACE_FORMAT.into(), title: "first".into(), target: String::new(), block: "latest".into(), trace: json!({}), code: HashMap::new(), input: String::new(), prestate: None, network: Some(tag), artifact_stamp: None };
        let hash = format!("0x{}", "ab".repeat(32));
        let first = save_trace(workspace, &saved, Some(&hash)).unwrap();
        let original = std::fs::read(&first).unwrap();
        let name = format!("local-1234abcd-{hash}.json");
        assert_eq!(first, traces_dir(workspace).join(&name));
        assert_eq!(compare_path(workspace, &hash).unwrap(), first);
        assert_eq!(compare_path(workspace, &format!("{hash}.json")).unwrap(), first);

        saved.title = "second".into();
        let second = save_trace(workspace, &saved, Some(&hash)).unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), original);
        assert_eq!(std::fs::read(&second).unwrap(), serde_json::to_vec(&saved).unwrap());
        assert!(compare_path(workspace, &hash).unwrap_err().contains("Ambiguous"));
        assert!(compare_path(workspace, &format!("{hash}.json")).unwrap_err().contains("Ambiguous"));
        for (file, label, _) in saved_traces(workspace) {
            assert_eq!(compare_path(workspace, &file).unwrap(), saved_path(workspace, &file).unwrap());
            assert!(label.starts_with("Transaction 0xab"));
        }

        let legacy_name = format!("{hash}.json");
        let legacy = traces_dir(workspace).join(&legacy_name);
        std::fs::write(&legacy, b"{}").unwrap();
        assert_eq!(compare_path(workspace, &legacy_name).unwrap(), legacy);
        assert!(compare_path(workspace, &hash).unwrap_err().contains("Ambiguous"));
        assert!(compare_path(workspace, &hash[10..]).is_err());
    }

    #[test]
    fn prepared_trace_is_discarded_when_context_changes_before_commit() {
        let workspace = tempfile::tempdir().unwrap();
        let saved = SavedTrace { format: TRACE_FORMAT.into(), title: "call".into(), target: String::new(), block: "latest".into(), trace: json!({}), code: HashMap::new(), input: String::new(), prestate: None, network: None, artifact_stamp: None };
        let mut state = DesktopState::new(workspace.path().to_path_buf(), 1.0);
        state.active = true;
        let epoch = state.workspace_epoch;
        let network_epoch = state.network_epoch;
        let prepared = prepare_trace(workspace.path(), &saved, None).unwrap();
        let temp = prepared.temp.path().to_path_buf();
        state.network_epoch = network_epoch.wrapping_add(1);
        assert!(commit_current_trace(&state, epoch, network_epoch, None, Ok(prepared)).is_err());
        assert!(!temp.exists());
        assert_eq!(std::fs::read_dir(traces_dir(workspace.path())).unwrap().count(), 0);
    }

    #[test]
    fn prepared_trace_does_not_clobber_a_file_created_before_commit() {
        let workspace = tempfile::tempdir().unwrap();
        let saved = SavedTrace { format: TRACE_FORMAT.into(), title: "call".into(), target: String::new(), block: "latest".into(), trace: json!({}), code: HashMap::new(), input: String::new(), prestate: None, network: None, artifact_stamp: None };
        let prepared = prepare_trace(workspace.path(), &saved, None).unwrap();
        let original = prepared.path.clone();
        let temp = prepared.temp.path().to_path_buf();
        std::fs::write(&original, b"existing").unwrap();
        let path = commit_trace(prepared).unwrap();
        assert_ne!(path, original);
        assert_eq!(std::fs::read(original).unwrap(), b"existing");
        assert_eq!(std::fs::read(path).unwrap(), serde_json::to_vec(&saved).unwrap());
        assert!(!temp.exists());
    }

    #[test]
    fn concurrent_saves_do_not_replace_each_other() {
        let workspace = tempfile::tempdir().unwrap();
        let hash = format!("0x{}", "12".repeat(32));
        let barrier = std::sync::Barrier::new(4);
        let paths = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4).map(|id| {
                let (barrier, workspace, hash) = (&barrier, workspace.path(), hash.as_str());
                scope.spawn(move || {
                    let saved = SavedTrace { format: TRACE_FORMAT.into(), title: id.to_string(), target: String::new(), block: "latest".into(), trace: json!({}), code: HashMap::new(), input: String::new(), prestate: None, network: None, artifact_stamp: None };
                    barrier.wait();
                    save_trace(workspace, &saved, Some(hash)).unwrap()
                })
            }).collect();
            workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
        });
        for (id, path) in paths.iter().enumerate() {
            let saved: SavedTrace = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(saved.title, id.to_string());
        }
    }

    #[test]
    fn listing_accepts_unicode_filenames() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = traces_dir(workspace.path());
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("é{}.json", "a".repeat(65));
        std::fs::write(dir.join(&name), b"{}").unwrap();
        let listed = saved_traces(workspace.path());
        assert_eq!(listed[0].0, name);
        assert_eq!(compare_path(workspace.path(), &name).unwrap(), dir.join(name));
    }

    /// A reopened project builds a new runtime; its `wire` must replace the
    /// stored handle, not keep the dropped one. Driving a task through the
    /// stored handle after the first runtime is dropped fails unless the
    /// replacement happened.
    #[test]
    fn a_second_runtime_replaces_the_first() {
        let first = tokio::runtime::Builder::new_current_thread().build().unwrap();
        set_runtime(first.handle().clone());
        let second = tokio::runtime::Builder::new_current_thread().build().unwrap();
        set_runtime(second.handle().clone());
        drop(first);
        assert_eq!(runtime_handle().unwrap().block_on(async { 21u8 + 21 }), 42, "the stored handle drives the replacement runtime, not the dropped one");
        drop(second);
    }
}
