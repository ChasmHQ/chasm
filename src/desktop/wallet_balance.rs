//! The active account and its balance on the project's own node, for the menu bar.
use super::{chain_tools, explorer_values, toolchain, AppData, DesktopState, MainWindow};
use ethers::types::U256;
use slint::{ComponentHandle, Weak};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHECK: Duration = Duration::from_millis(300);
/// Catches changes the app did not make, such as `cast send` from a terminal.
const REFRESH: Duration = Duration::from_secs(3);

/// Whose balance was read, and where. A balance is shown only while this matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    address: String,
    rpc: String,
    network_epoch: u64,
}

impl Source {
    fn current(state: &DesktopState) -> Option<Self> {
        (state.active && state.workspace_ready && !state.transition_pending() && !state.wallet_address.is_empty())
            .then(|| Self { address: state.wallet_address.clone(), rpc: state.rpc.clone(), network_epoch: state.network_epoch })
    }
}

/// At most six decimals, cut rather than rounded so it never shows more than there is.
fn six_decimals(wei: U256) -> String {
    let text = explorer_values::format_ether(wei);
    let Some((whole, fraction)) = text.split_once('.') else { return text };
    let fraction = fraction[..fraction.len().min(6)].trim_end_matches('0');
    match (whole, fraction) {
        ("0", "") => "<0.000001".into(),
        (_, "") => whole.into(),
        _ => format!("{whole}.{fraction}"),
    }
}

/// `9999.998765 ETH`, or nothing until the balance of this account is known.
fn label(state: &DesktopState) -> String {
    let Some((source, wei)) = &state.wallet_balance else { return String::new() };
    if source.address != state.wallet_address || source.rpc != state.rpc || source.network_epoch != state.network_epoch {
        return String::new();
    }
    let token = if state.network.is_local() { "ETH" } else { toolchain::native_token(state.fork_chain_id) };
    format!("{} {token}", six_decimals(*wei))
}

pub(super) fn render(ui: &MainWindow, state: &DesktopState) {
    let data = ui.global::<AppData>();
    data.set_wallet_short(chain_tools::short(&state.wallet_address).into());
    data.set_wallet_balance(label(state).into());
}

async fn read(source: &Source) -> Result<U256, String> {
    let value = chain_tools::call(&source.rpc, "eth_getBalance", serde_json::json!([source.address, "latest"])).await?;
    value.as_str().and_then(|raw| explorer_values::parse_wei(raw).ok()).ok_or_else(|| "The node returned no balance.".into())
}

#[derive(Default)]
struct Poll {
    busy: bool,
    /// What the last read was for, with the block, and when it started.
    last: Option<(Source, u64, Instant)>,
}

thread_local! { static POLL: RefCell<Poll> = RefCell::default(); }

/// Reads again as soon as the account, network or block changes.
pub(super) fn wire(ui: &MainWindow, state: &Arc<Mutex<DesktopState>>, runtime: tokio::runtime::Handle) -> slint::Timer {
    POLL.with(|poll| *poll.borrow_mut() = Poll::default());
    let weak = ui.as_weak();
    let held = state.clone();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, CHECK, move || {
        let (source, block) = {
            let state = held.lock().unwrap();
            let Some(source) = Source::current(&state) else { return };
            (source, state.block_number)
        };
        let due = POLL.with(|poll| {
            let mut poll = poll.borrow_mut();
            let fresh = poll.last.as_ref().is_some_and(|(last, at, when)| *last == source && *at == block && when.elapsed() < REFRESH);
            if poll.busy || fresh { return false; }
            poll.busy = true;
            poll.last = Some((source.clone(), block, Instant::now()));
            true
        });
        if due { refresh(&runtime, weak.clone(), held.clone(), source); }
    });
    timer
}

fn refresh(runtime: &tokio::runtime::Handle, weak: Weak<MainWindow>, held: Arc<Mutex<DesktopState>>, source: Source) {
    runtime.spawn(async move {
        let result = read(&source).await;
        let _ = slint::invoke_from_event_loop(move || {
            POLL.with(|poll| poll.borrow_mut().busy = false);
            let mut state = held.lock().unwrap();
            if Source::current(&state).as_ref() != Some(&source) { return; }
            // An unreachable node shows no balance instead of an old one.
            state.wallet_balance = result.ok().map(|wei| (source, wei));
            if let Some(ui) = weak.upgrade() { render(&ui, &state); }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balances_are_cut_to_six_decimals() {
        let shown = |wei: &str| six_decimals(U256::from_dec_str(wei).unwrap());
        assert_eq!(shown("0"), "0");
        assert_eq!(shown("1"), "<0.000001");
        assert_eq!(shown("1000000000000"), "0.000001");
        assert_eq!(shown("10000000000000000000000"), "10000");
        assert_eq!(shown("9999999999999999999999"), "9999.999999");
        assert_eq!(shown("1500000000000000000"), "1.5");
        assert_eq!(shown("2000000000000000001"), "2");
    }

    #[test]
    fn a_balance_is_shown_only_for_the_account_and_network_it_was_read_from() {
        let mut state = DesktopState::new(std::path::PathBuf::from("."), 1.0);
        assert_eq!(label(&state), "");
        state.use_anvil_key(0);
        let source = Source::current(&state).unwrap();
        assert_eq!(chain_tools::short(&source.address), "0xf39F…2266");
        state.wallet_balance = Some((source, U256::exp10(18)));
        assert_eq!(label(&state), "1 ETH");
        state.use_anvil_key(1);
        assert_eq!(label(&state), "");
        state.use_anvil_key(0);
        assert_eq!(label(&state), "1 ETH");
        state.network_epoch += 1;
        assert_eq!(label(&state), "");
    }
}
