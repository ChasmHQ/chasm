//! Deployments, their forms, the signer, and the snapshot timeline.
use super::*;

impl DesktopState {
    #[cfg(test)]
    pub fn open_deploy_doc(&mut self) {
        let owner = self
            .documents
            .get(self.active_document as usize)
            .and_then(|doc| match doc.kind {
                0 => Some(doc.id.clone()),
                1 => doc.deployment_origin_document.clone(),
                _ => None,
            });
        if let Some(owner) = owner {
            self.open_deploy_for_document(&owner);
        } else {
            self.notice = "Select a contract document before deploying.".into();
        }
    }

    #[cfg(test)]
    pub fn open_deploy_for_document(&mut self, owner_id: &str) -> bool {
        if self.transition_pending() || !self.workspace_ready || self.deploy_busy {
            return false;
        }
        let Some(owner) = self
            .documents
            .iter()
            .find(|doc| doc.kind == 0 && doc.id == owner_id)
        else {
            self.notice = "The originating contract document is no longer open.".into();
            return false;
        };
        let Some(name) = owner.contract_name().map(str::to_string) else {
            return false;
        };
        let owner_title = owner.title.clone();
        let existing = self.documents.iter().position(|doc| {
            doc.kind == 1 && doc.deployment_origin_document.as_deref() == Some(owner_id)
        });
        let index = match existing {
            Some(index) => index,
            None => {
                let mut doc = Document::new(format!("Deploy {owner_title}"), String::new(), 1);
                doc.contract_name = Some(name.clone());
                doc.deployment_origin_document = Some(owner_id.to_string());
                self.documents.push(doc);
                self.documents.len() - 1
            }
        };
        self.select_document(index as i32);
        self.status_left = format!("Deploy {name}");
        true
    }

    pub fn deployment_origin_document(&self) -> Option<String> {
        self.documents
            .get(self.active_document as usize)
            .and_then(|doc| match doc.kind {
                0 => Some(doc.id.clone()),
                1 => doc.deployment_origin_document.clone(),
                _ => None,
            })
    }

    pub fn complete_deployment(
        &mut self,
        origin_document_id: &str,
        contract_name: &str,
        address: &str,
        token: &RequestToken,
        artifact_id: &crate::desktop::contract_state::ArtifactId,
    ) -> Result<Option<String>, String> {
        if token.operation != Operation::Deploy
            || !self.active
            || self.workspace_epoch != token.workspace_epoch
            || self.network_epoch != token.network_epoch
            || self.rpc != token.rpc
        {
            return Err("Deployment completed in a different workspace or network context; its address was not bound.".into());
        }
        if contract_name.is_empty() || address.parse::<ethers::types::Address>().is_err() {
            return Err("Deployment returned an invalid contract name or address; its address was not bound.".into());
        }
        let deployment = Deployment {
            name: contract_name.to_string(),
            address: address.to_string(),
        };
        let key = deployment_key(&deployment);
        if self
            .deployments
            .iter()
            .any(|item| deployment_key(item) == key)
        {
            return Err("This deployment is already recorded; no document was rebound.".into());
        }
        if self
            .deployment_epochs
            .get(&key)
            .is_some_and(|epoch| *epoch != token.network_epoch)
        {
            return Err(
                "This address was recorded in an earlier network context; no document was rebound."
                    .into(),
            );
        }
        let origin = self
            .documents
            .iter()
            .position(|doc| doc.kind == 0 && doc.id == origin_document_id);
        self.deployment_artifacts.insert((key.0.clone(), key.1.clone(), token.network_epoch), artifact_id.clone());
        self.deployment_epochs.insert(key, token.network_epoch);
        self.deployments.push(deployment);
        let id = self
            .deployment_id(self.deployments.len() - 1)
            .expect("new deployment ID");
        let Some(origin) = origin else {
            self.notice =
                "Deployment recorded, but its originating contract document was closed.".into();
            return Ok(None);
        };
        if self.documents[origin].contract_name() != Some(contract_name)
            || self.documents[origin].artifact_id.as_ref() != Some(artifact_id)
            || self.document_artifact(&self.documents[origin]).is_none()
        {
            self.notice = "Deployment recorded, but its originating artifact changed; no tab was bound.".into();
            return Ok(None);
        }
        let target = crate::desktop::contract_state::Target {
            artifact_id: Some(artifact_id.clone()),
            contract: contract_name.to_string(),
            address: address.to_string(),
            deployment_id: Some(id),
            network_epoch: token.network_epoch,
        };
        let index = if self.documents[origin].contract_view.target.is_none() {
            self.documents[origin].contract_view.target = Some(target);
            self.documents[origin].contract_view.revision = self.documents[origin]
                .contract_view
                .revision
                .wrapping_add(1);
            origin
        } else {
            let title = self.next_contract_title(contract_name);
            let mut doc = Document::new(title, self.documents[origin].body.clone(), 0);
            doc.artifact_id = self.documents[origin].artifact_id.clone();
            doc.contract_name = Some(contract_name.to_string());
            doc.contract_view.target = Some(target);
            self.documents.push(doc);
            self.documents.len() - 1
        };
        self.view_revision = self.view_revision.wrapping_add(1);
        if self.active_document == index as i32 {
            self.restore_contract_view();
        }
        Ok(Some(self.documents[index].id.clone()))
    }

