# Live tests

**Disabled:** `run.py` and `profile_lifecycle.py` fail closed. Their historical flows
use fixed endpoints and do not yet prove child/listener ownership throughout the GUI
lifecycle. Do not run them against an existing desktop or node. The commands and flow
table below describe the old harness, not currently runnable or verified tests. The
mock-only `test_runner_safety.py` exercises its cleanup and fail-closed guards.

A separate ignored Windows test, `desktop::native_debugger::gui_e2e::native_offline_gui_in_owned_subprocess`, exercises start, stepping, breakpoint, memory inspection, evaluation, finish, a new session and cancellation through Slint callbacks, the gateway and native worker on a test-owned port-0 listener. It uses offline fixtures and a test-owned Job. It requires the staged native worker and an already installed `~/.solcx/solc-v0.8.28/solc.exe`, which it copies into its temporary workspace. It does not exercise Anvil, production bootstrap, a visual display, or a system installation.

`ui_flows.py` is the suite to run. It clicks through the real app and checks the results:

```bash
SLINT_EMIT_DEBUG_INFO=1 cargo test --locked --no-run
cargo build --locked
python tests/live/ui_flows.py            # every flow, a few minutes
python tests/live/ui_flows.py contract   # one flow
```

| Flow | Checks |
|---|---|
| `welcome` | start without a folder, cancel, a failed open, another project |
| `ai` | the recipes of the AI quickstart over the control API, with local approvals |
| `contract` | deploy, send, revert, debug tabs, storage, cheats, history, macro, then close and reopen |
| `demo` | the steps of the [demo guide](../../docs/DEMO.md) |
| `debugger` | the failing line and opcode are in view, small windows, floating panels |
| `debugger_views` | one click always opens the same debugger, whatever was hidden, arranged or saved before |
| `test_debugger` | choose a test, run it, break in a function, close it, and recover from a compile error |
| `menus` | every enabled row of *Panels* and *View* changes the page, and a second click undoes it |
| `complete` | Tab and function breakpoints in the consoles of both debuggers |
| `storage` | one entry of a mapping, and of a mapping of mappings |
| `navigation` | sidebar rows of open contracts, Read / Send / Try without sending, the result at 1360, 1100 and 900 px |
| `macros` | deleting a macro, with its question; adding steps, Run on a macro with a mistake, and what is kept after a restart |
| `pages` | every page and menu, compile errors, custom errors, 150% zoom |
| `keystore` | creates an encrypted keystore in the session folder |
| `busy_ports`, `no_foundry` | what happens when a port is taken or Foundry is missing |
| `foundry` | a Foundry project and Trusted Foundry Build |
| `fork` | a network profile that forks a second local Anvil on port 18545 |

`ux.py` drives the production UI headlessly: real pointer and key events, a real
Anvil, gateway and compiler, and PNG screenshots of each step. The window lives inside
the ignored test `desktop::ux_driver_tests::ux_session`, with a disposable workspace,
keystore and case folder. It refuses to start while port 3000 or 8545 is taken. Build
the test binary with `SLINT_EMIT_DEBUG_INFO=1` (elements are found by accessible name),
then use `Session` from your own script, as `ui_flows.py` does. It renders in
software, so it does not cover the native window, the GPU renderer or screen readers.

End-to-end flows that drive a real Chasm window through the local control
API. `cargo test` does not run them: they need a debug build, Foundry in PATH,
port 8545 free and the fixture compilers installed. The fork flows use public RPCs, and `fork` also uses Sourcify. `CHASM_SKIP_FORK=1` skips `fork`, `networks` and `base_fork`; `toolchain` and `template` can still download missing libraries. Skipped flows return normally, so the runner's pass count alone does not establish fork coverage.

```bash
cargo build
python tests/live/run.py                 # default suite, excluding stress and base_fork
python tests/live/run.py revert history  # bank always runs first
python tests/live/run.py stress          # large fixtures and timing budgets; slow
python tests/live/run.py base_fork       # Base RPC (override with CHASM_BASE_RPC)
CHASM_SKIP_FORK=1 python tests/live/run.py
```

