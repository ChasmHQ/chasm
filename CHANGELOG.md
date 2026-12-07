# Changelog

## Unreleased: native desktop app (branch `UI`)

Chasm is now a native Rust + Slint desktop app. The Axum + React web UI,
the `ui/` folder and the npm build are gone.

### Workspace
- Contract tabs now show whether an instance is attached, how to deploy or attach one, reasons a call cannot start, and the original context of the last result. Debugging a result or failed call uses its owning document rather than the currently active tab or global last transaction.
- Workspace build status is tracked separately from its label. A failed or in-progress compile leaves prior data available for inspection but blocks artifact-dependent actions; verified imports are also temporarily blocked when the build is not ready, and names with ambiguous provenance may remain blocked for the session.
- Explorer formats wei using uint256 precision and distinguishes unmined transactions, missing receipts, receipt errors and unknown status. Panel controls use distinct icons and hover tooltips; disabled controls cannot be activated by retained keyboard focus.
- Import addresses are validated before cache paths are formed, and an unreadable or corrupt import list is not overwritten by a new import. An import completion is discarded if its workspace, network epoch or source chain changed. Checkpoints with incomplete fork anchors or a different execution chain ID are held rather than overwritten. Artifact identity is tracked for calls and deployments made in the current session, but checkpoint persistence, name-based layout/trace provenance and cache ownership are not fully resolved. Restored deployments without proven identity need the user to select an artifact and attach the address again. Restored v2 checkpoints are updated in place; only legacy v1 or partially restored checkpoints are held, keeping their bytes. Closing or switching a held profile warns and needs a second close to leave without saving. Close, reopen and project switch save the running network before quitting; a failed save keeps the project open. Checkpoint writers take an OS file lock, so a second Chasm instance saving the same profile is refused; an external writer that ignores the lock is not covered. Leaving a held profile writes `state.candidate-*.json` beside the checkpoint and reports the path; it is not restored automatically.
- Closing the window normally saves the current profile before stopping Anvil. A failed dump or an unverified fork identity does not replace a good checkpoint. A rejected checkpoint moves to a sibling archive; a clean fork requires local confirmation. The one-use switch marker expires once a node is ready.
- Local and unidentified networks no longer list another chain's verified imports. History's Sends and Failures filters use the active network. Local trace recordings no longer overwrite an existing file when transaction hashes repeat. A control client can still send a three-field context; a supplied network key must match.
- **Per-network state** (Workspace > Network, `network.switch {mode: resume | fresh}`): switching away saves the running network's state under `.chasm/networks/<id>/` — the node's `anvil_dumpState`, its deployments with their bound tabs, and the signer *choice* (a dev-key index or an impersonated address; keys and keystores are never written). Switching back with **Resume** restores the chain state, deployments, tabs and signer when the saved identity matches the node, and pins a revertable *Restored from the previous session* point on the Timeline. A saved state from another chain starts clean with a notice and its files are kept. A `latest` fork that advances can resume accounts after both anchors are verified; the Timeline labels the partial restore. **Clean fork** archives the profile's checkpoint and always needs local approval, even at Full tier.
- **Data is tagged with its network.** History entries, saved traces, imports and macro definitions record `profile:chain:block`; the API `context` carries it too, so captures identify their network. History filters to the active network by default with *All networks*, and Repeat / Debug / To macro are refused for entries recorded on another network, with the reason. A trace file name carries its network (`mainnet-21000000-0x…json`), so two networks never overwrite each other and `compare` accepts a bare transaction hash when it identifies a single recording; opening a saved trace reads Sourcify's cache for the **recorded** chain, not the one that runs now, and a trace recorded on another network only trusts a bound contract tab when its code actually matches. Imports load for the forked chain only, get chain-suffixed names when two chains collide, and boot warns when an imported address has no code at this fork point. Macro definitions are stamped with the network they were first validated on; validation warns — never blocks — when the macro runs on another network.
- **Network profiles** (Workspace > Compiler and libraries > Network, `network.list/save/remove/switch`): named fork targets stored as `[[networks]]` in `.chasm/chasm.toml` instead of one `[network]` entry. The old single setting migrates to an active profile `fork-1`; a profile can keep its provider URL in an env var (`fork_url_env`), so a key never lands in the file — UI and API show hosts only. **Switch** tests the target RPC before anything is torn down: a refused test changes nothing, and a target that never boots falls back to the previous network with a banner notice. `toolchain.state.network` reports the active profile, the saved profiles (hosts only, with whether each has saved state) and a stable `key` (`profile:chain:block`).
- **Chain id Source mode** (`chain_id_mode = "source"`) runs the workspace node with the forked chain's own id, so EIP-712 domains and `block.chainid` behave as on the real chain. Every signing guard compares the node against that id instead of 31337, and the receipt checks accept it. In Source mode only the public Anvil dev keys and *Act as an address* may send: personal keystores are blocked, because a signature with the real chain id would be valid on the real network. A Local profile whose forked chain also uses 31337 blocks keystores the same way. `network.save` keeps a saved profile's chain id mode when a client omits the field, so an older client cannot silently downgrade it, and the signing guard refuses chain id 0 and re-checks the node right before an impersonated send. The identity probe now always prefers an Anvil fork's anchor block, so two reads of one node cannot disagree when a public RPC intermittently drops block 0. A yellow banner shows the mode in the status bar and Wallet.
- **OP Stack forks** use Anvil's Optimism mode automatically for Base, Optimism and their Sepolia networks. Profiles can override `optimism` or pin a `hardfork`; the switch preflight rejects incompatible combinations. Test RPC and traces describe OP fee and Arbitrum ArbOS limitations. Holesky is recognized as an Ethereum chain; the offline engine remains mainnet-only.
- **Resume across an advancing `latest` fork** restores saved accounts but leaves Anvil's new head, block history and receipts intact. If either fork anchor cannot be verified, Chasm holds the checkpoint without overwriting it. Accounts are overlaid on the new fork, not merged with upstream values.
- A fork whose source chain id cannot be read now retries, and if it still fails the boot continues with a "source chain unknown" banner offering **Retry** — import, Sourcify and the chain name wait for it instead of failing silently.
- A `.chasm/chasm.toml` that cannot be parsed refuses to open the project with a clear message instead of silently booting a local chain.
- Trace completions are dropped when a revert or a network change happens while a trace records, and the trace tasks survive a reopened project (the runtime handle is replaced on every reopen).
- **Macro bundle mode** (toolbar *Bundle*, `macros.bundle {enabled}`) groups consecutive sends and requests a mine per group; transactions remain separate and a shared block for the entire run is not verified. On failure the runner requests automine restoration and a snapshot revert. A matching head and acknowledged revert do not prove every state component or the pending pool was restored; unknown results remain unknown. Raw report `bundle` uses a `chasm.macro-bundle.v2` schema wrapper with an `outcome` field; variants include `mining_unconfirmed`, `revert_acknowledged_head_matched` and `revert_unconfirmed` in place of the older rollback labels. Consumers of the previous raw shape must migrate; this does not change the separate `RunStatus::RollbackFailed` status.
- **Act as an address** (Wallet, `wallet.impersonate {address}`): the owned workspace node can use a test sender for sends, deployments and macros without a private key. The same node checks apply as for signed sends, including chain ID 31337. The sender needs ETH for value and gas. `app.state.wallet.impersonated` identifies the mode; History records the sender. This local behavior is not evidence of signing authority on the source chain.
- A macro result says what reached the chain: how many transactions were confirmed (each separately, so the run is not atomic), what stays applied when it stops early, unknown submissions, and whether a revert was verified. A dry run says that nothing was sent and that it does not simulate the writes.
- Rate-limited public RPCs: the fork node retries with backoff (`--retries 8 --fork-retry-backoff 1000 --timeout 45000`), and Chasm's own upstream reads (Test RPC, Sourcify, replay block lookup) retry HTTP 429/503 following `Retry-After`, at most 5 attempts and 20 s of waiting. Sends are never retried.
- `toolchain.state.network` states both chain ids: `sourceChainId` (the forked chain) and `executionChainId` (31337, where workspace transactions run and are signed), with a note on `block.chainid`.
- The offline engine's workspace build-info is built with the same build source, settings and **locked solc** as the workspace, and records them (`chasmSettings`). Independent roots can compile with different solc versions, but the offline worker still needs one build-info unit. If several are required, the workspace build-info path reports the versions rather than selecting a unit per artifact.
- `locals` says why there are none: code that matches no build, Sourcify source without an AST, a step without source mapping, or a via-IR/optimized build.
- **Open verified contract** (Explorer, `contracts.import`): on a fork, a verified Sourcify response with a usable name and ABI opens a bound tab, with storage layout when available. For a recognized proxy, calls target the proxy while the ABI comes from the implementation. Reopening uses the cache; import does not independently match the provider's bytecode to the deployed code at the selected block.
- Attach and import detect EIP-1967 (implementation and beacon), legacy OpenZeppelin and EIP-1167 clone proxies; Details names the implementation while calls still go to the attached address.
- Send and Simulate say why they cannot run (`sendBlockReason`), and the button, `contracts.view` and the call itself use one check. Through the API a refused call fails with `not_ready` instead of reporting completed; an accepted one returns its `jobId`, and `jobs.list` gives that job's document, summary and transaction hash.
- Native workspace with an activity rail (Contracts, Explorer, Converter, Macros, Debugger), dockable panes, saved layouts and Chasm-styled scrollbars.
- An undeployed contract tab shows its constructor form and deploys in place; the tab then binds to the new address.
- Request editor with one field per ABI parameter, wei/gwei/ether units and an *ether to wei* helper. Response in a side pane with Simple, raw JSON and trace views.
- The function tree sits in the sidebar; functions are collapsible and highlighted by whole row.
- Fields keep focus while typing (request, constructor and macro forms).
- A Send that would revert is stopped before signing and shows the decoded reason. *Debug this call* opens the failing line.
- Storage lists every state variable with its decoded value, plus mapping-key and raw-slot readers.
- Known addresses (Anvil accounts, signer, deployments) and function selectors are named everywhere.
- Ctrl+K / Ctrl+Shift+P command palette.
- Notices offer the next step, and empty views say what to do.

