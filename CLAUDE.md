# CLAUDE.md

Guidance for Claude Code when working in this repository.

## What Chasm is

A native desktop workbench (Rust + Slint) for smart contract development and
security work. It compiles a Solidity workspace, runs a local Anvil node it
owns, and lets you deploy, call, trace, step-debug, script (macros) and
inspect contracts. It can also fork a live chain and debug real transactions.

There is no web UI any more. The React/Vite app, `ui/`, the Axum API server
and the file watcher were removed. The only HTTP servers are:
- the debugger gateway on `127.0.0.1:3000` (another free port when that is taken), used internally by the test debugger;
- the opt-in local control API for AI clients.

## Build and run

Prerequisites: Rust, Foundry (`anvil`, `cast`, `forge`) in PATH, and Git (to install Solidity libraries).

```bash
# Build the native debugger payload for the same profile as the desktop.
(cd native-debugger && cargo build -p chasm-revm-debugger --bins --locked)
cargo build              # debug desktop build
cargo run -- ./contracts # open a workspace folder
cargo test               # Rust test suite; does not run the Python live desktop flows
python tests/live/ui_flows.py  # clicks through the real app (Windows); see tests/live/README.md
cargo build --release    # build the desktop release; build the payload with --release too
```

`chasm` opens the GUI; `chasm cli ...` launches the bundled Rust terminal debugger before
Windows detaches the GUI console. The debugger worker defaults to Rust. The old Python
worker is selected only by `--debugger-legacy-python` or `--debugger-python PATH`; a
missing native payload is an error, not an implicit Python fallback. A `.py` driver still
needs Python. Tests/fixtures that use Python do not make it a native-runtime dependency.

**Memory:**
- The generated Slint code for `ui-slint/main.slint` is one very large module.
- `[profile.dev] debug = "line-tables-only"` keeps a debug build around 7–9 GB.
- Full debug info needed over 11 GB.
- On a 16 GB machine, build with a few jobs (`-j 6`), and test with `-j 1` when memory is tight.

A running `chasm.exe` locks `target/debug/chasm.exe`; close it before building.

## Layout

```
src/
  main.rs            GUI launcher and `cli` routing; debugger backend selection
  native_payload.rs  trusted paths for the bundled native CLI and worker
  anvil.rs           Anvil process: local or fork, contained in a Windows job
  compiler.rs        foundry-compilers wrapper; storage layout; locked solc
  config.rs          .chasm/chasm.toml: remappings, [compiler], [network]
  debugger/          Rust gateway to the offline worker
  desktop/           the application (state, services, native views)
ui-slint/            Slint UI, one file per area (main, contract, trace, …)
contracts/           sample workspace (Bank.sol)
native-debugger/     Rust debugger workspace, native CLI/worker, separate Cargo lockfile
debugger/            legacy Python worker and REVM bridge, offline fixtures and tests
```

The desktop and native debugger have separate Cargo lockfiles. The native worker and
terminal debugger use the same `native-debugger/` source, but GUI and CLI sessions are
independent. Recorded node traces remain read-only and retain their own reverse-navigation
semantics; they are not evidence that REVM can execute backwards. Keep the JSONL
protocol, process isolation, existing fixtures and explicit legacy Python path working.
The Python environment (`uv sync --project debugger --locked`) is needed only for legacy
worker/oracle tests, not to run the native worker.

### `src/desktop`, by area

| Area | Files |
|---|---|
| App shell, render loop, project boot | `mod.rs` (`launch`), `boot.rs` (Anvil, gateway, saved state), `wire.rs` (callbacks), `render.rs` (`render`, `paint`), `session.rs` (`DesktopState`) and `session/` (deployments, compile report, `cast`, chain lookups, debugger client, settings) |
| Docking panes and layout | `layout.rs`, `panels.rs` |
| Contracts: requests, results, storage, deploy in place | `native_contract.rs`, `contract_service.rs` (signing, preflight, revert decoding), `call_result.rs`, `request_form.rs`, `storage_layout.rs`, `deployment.rs`, `templates.rs` (ERC20/ERC721/Ownable) |
| Explorer, History, Timeline | `chain_read.rs`, `history.rs` + `native_history.rs`, `chain_tools.rs` + `native_chain.rs`, `address_book.rs` |
| Step debugger (recorded traces) | `trace_debug.rs` (session, stepping, slot naming), `native_trace.rs` (record/save/render, fork replay node), `trace_console.rs`, `trace_locals.rs` (Solidity locals from the AST), `gas_profile.rs`, `sourcify.rs` (verified source on forks) |
| Test debugger (live sevm sessions) | `native_debugger.rs`, `debug_session.rs`, `debug_transport.rs`, `console.rs`, `captures.rs` (saved captures) |
| Macros | `macro_model.rs`, `macro_form.rs`, `macro_runner.rs`, `macro_backend.rs`, `macro_adapter.rs`, `native_macro.rs` |
| Compiler, libraries, fork (RPC presets, chain names) | `toolchain.rs` + `native_toolchain.rs` |
| Palette, notices | `native_palette.rs`, `notice_action.rs` |
| AI control API | `control.rs` (tiers, hub), `control_http.rs` (HTTP + MCP), `application.rs` (commands, queries, catalog), `native_control.rs` (runs commands on the UI thread) |
| Wallet | `keystore.rs`, `owned_node.rs`, `mutation_gate.rs` |

