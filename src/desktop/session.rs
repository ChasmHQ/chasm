use super::deployment::{validate_draft, ConstructorSpec, DeploymentDraft};
use super::jobs::{self, JobEntry, JobId, JobTracker, Operation, RequestToken};
use crate::compiler::Compiler;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod cast;
mod chain_lookup;
mod compile_report;
mod debugger_client;
mod deployments;
mod settings;

pub use cast::*;
pub use chain_lookup::*;
pub use compile_report::*;
pub use debugger_client::*;
pub use settings::*;

pub const ZOOM_LEVELS: [f32; 4] = [1.0, 1.1, 1.25, 1.5];
static NEXT_WORKSPACE_EPOCH: AtomicU64 = AtomicU64::new(1);

const ANVIL_DEV_ACCOUNTS: [(&str, &str); 3] = [
    (
        "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266",
        "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80",
    ),
    (
        "0x70997970C51812dc3A010C7d01b50e0d17dc79C8",
        "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
    ),
    (
        "0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC",
        "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a",
    ),
];

/// Index of the public Anvil dev key this signer is, if any.
pub fn anvil_dev_key_index(key: &str) -> Option<u8> {
    (0..=2u8).find(|index| anvil_dev_account(*index as i32).is_some_and(|(_, dev_key)| dev_key == key))
}

/// Signers that stay safe on a profile with its real chain id: the public
/// Anvil dev keys and impersonation (which signs nothing).
pub fn signer_allowed_on_source_chain(key: &str) -> bool {
    super::contract_service::impersonated(key).is_some() || anvil_dev_key_index(key).is_some()
}

pub fn anvil_dev_account(index: i32) -> Option<(&'static str, &'static str)> {
    usize::try_from(index)
        .ok()
        .and_then(|index| ANVIL_DEV_ACCOUNTS.get(index).copied())
}

