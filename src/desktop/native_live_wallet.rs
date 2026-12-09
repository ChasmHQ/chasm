//! Local desktop-only review for an explicitly pinned native transfer.
//! No control, macro or AI callback is wired to these actions.

use super::live_wallet_service::{
    EndpointPin, LiveWalletService, ManualTransfer, PreparedDraft, SubmissionOutcome,
};
use super::session::DesktopState;
use super::{LiveWalletData, LiveWalletLogic, MainWindow};
use ethers::signers::Signer;
use ethers::types::{Address, H256, U256};
use slint::{ComponentHandle, Weak};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const ALIAS_PREFIX: &str = "CHASM_REMOTE_RPC_";
const CUSTOM_PIN_ALIAS: &str = "CHASM_REMOTE_RPC_CUSTOM";
type State = Arc<Mutex<DesktopState>>;

#[derive(Clone)]
enum EndpointSource {
    Environment(String),
    Custom,
}

impl EndpointSource {
    fn pin_alias(&self) -> &str {
        match self {
            Self::Environment(alias) => alias,
            Self::Custom => CUSTOM_PIN_ALIAS,
        }
    }

    fn still_current(&self, endpoint: &str, lookup: impl FnOnce(&str) -> Option<String>) -> bool {
        match self {
            Self::Environment(alias) => lookup(alias).is_some_and(|value| value == endpoint),
            // The submitted URL is held only by this draft; the draft generation
            // is invalidated on edits or when the endpoint source changes.
            Self::Custom => true,
        }
    }
}

fn resolve_endpoint(
    custom: bool,
    input: String,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Result<(EndpointSource, String), &'static str> {
    if custom {
        if input.is_empty() || input.len() > 4096 {
            return Err("Enter a custom HTTPS RPC URL (at most 4096 bytes).");
        }
        return Ok((EndpointSource::Custom, input));
    }
    if !alias_valid(&input) {
        return Err("Enter a CHASM_REMOTE_RPC_ environment variable name.");
    }
    let endpoint = lookup(&input).ok_or("The selected RPC environment variable is unavailable.")?;
    Ok((EndpointSource::Environment(input), endpoint))
}

#[derive(Clone)]
struct ReviewContext {
    workspace: PathBuf,
    workspace_epoch: u64,
    network_epoch: u64,
    wallet_generation: u64,
    wallet_source: Option<String>,
    from: Address,
    endpoint_source: EndpointSource,
    endpoint: String,
}

impl ReviewContext {
    fn matches(&self, state: &DesktopState) -> bool {
        state.active
            && state.workspace_ready
            && !state.project_opening
            && !state.workspace_busy
            && !state.folder_picker_busy
            && !state.security_confirmation
            && state.pending_workspace.is_none()
            && state.pending_keystore_delete.is_none()
            && !state.wallet_busy
            && !state.send_busy
            && state.live_wallet_review
            && state.workspace == self.workspace
            && state.workspace_epoch == self.workspace_epoch
            && state.network_epoch == self.network_epoch
            && state.wallet_generation == self.wallet_generation
            && state.wallet_source == self.wallet_source
            && state
                .live_wallet_signer_address()
                .and_then(|address| Address::from_str(address).ok())
                == Some(self.from)
    }

    fn guard(&self, held: &State, generation: &AtomicU64, expected: u64) -> bool {
        generation.load(Ordering::Acquire) == expected
            && held.lock().is_ok_and(|state| self.matches(&state))
            && self.endpoint_source.still_current(&self.endpoint, |alias| std::env::var(alias).ok())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Preparing,
    Reviewing,
    Submitting,
}

struct ReviewSession {
    phase: Phase,
    serial: u64,
    pending: Option<(LiveWalletService, PreparedDraft, ReviewContext)>,
}

impl Default for ReviewSession {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            serial: 0,
            pending: None,
        }
    }
}

fn clear_preview(ui: &MainWindow) {
    let data = ui.global::<LiveWalletData>();
    data.set_review_pending(false);
    data.set_review_host("".into());
    data.set_review_from("".into());
    data.set_review_to("".into());
    data.set_review_chain("".into());
    data.set_review_genesis("".into());
    data.set_review_nonce("".into());
    data.set_review_amount("".into());
    data.set_review_max_fee("".into());
}

