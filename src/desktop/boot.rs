//! Starts and stops what a project needs: Anvil, the gateway and its saved state.
use super::*;

pub(super) struct Services {
    anvil: AnvilNode,
    manager: Arc<Manager>,
    gateway_shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    gateway: tokio::task::JoinHandle<()>,
}

impl Drop for Services {
    fn drop(&mut self) {
        self.gateway.abort();
    }
}

impl Services {
    pub(super) async fn shutdown(mut self) -> anyhow::Result<()> {
        // Release port 8545 first: the remaining steps can wait several
        // seconds, and a user who force-closes then must not orphan the node.
        let cleanup = self.anvil.stop();
        let debugger_cleanup = self.manager.shutdown().await;
        if let Some(shutdown) = self.gateway_shutdown.take() {
            let _ = shutdown.send(());
        }
        let gateway = stop_gateway(&mut self.gateway, std::time::Duration::from_secs(5)).await;
        let mut errors = Vec::new();
        if let Err(error) = cleanup {
            errors.push(format!("Anvil cleanup unconfirmed: {error:#}"));
        }
        if let Err(error) = debugger_cleanup {
            errors.push(format!("Debugger cleanup unconfirmed ({}): {}", error.code, error.message));
        }
        if let Err(error) = gateway {
            errors.push(format!("Debugger server cleanup unconfirmed: {error:#}"));
        }
        if errors.is_empty() { Ok(()) } else { Err(anyhow::anyhow!(errors.join("; "))) }
    }
}

pub(super) async fn stop_gateway(gateway: &mut tokio::task::JoinHandle<()>, limit: std::time::Duration) -> anyhow::Result<()> {
    match tokio::time::timeout(limit, &mut *gateway).await {
        Ok(result) => result.map_err(|error| anyhow::anyhow!("Debugger server shutdown failed: {error}")),
        Err(_) => {
            gateway.abort();
            let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), &mut *gateway).await;
            Err(anyhow::anyhow!("Graceful debugger server shutdown timed out; abort completion {}.",
                if stopped.is_ok() { "observed" } else { "unconfirmed" }))
        }
    }
}

pub(super) fn restore_after_foundry_stop_failure(state: &mut DesktopState, error: &str, retry_available: bool) {
    state.active = true;
    state.workspace_busy = false;
    state.next_workspace = None;
    state.profile_state_saved = false;
    let action = if retry_available {
        "Close again to retry cleanup."
    } else {
        "Cleanup cannot be retried now; wait or seek manual assistance."
    };
    state.notice = format!("Could not confirm that the Foundry worker stopped: {error} The project remains open. {action}");
    state.status_left = "Foundry cleanup unconfirmed".into();
}

pub(super) fn clear_session_inputs(ui: &MainWindow) {
    let data = ui.global::<AppData>();
    data.set_wallet_password("".into());
    data.set_keystore_password("".into());
    data.set_keystore_confirm("".into());
    data.set_keystore_import("".into());
    data.set_keystore_name("".into());
    data.set_call_args("".into());
    data.set_call_value("".into());
    data.set_storage_slot("".into());
    data.set_converter_input("".into());
    data.set_explorer_input("".into());
    ui.global::<AutomationData>().set_pairing_token("".into());
    ui.global::<AutomationData>().set_visible(false);
    ui.global::<InvestigationData>().set_visible(false);
    ui.global::<InvestigationData>().set_busy(false);
    ui.global::<InvestigationData>().set_case_loaded(false);
    ui.global::<InvestigationData>().set_selected_capture(-1);
    ui.global::<InvestigationData>().set_selected_case(-1);
    ui.global::<InvestigationData>().set_selected_evidence(-1);
    ui.global::<InvestigationData>().set_import_input("".into());
    let debug=ui.global::<DebugData>();
    debug.set_session_tab(0);
    debug.set_run_to("".into());
    debug.set_evaluate_input("".into());
    debug.set_memory_offset("".into());
    debug.set_storage_slots("".into());
    debug.set_source_start("".into());
    debug.set_around_pc("".into());
    ui.set_hover_label("".into());
}