    #[cfg(test)]
    pub fn complete_fixture_deployment(&mut self, origin: &str, name: &str, address: &str, token: &RequestToken) -> Result<Option<String>, String> {
        let artifact_id = self.documents.iter().find(|doc| doc.id == origin)
            .and_then(|doc| doc.artifact_id.clone()).ok_or("Fixture document has no artifact identity.")?;
        self.complete_deployment(origin, name, address, token, &artifact_id)
    }

    pub fn set_contract_address(&mut self, address: String) -> bool {
        if self.transition_pending()
            || !self.workspace_ready
            || self.send_busy
            || self.deploy_busy
            || self.wallet_busy
            || self.rpc_busy
            || address.len() > 42
            || (!address.is_empty() && address.parse::<ethers::types::Address>().is_err())
        {
            return false;
        }
        let Some(index) = usize::try_from(self.active_document)
            .ok()
            .filter(|index| self.documents.get(*index).is_some_and(|doc| doc.kind == 0))
        else {
            return false;
        };
        let Some(contract) = self.documents[index].contract_name().map(str::to_string) else {
            return false;
        };
        let old_target = self.documents[index].contract_view.target.clone();
        if old_target
            .as_ref()
            .is_some_and(|target| target.address == address)
            || (address.is_empty() && old_target.is_none())
        {
            self.address_input = address;
            return true;
        }
        let target = if address.is_empty() {
            None
        } else {
            Some(crate::desktop::contract_state::Target {
                artifact_id: self.documents[index].artifact_id.clone(),
                contract,
                address: address.clone(),
                deployment_id: None,
                network_epoch: old_target
                    .as_ref()
                    .map(|target| target.network_epoch)
                    .unwrap_or(self.network_epoch),
            })
        };
        let view = &mut self.documents[index].contract_view;
        view.target = target;
        view.revision = view.revision.wrapping_add(1);
        view.call_generation = view.call_generation.wrapping_add(1);
        view.storage_generation = view.storage_generation.wrapping_add(1);
        view.variables_generation = view.variables_generation.wrapping_add(1);
        view.variables.clear();
        view.variables_busy = false;
        view.variables_status.clear();
        view.result = None;
        view.storage.clear();
        view.storage_raw = None;
        view.storage_busy = false;
        view.storage_status.clear();
        view.mapping_result = None;
        view.mapping_error.clear();
        view.reverted_call = None;
        view.call_status.clear();
        self.address_input = address;
        self.call_output.clear();
        self.storage_output.clear();
        self.view_revision = self.view_revision.wrapping_add(1);
        true
    }

    fn deployment_context(&self, document_id: &str) -> Option<(String, &ContractItem)> {
        let doc = self.documents.iter().find(|doc| doc.id == document_id)?;
        let owner = match doc.kind {
            0 => doc.id.as_str(),
            1 => doc.deployment_origin_document.as_deref()?,
            _ => return None,
        };
        let owner_doc = self
            .documents
            .iter()
            .find(|doc| doc.kind == 0 && doc.id == owner)?;
        let name = owner_doc.contract_name()?;
        if doc.contract_name() != Some(name) {
            return None;
        }
        let target = self.document_artifact(owner_doc).filter(|item| item.kind == "src")?;
        Some((owner.to_string(), target))
    }