### Debugger
- Foundry tests reconstruct the built-in cheat handler and environment overlay between tests; custom handlers and command executors must support resetting for a fresh test. The synthetic isolation fixture does not establish rollback of external effects.
- Native clients can negotiate `chasm-execution/1` to distinguish terminal success, revert and known halt/out-of-gas reasons. A caught internal revert is diagnostic, not the terminal outcome; legacy clients can continue without the extension.
- Native local/Foundry reset fails closed when a fresh chain cannot be reconstructed. Fork execution errors invalidate the session and clear stale GUI snapshots; metadata RPC responses are bounded to 8 MiB. Worker cleanup failures are reported as unconfirmed rather than silently treated as success. Built-in `vm.setEnv` writes are scoped to a session, with a dynamic process-environment fallback for keys not set there.
- The separate Anvil replay-node path for recorded tracing is temporarily disabled: binding and releasing a port did not prove the endpoint belonged to the spawned child throughout requests. Offline capture replay is separate.
- The legacy live GUI test entry points are disabled until their endpoints and child ownership are isolated. Synthetic tests and a staged bundle do not establish full GUI/Anvil lifecycle coverage or a real installation.
- The standalone debugger's command, worker and MCP gates check the narrowly documented safety differences against the frozen Python references; strict legacy diagnostics still expose those differences instead of claiming byte-for-byte parity.
- The desktop defaults to the bundled Rust worker for Foundry, offline capture, replay and fork modes, and `chasm cli ...` opens the native terminal debugger. Both use the source snapshot in `native-debugger/`; their live sessions remain separate. The legacy Python worker and `.py` drivers still require Python when explicitly used; a missing native worker does not silently fall back.
- The offline/Foundry GUI uses the terminal debugger's stepping keys (`F5` continue, `F6` finish, `F7` step line, `F8` next line, `F9` breakpoint, `F10` step opcode). Tab completes debugger commands and `info` topics in the terminal TUI, not the line-oriented console.
- Recorded node tracing remains a separate read-only path, including backward navigation. It is not REVM reverse execution; replay fidelity depends on the network, hardfork, state and witness. Native integration has synthetic gateway and terminal gates, but it is not a claim of complete 1:1 parity, historical-mainnet validation or tested installation on every platform.
- The desktop and offline engine share this repository; neither needs an adjacent checkout. The native executables come from `native-debugger/` in development or the installed payload, while `debugger/` retains offline fixtures and the optional legacy worker.
- Step debugger for any transaction or call on the project node, mapped to source through solc source maps.
- Step into, over and out, and single instructions, each with a reverse step; internal function calls nest correctly.
- Breakpoints, opcode search, and a Variables tab with decoded arguments and named storage writes.
- Resizable, hideable and compact panes that also float or dock like any other pane, a sevm-style layout preset, and a sevm-style console (`s`, `n`, `si`, `fin`, `c`, `rc`, `b`, `p`, `x`, `sload`, `find`, `args`, `writes`).
- Call tree in the Calls tab and console (`calls`, `frame n`). Arguments decode per frame with matched, attached or unique workspace ABIs. Breakpoints by pc, opcode and frame entry.
- A reverted trace names the frame where the failure started and decodes its custom error from any known ABI. Failed deploys are debuggable and name the EIP-170/3860 size rules. `debugger.trace` traces unsent calls.
- Solidity locals of the function at the cursor (Variables tab, console `locals`).
- **Scenarios**: several transactions (a list of hashes or a macro run) open as one session with storage carried over; `txs` and `tx <n>` move between them.
- Conditional breakpoints (`b op SSTORE if $1 > 100`, `b if depth == 2`), watchpoints on variables and slots, `nexti`, and `compare` against a saved trace (first divergence, then named storage and balance differences).
- **Foundry tests** in the offline engine take breakpoints before the first step and can run straight to the first one. An Output tab shows compile errors, which breakpoints were set, and why a run ended without stopping.
- **Foundry builds from another folder** map in the debugger without recompiling: Compiler and libraries > *Foundry builds for the debugger* reads a project's `out/` artifacts (code, source map, ABI, AST, storage layout).
- State variables by name at any step: `p balanceOf[0x…]`, nested mappings, array elements and struct members. The state before the execution is read when the trace is recorded and saved with it. `diff` lists every named slot and balance the execution changed. Writes undone by a reverting frame are marked, and DELEGATECALL writes land in the caller's storage.
- Gas profile per call frame and per source line (Gas tab, console `gas`).
- Offline-engine replays are saved as captures in `.chasm/captures/` and reopen offline.
- Traces are saved under `.chasm/traces/` and reopen without the node.