pub(super) async fn recover_startup<T>(future: impl std::future::Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    use futures::FutureExt;
    std::panic::AssertUnwindSafe(future).catch_unwind().await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Project startup failed unexpectedly. Check dependencies and try another project.")))
}

pub(super) fn checkpoint_restore_incomplete(restored: usize, deployments: usize, tabs: usize, rebound: usize, signer_restored: bool, accounts_only: bool) -> bool {
    restored != deployments || rebound != tabs || !signer_restored || accounts_only
}

/// Per-profile state (N3): resume what a previous session saved for this
/// network — the node's dumped state, deployments, bound tabs and the signer
/// choice — or pin a fresh starting point on the timeline. A saved state from
/// another chain starts clean with a notice; an unknown identity defers and
/// holds the saved files so nothing overwrites or moves them. Saved files are
/// never deleted automatically. A notice already set (a failed switch) is
/// kept; these notes go to the log then.
pub(super) async fn apply_saved_state(state: &mut DesktopState, root: &std::path::Path) {
    state.checkpoint_revision = network::CheckpointRevision::Unknown;
    let Some(identity) = state.network_identity.clone() else { return };
    let fresh_label = if state.network.is_local() {
        "Fresh local chain".to_string()
    } else {
        format!("Fork at block {}", identity.fork_block.map(|block| block.to_string()).unwrap_or_else(|| "latest".into()))
    };
    let is_fork = !state.network.is_local();
    let note = |state: &mut DesktopState, text: String| {
        if state.notice.is_empty() {
            state.notice = text.clone();
        }
        state.push_log(text);
    };
    match network::load_profile_state(root, &state.network.profile_id, &identity, is_fork) {
        network::LoadOutcome::None => state.checkpoint_revision = network::CheckpointRevision::Missing,
        network::LoadOutcome::Deferred { reason } => {
            state.profile_state_held = true;
            note(state, reason);
        }
        network::LoadOutcome::Rejected { reason } => note(state, reason),
        network::LoadOutcome::Restored { saved, moved_blocks } => {
            state.checkpoint_revision = saved.revision.clone();
            let chain_changed = saved.identity.execution_chain_id != identity.execution_chain_id;
            let accounts_only = moved_blocks || chain_changed;
            let result = if moved_blocks {
                match (saved.identity.fork_block, identity.fork_block, saved.identity.anchor_hash.as_deref(), identity.anchor_hash.as_deref()) {
                    (Some(old), Some(new), Some(old_hash), Some(new_hash)) if state.network.fork_block.is_none() && new > old => {
                        let url = &state.network.fork_url;
                        let (old_anchor, new_anchor) = tokio::join!(network::anchor_hash(url, Some(old)), network::anchor_hash(url, Some(new)));
                        if old_anchor.is_some_and(|hash| hash.eq_ignore_ascii_case(old_hash))
                            && new_anchor.is_some_and(|hash| hash.eq_ignore_ascii_case(new_hash))
                        {
                            network::load_node_accounts(&state.rpc, &saved.state).await
                        } else {
                            Err("the old and new fork anchors could not both be verified on the upstream chain".into())
                        }
                    }
                    _ => Err("only an advancing latest fork with a recorded anchor can restore accounts across blocks".into()),
                }
            } else if chain_changed {
                if is_fork && saved.identity.anchor_hash.is_some() {
                    network::load_node_accounts(&state.rpc, &saved.state).await
                } else {
                    Err("the execution chain ID changed without a verified fork anchor".into())
                }
            } else {
                network::load_node_state(&state.rpc, &saved.state).await
            };
            if let Err(error) = result {
                state.profile_state_held = true;
                note(state, format!("The saved chain state could not be loaded ({error}). Its deployments, tabs and signer were not restored. The checkpoint will not be overwritten."));
                let snapshot = network::snapshot(&state.rpc).await.unwrap_or_default();
                state.push_timeline(snapshot, state.block_number, "Saved state not restored".into(), state.current_deployment_keys());
                return;
            }
            let notice_before = state.notice.clone();
            // Deployments first, then their tabs (they need the compiled
            // contracts, which the compile above already produced), then the
            // signer choice. Impersonation needs no node call here: each
            // send starts and stops it itself.
            let mut restored = 0;
            let mut rebound = 0;
            if let Some(bindings) = &saved.artifact_bindings {
                for binding in &bindings.deployments {
                    if state.restore_artifact_deployment(binding) {
                        restored += 1;
                    }
                }
                for binding in &bindings.tabs {
                    if state.restore_artifact_tab(binding) {
                        rebound += 1;
                    }
                }
            } else {
                for (name, address) in &saved.deployments {
                    if state.restore_deployment(name.clone(), address.clone()) {
                        restored += 1;
                    }
                }
                for (contract, address) in &saved.tabs {
                    let Some(index) = state.deployments.iter().position(|item| item.name == *contract && item.address.eq_ignore_ascii_case(address)) else { continue };
                    let Some(id) = state.deployment_id(index) else { continue };
                    if state.select_deployment_by_id(&id) {
                        rebound += 1;
                    }
                }
            }
            match &saved.signer {
                Some(network::SignerChoice::DevAccount { index }) => state.use_anvil_key(*index as i32),
                Some(network::SignerChoice::Impersonate { address }) => state.impersonate(address),
                None => {}
            }
            let signer_restored = saved.signer.as_ref().map_or(true, |signer| state.saved_signer().as_ref() == Some(signer));
            // Choosing a signer rewrites the notice; restore the earlier one.
            if !notice_before.is_empty() {
                state.notice = notice_before;
            }
            if saved.artifact_bindings.is_none() || checkpoint_restore_incomplete(restored, saved.deployments.len(), saved.tabs.len(), rebound, signer_restored, accounts_only) {
                state.profile_state_held = true;
                let message = if saved.artifact_bindings.is_none() {
                    "The checkpoint has no artifact provenance and is held unchanged until lossless migration is available; later session changes will not be saved to it."
                } else {
                    "The saved session could not be fully restored. Its files are held and will not be overwritten; a checkpoint saved later in this session may not be."
                };
                if !state.notice.is_empty() { state.notice.push('\n'); }
                state.notice.push_str(message);
                state.push_log(message.into());
            }
            // The restored chain is at its own block, not the fresh node's.
            if let Ok(block) = chain_tools::block_number(&state.rpc).await {
                state.block_number = block;
            }
            let snapshot = network::snapshot(&state.rpc).await.ok();
            let keys = state.current_deployment_keys();
            let mut label = format!("Restored from the previous session: {restored} deployment(s), {rebound} tab(s)");
            if accounts_only {
                let reason = if moved_blocks { "The latest fork advanced." } else { "The execution chain ID changed." };
                label.push_str(" (accounts only)");
                note(state, format!("{reason} Saved accounts were restored as an overlay, not merged with newer upstream values. Previous blocks and transactions were not restored."));
            }
            state.push_timeline(snapshot.unwrap_or_default(), state.block_number, label, keys);
            state.push_log(format!("Resumed profile {} ({}).", state.network.profile_id, identity.key()));
            return;
        }
    }
    let snapshot = network::snapshot(&state.rpc).await.unwrap_or_default();
    state.push_timeline(snapshot, state.block_number, fresh_label, state.current_deployment_keys());
}