    pub fn deployment_draft_for_document(&self, document_id: &str) -> DeploymentDraft {
        let Some((owner, target)) = self.deployment_context(document_id) else {
            return DeploymentDraft::new(None);
        };
        self.deployment_drafts
            .get(&owner)
            .cloned()
            .unwrap_or_else(|| DeploymentDraft::new(target.constructor.as_ref()))
    }

    pub fn selected_deployment_draft(&self) -> DeploymentDraft {
        self.current_document_id()
            .map(|id| self.deployment_draft_for_document(&id))
            .unwrap_or_else(|| DeploymentDraft::new(None))
    }

    pub fn edit_constructor_argument(&mut self, index: i32, value: String) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        let Some(id) = self.current_document_id() else {
            return false;
        };
        let Some((owner, target)) = self.deployment_context(&id) else {
            return false;
        };
        let Some(spec) = target.constructor.as_ref() else {
            return false;
        };
        if index >= spec.inputs.len() {
            return false;
        }
        let initial = DeploymentDraft::new(Some(spec));
        let draft = self.deployment_drafts.entry(owner).or_insert(initial);
        let Some(field) = draft.values.get_mut(index) else {
            return false;
        };
        *field = value;
        true
    }

    pub fn reset_constructor_draft(&mut self) -> bool {
        if self.deploy_busy {
            return false;
        }
        let Some(id) = self.current_document_id() else {
            return false;
        };
        let Some((owner, target)) = self.deployment_context(&id) else {
            return false;
        };
        let mut draft = DeploymentDraft::new(target.constructor.as_ref());
        if let Some(existing) = self.deployment_drafts.get(&owner) {
            draft.value_wei = existing.value_wei.clone();
        }
        self.deployment_drafts.insert(owner, draft);
        true
    }

    pub fn edit_deployment_value(&mut self, value: String) {
        let Some(id) = self.current_document_id() else {
            return;
        };
        let Some((owner, target)) = self.deployment_context(&id) else {
            return;
        };
        let initial = DeploymentDraft::new(target.constructor.as_ref());
        self.deployment_drafts
            .entry(owner)
            .or_insert(initial)
            .value_wei = value;
    }

    pub fn deployment_problem(&self) -> String {
        let Some(id) = self.current_document_id() else {
            return "Select a compiled contract before deploying.".into();
        };
        self.deployment_problem_for_document(&id)
    }

    pub fn deployment_problem_for_document(&self, document_id: &str) -> String {
        let Some((_, target)) = self.deployment_context(document_id) else {
            return "The selected contract is not in the current compile output or its originating document is closed. Compile it again before deploying.".into();
        };
        if let Some(reason) = self.artifact_block_reason(Some(&target.name)) {
            return reason.into();
        }
        if self.transition_pending() || !self.workspace_ready || self.wallet_busy || self.send_busy
        {
            return "Finish the current confirmation or wallet operation before deploying.".into();
        }
        if self.deploy_busy {
            return "A deployment is already in progress. Wait for it to finish before submitting again.".into();
        }
        if let Some(error) = &target.constructor_error {
            return format!("Cannot read the constructor ABI: {error}. Recompile the contract with a valid ABI.");
        }
        let code = target
            .bytecode
            .strip_prefix("0x")
            .unwrap_or(&target.bytecode);
        if code.is_empty()
            || code.len() % 2 != 0
            || !code.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return "This contract has no valid creation bytecode. Compile a deployable contract and link any required libraries.".into();
        }
        let draft = self.deployment_draft_for_document(document_id);
        let validation = validate_draft(target.constructor.as_ref(), &draft);
        if !validation.is_valid() {
            let mut errors = Vec::new();
            if !validation.form_error.is_empty() {
                errors.push(validation.form_error);
            }
            for (index, error) in validation
                .field_errors
                .iter()
                .enumerate()
                .filter(|(_, error)| !error.is_empty())
            {
                let label = target
                    .constructor
                    .as_ref()
                    .and_then(|spec| spec.inputs.get(index))
                    .map(|param| {
                        if param.name.is_empty() {
                            format!("Constructor argument {} ({})", index + 1, param.kind)
                        } else {
                            format!(
                                "Constructor argument {} \"{}\" ({})",
                                index + 1,
                                param.name,
                                param.kind
                            )
                        }
                    })
                    .unwrap_or_else(|| format!("Constructor argument {}", index + 1));
                errors.push(format!("{label}: {error}"));
            }
            if !validation.value_error.is_empty() {
                errors.push(format!(
                    "Deployment value (wei): {}",
                    validation.value_error
                ));
            }
            return if errors.is_empty() {
                "Review the constructor arguments and deployment value.".into()
            } else {
                errors.join("\n")
            };
        }
        let Some(key) = self
            .wallet_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
        else {
            return "Choose a wallet key before deploying. Constructor drafts can be edited without a key.".into();
        };
        if let Some(reason) = self.signer_block_reason(key) {
            return format!("{reason} Constructor drafts can still be edited.");
        }
        String::new()
    }

    pub fn deployment_can_submit(&self) -> bool {
        self.deployment_problem().is_empty()
    }

    pub fn use_anvil_key(&mut self, index: i32) {
        if !self.can_start_wallet_operation() {
            return;
        }
        let Some((address, key)) = anvil_dev_account(index) else {
            self.notice = "Choose one of the first three Anvil dev accounts.".into();
            return;
        };
        self.wallet_generation = self.wallet_generation.wrapping_add(1);
        self.wallet_source = None;
        self.wallet_key = Some(key.to_string());
        self.wallet_address = address.to_string();
        self.notice.clear();
        self.status_left = format!("Using Anvil dev key #{index}");
        self.push_log(format!("Using Anvil dev key #{index} (local only)"));
    }

    /// Sends as `address` through the owned node, without a key. The node
    /// accepts it only on the owned local node, on whatever chain id its
    /// profile runs; nothing is signed.
    pub fn impersonate(&mut self, address: &str) {
        if !self.can_start_wallet_operation() {
            return;
        }
        let Ok(parsed) = address.trim().parse::<ethers::types::Address>() else {
            self.notice = "Act as: enter an exact 20-byte address.".into();
            return;
        };
        let address = format!("{parsed:#x}");
        self.wallet_generation = self.wallet_generation.wrapping_add(1);
        self.wallet_source = None;
        self.wallet_key = Some(format!("{}{address}", crate::desktop::contract_service::IMPERSONATE_PREFIX));
        self.wallet_address = address.clone();
        let token = crate::desktop::toolchain::native_token(self.fork_chain_id);
        self.notice = format!("Acting as {address}. Sends from it are impersonated by the local node: it needs {token} for gas (Explorer > Timeline > Deal), and tx.origin is this address even if it is a contract, which a real chain never allows.");
        self.status_left = format!("Acting as {address} (impersonated)");
        self.push_log(format!("Acting as {address} (impersonated, local node only)"));
    }

    /// Whether the active signer is an impersonated address.
    pub fn impersonating(&self) -> bool {
        self.wallet_key.as_deref().is_some_and(|key| crate::desktop::contract_service::impersonated(key).is_some())
    }

    /// Record a deployment restored from a saved profile; it belongs to the
    /// network that runs now. False when it is already recorded.
    pub fn restore_deployment(&mut self, name: String, address: String) -> bool {
        if self.deployments.iter().any(|item| item.name == name && item.address.eq_ignore_ascii_case(&address)) {
            return false;
        }
        self.deployment_epochs.insert((name.clone(), address.to_lowercase()), self.network_epoch);
        self.deployments.push(Deployment { name, address });
        true
    }

    pub fn restore_artifact_deployment(&mut self, binding: &crate::desktop::network::ArtifactBinding) -> bool {
        let Some(id) = binding.artifact_id.as_ref().filter(|id| id.is_valid()) else { return false };
        if binding.address.parse::<ethers::types::Address>().is_err()
            || self.artifact_block_reason(Some(&binding.name)).is_some()
            || unique_contract(&self.contracts, &binding.name).and_then(|item| item.artifact_id.as_ref()) != Some(id) {
            return false;
        }
        if !self.restore_deployment(binding.name.clone(), binding.address.clone()) { return false; }
        self.deployment_artifacts.insert((binding.name.clone(), binding.address.to_lowercase(), self.network_epoch), id.clone());
        true
    }

    pub fn restore_artifact_tab(&mut self, binding: &crate::desktop::network::ArtifactBinding) -> bool {
        let Some(artifact_id) = binding.artifact_id.as_ref().filter(|id| id.is_valid()) else { return false };
        let Some(tab_id) = binding.tab_id.as_deref().filter(|id| !id.is_empty()) else { return false };
        if binding.address.parse::<ethers::types::Address>().is_err()
            || self.documents.iter().any(|doc| doc.id == tab_id)
            || self.artifact_block_reason(Some(&binding.name)).is_some()
            || unique_contract(&self.contracts, &binding.name).and_then(|item| item.artifact_id.as_ref()) != Some(artifact_id) {
            return false;
        }
        let deployment_id = match binding.tab_source {
            Some(crate::desktop::network::TabSource::Deployment) => {
                let matches: Vec<_> = self.deployments.iter().enumerate().filter(|(_, deployment)| {
                    deployment.name == binding.name && deployment.address.eq_ignore_ascii_case(&binding.address)
                        && self.deployment_epoch(deployment) == self.network_epoch
                        && self.deployment_artifacts.get(&(deployment.name.clone(), deployment.address.to_lowercase(), self.network_epoch)) == Some(artifact_id)
                }).collect();
                let [(index, _)] = matches.as_slice() else { return false };
                self.deployment_id(*index)
            }
            Some(crate::desktop::network::TabSource::Attachment) => None,
            None => return false,
        };
        if binding.tab_source == Some(crate::desktop::network::TabSource::Deployment) && deployment_id.is_none() {
            return false;
        }
        let title = self.next_contract_title(&binding.name);
        let mut doc = Document::new(title, String::new(), 0);
        doc.id = tab_id.to_string();
        doc.contract_name = Some(binding.name.clone());
        doc.artifact_id = Some(artifact_id.clone());
        doc.contract_view.target = Some(crate::desktop::contract_state::Target {
            artifact_id: Some(artifact_id.clone()), contract: binding.name.clone(),
            address: binding.address.clone(), deployment_id, network_epoch: self.network_epoch,
        });
        self.documents.push(doc);
        self.select_document(self.documents.len() as i32 - 1);
        true
    }

    pub fn current_artifact_bindings(&self) -> crate::desktop::network::SavedArtifactBindings {
        let deployments = self.deployments.iter()
            .filter(|deployment| self.deployment_epoch(deployment) == self.network_epoch)
            .map(|deployment| {
                let (name, address) = deployment_key(deployment);
                crate::desktop::network::ArtifactBinding {
                    name, address: deployment.address.clone(),
                    artifact_id: self.deployment_artifacts.get(&(deployment.name.clone(), address, self.network_epoch)).cloned(),
                    tab_id: None, tab_source: None,
                }
            }).collect();
        let tabs = self.documents.iter().filter_map(|doc| {
            let target = doc.contract_view.target.as_ref().filter(|target| target.network_epoch == self.network_epoch)?;
            Some(crate::desktop::network::ArtifactBinding {
                name: target.contract.clone(), address: target.address.clone(),
                artifact_id: if doc.artifact_id == target.artifact_id { target.artifact_id.clone() } else { None },
                tab_id: Some(doc.id.clone()),
                tab_source: Some(if target.deployment_id.is_some() {
                    crate::desktop::network::TabSource::Deployment
                } else {
                    crate::desktop::network::TabSource::Attachment
                }),
            })
        }).collect();
        crate::desktop::network::SavedArtifactBindings { deployments, tabs }
    }

    /// Deployments of the current network context, as timeline keys.
    pub fn current_deployment_keys(&self) -> HashSet<(String, String)> {
        self.deployments
            .iter()
            .filter(|deployment| self.deployment_epoch(deployment) == self.network_epoch)
            .map(deployment_key)
            .collect()
    }

    /// Deployments of the network that runs now: (contract name, address),
    /// as the per-profile saved state records them.
    pub fn current_network_deployments(&self) -> Vec<(String, String)> {
        self.deployments
            .iter()
            .filter(|deployment| self.deployment_epoch(deployment) == self.network_epoch)
            .map(|deployment| (deployment.name.clone(), deployment.address.clone()))
            .collect()
    }

    /// Contract tabs bound to the network that runs now:
    /// (contract name, address).
    pub fn current_network_tabs(&self) -> Vec<(String, String)> {
        self.documents
            .iter()
            .filter_map(|doc| {
                let target = doc.contract_view.target.as_ref().filter(|target| target.network_epoch == self.network_epoch)?;
                Some((target.contract.clone(), target.address.clone()))
            })
            .collect()
    }

    /// The signer choice only: a dev key index or an impersonated address. A
    /// keystore unlock is never saved; it must be unlocked again.
    pub fn saved_signer(&self) -> Option<crate::desktop::network::SignerChoice> {
        let key = self.wallet_key.as_deref()?;
        if let Some(address) = crate::desktop::contract_service::impersonated(key) {
            return Some(crate::desktop::network::SignerChoice::Impersonate { address: format!("{address:#x}") });
        }
        anvil_dev_key_index(key).map(|index| crate::desktop::network::SignerChoice::DevAccount { index })
    }

    /// The chain id the workspace node reports; 31337 in Local mode and the
    /// forked chain's own id in Source mode. Display and API use this; the
    /// signing paths use `known_execution_chain_id` and refuse to guess.
    pub fn execution_chain_id(&self) -> u64 {
        self.known_execution_chain_id().unwrap_or(31337)
    }

    /// The node's chain id when the boot pinned an identity. Signing must not
    /// guess: the guard compares the node against this value.
    pub fn known_execution_chain_id(&self) -> Option<u64> {
        self.network_identity.as_ref().map(|identity| identity.execution_chain_id)
    }

    /// Whether this profile runs the forked chain's id, which makes a
    /// personal keystore signature valid on the real network.
    pub fn source_chain_id_mode(&self) -> bool {
        self.network.chain_id_mode == crate::config::ChainIdMode::Source
    }

    /// Whether a personal keystore signature could be replayed upstream. A
    /// Source profile always could; a Local profile could too when the forked
    /// chain itself uses 31337, so the local chain id is not a safe stand-in
    /// there. Dev keys and impersonation are always allowed.
    pub fn keystores_blocked(&self) -> bool {
        self.source_chain_id_mode() || self.fork_chain_id == Some(31337)
    }

    /// Why this signer may not send on the network that runs now, if it may
    /// not. Only the public Anvil dev keys and impersonation are allowed on a
    /// profile that runs its source chain id.
    pub fn signer_block_reason(&self, key: &str) -> Option<&'static str> {
        if !self.keystores_blocked() || signer_allowed_on_source_chain(key) {
            return None;
        }
        Some("Personal keystores are blocked on this network: its chain id makes a signed transaction valid on the real network. Use an Anvil development account or Act as an address.")
    }

    pub fn push_timeline(&mut self, id: String, block: u64, label: String, deployments: HashSet<(String, String)>) {
        self.timeline.push(TimelinePoint { id, block, time: crate::desktop::history::now(), label, deployments });
        if self.timeline.len() > MAX_TIMELINE {
            self.timeline.remove(0);
        }
    }

    /// Anvil reverted to the point at `index`: it and every later snapshot are
    /// consumed, and the chain is in the state it had when it was taken.
    pub fn revert_to_point(&mut self, index: usize) {
        let Some(point) = self.timeline.get(index).cloned() else { return };
        self.timeline.truncate(index);
        // The single manual snapshot is gone too when it was taken later.
        if !self.snapshot_id.is_empty() && crate::desktop::chain_tools::snapshot_order(&self.snapshot_id) >= crate::desktop::chain_tools::snapshot_order(&point.id) {
            self.snapshot_id.clear();
        }
        self.snapshot_deployments = point.deployments;
        self.apply_revert();
    }

    /// The node lost the snapshot at `index` and every later one.
    pub fn forget_points_from(&mut self, index: usize) {
        self.timeline.truncate(index);
    }

    pub fn record_snapshot(&mut self, id: String) {
        self.snapshot_deployments = self
            .deployments
            .iter()
            .filter(|deployment| self.deployment_epoch(deployment) == self.network_epoch)
            .map(deployment_key)
            .collect();
        self.snapshot_id = id;
    }

    /// Anvil consumed the snapshot and rolled the chain back. Start a new
    /// network context: deployments from after the snapshot no longer exist,
    /// so they are dropped, and every other open target becomes stale except
    /// documents bound to a deployment that predates the snapshot.
    pub fn apply_revert(&mut self) {
        if let Some(id) = (!self.snapshot_id.is_empty()).then(|| crate::desktop::chain_tools::snapshot_order(&self.snapshot_id)) {
            self.timeline.retain(|point| crate::desktop::chain_tools::snapshot_order(&point.id) < id);
        }
        let previous = self.network_epoch;
        self.network_epoch = previous.wrapping_add(1);
        let kept = std::mem::take(&mut self.snapshot_deployments);
        self.snapshot_id.clear();
        let mut surviving_ids = HashMap::new();
        let mut dropped = 0;
        let deployments = std::mem::take(&mut self.deployments);
        for deployment in deployments {
            let key = deployment_key(&deployment);
            let current = self.deployment_epoch(&deployment) == previous;
            if current && kept.contains(&key) {
                let old_id = self.deployment_id_for(&deployment);
                if let Some(artifact_id) = self.deployment_artifacts.remove(&(key.0.clone(), key.1.clone(), previous)) {
                    self.deployment_artifacts.insert((key.0.clone(), key.1.clone(), self.network_epoch), artifact_id);
                }
                self.deployment_epochs.insert(key, self.network_epoch);
                surviving_ids.insert(old_id, self.deployment_id_for(&deployment));
                self.deployments.push(deployment);
            } else if current {
                // The address can be reused by the next deployment after a revert.
                self.deployment_epochs.remove(&key);
                self.deployment_artifacts.remove(&(key.0.clone(), key.1.clone(), previous));
                dropped += 1;
            } else {
                self.deployments.push(deployment);
            }
        }
        for doc in self.documents.iter_mut().filter(|doc| doc.kind == 0) {
            let Some(target) = doc.contract_view.target.as_mut() else { continue };
            if target.network_epoch != previous {
                continue;
            }
            if let Some(id) = target.deployment_id.as_ref().and_then(|id| surviving_ids.get(id)) {
                target.deployment_id = Some(id.clone());
                target.network_epoch = self.network_epoch;
            }
            doc.contract_view.revision = doc.contract_view.revision.wrapping_add(1);
        }
        self.view_revision = self.view_revision.wrapping_add(1);
        if dropped > 0 {
            self.notice = format!(
                "Reverted to snapshot. {dropped} deployment(s) made after it no longer exist and were removed."
            );
        }
    }

    pub(super) fn deployment_id_for(&self, deployment: &Deployment) -> String {
        crate::desktop::application::entity_id(
            self,
            "deployment",
            &format!(
                "{}:{}:{}",
                self.deployment_epoch(deployment),
                deployment.name,
                deployment.address.to_lowercase()
            ),
        )
    }

    pub fn remove_deployment(&mut self, index: i32) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        if index >= self.deployments.len() {
            return false;
        }
        let removed_id = self.deployment_id(index);
        let removed = self.deployments.remove(index);
        let key = deployment_key(&removed);
        let epoch = self.deployment_epoch(&removed);
        self.deployment_artifacts.remove(&(key.0, key.1, epoch));
        let mut detached = false;
        for doc in self.documents.iter_mut().filter(|doc| doc.kind == 0) {
            if let Some(target) = doc.contract_view.target.as_mut() {
                if target.deployment_id == removed_id && removed_id.is_some() {
                    target.deployment_id = None;
                    doc.contract_view.revision = doc.contract_view.revision.wrapping_add(1);
                    detached = true;
                }
            }
        }
        if !detached
            && self.current_contract_view().is_none()
            && self.address_input == removed.address
        {
            self.address_input.clear();
        }
        self.view_revision = self.view_revision.wrapping_add(1);
        if detached {
            self.notice = format!("Removed the {} deployment record. Open tabs retain their address as an attached target.", removed.name);
        }
        self.status_left = format!("Removed deployment {}", removed.name);
        true
    }
}