`run.py` copies `contracts/` to a temporary folder, starts
`target/debug/chasm` on it with `--control-token-file`, runs the flows in
`flows.py` in order and prints a table. Your own `.chasm/` folder is never
touched. The private-key check derives Anvil's public test key with `cast`, so no
key is stored here.

## Flows

| Flow | Checks |
|---|---|
| `bank` | deploy, deposit, trace, snapshot/revert; no query leaks the Anvil key |
| `revert`, `steps` | revert reason before sending; step into/over/out and their reverses |
| `history`, `timeline` | saved calls, Repeat/Debug/To macro; snapshots, cheats, revert to a point |
| `toolchain`, `template` | lock solc, install/use/remove a library, Test RPC without showing the URL; ERC20 template compiled and deployed |
| `call_jobs` | Send on a tab without a deployment fails with `not_ready` and starts no job; a real Send returns a `jobId` that finishes with a hash and lands in its own document |
| `bundle` | Two deposits add one block containing two transactions. After a deposit and a failing withdrawal, the flow compares the block height and Bank balance to their starting values. It checks automine after both runs. |
| `impersonate` | act as an address: refused without gas, deposit after a deal is from that address, history records it, a contract address works too |
| `palette`, `macro` | Ctrl+K; a macro built from form commands |
| `inline_deploy` | deploy from the contract tab, call and debug in five clicks |
| `panes` | trace panes dock, float and hide |
| `gas`, `locals` | gas profile per call and line; Solidity locals (`i`, `result`, calldata array) |
| `scenario` | two deposits as one session (`txs`, `tx 2`, storage carried over, one TX frame each), a watch stopping in each, a conditional opcode break, `compare` naming the differing slot |
| `storage_names` | `p balanceOf[owner]` before and after a deposit, `p owner`, `p luckyNumbers[1]`, named `writes`, `diff` with the balance change |
| `foundry_test` | a test in the workspace pauses at its first line, runs to a launch breakpoint, lists unresolved breakpoints and shows a compile error in Output |
| `captures` | offline replay saved to `.chasm/captures/`, uploaded and replayed |
| `call_tree` | keeper → token frames with outcomes, per-frame args, entry and opcode breaks, an attached ABI naming code Chasm did not build |
| `external_build` | a via-IR, optimizer, no-metadata contract with an immutable, deployed by `cast`, maps to source with matching `[compiler]` settings |
| `foundry_import` | a via-IR build in another folder, added as an import, maps to source with args and `p total` from its layout; a missing folder is refused |
| `build_source` | Auto follows `foundry.toml`; a duplicate library names both copies |
| `revert_explained` | a keeper revert names `MiniToken.transfer` and its custom error; an oversized deploy names EIP-170; unsent calls trace through the API |
| `fork` | mainnet fork, real transaction replay matches the receipt, Sourcify source; USDC imported by address as a proxy with its implementation's ABI, `name()` read through it |
| `networks` | named profiles: switch with preflight and resume, per-network History and imports, Source mode with `ChainIdProbe`, a refused bad RPC, and a Sepolia check; needs the public RPC |
| `base_fork` (only when named) | Base source chain ID, automatic OP Stack mode, WETH read and unsigned trace, OP deposit transaction decoding |
| `stress` (only when named) | 20-field form, 200k-step trace, 30 deployments, 500 History rows, 128-step macro, three zooms |

The table describes assertions in `flows.py`, not results from a particular run. The `bundle` flow does not query the transaction pool or mine a later block to check for leftover sends. `src/desktop/macro_runner_tests.rs` covers an unconfirmed rollback with a mock backend, not a live node failure.

`python tests/live/profile_lifecycle.py` checks profile persistence on Windows. It starts a disposable upstream Anvil with chain ID 11155111 on loopback, pins the fork to a known block, and waits for a new workspace ID after each switch. It verifies the anchor hash, marker removal, isolated balances, and an edit just before closing the window. A second profile follows `latest`; the test advances the upstream head and checks that the overlay restores balance and storage without changing the new head or invalidating new receipts. It does **not** require or test the public Sepolia RPC. Forced termination is not a graceful close.

`CHASM_STRESS_SHOTS=<folder>` saves a screenshot of each view per zoom.