/// Start the node for `network` and wait until it answers with the chain id
/// this profile must run. Returns the source chain id (forks), the chain id
/// the node reports, and why the source id is unknown when it is. A Source
/// profile reads the source id before the spawn: the node has to come up
/// already reporting it, and nothing starts when the RPC cannot say it.
async fn start_network(anvil: &mut AnvilNode, network: &crate::config::NetworkSettings) -> Result<(Option<u64>, u64, Option<String>, bool), anyhow::Error> {
    let mut source = None;
    let mut source_error = None;
    let mut optimism = false;
    if network.is_local() {
        anvil.start()?;
    } else {
        if !network.chain_id_mode.is_local() || network.optimism.is_none() {
            match network::fetch_source_chain_id(&network.fork_url).await {
                Ok(id) if id > 0 => source = Some(id),
                result => {
                    let error = result.err().unwrap_or_else(|| "the chain ID was zero".into());
                    if !network.chain_id_mode.is_local() {
                        anyhow::bail!("Profile {} runs its source chain id, but the RPC did not supply a valid eth_chainId: {error}.", network.profile_id);
                    }
                    source_error = Some(error);
                }
            }
        }
        optimism = network.optimism.unwrap_or_else(|| source.is_some_and(toolchain::is_op_stack));
        anvil.start_fork(network, optimism)?;
    }
    let expected = network.execution_chain_id(source);
    let probe = reqwest::Client::builder().timeout(std::time::Duration::from_millis(400)).build()?;
    let mut ready = false;
    // A fork fetches the remote head first, so it gets longer to come up.
    let attempts = if network.is_local() { 40 } else { 600 };
    for _ in 0..attempts {
        anvil.check_process()?;
        if let Ok(response) = probe.post("http://127.0.0.1:8545")
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]})).send().await {
            if let Ok(body) = response.json::<serde_json::Value>().await {
                if body.get("result").and_then(serde_json::Value::as_str) == Some(format!("{expected:#x}").as_str()) { ready = true; break; }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if !ready {
        if network.is_local() {
            anyhow::bail!("Local Anvil did not become ready. Check Foundry and try opening the project again.");
        }
        let block = network.fork_block.map(|block| format!(" at block {block}")).unwrap_or_default();
        anyhow::bail!("The fork of {}{block} did not become ready within a minute. Check the RPC URL of profile {} in Workspace > Compiler and libraries.", fork_host(&network.fork_url), network.profile_id);
    }
    // The forked chain's own id names the network in the UI; read it with
    // retries. A failure keeps the boot: the notice offers a Retry.
    if source.is_none() && !network.is_local() {
        match network::fetch_source_chain_id(&network.fork_url).await {
            Ok(id) if id > 0 => {
                source = Some(id);
                source_error = None;
            }
            Ok(_) => source_error = Some("the chain ID was zero".into()),
            Err(error) => source_error = Some(error),
        }
    }
    Ok((source, expected, source_error, optimism))
}

async fn bind_gateway(port: u16) -> anyhow::Result<tokio::net::TcpListener> {
    // A reopened project may still be releasing the port; after that another
    // program owns it. Only this window uses the gateway, so any port will do.
    for _ in 0..5 {
        match tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => return Ok(listener),
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(400)).await,
        }
    }
    tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await
        .map_err(|error| anyhow::anyhow!("Could not bind the local debugger gateway: {error}"))
}

