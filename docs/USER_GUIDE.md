# User guide

What each part of Chasm does, and its limits. For installation see the
[README](../README.md); for the debuggers see [DEBUGGER.md](../DEBUGGER.md);
for AI clients see [AI_CONTROL.md](../AI_CONTROL.md).

## Contracts
- **Templates.** *New contract from template* writes an ERC20, ERC721 or Ownable contract on OpenZeppelin v5 and recompiles; if OpenZeppelin is not mapped, the notice links to the library manager.
- **Foundry projects build as Foundry does.**
  - With `foundry.toml`, Chasm uses the project's own remappings and compiler settings, as `forge config` resolves them.
  - *Build source* in Compiler and libraries switches between Auto, Foundry and Chasm.
  - The two sources are never mixed.
  - Two copies of one library name both paths and the remapping that brought each.
- **Zero-config compile.** Chasm finds the Solidity files in the folder and compiles them with `foundry-compilers`; no `foundry.toml` is needed. If the latest workspace compile fails or is in progress, prior artifacts are retained for inspection but artifact-dependent actions are blocked until a successful build.
  - Verified imports are also temporarily blocked when the workspace build is not ready. The current name-based provenance guard can keep an import blocked after recompile when identity is ambiguous; saved imports and drafts are not deleted. Artifact identity is tracked for deployments created in the current session, but older checkpoints do not contain that identity. For a restored deployment without proven identity, select an artifact and attach the address again before artifact-dependent actions can proceed. Restored v2 checkpoints are updated in place; a checkpoint in the legacy v1 format, or one restored only partially, is held so its files keep their bytes. Closing or switching such a profile warns first and needs a second close to leave without saving. Closing, reopening and switching projects save the running network before the window quits; a failed save keeps the project open. Checkpoint writers take an OS file lock, so a second Chasm instance saving the same profile is refused. Leaving a held profile writes `state.candidate-*.json` beside the checkpoint and reports the path; that file is never loaded automatically.
- **Deploy in place.** An undeployed tab shows its constructor form and an Attach shortcut. Bind a deployment or attach an address before calling; entering an address alone does not bind the tab or verify that its code matches the ABI. Send and Try without sending report why they cannot start, or start a job associated with that contract so you can open another page. A result shows its original contract, function, target and pinned block; Debug uses that result's contract rather than another one that is open.
- **Request editor.**
  - One field per ABI parameter.
  - Values in wei, gwei or ether, with an *ether to wei* helper for amount fields.
  - View and pure functions have *Read*. Other functions have *Send* and *Try without sending*, which runs the call on the node and changes nothing.
  - A result starts with what happened and what came back. *Show details* has raw JSON, the call trace, Copy and Save. In a narrow window the result is below the inputs.
- **Getting around.** The icons on the left switch pages. The sidebar lists what is on the page: contracts, deployments with their functions, and under *Also open* every other open contract, such as an address attached in Details. Inputs and results are kept when you leave a contract. Tabs only switch between parts of the page in view.
- **Readable reverts.** A Send that would revert is stopped before signing and shows the decoded reason (`Error`, `Panic` or a custom error). *Debug this call* opens the failing line.
- **Storage by name.**
  - Every state variable is read and decoded from the compiler's storage layout.
  - *Read key* opens key fields under a mapping, one per level, and shows the entry's value there. A raw slot reader sits below.
- **Known addresses are named everywhere.** Anvil accounts, your signer and each deployment show by name.

## Debugger
- **Step debugger** for transactions and calls the project node can trace:
  - step into, over and out, and single instructions, each with a reverse step;
  - breakpoints and opcode search;
  - Solidity locals where the build's AST and recorded stack allow reconstruction;
  - a gas profile per call and per source line.
- **Variables.**
  - The call's decoded arguments.
  - Every storage write by variable name, with its old and new value. Mapping keys and array indexes are recovered from the trace.
- **sevm-style console**, with Tab completion for commands, variables, mapping keys, lines, functions and opcodes:
  - `s`, `n`, `si`, `fin`, `c`, `rc`;
  - `b 28`, `p stack[0]`, `x 0x40`, `sload 0`, `find SSTORE`, `args`, `writes`, `locals`, `gas`;
  - `p balanceOf[0xf39F…]`, `p position.amount` at any step, and `diff` for the whole state change, without `cast index`;
  - `b deposit` or `b Vault.deposit` stops each time that function is entered;
  - `b op SSTORE if $1 > 100`, `watch balanceOf[0x…]`, several transactions in one session (`tx 2`), and `compare` against a saved trace.