fn phase_ui(ui: &MainWindow, phase: Phase) {
    let data = ui.global::<LiveWalletData>();
    data.set_busy(matches!(phase, Phase::Preparing | Phase::Submitting));
    data.set_can_cancel(phase == Phase::Preparing);
    data.set_review_pending(phase == Phase::Reviewing);
}

pub(super) fn render(ui: &MainWindow, state: &DesktopState) {
    ui.global::<LiveWalletData>().set_can_review(
        state.workspace_ready
            && !state.transition_pending()
            && state.live_wallet_signer_address().is_some(),
    );
}

fn report(weak: &Weak<MainWindow>, held: &State, message: &'static str) {
    if let Some(ui) = weak.upgrade() {
        ui.global::<LiveWalletData>().set_status(message.into());
        super::paint(weak, held);
    }
}

fn alias_valid(alias: &str) -> bool {
    let Some(suffix) = alias.strip_prefix(ALIAS_PREFIX) else {
        return false;
    };
    !suffix.is_empty()
        && suffix.len() <= 48
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn parse_amount(amount: &str) -> Option<U256> {
    if amount.is_empty() || amount.len() > 80 || amount.starts_with('.') || amount.ends_with('.') {
        return None;
    }
    let mut parts = amount.split('.');
    let whole = parts.next()?;
    let fractional = parts.next().unwrap_or("");
    if parts.next().is_some()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fractional.bytes().all(|byte| byte.is_ascii_digit())
        || fractional.len() > 18
    {
        return None;
    }
    let wei = ethers::utils::parse_ether(amount).ok()?;
    (!wei.is_zero()).then_some(wei)
}

fn parse_genesis(genesis: &str) -> Option<H256> {
    (genesis.len() == 66 && genesis.starts_with("0x"))
        .then(|| H256::from_str(genesis).ok())
        .flatten()
        .filter(|value| *value != H256::zero())
}

fn revoke(
    ui: &MainWindow,
    held: &State,
    session: &Arc<Mutex<ReviewSession>>,
    generation: &AtomicU64,
    status: &str,
) {
    let mut review = session.lock().unwrap();
    // A submit in progress must not be cancelled: the network may already have
    // received the one-shot transaction.
    if review.phase == Phase::Submitting {
        return;
    }
    review.serial = generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    review.phase = Phase::Idle;
    review.pending = None;
    held.lock().unwrap().live_wallet_review = false;
    drop(review);
    clear_preview(ui);
    phase_ui(ui, Phase::Idle);
    ui.global::<LiveWalletData>().set_status(status.into());
}

fn finish_without_ui(
    held: &State,
    session: &Arc<Mutex<ReviewSession>>,
    generation: &AtomicU64,
    serial: u64,
    phase: Phase,
) {
    let mut review = session.lock().unwrap();
    if review.serial != serial || review.phase != phase {
        return;
    }
    review.serial = generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    review.phase = Phase::Idle;
    review.pending = None;
    held.lock().unwrap().live_wallet_review = false;
}

pub(super) fn wire(ui: &MainWindow, state: &State, runtime: tokio::runtime::Handle) {
    let session = Arc::new(Mutex::new(ReviewSession::default()));
    let generation = Arc::new(AtomicU64::new(0));
    ui.global::<LiveWalletData>().set_custom_rpc_url("".into());
    render(ui, &state.lock().unwrap());
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let session = session.clone();
        let generation = generation.clone();
        ui.global::<LiveWalletLogic>().on_draft_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let idle = { session.lock().unwrap().phase == Phase::Idle };
            if idle {
                clear_preview(&ui);
                ui.global::<LiveWalletData>().set_status("".into());
            } else {
                revoke(
                    &ui,
                    &held,
                    &session,
                    &generation,
                    "Transfer draft changed. Review again.",
                );
            }
            super::paint(&weak, &held);
        });
    }
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let session = session.clone();
        let generation = generation.clone();
        ui.global::<LiveWalletLogic>().on_cancel_review(move || {
            let Some(ui) = weak.upgrade() else { return };
            revoke(
                &ui,
                &held,
                &session,
                &generation,
                "Live transfer review cancelled.",
            );
            super::paint(&weak, &held);
        });
    }
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let session = session.clone();
        let generation = generation.clone();
        let runtime = runtime.clone();
        ui.global::<LiveWalletLogic>().on_review(move |custom, input, chain, genesis, to, amount| {
            let chain = chain.to_string();
            let genesis = genesis.to_string();
            let to = to.to_string();
            let amount = amount.to_string();
            let (endpoint_source, endpoint) = match resolve_endpoint(custom, input.to_string(), |alias| std::env::var(alias).ok()) {
                Ok(resolved) => resolved,
                Err(message) => return report(&weak, &held, message),
            };
            let Ok(chain_id) = chain.parse::<u64>() else {
                return report(&weak, &held, "Enter a nonzero decimal chain ID.");
            };
            if chain_id == 0 || chain.starts_with('+') || chain.starts_with('0') && chain != "0" {
                return report(&weak, &held, "Enter a nonzero decimal chain ID.");
            }
            let Some(genesis) = parse_genesis(&genesis) else {
                return report(&weak, &held, "Enter the expected nonzero 32-byte genesis hash.");
            };
            let Ok(to) = Address::from_str(&to) else {
                return report(&weak, &held, "Enter a valid recipient address.");
            };
            let Some(value_wei) = parse_amount(&amount) else {
                return report(&weak, &held, "Enter a positive native amount with at most 18 decimals.");
            };
            let pin = match EndpointPin::new(endpoint_source.pin_alias().to_owned(), endpoint.clone(), chain_id, genesis) {
                Ok(pin) => pin,
                Err(error) => {
                    if let Some(ui) = weak.upgrade() { ui.global::<LiveWalletData>().set_status(error.to_string().into()); }
                    return;
                }
            };
            let service = match LiveWalletService::new(pin) {
                Ok(service) => service,
                Err(error) => {
                    if let Some(ui) = weak.upgrade() { ui.global::<LiveWalletData>().set_status(error.to_string().into()); }
                    return;
                }
            };
            let context = {
                let mut current = held.lock().unwrap();
                if current.transition_pending() || !current.workspace_ready || current.wallet_busy || current.send_busy {
                    Err("Finish the current desktop operation before reviewing a live transfer.")
                } else if let Some(from) = current.live_wallet_signer_address().and_then(|address| Address::from_str(address).ok()) {
                    let context = ReviewContext {
                        workspace: current.workspace.clone(), workspace_epoch: current.workspace_epoch,
                        network_epoch: current.network_epoch, wallet_generation: current.wallet_generation,
                        wallet_source: current.wallet_source.clone(), from, endpoint_source, endpoint,
                    };
                    current.live_wallet_review = true;
                    Ok(context)
                } else {
                    Err("Unlock a personal keystore before reviewing a live transfer.")
                }
            };
            let context = match context {
                Ok(context) => context,
                Err(message) => return report(&weak, &held, message),
            };
            let serial = generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            {
                let mut review = session.lock().unwrap();
                review.serial = serial;
                review.phase = Phase::Preparing;
                review.pending = None;
            }
            if let Some(ui) = weak.upgrade() {
                if custom {
                    ui.global::<LiveWalletData>().set_custom_rpc_url("".into());
                }
                clear_preview(&ui);
                phase_ui(&ui, Phase::Preparing);
                ui.global::<LiveWalletData>().set_status("Preparing the pinned transfer without signing…".into());
            }
            super::paint(&weak, &held);
            let weak_task = weak.clone();
            let held_task = held.clone();
            let session_task = session.clone();
            let generation_task = generation.clone();
            runtime.spawn(async move {
                let request = ManualTransfer { from: context.from, to, value_wei };
                let guard = || context.guard(&held_task, &generation_task, serial);
                let result = service.prepare(request, &guard).await;
                let cleanup_held = held_task.clone();
                let cleanup_session = session_task.clone();
                let cleanup_generation = generation_task.clone();
                let queued = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak_task.upgrade() else {
                        finish_without_ui(&held_task, &session_task, &generation_task, serial, Phase::Preparing);
                        return;
                    };
                    let mut review = session_task.lock().unwrap();
                    if review.serial != serial || review.phase != Phase::Preparing { return; }
                    if !context.guard(&held_task, &generation_task, serial) {
                        review.phase = Phase::Idle;
                        held_task.lock().unwrap().live_wallet_review = false;
                        phase_ui(&ui, Phase::Idle);
                        ui.global::<LiveWalletData>().set_status("Live wallet context changed. Prepare a new transfer.".into());
                    } else if let Ok(draft) = result {
                        let preview = draft.preview();
                        let data = ui.global::<LiveWalletData>();
                        data.set_review_host(preview.hostname.clone().into());
                        data.set_review_from(format!("{:#x}", preview.from).into());
                        data.set_review_to(format!("{:#x}", preview.to).into());
                        data.set_review_chain(preview.chain_id.to_string().into());
                        data.set_review_genesis(format!("{:#x}", preview.genesis).into());
                        data.set_review_nonce(preview.nonce.to_string().into());
                        data.set_review_amount(format!("{} wei", preview.value_wei).into());
                        let network_fee = preview.max_fee_per_gas * U256::from(preview.gas_limit);
                        data.set_review_max_fee(format!("{} wei network fee ({} wei/gas × {} gas); max total including amount {} wei", network_fee, preview.max_fee_per_gas, preview.gas_limit, preview.max_cost_wei).into());
                        data.set_status("Review the immutable transfer fields before signing.".into());
                        let expiry = draft.expires_in();
                        review.pending = Some((service, draft, context));
                        review.phase = Phase::Reviewing;
                        phase_ui(&ui, Phase::Reviewing);
                        let weak_expiry = weak_task.clone();
                        let held_expiry = held_task.clone();
                        let session_expiry = session_task.clone();
                        let generation_expiry = generation_task.clone();
                        slint::Timer::single_shot(expiry, move || {
                            let Some(ui) = weak_expiry.upgrade() else {
                                finish_without_ui(&held_expiry, &session_expiry, &generation_expiry, serial, Phase::Reviewing);
                                return;
                            };
                            let is_current = {
                                let review = session_expiry.lock().unwrap();
                                review.serial == serial && review.phase == Phase::Reviewing
                            };
                            if is_current {
                                revoke(&ui, &held_expiry, &session_expiry, &generation_expiry, "Transfer review expired. Prepare a new transfer.");
                                super::paint(&weak_expiry, &held_expiry);
                            }
                        });
                    } else {
                        review.phase = Phase::Idle;
                        held_task.lock().unwrap().live_wallet_review = false;
                        phase_ui(&ui, Phase::Idle);
                        ui.global::<LiveWalletData>().set_status(result.err().unwrap().to_string().into());
                    }
                    drop(review);
                    super::paint(&weak_task, &held_task);
                });
                if queued.is_err() {
                    finish_without_ui(&cleanup_held, &cleanup_session, &cleanup_generation, serial, Phase::Preparing);
                }
            });
        });
    }
    {
        let weak = ui.as_weak();
        let held = state.clone();
        let session = session.clone();
        let generation = generation.clone();
        ui.global::<LiveWalletLogic>().on_sign_and_send(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut review = session.lock().unwrap();
            if review.phase != Phase::Reviewing { return; }
            let serial = review.serial;
            let Some((service, draft, context)) = review.pending.take() else { return };
            let valid = context.guard(&held, &generation, serial);
            let signer = {
                let current = held.lock().unwrap();
                if !valid || !context.matches(&current) {
                    drop(current);
                    drop(review);
                    revoke(&ui, &held, &session, &generation, "Live wallet context changed. Prepare a new transfer.");
                    super::paint(&weak, &held);
                    return;
                }
                current.live_wallet_signer()
            };
            let Some(signer) = signer.filter(|signer| signer.address() == draft.preview().from) else {
                drop(review);
                revoke(&ui, &held, &session, &generation, "The selected personal signer changed. Prepare a new transfer.");
                super::paint(&weak, &held);
                return;
            };
            review.phase = Phase::Submitting;
            drop(review);
            clear_preview(&ui);
            phase_ui(&ui, Phase::Submitting);
            ui.global::<LiveWalletData>().set_status("Checking and sending this transfer once…".into());
            super::paint(&weak, &held);
            let weak_task = weak.clone();
            let held_task = held.clone();
            let session_task = session.clone();
            let generation_task = generation.clone();
            runtime.spawn(async move {
                let guard = || context.guard(&held_task, &generation_task, serial);
                let result = service.submit(draft, &guard, |tx| signer.sign_transaction_sync(tx).map_err(|_| ())).await;
                let cleanup_held = held_task.clone();
                let cleanup_session = session_task.clone();
                let cleanup_generation = generation_task.clone();
                let queued = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak_task.upgrade() else {
                        finish_without_ui(&held_task, &session_task, &generation_task, serial, Phase::Submitting);
                        return;
                    };
                    let mut review = session_task.lock().unwrap();
                    if review.serial != serial || review.phase != Phase::Submitting { return; }
                    held_task.lock().unwrap().live_wallet_review = false;
                    review.phase = Phase::Idle;
                    phase_ui(&ui, Phase::Idle);
                    clear_preview(&ui);
                    let status = match result {
                        Ok(SubmissionOutcome::Submitted(hash)) => format!("Transfer submitted. Public transaction hash: {hash:#x}"),
                        Ok(SubmissionOutcome::Unconfirmed(hash)) => format!("Submission status unknown. Do not retry automatically. Public transaction hash: {hash:#x}"),
                        Err(error) => error.to_string(),
                    };
                    ui.global::<LiveWalletData>().set_status(status.into());
                    drop(review);
                    super::paint(&weak_task, &held_task);
                });
                if queued.is_err() {
                    finish_without_ui(&cleanup_held, &cleanup_session, &cleanup_generation, serial, Phase::Submitting);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_alias_requires_approved_environment_namespace() {
        assert!(alias_valid("CHASM_REMOTE_RPC_TEST"));
        assert!(!alias_valid("OTHER_RPC_TEST"));
        assert!(!alias_valid("CHASM_REMOTE_RPC_"));
        assert!(!alias_valid("CHASM_REMOTE_RPC_TEST-url"));
    }

    #[test]
    fn custom_rpc_does_not_resolve_environment_and_uses_the_same_url_policy() {
        let (source, url) = resolve_endpoint(true, "https://fixture.invalid/endpoint".into(), |_| {
            panic!("custom RPC must not read an environment alias")
        }).unwrap();
        assert!(matches!(source, EndpointSource::Custom));
        assert!(source.still_current(&url, |_| panic!("custom RPC must not consult the environment")));
        assert!(EndpointPin::new(source.pin_alias().into(), url, 11155111, H256::repeat_byte(1)).is_ok());
        assert!(EndpointPin::new(source.pin_alias().into(), "http://fixture.invalid/endpoint".into(), 11155111, H256::repeat_byte(1)).is_err());
        assert!(resolve_endpoint(true, String::new(), |_| None).is_err());
        assert!(resolve_endpoint(false, "https://fixture.invalid/endpoint".into(), |_| None).is_err());
    }

    #[test]
    fn environment_rpc_is_invalidated_if_the_alias_changes_or_disappears() {
        let original = "https://fixture.invalid/first";
        let (source, url) = resolve_endpoint(false, "CHASM_REMOTE_RPC_TEST".into(), |alias| {
            assert_eq!(alias, "CHASM_REMOTE_RPC_TEST");
            Some(original.into())
        }).unwrap();
        assert!(source.still_current(&url, |_| Some(original.into())));
        assert!(!source.still_current(&url, |_| Some("https://fixture.invalid/second".into())));
        assert!(!source.still_current(&url, |_| None));
    }

    #[test]
    fn amount_rejects_non_decimal_and_wei_precision_loss() {
        assert_eq!(parse_amount("0"), None);
        assert_eq!(parse_amount("0.0000000000000000001"), None);
        assert_eq!(parse_amount("1e3"), None);
        assert_eq!(parse_amount(".1"), None);
        assert_eq!(
            parse_amount("1.5"),
            Some(U256::from(1_500_000_000_000_000_000u64))
        );
    }
}