fn gateway_authority(listener: &tokio::net::TcpListener) -> anyhow::Result<debug_transport::DebuggerAuthority> {
    let address = listener.local_addr()?;
    debug_transport::DebuggerAuthority::from_listener(address)
        .ok_or_else(|| anyhow::anyhow!("Debugger gateway did not bind a valid IPv4 loopback address."))
}

#[cfg(test)]
mod gateway_authority_tests {
    use super::*;

    #[tokio::test]
    async fn a_busy_gateway_port_falls_back_to_a_free_one() {
        let owner = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = owner.local_addr().unwrap().port();
        let listener = bind_gateway(busy).await.unwrap();
        assert!(![0, busy].contains(&gateway_authority(&listener).unwrap().port()));
    }

    #[tokio::test]
    async fn bound_gateway_authority_reaches_desktop_state() {
        let first = bind_gateway(0).await.unwrap();
        let second = bind_gateway(0).await.unwrap();
        let authority = gateway_authority(&first).unwrap();
        let other = gateway_authority(&second).unwrap();
        assert_eq!(authority.port(), first.local_addr().unwrap().port());
        assert_ne!(authority, other);
        assert_ne!(authority.port(), 0);
        let state = DesktopState::new_with_debug_authority(std::path::PathBuf::new(), 1.0, authority);
        assert_eq!(state.debug_authority, authority);
        assert_eq!(state.debug_authority.base(), format!("http://{}", first.local_addr().unwrap()));
        assert_eq!(DesktopState::new(std::path::PathBuf::new(), 1.0).debug_authority.port(), 3000);
    }
}

pub(super) async fn boot(cli: Cli, zoom: f32) -> anyhow::Result<(Services, DesktopState)> {
    boot_with_gateway_port(cli, zoom, 3000).await
}