### Chain
- Explorer lists the 100 latest blocks and transactions; Investigation moved inside it.
- Project History (`.chasm/history.jsonl`) of every Send and Simulate, with Repeat, Debug and To macro.
- Timeline: a snapshot before every Send, Deploy and cheat, with *Revert to here*.
- Local chain cheats: time, blocks, balance, nonce, storage slot and code.
- Fork a live chain at the latest or a chosen block (chain id stays 31337), from public RPC presets or any URL. The status bar names the forked chain.
- Verified contracts on a fork show their source in the debugger, from Sourcify, cached per project.
- **Test RPC** in Network checks a fork URL before it is saved: chain id, head, the fork block, block 0 and state at the fork block, one line each. Only the host is shown.
- An RPC that prunes block 0 still forks: the identity pins to the fork block instead of the genesis block.
- A separate-node replay of a real fork transaction was added; it is currently disabled pending endpoint-ownership guarantees, as noted above.

### Project
- Build source: Auto uses `foundry.toml` (remappings and solc settings via `forge config --json`) when present, else `.chasm/chasm.toml`; never both. A duplicate-library compile error names both copies and their remappings.
- Compiler: auto per-file pragma, or one solc version locked in `.chasm/chasm.toml`, plus optimizer, runs, via-IR, EVM version and metadata hash. The debugger matches deployed code across immutables, linked libraries and builds without a metadata hash.
- Library manager for OpenZeppelin, OpenZeppelin Upgradeable, forge-std, Solmate and Solady, installed once into `~/.chasm/lib`. Missing imports are flagged.
- New contract from an ERC20, ERC721 or Ownable template (OpenZeppelin v5).
- Macros can be built from a form as well as JSON.

### AI control
- Opt-in local API and MCP server with Limited, Partial and Full tiers.
- No tier can read private keys, mnemonics, passwords or signed payloads. Sensitive actions need local approval.

### Fixes
- Local chain, config, keystore and layout persistence bugs.
- Macro, panel and debugger ownership bugs in the native workspace.
- Clipped UI, em dashes, edge contrast and the grip glyph.

### Development
- `CLAUDE.md` rewritten for the native app. Finished plans moved to `docs/archive/`.
- `[profile.dev] debug = "line-tables-only"` lowers the peak build memory.
- Builds and tests have no warnings.
- End-to-end flows in `tests/live/` (`python tests/live/run.py`), and a stress flow (`run.py stress`) with timing budgets.