- **Panes float and dock** like any other pane; *Panels > Step debugger layout* lays them out like the sevm TUI. Panel controls distinguish undock, return to dock, position and hide; closing a floating panel window returns that panel to its previous dock location.
- **Test debugger** for Foundry tests: open *Foundry test or capture*, choose the file and the test, tick *I trust this project* and press **Start test**. **Stop and close** returns to the form. It uses the step debugger's keys.
- **Captures** from the test debugger are saved in `.chasm/captures/` and replay without the network. The native debugger can report terminal revert and known halt/out-of-gas reasons; a caught internal revert is not a terminal failure.
- **Foundry test isolation.** Built-in cheat state and the session environment overlay are recreated between tests. Reset of an active local/Foundry session is still refused when a fresh session cannot be reconstructed safely.
- **Saved traces** in `.chasm/traces/`. They reopen without the node.
- See [DEBUGGER.md](../DEBUGGER.md).

## Chain
- **Timeline.**
  - Use *Snapshot now* before a change you may want to undo. Send, Deploy and chain edits also attempt to record checkpoints. Look for the checkpoint in Explorer > Timeline before relying on it.
  - Timeline keeps up to 200 points for this node session. A successful revert consumes the chosen snapshot and later ones. Reopening a project or restarting the node does not restore those checkpoints.
- **Cheats.** Advance time, set the timestamp, mine blocks, and set an address's balance, nonce, storage slot or code.
- **Explorer.**
  - The newest 100 blocks and transactions; search finds older ones.
  - Function selectors are named.
- **History.**
  - Every Send and Simulate is saved per project.
  - *Repeat* refills the request, *Debug* opens the trace, *To macro* adds it as a macro step.
- **Fork a live chain** at the latest or a chosen block: pick Ethereum, Base, Arbitrum, Optimism, Polygon or Sepolia, or paste any EVM RPC. Saved fork targets are **named network profiles** (Workspace > Network): switch between them with a preflight, and a target that never boots falls back to the network that ran before. A profile can keep its provider URL in an env var so keys stay out of `.chasm/chasm.toml`.
  - **Each network keeps its own state.** A switch or normal window close saves the node state, deployments, bound tabs and signer choice under `.chasm/networks/<id>/`. A forced exit does not save. On a fork with unknown identity, Chasm leaves the last checkpoint untouched; retry the chain lookup and reopen the project before resuming it. A confirmed *Clean fork* moves the old checkpoint aside rather than deleting it. Keystores must be unlocked again. A fork at the same block and execution chain ID restores its full checkpoint. When a `latest` fork advances, Resume verifies both fork anchors against the upstream and restores accounts only. This overlays saved balances, code, nonces and storage on the new fork; it does not merge newer upstream values or restore old blocks and receipts. Pin a block to reproduce the original chain state.
  - A profile can run with the **source chain id** instead of 31337, so `block.chainid` and EIP-712 domains behave as on the real chain. Personal keystores are then blocked: only Anvil dev keys and *Act as an address* may send, because a keystore signature would be valid on the real network. The same applies to a Local profile whose forked chain itself uses 31337, where the local id is no protection. A yellow banner says so in the status bar and Wallet.
  - **OP Stack mode is automatic** for Base, Optimism and their Sepolia networks. Set `optimism = false` in the profile to opt out, or `optimism = true` for another OP Stack chain. An optional `hardfork = "..."` pins an Anvil hardfork name for the selected mode. Both fields can be set in `.chasm/chasm.toml` or via `network.save`. OP Stack replays do not reproduce L1 data fees; Arbitrum forks do not emulate ArbOS or its L1 block numbering. Ethereum, Sepolia and historical Holesky profiles are recognized as Ethereum; generic EVM forks show compatibility warnings. The test debugger still supports Ethereum mainnet only.
  - Verified contracts can show source fetched from Sourcify. Replay of a pasted real-chain transaction is temporarily unavailable, as described below.
  - The workspace defaults to chain ID 31337. The separate Anvil replay-node path for real-chain transactions is temporarily disabled until endpoint ownership can be guaranteed; offline capture replay remains separate.
  - In Explorer, **Open verified contract** imports an address from Sourcify on the source chain. If Chasm recognizes a proxy at the local head, it uses the implementation's ABI but calls the entered address. Source and layout depend on what Sourcify supplies. The import records ABI provenance, not proof that the ABI matched local bytecode at a particular block.
  - Test RPC, Sourcify lookup and replay block lookup retry HTTP 429/503 with bounded backoff. This does not cover every RPC read or retry a transaction submission.
  - **Test RPC** checks the URL first (chain, head, fork block, archive state) and shows only its host.