#[derive(Clone, Debug)]
pub struct FunctionInfo {
    pub name: String,
    pub inputs: String,
    pub mutability: String,
    pub params: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct ContractItem {
    pub artifact_id: Option<super::contract_state::ArtifactId>,
    pub abi: ethers::abi::Abi,
    pub name: String,
    pub kind: String,
    pub functions: Vec<FunctionInfo>,
    pub bytecode: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub constructor_sig: String,
    pub constructor: Option<ConstructorSpec>,
    pub constructor_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Document {
    pub artifact_id: Option<super::contract_state::ArtifactId>,
    pub id: String,
    pub contract_view: super::contract_state::ContractView,
    pub title: String,
    pub body: String,
    pub kind: i32,
    contract_name: Option<String>,
    deployment_origin_document: Option<String>,
}

impl Document {
    pub fn new(title: String, body: String, kind: i32) -> Self {
        let contract_name = match kind {
            0 => Some(title.clone()),
            1 => title.strip_prefix("Deploy ").map(str::to_string),
            _ => None,
        };
        Self {
            artifact_id: None,
            id: super::contract_state::new_document_id(),
            contract_view: super::contract_state::ContractView::new(None),
            title,
            body,
            kind,
            contract_name,
            deployment_origin_document: None,
        }
    }

    pub fn contract_name(&self) -> Option<&str> {
        self.contract_name.as_deref()
    }
}

#[derive(Clone, Debug)]
pub struct MacroNote {
    #[allow(dead_code)]
    pub name: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct Deployment {
    pub name: String,
    pub address: String,
}

fn deployment_key(deployment: &Deployment) -> (String, String) {
    (deployment.name.clone(), deployment.address.to_lowercase())
}

fn unique_contract<'a>(contracts: &'a [ContractItem], name: &str) -> Option<&'a ContractItem> {
    let mut matches = contracts.iter().filter(|item| item.name == name);
    let contract = matches.next()?;
    matches.next().is_none().then_some(contract)
}

fn matching_function_index(old: &FunctionInfo, functions: &[FunctionInfo]) -> Option<usize> {
    let mut matches = functions.iter().enumerate().filter(|(_, candidate)| {
        candidate.name == old.name
            && candidate
                .params
                .iter()
                .map(|(_, kind)| kind)
                .eq(old.params.iter().map(|(_, kind)| kind))
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

/// One Anvil snapshot on the timeline and the deployments alive when it was taken.
#[derive(Clone, Debug)]
pub struct TimelinePoint {
    pub id: String,
    pub block: u64,
    pub time: u64,
    pub label: String,
    pub deployments: HashSet<(String, String)>,
}

/// Points kept on the timeline; the oldest are dropped first.
const MAX_TIMELINE: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRow {
    pub title: String,
    pub detail: String,
    pub query: String,
    /// Full recipient of a transaction row, for its address label.
    pub to: Option<String>,
    /// Function selector of a transaction row (0x + 8 hex), for its name.
    pub selector: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChainQuery {
    Address(String),
    Hash(String),
    BlockNumber(String),
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildState {
    NotBuilt,
    Compiling,
    Ready,
    Failed,
}

pub struct DesktopState {
    pub active: bool,
    pub startup_screen: bool,
    pub project_opening: bool,
    pub workspace_ready: bool,
    pub workspace_busy: bool,
    pub folder_picker_busy: bool,
    pub security_confirmation: bool,
    pub live_wallet_review: bool,
    pub pending_workspace: Option<PathBuf>,
    pub next_workspace: Option<PathBuf>,
    pub wallet_busy: bool,
    pub wallet_generation: u64,
    pub wallet_source: Option<String>,
    live_wallet_keystore_generation: Option<u64>,
    pub pending_keystore_delete: Option<super::keystore::PendingDelete>,
    pub keystore_error: String,
    pub send_busy: bool,
    pub rpc_busy: bool,
    pub mutation_gate: super::mutation_gate::MutationGate,
    /// When the held-checkpoint warning was shown; a second close within a few
    /// seconds leaves without saving.
    pub close_without_save: Option<std::time::Instant>,
    pub activity: i32,
    /// The Debugger page shows one of two: 0 steps through a transaction, 1 runs a test.
    pub debugger_mode: i32,
    pub submenu: i32,
    pub sidebar_width: f32,
    pub sidebar_collapsed: bool,
    /// Width of the main window in logical pixels, before zoom.
    pub window_width: f32,
    pub sidebar_drag: Option<(f32, f32)>,
    pub log_filter: String,
    pub zoom: f32,
    pub zoom_index: i32,
    pub contracts: Vec<ContractItem>,
    pub build_state: BuildState,
    imported_contracts: HashSet<String>,
    ambiguous_artifacts: HashSet<String>,
    pub documents: Vec<Document>,
    pub active_document: i32,
    last_contracts_document: Option<String>,
    pub selected_contract: Option<String>,
    pub deployment_drafts: HashMap<String, DeploymentDraft>,
    pub selected_function: i32,
    pub deployments: Vec<Deployment>,
    /// Compiler storage layouts by contract name, for the named Storage view.
    pub storage_layouts: HashMap<String, Value>,
    pub runtimes: HashMap<String, RuntimeInfo>,
    /// The transaction/call step debugger session, if one is loaded.
    pub trace: Option<super::trace_debug::Session>,
    /// Outcome of the last Send/Simulate click: the job it started, or why
    /// it did not start. The control API reports these to the caller.
    pub last_call_job: Option<super::jobs::JobId>,
    pub last_call_rejection: Option<String>,
    pub trace_busy: bool,
    pub trace_status: String,
    /// Trace console transcript and command history (newest last).
    pub trace_console: String,
    pub trace_history: Vec<String>,
    pub trace_history_at: usize,
    pub trace_choices: super::complete::List,
    pub console_choices: super::complete::List,
    /// Lowercased addresses whose function list is folded in the sidebar.
    pub collapsed_instances: HashSet<String>,
    /// Lowercased addresses the user opened explicitly; others start folded
    /// once the workspace has more than a few deployments.
    pub expanded_instances: HashSet<String>,
    deployment_epochs: HashMap<(String, String), u64>,
    deployment_artifacts: HashMap<(String, String, u64), super::contract_state::ArtifactId>,
    deployment_default_epoch: u64,
    pub macros: Vec<MacroNote>,
    pub logs: Vec<String>,
    pub jobs: Vec<JobEntry>,
    pub job_tracker: JobTracker,
    pub workspace_epoch: u64,
    pub network_epoch: u64,
    pub view_revision: u64,
    pub selected_job: Option<JobId>,
    pub notice: String,
    pub status_left: String,
    pub compile_label: String,
    pub debugger_label: String,
    pub debugger_body: String,
    pub debugger_live: bool,
    pub debug: super::debug_session::DebugSession,
    pub debug_drafts: HashMap<String, String>,
    pub debug_launch_mode: i32,
    pub debug_foundry_target: String,
    /// Test files of the project, and the tests in the chosen one.
    pub debug_test_files: Vec<String>,
    pub debug_tests: Vec<String>,
    pub debug_foundry_match: String,
    pub debug_foundry_trusted: bool,
    /// Start was pressed after a failed run: start once that one is closed.
    pub debug_start_again: bool,
    /// Breakpoints set before a Foundry test starts, one per line.
    pub debug_foundry_breakpoints: String,
    pub debug_foundry_run_to_break: bool,
    pub debug_capture_id: String,
    /// Result of the last Save capture / Open capture.
    pub debug_capture_status: String,
    pub debug_build_info_id: String,
    pub debug_launch_summary: String,
    pub debug_prepared_launch: Option<super::debug_transport::PreparedLaunch>,
    pub(crate) debug_authority: super::debug_transport::DebuggerAuthority,
    pub console: super::console::ConsoleState,
    pub layout: super::layout::Layout,
    pub explorer_input: String,
    pub explorer_result: String,
    pub recent_blocks: Vec<ChainRow>,
    pub recent_transactions: Vec<ChainRow>,
    pub converter_output: String,
    pub converter_input: String,
    pub converter_tool: i32,
    pub converter_mode: i32,
    pub converter_error: String,
    pub block_number: u64,
    pub keystores: Vec<String>,
    pub selected_keystore: String,
    pub wallet_key: Option<String>,
    pub wallet_address: String,
    /// Last balance read from the project's node, and what it was read for.
    pub(super) wallet_balance: Option<(super::wallet_balance::Source, ethers::types::U256)>,
    pub address_input: String,
    pub deploy_output: String,
    pub deploy_busy: bool,
    pub call_output: String,
    pub storage_output: String,
    pub trace_output: String,
    pub last_tx: String,
    pub snapshot_id: String,
    /// Deployments that existed when `snapshot_id` was taken; they survive a revert.
    snapshot_deployments: HashSet<(String, String)>,
    /// Snapshots taken before each Send, Deploy and cheat, oldest first.
    pub timeline: Vec<TimelinePoint>,
    /// The network the node was started with, resolved from the active
    /// profile (empty URL: local chain).
    pub network: crate::config::NetworkSettings,
    /// Chain id of the forked network, read from its RPC at boot.
    pub fork_chain_id: Option<u64>,
    pub fork_optimism: bool,
    /// The identity pinned at boot: profile, source chain, fork block and
    /// what the node reports as its chain id.
    pub network_identity: Option<super::network::NetworkIdentity>,
    /// The exact checkpoint seen at boot; Unknown cannot authorize a publish.
    pub checkpoint_revision: super::network::CheckpointRevision,
    /// Boot could neither restore nor archive this checkpoint. Do not overwrite it on close or switch.
    pub profile_state_held: bool,
    /// Set once a switch has saved this session's state: the close that
    /// follows must not save again (a clean fork of this same profile would
    /// otherwise be written back).
    pub profile_state_saved: bool,
    pub menu_open: i32,
    pub deployment_menu: i32,
    pub dock_tab: i32,
    pub show_logs: bool,
    pub rpc: String,
    pub owned_node: Option<std::sync::Arc<super::owned_node::OwnedNode>>,
    pub(crate) csrf: String,
    pub(crate) client: reqwest::Client,
    pub(crate) session_id: Option<String>,
    pub(crate) generation: u64,
    pub(crate) revision: u64,
    pub(crate) workspace: PathBuf,
    pub(crate) keystore_root: Option<PathBuf>,
}

impl DesktopState {
    pub fn welcome() -> Self {
        let mut state = Self::new(PathBuf::new(), 1.0);
        state.startup_screen = true;
        state.workspace_ready = false;
        state.status_left = "Open a project folder to begin.".into();
        state.compile_label.clear();
        state.debugger_label = "Debugger not started".into();
        state.logs.clear();
        state
    }

    pub fn opening(workspace: PathBuf) -> Self {
        let mut state = Self::welcome();
        state.workspace = workspace;
        state.startup_screen = false;
        state.project_opening = true;
        state.status_left = "Opening project…".into();
        state
    }

    /// True when the folder can open right away. An open project asks first.
    /// `request_exit` does the opening, so nothing may mark the state busy here.
    pub fn accept_project_folder(&mut self, path: PathBuf) -> bool {
        if !self.can_change_workspace() {
            return false;
        }
        if self.workspace_ready {
            if path != self.workspace {
                self.pending_workspace = Some(path);
            }
            false
        } else {
            true
        }
    }

    pub fn new(workspace: PathBuf, zoom: f32) -> Self {
        Self::new_with_debug_authority(workspace, zoom, Default::default())
    }

    pub(crate) fn new_with_debug_authority(
        workspace: PathBuf,
        zoom: f32,
        debug_authority: super::debug_transport::DebuggerAuthority,
    ) -> Self {
        Self {
            active: true,
            startup_screen: false,
            project_opening: false,
            workspace_ready: true,
            workspace_busy: false,
            folder_picker_busy: false,
            security_confirmation: false,
            live_wallet_review: false,
            pending_workspace: None,
            next_workspace: None,
            wallet_busy: false,
            wallet_generation: 0,
            wallet_source: None,
            live_wallet_keystore_generation: None,
            pending_keystore_delete: None,
            keystore_error: String::new(),
            send_busy: false,
            rpc_busy: false,
            mutation_gate: super::mutation_gate::MutationGate::default(),
            close_without_save: None,
            activity: 0,
            debugger_mode: 0,
            submenu: 0,
            sidebar_width: 250.0,
            sidebar_collapsed: false,
            window_width: 1360.0,
            sidebar_drag: None,
            log_filter: String::new(),
            zoom,
            zoom_index: zoom_index_for(zoom),
            contracts: Vec::new(),
            build_state: BuildState::NotBuilt,
            imported_contracts: HashSet::new(),
            ambiguous_artifacts: HashSet::new(),
            documents: Vec::new(),
            active_document: -1,
            last_contracts_document: None,
            selected_contract: None,
            deployment_drafts: HashMap::new(),
            selected_function: -1,
            deployments: Vec::new(),
            storage_layouts: HashMap::new(),
            runtimes: HashMap::new(),
            trace: None,
            last_call_job: None,
            last_call_rejection: None,
            trace_busy: false,
            trace_status: String::new(),
            trace_console: String::new(),
            trace_history: Vec::new(),
            trace_history_at: 0,
            trace_choices: Default::default(),
            console_choices: Default::default(),
            collapsed_instances: HashSet::new(),
            expanded_instances: HashSet::new(),
            deployment_epochs: HashMap::new(),
            deployment_artifacts: HashMap::new(),
            deployment_default_epoch: 1,
            macros: Vec::new(),
            logs: vec!["Desktop session ready. Activity changes keep this workspace.".into()],
            jobs: Vec::new(),
            job_tracker: JobTracker::default(),
            workspace_epoch: NEXT_WORKSPACE_EPOCH.fetch_add(1, Ordering::Relaxed),
            network_epoch: 1,
            view_revision: 0,
            selected_job: None,
            notice: String::new(),
            status_left: "Ready".into(),
            compile_label: "Compile".into(),
            debugger_label: "Debugger idle".into(),
            debugger_body: "No debugger session. Choose Synthetic, Trusted Foundry, or Offline Capture, then review the launch source before Start.".into(),
            debugger_live: false,
            debug: super::debug_session::DebugSession::default(),
            debug_drafts: HashMap::new(),
            debug_launch_mode: 1,
            debug_foundry_target: String::new(),
            debug_test_files: Vec::new(),
            debug_tests: Vec::new(),
            debug_foundry_match: String::new(),
            debug_foundry_trusted: false,
            debug_start_again: false,
            debug_foundry_breakpoints: String::new(),
            debug_foundry_run_to_break: false,
            debug_capture_id: String::new(),
            debug_capture_status: String::new(),
            debug_build_info_id: String::new(),
            debug_launch_summary: String::new(),
            debug_prepared_launch: None,
            debug_authority,
            console: super::console::ConsoleState::default(),
            layout: super::layout::Layout::preset(super::layout::Preset::Contracts),
            explorer_input: String::new(),
            explorer_result: "No lookup yet. Search an address, transaction hash, or block, or open one from the lists.".into(),
            recent_blocks: Vec::new(),
            recent_transactions: Vec::new(),
            converter_output: "Enter a value. Choose a tool in the sidebar.".into(),
            converter_input: String::new(),
            converter_tool: 0,
            converter_mode: 0,
            converter_error: String::new(),
            block_number: 0,
            keystores: Vec::new(),
            selected_keystore: String::new(),
            wallet_key: None,
            wallet_address: String::new(),
            wallet_balance: None,
            address_input: String::new(),
            deploy_output: String::new(),
            deploy_busy: false,
            call_output: String::new(),
            storage_output: String::new(),
            trace_output: "No trace yet. Deploy or send a call, then open Trace.".into(),
            last_tx: String::new(),
            snapshot_id: String::new(),
            snapshot_deployments: HashSet::new(),
            timeline: Vec::new(),
            network: Default::default(),
            fork_chain_id: None,
            fork_optimism: false,
            network_identity: None,
            checkpoint_revision: super::network::CheckpointRevision::Unknown,
            profile_state_held: false,
            profile_state_saved: false,
            menu_open: -1,
            deployment_menu: -1,
            dock_tab: 0,
            show_logs: true,
            rpc: "http://127.0.0.1:8545".into(),
            owned_node: None,
            csrf: String::new(),
            client: reqwest::Client::builder()
                .cookie_store(true)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("debugger client"),
            session_id: None,
            generation: 0,
            revision: 0,
            workspace,
            keystore_root: super::keystore::default_root().ok(),
        }
    }

    pub fn heading(&self) -> String {
        match self.activity {
            0 => match &self.selected_contract {
                Some(name) => name.clone(),
                None => "Contracts".into(),
            },
            1 => "Explorer".into(),
            2 => format!(
                "Converter · {}",
                super::converter::title(self.converter_tool)
            ),
            3 => match self.current_doc_kind() {
                7 => "Trusted Foundry Build".into(),
                _ => "Macros".into(),
            },
            _ => "Debugger".into(),
        }
    }

    pub fn artifact_block_reason(&self, name: Option<&str>) -> Option<&'static str> {
        if name.is_some_and(|name| self.ambiguous_artifacts.contains(name)) {
            return Some("This artifact name is ambiguous. Its import and workspace provenance cannot be distinguished safely.");
        }
        match self.build_state {
            BuildState::Ready => None,
            BuildState::NotBuilt => Some("Compile the workspace before using artifacts; verified imports are temporarily blocked too."),
            BuildState::Compiling => Some("The workspace is compiling; artifacts and verified imports are temporarily blocked."),
            BuildState::Failed => Some("The last workspace compile failed. Fix the errors and compile again; verified imports are temporarily blocked too."),
        }
    }

    pub fn document_artifact(&self, doc: &Document) -> Option<&ContractItem> {
        let name = doc.contract_name()?;
        let id = doc.artifact_id.as_ref()?;
        let contract = unique_contract(&self.contracts, name)?;
        (contract.artifact_id.as_ref() == Some(id)).then_some(contract)
    }

    pub fn accept_compile_report(&mut self, report: CompileReport) {
        self.build_state = BuildState::Ready;
        self.ambiguous_artifacts.extend(report.ambiguous_names);
        let mut contracts = report.contracts;
        let mut layouts = report.layouts;
        let mut runtimes = report.runtimes;
        for imported in self.contracts.iter().filter(|item| self.imported_contracts.contains(&item.name)) {
            if contracts.iter().any(|contract| contract.name == imported.name) {
                self.ambiguous_artifacts.insert(imported.name.clone());
                layouts.remove(&imported.name);
                runtimes.remove(&imported.name);
            } else if let Some(layout) = self.storage_layouts.get(&imported.name) {
                layouts.insert(imported.name.clone(), layout.clone());
            }
            contracts.push(imported.clone());
        }
        self.storage_layouts = layouts;
        self.runtimes = runtimes;
        self.replace_compiled_contracts(contracts);
    }

    pub fn replace_compiled_contracts(&mut self, mut contracts: Vec<ContractItem>) {
        for name in &self.imported_contracts {
            self.ambiguous_artifacts.insert(name.clone());
        }
        self.imported_contracts.retain(|name| contracts.iter().any(|item| &item.name == name));
        // Verified imports stay listed across recompiles, read from their
        // cache — only the ones for the chain this node forks, if known.
        let mut names: HashSet<String> = contracts.iter().map(|item| item.name.clone()).collect();
        for imported in super::contract_import::reload(&self.workspace, self.fork_chain_id) {
            if names.contains(&imported.contract.name)
                || self.documents.iter().any(|doc| doc.contract_name() == Some(imported.contract.name.as_str()))
            {
                self.ambiguous_artifacts.insert(imported.contract.name.clone());
                continue;
            }
            let name = imported.contract.name.clone();
            if let Some(layout) = imported.layout {
                self.storage_layouts.insert(name.clone(), layout);
            }
            names.insert(name.clone());
            self.imported_contracts.insert(name.clone());
            let mut item = imported.contract;
            item.name = name;
            contracts.push(item);
        }
        let mut cleared = 0;
        for doc in self.documents.iter_mut().filter(|doc| doc.kind == 0) {
            let old_index = doc.contract_view.selected_function;
            if old_index == -1 {
                continue;
            }
            let replacement = doc.contract_name().and_then(|name| {
                let old = unique_contract(&self.contracts, name)?;
                let selected = old.functions.get(old_index as usize)?;
                let new = unique_contract(&contracts, name)?;
                matching_function_index(selected, &new.functions)
            });
            let new_index = replacement.map(|index| index as i32).unwrap_or(-1);
            if new_index == -1 {
                cleared += 1;
            }
            if new_index != old_index {
                doc.contract_view.selected_function = new_index;
                doc.contract_view.revision = doc.contract_view.revision.wrapping_add(1);
            }
        }
        self.contracts = contracts;
        self.view_revision = self.view_revision.wrapping_add(1);
        if self.current_contract_view().is_some() {
            self.restore_contract_view();
        } else {
            self.selected_function = -1;
        }
        if cleared > 0 {
            self.notice = format!("Cleared {cleared} function selection(s) that are unavailable or ambiguous in the new ABI.");
        }
        if !self.ambiguous_artifacts.is_empty() {
            if !self.notice.is_empty() { self.notice.push('\n'); }
            self.notice.push_str("Some artifact names have ambiguous provenance; affected imports and contracts are blocked.");
        }
    }

    pub fn visible_contracts(&self) -> Vec<ContractItem> {
        self.contracts
            .iter()
            .filter(|item| item.kind == "src")
            .cloned()
            .collect()
    }

    pub fn current_doc_kind(&self) -> i32 {
        self.documents
            .get(self.active_document as usize)
            .map(|doc| doc.kind)
            .unwrap_or(0)
    }

    pub fn open_activity(&mut self, activity: i32) {
        let activity = activity.clamp(0, 4);
        match activity {
            1 => self.open_tool_document(4, "Explorer"),
            2 => self.open_tool_document(5, "Converter"),
            3 => self.open_tool_document(6, "Macros"),
            0 if self
                .documents
                .get(self.active_document as usize)
                .is_none_or(|doc| doc.kind == 2 || (4..=8).contains(&doc.kind)) =>
            {
                let index = self
                    .last_contracts_document
                    .as_deref()
                    .and_then(|id| {
                        self.documents
                            .iter()
                            .position(|doc| doc.id == id && matches!(doc.kind, 0 | 1 | 3))
                    })
                    .or_else(|| {
                        self.documents
                            .iter()
                            .rposition(|doc| matches!(doc.kind, 0 | 1 | 3))
                    });
                if let Some(index) = index {
                    self.select_document(index as i32);
                } else {
                    self.active_document = -1;
                    self.activity = 0;
                    self.selected_function = -1;
                    self.view_revision = self.view_revision.wrapping_add(1);
                }
            }
            _ => self.activity = activity,
        }
        self.menu_open = -1;
        self.status_left = format!("Opened {}", self.heading());
        self.push_log(format!("Opened {}", self.heading()));
    }

    /// Opens the Debugger page on one of its two debuggers.
    pub fn open_debugger(&mut self, mode: i32) {
        self.debugger_mode = mode.clamp(0, 1);
        if self.debugger_mode == 1 {
            self.debug_test_files = super::foundry_tests::files(&self.workspace);
            self.debug_tests = super::foundry_tests::names(&self.workspace, &self.debug_foundry_target);
        }
        self.open_activity(4);
    }

    /// Whether the test debugger is on screen, rather than another page or debugger.
    pub fn test_debugger(&self) -> bool {
        self.activity == 4 && self.debugger_mode == 1
    }

    pub fn open_toolchain(&mut self) {
        self.open_tool_document(8, "Compiler and libraries");
        self.status_left = "Opened Compiler and libraries".into();
    }

    pub fn open_foundry_build(&mut self) {
        self.open_tool_document(7, "Trusted Foundry Build");
        self.status_left = "Opened Trusted Foundry Build".into();
    }

    fn open_tool_document(&mut self, kind: i32, title: &str) {
        if let Some(doc) = self.documents.get(self.active_document as usize) {
            if (0..=3).contains(&doc.kind) {
                self.last_contracts_document = Some(doc.id.clone());
            }
        }
        let index = match self.documents.iter().position(|doc| doc.kind == kind) {
            Some(index) => index,
            None => {
                self.documents
                    .push(Document::new(title.into(), String::new(), kind));
                self.documents.len() - 1
            }
        };
        self.select_document(index as i32);
    }

    pub fn set_converter_tool(&mut self, index: i32) {
        self.converter_tool = index.clamp(0, 3);
        self.open_tool_document(5, "Converter");
        self.status_left = format!("Opened {}", self.heading());
        self.converter_mode = 0;
        self.recalculate_converter();
    }

    pub fn select_contract(&mut self, visible_index: i32) {
        let Some(item) = self
            .visible_contracts()
            .get(visible_index as usize)
            .cloned()
        else {
            return;
        };
        if unique_contract(&self.contracts, &item.name).is_none() {
            self.notice = format!("Contract {} is ambiguous in the compile output.", item.name);
            return;
        }
        if let Some(index) = self.documents.iter().position(|doc| {
            doc.kind == 0
                && doc.contract_name() == Some(item.name.as_str())
                && doc.artifact_id == item.artifact_id
                && doc.artifact_id.is_some()
                && doc.contract_view.target.is_none()
        }) {
            self.select_document(index as i32);
            return;
        }
        self.open_contract_doc(item.name, item.functions);
    }

    fn deployment_epoch(&self, deployment: &Deployment) -> u64 {
        self.deployment_epochs
            .get(&deployment_key(deployment))
            .copied()
            .unwrap_or(self.deployment_default_epoch)
    }

    pub fn deployment_id(&self, index: usize) -> Option<String> {
        let deployment = self.deployments.get(index)?;
        Some(self.deployment_id_for(deployment))
    }

    pub fn select_deployment(&mut self, index: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(id) = self.deployment_id(index) else {
            return;
        };
        self.select_deployment_by_id(&id);
    }

    pub fn select_deployment_by_id(&mut self, id: &str) -> bool {
        let matches: Vec<_> = (0..self.deployments.len())
            .filter(|&index| self.deployment_id(index).as_deref() == Some(id))
            .collect();
        let [index] = matches.as_slice() else {
            self.notice = "Deployment is missing or ambiguous. Refresh the deployment list.".into();
            return false;
        };
        let deployment = self.deployments[*index].clone();
        let epoch = self.deployment_epoch(&deployment);
        if epoch != self.network_epoch {
            self.notice =
                "This deployment belongs to an earlier network context; it was not rebound.".into();
            return false;
        }
        if self
            .contracts
            .iter()
            .filter(|item| item.name == deployment.name)
            .count()
            > 1
        {
            self.notice = format!(
                "Deployment {} has an ambiguous contract ABI.",
                deployment.name
            );
            return false;
        }
        if let Some(index) = self.documents.iter().position(|doc| {
            doc.kind == 0
                && doc.contract_view.target.as_ref().is_some_and(|target| {
                    target.deployment_id.as_deref() == Some(id) && target.network_epoch == epoch
                })
        }) {
            self.select_document(index as i32);
            return true;
        }
        let key = deployment_key(&deployment);
        let artifact_id = self.deployment_artifacts.get(&(key.0, key.1, epoch)).cloned();
        let title = self.next_contract_title(&deployment.name);
        let mut doc = Document::new(title, String::new(), 0);
        doc.contract_name = Some(deployment.name.clone());
        doc.artifact_id = artifact_id.clone();
        doc.contract_view.target = Some(super::contract_state::Target {
            artifact_id,
            contract: deployment.name,
            address: deployment.address,
            deployment_id: Some(id.to_string()),
            network_epoch: epoch,
        });
        self.documents.push(doc);
        self.select_document(self.documents.len() as i32 - 1);
        true
    }

    fn next_contract_title(&self, name: &str) -> String {
        if !self
            .documents
            .iter()
            .any(|doc| doc.kind == 0 && doc.title == name)
        {
            return name.to_string();
        }
        for suffix in 2.. {
            let title = format!("{name} {suffix}");
            if !self
                .documents
                .iter()
                .any(|doc| doc.kind == 0 && doc.title == title)
            {
                return title;
            }
        }
        unreachable!()
    }

    pub fn current_contract_view(&self) -> Option<&super::contract_state::ContractView> {
        self.documents
            .get(self.active_document as usize)
            .filter(|doc| doc.kind == 0)
            .map(|doc| &doc.contract_view)
    }
    pub fn current_contract_view_mut(
        &mut self,
    ) -> Option<&mut super::contract_state::ContractView> {
        self.documents
            .get_mut(self.active_document as usize)
            .filter(|doc| doc.kind == 0)
            .map(|doc| &mut doc.contract_view)
    }
    pub fn current_document_id(&self) -> Option<String> {
        self.documents
            .get(self.active_document as usize)
            .map(|doc| doc.id.clone())
    }
    pub fn restore_contract_view(&mut self) {
        if let Some(view) = self.current_contract_view().cloned() {
            self.address_input = view
                .target
                .as_ref()
                .map(|target| target.address.clone())
                .unwrap_or_default();
            self.selected_function = view.selected_function;
            self.call_output = view
                .result
                .as_ref()
                .map(|result| result.simple.clone())
                .unwrap_or_default();
            self.storage_output = view.storage;
        }
    }

    /// Adds a verified import to the Contracts list and opens a tab bound to
    /// its address, so it can be called at once.
    pub fn open_import(&mut self, imported: super::contract_import::Imported) {
        let name = imported.contract.name.clone();
        let saved = super::contract_import::saved(&self.workspace).and_then(|mut imports| {
            imports.retain(|item| !(item.chain == imported.import.chain && item.address == imported.import.address));
            imports.push(imported.import.clone());
            super::contract_import::save(&self.workspace, &imports)
        });
        if let Err(error) = saved {
            self.notice = format!("Imported, but the import list was not saved: {error}");
        }
        let collision = self.contracts.iter().any(|item| item.name == name)
            || self.documents.iter().any(|doc| doc.contract_name() == Some(name.as_str()));
        if collision {
            self.ambiguous_artifacts.insert(name.clone());
            if !self.notice.is_empty() { self.notice.push('\n'); }
            self.notice.push_str(&format!("Import {name} shares an artifact name. Both artifacts are retained but blocked until their provenance can be distinguished."));
        } else if let Some(layout) = imported.layout {
            self.storage_layouts.insert(name.clone(), layout);
        }
        self.imported_contracts.insert(name.clone());
        let artifact_id = imported.contract.artifact_id.clone();
        self.contracts.push(imported.contract);
        let title = self.next_contract_title(&name);
        let mut doc = Document::new(title, String::new(), 0);
        doc.contract_name = Some(name.clone());
        doc.artifact_id = artifact_id.clone();
        doc.contract_view.target = Some(super::contract_state::Target {
            artifact_id,
            contract: name.clone(),
            address: imported.import.address.clone(),
            deployment_id: None,
            network_epoch: self.network_epoch,
        });
        doc.contract_view.abi_origin = imported.origin;
        doc.contract_view.proxy_note = if imported.import.note.is_empty() { "Not a recognised proxy.".into() } else { imported.import.note };
        self.documents.push(doc);
        self.select_document(self.documents.len() as i32 - 1);
        self.view_revision = self.view_revision.wrapping_add(1);
        self.status_left = format!("Imported {name}");
    }

    fn open_contract_doc(&mut self, name: String, functions: Vec<FunctionInfo>) {
        let body = if functions.is_empty() {
            format!("{name}\n\nNo ABI functions in this compile output.")
        } else {
            format!(
                "{name}\n\nFunctions:\n{}",
                functions
                    .iter()
                    .map(|f| f.name.clone())
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let title = self.next_contract_title(&name);
        let mut doc = Document::new(title, body, 0);
        doc.artifact_id = unique_contract(&self.contracts, &name).and_then(|item| item.artifact_id.clone());
        doc.contract_name = Some(name.clone());
        self.documents.push(doc);
        self.select_document(self.documents.len() as i32 - 1);
        self.status_left = format!("Selected {name}");
    }

    /// Shows the constructor form of the active (or selected) contract at the
    /// top of an unbound contract tab, opening one when every tab of that
    /// contract is already bound to an address.
    pub fn open_inline_deploy(&mut self) -> bool {
        if self.transition_pending() || !self.workspace_ready || self.deploy_busy {
            return false;
        }
        let name = self
            .documents
            .get(self.active_document as usize)
            .filter(|doc| doc.kind <= 1)
            .and_then(|doc| doc.contract_name().map(str::to_string))
            .or_else(|| self.selected_contract.clone());
        let Some(name) = name else {
            self.notice = "Select a contract before deploying.".into();
            return false;
        };
        let Some(item) = unique_contract(&self.contracts, &name).cloned() else {
            self.notice = format!("Contract {name} is missing or ambiguous in the compile output.");
            return false;
        };
        let unbound = self.documents.iter().position(|doc| {
            doc.kind == 0 && doc.contract_name() == Some(name.as_str()) && doc.artifact_id.is_some()
                && doc.artifact_id == item.artifact_id && doc.contract_view.target.is_none()
        });
        match unbound {
            Some(index) => self.select_document(index as i32),
            None => self.open_contract_doc(item.name, item.functions),
        }
        if let Some(view) = self.current_contract_view_mut() {
            view.section = 0;
            view.interact_view = 0;
            view.revision = view.revision.wrapping_add(1);
        }
        self.view_revision = self.view_revision.wrapping_add(1);
        self.status_left = format!("Deploy {name}: fill in the constructor, then Deploy");
        true
    }

    pub fn start_sidebar_drag(&mut self, pointer_x: f32) {
        if pointer_x.is_finite() {
            self.sidebar_drag = Some((pointer_x, self.sidebar_width));
            self.sidebar_collapsed = false;
        }
    }

    pub fn drag_sidebar(&mut self, pointer_x: f32) {
        if let Some((start_x, width)) = self.sidebar_drag {
            self.set_sidebar_width(width + (pointer_x - start_x) / self.zoom);
        }
    }

    pub fn set_sidebar_width(&mut self, width: f32) {
        if !width.is_finite() {
            return;
        }
        self.sidebar_width = width.clamp(180.0, 460.0);
    }

    #[cfg(test)]
    pub fn open_trace_doc(&mut self) {
        if let Some(existing) = self.documents.iter().position(|doc| doc.kind == 3) {
            self.active_document = existing as i32;
        } else {
            self.documents
                .push(Document::new("Trace".into(), String::new(), 3));
            self.active_document = self.documents.len() as i32 - 1;
        }
        self.activity = 0;
        self.status_left = "Trace".into();
    }

    pub fn open_wallet_doc(&mut self) {
        if let Some(existing) = self.documents.iter().position(|doc| doc.kind == 2) {
            self.active_document = existing as i32;
        } else {
            self.documents
                .push(Document::new("Wallet".into(), String::new(), 2));
            self.active_document = self.documents.len() as i32 - 1;
        }
        self.activity = 0;
        self.status_left = "Wallet".into();
    }

    pub fn select_document(&mut self, index: i32) {
        if let Some(doc) = self.documents.get(index as usize) {
            self.view_revision = self.view_revision.wrapping_add(1);
            self.activity = match doc.kind {
                4 => 1,
                5 => 2,
                6 => 3,
                _ => 0,
            };
            self.active_document = index;
            if matches!(doc.kind, 0 | 1 | 3) {
                self.last_contracts_document = Some(doc.id.clone());
            }
            if matches!(doc.kind, 0 | 1) {
                self.selected_contract = doc.contract_name().map(str::to_string);
            }
            self.selected_function = -1;
            self.restore_contract_view();
        }
    }

    /// Too narrow for the sidebar, a request and a result side by side.
    pub fn narrow(&self) -> bool {
        self.window_width / self.zoom.max(0.1) < 1100.0
    }

    pub fn close_document(&mut self, index: i32) {
        if (index as usize) >= self.documents.len() {
            return;
        }
        let activity = self.activity;
        let removed = self.documents.remove(index as usize);
        if self.last_contracts_document.as_deref() == Some(removed.id.as_str()) {
            self.last_contracts_document = None;
        }
        if self.documents.is_empty() {
            self.active_document = -1;
            self.selected_contract = None;
            self.selected_function = -1;
        } else if index == self.active_document {
            self.select_document(index.min(self.documents.len() as i32 - 1));
        } else if index < self.active_document {
            self.active_document -= 1;
        }
        if self.documents.is_empty() {
            self.view_revision = self.view_revision.wrapping_add(1);
        } else if activity == 0 && self.activity != 0 {
            // Closing a contract must not switch to another page.
            self.open_activity(0);
        }
    }

    pub fn selected_contract_functions(&self) -> Vec<FunctionInfo> {
        self.documents.get(self.active_document as usize)
            .and_then(|doc| self.document_artifact(doc))
            .map(|item| item.functions.clone())
            .unwrap_or_default()
    }

    pub fn select_function(&mut self, index: i32) {
        if let Some(owner) = self.current_document_id() {
            self.select_document_function(&owner, index);
        }
    }

    pub fn select_document_function(&mut self, owner_id: &str, index: i32) -> bool {
        if self.transition_pending() || !self.workspace_ready || self.send_busy {
            return false;
        }
        let Some(doc_index) = self
            .documents
            .iter()
            .position(|doc| doc.kind == 0 && doc.id == owner_id)
        else {
            return false;
        };
        let functions = self.document_artifact(&self.documents[doc_index])
            .map(|item| item.functions.clone())
            .unwrap_or_default();
        let selected = if index >= 0 && (index as usize) < functions.len() {
            index
        } else {
            -1
        };
        let payable = functions
            .get(selected as usize)
            .is_some_and(|function| function.mutability == "payable");
        let view = &mut self.documents[doc_index].contract_view;
        if view.selected_function != selected {
            // Drafts belong to one function: arguments or a value left from the
            // previous function would make the next call fail. A draft typed
            // before any function was chosen is kept.
            view.forget_revert();
            if view.selected_function >= 0 {
                view.arguments.clear();
                // The status line described the previous function's call.
                view.call_status.clear();
            }
            if !payable {
                view.value = "0".into();
                view.value_amount.clear();
                view.value_error.clear();
            }
            view.selected_function = selected;
            view.revision = view.revision.wrapping_add(1);
            self.view_revision = self.view_revision.wrapping_add(1);
        }
        if self.active_document == doc_index as i32 {
            self.restore_contract_view();
        }
        selected >= 0
    }

    pub fn selected_function_detail(&self) -> (String, Vec<(String, String)>) {
        let functions = self.selected_contract_functions();
        match functions.get(self.selected_function as usize) {
            Some(item) => (item.name.clone(), item.params.clone()),
            None => (String::new(), Vec::new()),
        }
    }

    pub fn document_body(&self) -> String {
        if self.current_doc_kind() == 3 {
            return self.trace_output.clone();
        }
        if self.activity == 4 {
            return self.debugger_body.clone();
        }
        if self.activity == 3 {
            return self.macros.get(self.submenu as usize).map(|item| item.body.clone()).unwrap_or_else(|| {
                "Macros stay in this session when you switch activities. A new macro is a note until its steps are connected to the workspace client.".into()
            });
        }
        self.documents
            .get(self.active_document as usize)
            .map(|doc| doc.body.clone())
            .unwrap_or_else(|| {
                "Select a contract from the sidebar. Open tabs stay when activities change.".into()
            })
    }

    #[cfg(test)]
    pub fn new_macro(&mut self) {
        let name = format!("Macro {}", self.macros.len() + 1);
        self.macros.push(MacroNote {
            name: name.clone(),
            body: "No steps yet. This record is local to the desktop session and is not executed."
                .into(),
        });
        self.submenu = self.macros.len() as i32 - 1;
        self.open_tool_document(6, "Macros");
        self.push_log(format!("Created {name}"));
    }

    pub fn convert(&mut self, raw: &str) {
        self.converter_input = raw.to_string();
        self.recalculate_converter();
    }

    pub fn set_converter_mode(&mut self, mode: i32) {
        let count = match self.converter_tool {
            0 => 4,
            1 => 3,
            2 => 2,
            _ => 1,
        };
        if !(0..count).contains(&mode) {
            return;
        }
        self.converter_mode = mode;
        self.recalculate_converter();
    }

    fn recalculate_converter(&mut self) {
        match super::converter::convert(
            self.converter_tool,
            self.converter_mode,
            &self.converter_input,
        ) {
            Ok(output) => {
                self.converter_output = output;
                self.converter_error.clear();
            }
            Err(error) => {
                self.converter_output.clear();
                self.converter_error = error;
            }
        }
    }

    pub fn push_log(&mut self, line: String) {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            % 86400;
        self.logs.push(format!(
            "[{:02}:{:02}:{:02} UTC] {line}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        ));
        if self.logs.len() > 200 {
            self.logs.drain(0..self.logs.len() - 200);
        }
    }

    pub fn begin_request(
        &mut self,
        operation: Operation,
        name: &str,
        view_sensitive: bool,
    ) -> RequestToken {
        let id = self.job_tracker.begin(operation);
        self.jobs.push(JobEntry {
            id,
            name: name.into(),
            status: "running".into(),
            output: String::new(),
            context: self
                .selected_contract
                .clone()
                .unwrap_or_else(|| self.heading()),
            transaction_hash: None,
            document: None,
        });
        jobs::prune(&mut self.jobs);
        self.dock_tab = 1;
        RequestToken {
            id,
            operation,
            workspace_epoch: self.workspace_epoch,
            network_epoch: self.network_epoch,
            rpc: self.rpc.clone(),
            view_revision: view_sensitive.then_some(self.view_revision),
        }
    }

    pub fn accepts_request(&self, token: &RequestToken) -> bool {
        self.active
            && !self.workspace_busy
            && token.workspace_epoch == self.workspace_epoch
            && token.network_epoch == self.network_epoch
            && token.rpc == self.rpc
            && token
                .view_revision
                .map(|revision| revision == self.view_revision)
                .unwrap_or(true)
            && self.job_tracker.is_latest(token)
    }

    pub fn finish_request(
        &mut self,
        token: &RequestToken,
        result: &Result<String, String>,
        transaction_hash: Option<String>,
    ) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == token.id) {
            job.status = if result.is_ok() { "ok" } else { "failed" }.into();
            job.output = jobs::bounded_output(match result {
                Ok(output) | Err(output) => output,
            });
            job.transaction_hash = transaction_hash;
        }
        jobs::prune(&mut self.jobs);
    }

    pub fn operation_status(&self, operation: Operation) -> String {
        self.jobs
            .iter()
            .rev()
            .find(|job| {
                job.status == "running"
                    && match operation {
                        Operation::Compile => job.name == "compile workspace",
                        Operation::Deploy => job.name == "deploy contract",
                        Operation::Call => job.name == "send call" || job.name == "simulate call",
                        Operation::Storage => job.name == "read storage",
                        Operation::Explorer => job.name == "explorer lookup",
                        Operation::Chain => job.name == "refresh chain",
                    }
            })
            .map(|job| format!("{}…", job.name))
            .unwrap_or_default()
    }

    pub fn selected_job_output(&self) -> String {
        self.selected_job
            .and_then(|id| self.jobs.iter().find(|job| job.id == id))
            .map(|job| {
                format!(
                    "{}\n{}\n{}\n\n{}",
                    job.name, job.context, job.status, job.output
                )
            })
            .unwrap_or_else(|| "Select a job to inspect its result.".into())
    }

    pub fn transition_pending(&self) -> bool {
        !self.active
            || self.workspace_busy
            || self.project_opening
            || self.folder_picker_busy
            || self.security_confirmation
            || self.live_wallet_review
            || self.pending_workspace.is_some()
            || self.pending_keystore_delete.is_some()
    }

    /// Mark only the accepted result of a local encrypted-keystore unlock.
    pub(super) fn note_live_wallet_keystore_unlock(&mut self) {
        self.live_wallet_keystore_generation = Some(self.wallet_generation);
    }

    pub(super) fn live_wallet_signer_address(&self) -> Option<&str> {
        if !self.active || !self.workspace_ready || self.wallet_busy
            || self.live_wallet_keystore_generation != Some(self.wallet_generation)
            || self.saved_signer().is_some()
        {
            return None;
        }
        self.wallet_source.as_deref().filter(|source| !source.is_empty())?;
        self.wallet_key.as_ref()?;
        self.wallet_address.parse::<ethers::types::Address>().ok()?;
        Some(&self.wallet_address)
    }

    pub(super) fn live_wallet_signer(&self) -> Option<ethers::signers::LocalWallet> {
        use ethers::signers::Signer;

        let address = self.live_wallet_signer_address()?.parse::<ethers::types::Address>().ok()?;
        let signer: ethers::signers::LocalWallet = self.wallet_key.as_deref()?.parse().ok()?;
        (signer.address() == address).then_some(signer)
    }

    pub fn can_start_wallet_operation(&self) -> bool {
        self.workspace_ready
            && !self.transition_pending()
            && !self.wallet_busy
            && !self.deploy_busy
            && !self.send_busy
    }

    pub fn can_change_workspace(&self) -> bool {
        self.active
            && !self.workspace_busy
            && !self.project_opening
            && !self.folder_picker_busy
            && !self.security_confirmation
            && !self.live_wallet_review
            && !self.wallet_busy
            && !self.deploy_busy
            && !self.send_busy
            && !self.rpc_busy
            && self.pending_keystore_delete.is_none()
    }

    pub fn begin_wallet_operation(&mut self) -> Option<u64> {
        if !self.can_start_wallet_operation() {
            return None;
        }
        self.wallet_generation = self.wallet_generation.wrapping_add(1);
        self.wallet_busy = true;
        Some(self.wallet_generation)
    }

    pub fn accepts_wallet_result(&self, generation: u64) -> bool {
        self.active
            && !self.workspace_busy
            && self.wallet_busy
            && self.wallet_generation == generation
    }

    pub fn finish_keystore_delete(&mut self, name: &str) {
        self.wallet_generation = self.wallet_generation.wrapping_add(1);
        self.wallet_busy = false;
        self.pending_keystore_delete = None;
        if self.wallet_source.as_deref() == Some(name) {
            self.wallet_key = None;
            self.wallet_address.clear();
            self.wallet_source = None;
        }
        self.refresh_keystores();
        self.status_left = format!("Deleted keystore {name}");
        self.notice.clear();
    }

    pub fn refresh_keystores(&mut self) {
        match self
            .keystore_root
            .clone()
            .ok_or_else(|| "Could not resolve the keystore folder.".to_string())
            .and_then(|root| super::keystore::KeystoreStore::new(root).list())
        {
            Ok(names) => {
                self.keystores = names;
                self.keystore_error.clear();
            }
            Err(error) => {
                self.keystores.clear();
                self.keystore_error = error;
            }
        }
        if !self
            .keystores
            .iter()
            .any(|name| name == &self.selected_keystore)
        {
            self.selected_keystore = self.keystores.first().cloned().unwrap_or_default();
        }
        self.push_log(format!("Loaded {} keystore(s)", self.keystores.len()));
    }

    pub fn select_keystore(&mut self, index: i32) {
        if let Some(name) = self.keystores.get(index as usize) {
            self.selected_keystore = name.clone();
        }
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }

    pub fn set_zoom_level(&mut self, index: i32) -> bool {
        let Some(&zoom) = ZOOM_LEVELS.get(index as usize) else {
            return false;
        };
        self.zoom = zoom;
        self.zoom_index = index;
        true
    }
}

#[cfg(test)]
#[path = "session_contract_tests.rs"]
mod session_contract_tests;

#[cfg(test)]
mod tests;