async fn boot_with_gateway_port(cli: Cli, zoom: f32, gateway_port: u16) -> anyhow::Result<(Services, DesktopState)> {
    let root = platform::validate_workspace(&cli.path).map_err(anyhow::Error::msg)?;
    // A config that exists but cannot be read refuses to boot: silently
    // starting a local chain would hide the user's saved fork setting.
    let mut config = ChasmConfig::load(&root).map_err(|error| {
        anyhow::anyhow!("{error}. Chasm does not open a project with a config it cannot read; fix .chasm/chasm.toml and open the project again.")
    })?;
    // Only for Chasm-managed builds: a Foundry project brings its own remappings.
    let foundry_build = crate::build_config::resolve(&root).is_ok_and(|effective| effective.active == crate::build_config::Source::Foundry);
    let mut config_warning = None;
    if let Some(oz) = crate::config::scan_openzeppelin(&root).filter(|_| !foundry_build) {
        let remapping = crate::config::generate_remapping(&oz, &root);
        if !config.remappings.iter().any(|item| item.contains("@openzeppelin")) {
            config.add_remapping(remapping);
            if let Err(error) = config.save(&root) {
                config_warning = Some(format!("Could not save .chasm/chasm.toml: {error}"));
            }
        }
    }
    let mut network = config.resolve_network().map_err(|error| anyhow::anyhow!("{error} Fix [[networks]] or [network] in .chasm/chasm.toml."))?;
    let remappings = config.remappings.clone();

    let listener = bind_gateway(gateway_port).await?;
    let debug_authority = gateway_authority(&listener)?;

    let reservation = std::net::TcpListener::bind("127.0.0.1:8545")
        .map_err(|_| anyhow::anyhow!("Local Anvil port 8545 is already in use. Close the owning application before opening this project."))?;
    drop(reservation);
    let mut anvil = AnvilNode::new_silent(8545);
    // Start the node, then probe it. A network switch whose target never
    // becomes ready falls back to the profile that ran before it.
    let (fork_chain_id, execution_chain_id, source_error, optimism, switch_error) = match start_network(&mut anvil, &network).await {
        Ok((source, exec, source_error, optimism)) => (source, exec, source_error, optimism, None),
        Err(error) => {
            let Some(previous) = network::fallback_settings(&root, &network.profile_id) else { anyhow::bail!("{error:#}") };
            let target = config.profile(&network.profile_id).map(|profile| profile.title().to_string()).unwrap_or_else(|| network.profile_id.clone());
            let previous_id = previous.profile_id.clone();
            anvil.stop().map_err(|cleanup| anyhow::anyhow!("{error:#}; Anvil cleanup unconfirmed, previous profile was not started: {cleanup:#}"))?;
            let (source, exec, source_error, optimism) = start_network(&mut anvil, &previous).await
                .map_err(|second| anyhow::anyhow!("{error:#} Booting the previous profile {previous_id} also failed: {second:#}"))?;
            // Keep the saved config in step with the network that now runs.
            let _ = ChasmConfig::update(&root, |config| config.network.active = previous_id.clone());
            network = previous;
            (source, exec, source_error, optimism, Some(format!("Network switch to {target} failed: {error:#}. The previous network is running again.")))
        }
    };
    // A node is ready: the switch marker described one attempt and is done,
    // whichever profile ended up running. A later ordinary restart whose RPC
    // fails must not silently fall back to an old profile.
    network::clear_switch(&root);
    let info = network::node_info("http://127.0.0.1:8545").await;
    let forked_block = network::fork_block_of(info.as_ref()).or(network.fork_block);
    // A fork anchors to its fork block; a local chain to its genesis, which
    // is new on every start (traces use it to keep restarts apart).
    let anchor_hash = if network.is_local() || forked_block.is_some() {
        network::anchor_hash("http://127.0.0.1:8545", forked_block).await
    } else {
        None
    };
    let identity = network::NetworkIdentity {
        profile_id: network.profile_id.clone(),
        source_chain_id: fork_chain_id,
        fork_block: forked_block,
        anchor_hash,
        execution_chain_id,
    };
    let mut debugger_config = cli.debugger_config(root.clone())?;
    debugger_config.port = debug_authority.port();
    let build_root = root.clone();
    let build_remappings = remappings.clone();
    debugger_config.build_info = Some(Arc::new(move || {
        crate::compiler::debug_build_info(build_root.clone(), build_remappings.clone())
    }));
    let manager = Manager::new(debugger_config).await;
    let gateway_manager = manager.clone();
    let (gateway_shutdown, stop_gateway) = tokio::sync::oneshot::channel();
    let gateway = tokio::spawn(async move {
        let app = axum::Router::new().nest("/api/debugger", debugger::router(gateway_manager));
        let _ = axum::serve(listener, app).with_graceful_shutdown(async { let _ = stop_gateway.await; }).await;
    });
    let services = Services { anvil, manager, gateway_shutdown: Some(gateway_shutdown), gateway };

    let mut state = DesktopState::new_with_debug_authority(root.clone(), zoom, debug_authority);
    state.network = network;
    state.fork_chain_id = fork_chain_id;
    state.fork_optimism = optimism;
    state.network_identity = Some(identity);
    state.owned_node = services.anvil.duplicate_process_handle().ok()
        .map(|handle| owned_node::OwnedNode::from_child_handle(handle, services.anvil.port()));
    (state.sidebar_width, state.sidebar_collapsed) = load_sidebar(&root);
    state.refresh_keystores();
    let _ = &remappings;
    match compile_workspace_report(&root) {
        Ok(report) => {
            let warning = report.warning();
            state.compile_label = format!("{} contract{}", report.contracts.len(), if report.contracts.len() == 1 { "" } else { "s" });
            state.accept_compile_report(report);
            if let Some(warning) = warning { state.notice = warning; }
            state.push_log("Workspace compile finished.".into());
        }
        Err(error) => {
            state.build_state = session::BuildState::Failed;
            state.replace_compiled_contracts(Vec::new());
            state.compile_label = "Compile failed".into();
            state.notice = error.clone();
            state.push_log(error);
        }
    }
    if let Some(warning) = config_warning {
        if state.notice.is_empty() { state.notice = warning.clone(); }
        state.push_log(warning);
    }
    if let Some(error) = switch_error {
        // The failed switch is the most recent user action; it wins the banner.
        state.notice = error.clone();
        state.push_log(error);
    }
    // A fork whose source chain id could not be read keeps booting: import,
    // Sourcify and the chain name are what wait for it. The banner and the
    // status bar say so; the notice names one action (Retry).
    if let Some(error) = source_error {
        let text = format!("Source chain unknown: {error}. Import, verified source and the chain name wait until it is fetched again.");
        if state.notice.is_empty() {
            state.notice = text.clone();
        }
        state.push_log(text);
    }
    let rpc = state.rpc.clone();
    state.block_number = tokio::task::spawn_blocking(move || cast_block_number(&rpc)).await.ok().and_then(Result::ok).unwrap_or(0);
    apply_saved_state(&mut state, &root).await;
    // Imports verified on this chain but absent at this fork point: the node
    // has no code at the address yet, so calling them would fail.
    let missing = contract_import::missing_code(&root, &state.rpc, state.fork_chain_id).await;
    if !missing.is_empty() {
        let text = format!("{} imported contract(s) have no code at this fork point; they were verified at other blocks. Imports stay listed; attach again once the chain reaches them.", missing.len());
        if state.notice.is_empty() { state.notice = text.clone(); }
        state.push_log(text);
    }
    match establish_debugger_at(&state.client, state.debug_authority).await {
        Ok(owner) => {
            state.csrf = owner.csrf;
            state.debugger_label = if owner.unavailable.is_some() { "Debugger unavailable" } else { "Debugger ready" }.into();
            if let Some(reason) = owner.unavailable {
                if state.notice.is_empty() { state.notice = reason.clone(); }
                // The test debugger's form shows it too.
                state.debug.notice = reason.clone();
                state.push_log(reason);
            }
        }
        Err(error) => {
            state.debugger_label = "Debugger unavailable".into();
            if state.notice.is_empty() { state.notice = error.clone(); }
            state.push_log(error);
        }
    }
    state.status_left = format!("Workspace {}", root.display().to_string().trim_start_matches("\\\\?\\"));
    Ok((services, state))
}