## Inspect an event-provided RPC

For an authorized practice or CTF chain, set an environment variable whose name starts with
`CHASM_REMOTE_RPC_` **for the Chasm process**. Keep the URL out of the workspace and shared
scripts. Prefer HTTPS when the organizer supports it. Open **Tools > Investigation**
and find **Remote RPC**. Enter only the variable name and the expected decimal chain ID
from the organizer. Inspect
`latest` or a block number; account inspection also requires a public 20-byte address.
The reply shows the host and pinned chain/block identity, not the URL. This view does not
save the result as a capture, change the workspace node, or send transactions. An endpoint that
cannot provide the genesis header is rejected rather than treated as a local Anvil node.

**Fork locally** is separate: it uses upstream state but executes against the workspace's own
Anvil. The Contract Send and Deploy actions still target only that node. A fork whose execution
chain ID is replayable still blocks personal keystores.

## Live Wallet preview

**Wallet → Live Wallet** is a separate, manual flow for transferring a native asset to an
ordinary address on an external EVM network (for example, Sepolia). It does not change the
workspace node or the read-only Investigation view. It does not support contract calls,
contract deployment, arbitrary data signing, dev signers, impersonation, or automation.

1. Unlock your own encrypted keystore in Wallet on your machine. Never enter a key in a
   command-line argument, RPC field, report, or control API.
2. Choose **Environment variable** and enter a `CHASM_REMOTE_RPC_…` alias, or choose
   **Custom RPC URL** and paste the endpoint in the masked input. Chasm clears that input
   when preparation begins and does not save the URL. Both choices require HTTPS with a DNS
   hostname on the standard port, without URL userinfo, query or fragment. Enter the expected
   decimal chain ID and genesis hash from a trusted source independent of the RPC. The node
   cannot choose these for you.
3. Enter the recipient and amount, then choose **Review live transfer**. Confirm the host,
   chain, addresses, amount, nonce and maximum cost. **Sign & Send** signs and attempts to
   broadcast exactly one transfer; cancel or re-review if anything differs from your intent.

A submitted hash is not a mined receipt. If the RPC outcome is **unconfirmed**, check the
public hash on that network before preparing another transaction. Chasm does not retry or
export the signed transaction. Use a trusted RPC: chain identity checks do not validate
all data reported by a node. Network access and approval tests use local fixtures, not live
transfers.

## Project
- **Compiler.** Auto can use different solc versions for independent source groups; dependent imports still need compatible pragmas. Debugger build-info uses the resolved build settings and compiler lock. The offline worker accepts one compilation unit: if the workspace produces several solc versions, use a compatible lock or supply a single build-info file. Matching bytecode can yield source lines even when locals are unavailable.
- **Libraries.**
  - OpenZeppelin, OpenZeppelin Upgradeable, forge-std, Solmate and Solady.
  - Each is installed once into `~/.chasm/lib` and mapped per project.
  - Missing imports are flagged with the fix.
- **Macros.** Choose a macro in the sidebar, or create one there. *Add step* puts a step after the selected one. *Run* checks the macro first; when something is wrong it opens that step and runs nothing. Changes are saved when you stop typing, unless the JSON is incomplete. The `⋯` beside the name has *Export JSON*, *Edit as JSON* and *Delete*, which asks first. *Try without sending*, under the arrow beside Run, is a dry run: it reads current state and skips writes and their dependent steps. An ordinary run sends separate transactions; a later failure can leave earlier changes in place. *Group sends in one block* (bundle mode) queues consecutive sends and requests one mine per group before the next non-send step or the end. It does not guarantee inclusion order, a single block for the run, or atomic execution. On failure after setup, Chasm attempts to revert its snapshot and checks the head. Check the run status, receipts and node mining state if rollback or automining is uncertain. See [Reading a macro result](../AI_CONTROL.md#reading-a-macro-result).
- **Ctrl+K** jumps to any deployed function, contract, transaction or view.