## Project files Chasm writes (inside the opened workspace)

All under `.chasm/`, which `.gitignore` excludes:
- `chasm.toml`: `[build] source` (auto, foundry or chasm; see `src/build_config.rs`), `remappings`, `[compiler] solc / optimizer / optimizer_runs / via_ir / evm_version / bytecode_hash`, `[network] fork_url / fork_block`.
- `history.jsonl`: every Send/Simulate (public addresses only).
- `traces/*.json`: recorded step-debugger sessions; they reopen without the node.
- `sources/<chain>/<address>.json`: Sourcify answers (verified or not) for forked contracts.
- `captures/*.json`: test-debugger replays (`chasm-fork-capture`), reopened offline.
- `desktop-settings.json`: the layout. Macro libraries live alongside it.

Libraries install once per machine into `~/.chasm/lib/<id>@<tag>` (git
shallow clone). solc binaries are managed by svm.

## Rules that must not break

- **Private keys never leave the wallet code.** No control-API command or query may return or accept a key, mnemonic, password or signed payload. `control.rs` has tests that every query is free of the Anvil key. Keep them passing.
- **Signing only against the owned node, chain id 31337.** Forks keep `--chain-id 31337` so a signed transaction is never valid on a real network. The debugger's replay node (`AnvilNode::start_replay`) keeps the real chain id but is only traced, never signed on.
- **Chain mutations hold the mutation gate** (`state.mutation_gate.try_acquire()`): deploy, send, snapshot, revert, cheats, macro runs.
- **Revert/Timeline:** a revert must call `apply_revert` / `revert_to_point` so deployments made after the snapshot are dropped and the network epoch advances.
- Provider error messages from RPC are untrusted; `contract_service::validate_and_redact_rpc` keeps only ABI-shaped revert data.

## Slint gotchas met in this codebase

- A property named `row` conflicts with `ActionControl`; use another name.
- An element cannot set both `height` and `min-height` (or `width` and `min-width`).
- Ids inside an `if` cannot be referenced from outside it.
- Rebuilding a `ModelRc` every paint recreates its `LineEdit`s and drops keyboard focus. Reuse the model with `render.rs::keep_rows`.
- Feed widths that depend on the viewport from Rust (`PanelData.viewport-width`, `TraceData.window-width/height`) to avoid binding loops.
- Work that walks every trace step (gas profile, locals) runs only while its tab is shown; locals resume from checkpoints.
- Read-only text uses `SelectableText` (`text-cursor-width: 0`).

## Testing through the control API

Debug builds accept `--control-token-file <file>`. It enables the local API,
pairs one Full-tier client and writes the endpoint and token to the file:

```bash
python tests/live/run.py            # starts its own debug build on a copy of contracts/
python tests/live/run.py stress     # slow; timing budgets
```

- `POST /api/v1/query` with `{"query":"app.catalog"}` lists actions for the current workspace. `GET /api/v1/schema` returns the command and query schemas.
- Commands are POSTed to `/api/v1/command` with the current `context` from `app.state`.
- Useful queries:
  - `app.state`, `contracts.view`;
  - `debugger.state` (step debugger under `debugger.trace`);
  - `history.list`, `toolchain.state` (fork chain, public RPCs);
  - `ui.screenshot` (PNG).
- `app.state.layout.panes` lists where every pane sits; `ui.panel` docks, floats, hides or applies a preset.
- For `contracts.send` and `contracts.simulate`, distinguish `not_ready` (no job) from `job_started`. Poll `jobs.list` by the returned `jobId` and use `documentId` to identify the originating tab; an idle app alone does not establish success.
- Bundle sends are separate transactions. A successful local rollback check compares the observed head after the acknowledged revert with the starting head. It does not inspect the transaction pool. After `RollbackFailed`, a submitted transaction can still be queued or mined; do not automatically resubmit.

See `AI_CONTROL.md` for the tier table and `DEBUGGER.md` for the step
debugger's commands and keys.

## Workflow

- Branch `UI` holds the native redesign and tracks `origin/native-ui`. Never merge into `main`; ask before every push. `origin/UI` is a different line of work (rust/revm, python sevm) and is not merged.
- `docs/WORKSPACE_RELIABILITY_PLAN.md` tracks open acceptance criteria. In particular, a Sourcify import records ABI provenance without checking deployed bytecode at the fork block, and offline workspace build-info still requires one compiler unit. Archived plans are in `docs/archive/`.
- Each change gets its tests and a live check through the API, then its own commit.
