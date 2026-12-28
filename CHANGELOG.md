# Changelog

## Unreleased: native desktop app

Chasm is now a native Rust + Slint desktop app. The web UI, its server and the npm
build are gone. Technical detail for each area is in the
[native change notes](docs/archive/NATIVE_CHANGES.md).

### License
- Chasm is released under the MIT License.

### Installation
- One package per system holds the app, the debugger and the installer. No Python is needed, and on Windows no separate C++ runtime.
- The install scripts download the latest release package and check its SHA-256 before installing. They used to fetch a single old executable.
- The installer names missing Foundry or Git tools, and stops with a message when nobody answers whether to continue. On Windows it used to continue. `uninstall.sh` finds the installation by itself.
- On macOS and Linux, data and compilers are kept in each system's usual folders.

### Contracts
- Deploy and call from forms with one field per argument, in wei, gwei or ether. An undeployed contract deploys in its own tab.
- A Send that would revert is stopped before signing and shows the decoded reason.
- Storage is listed by variable name. Known addresses and functions are named everywhere.
- Send and Simulate say why they cannot run. A failed compile keeps earlier results readable but blocks deploying old code.
- ERC20, ERC721 and Ownable templates, and a library manager.
- **Act as an address** on the local node, without its private key.

### Debugger
- The **step debugger** moves forward and back through any transaction or call on the project node, with variables, storage by name, call tree and gas per line.
- Conditional breakpoints, watchpoints, several transactions in one session, and comparison with a saved trace.
- The **test debugger** runs Foundry tests and saved captures live, now in Rust. It was called *offline engine*.
- The test debugger opens on one form: choose the test file and the test, trust the project, start. **Stop and close** returns to it. A compile error shows in the form.
- The same click always opens the same view. Before, hiding a pane could leave the Macro library in the test debugger, and a layout preset could hide the sidebar for good.
- **Both debuggers use the same keys:** F11 into, F10 over, Shift+F11 out, F7 one instruction. In the test debugger F6, F7, F8 and F10 meant something else before. `chasm cli` keeps its keys.
- Every pane of the test debugger reads as text instead of JSON: variables, calls, stack, memory, storage, calldata, logs, gas and changes. All *State* tabs stay in view.
- The status bar says *Debugger unavailable*, with the reason, when the debugger worker is missing. It used to say *ready*.
- Leaving a function stops on its closing `}`. It used to go back to the `function` line, which looked like a second call and stopped at a breakpoint there again.
- **Step over** from a public function's first line goes to its body. In unoptimized builds it ran the whole function.
- Instruction counts beside the source show only with the Opcodes pane open.
- **Breakpoints by function** in the step debugger too: `b deposit` or `b Vault.deposit`.
- **Tab completes commands** in both debugger consoles, from what the session holds: variables with their values, mapping keys by account name, lines that ran, functions, opcodes and breakpoints. It says when nothing matches.
- The *Panels* menu shows what is open, and says why a panel is not available on this page.
- Contracts built in another Foundry folder map to source without recompiling.
- `chasm cli` opens the same debugger in a terminal.

### Storage
- **Read key** opens its fields right under the mapping, and the value appears there. With one mapping the field is ready at once; before, it looked like an empty field that did nothing.
- A mapping of mappings, such as `allowance`, asks for every key. With one key it used to show a wrong 0.
- A key that is not a `bool` is refused instead of read as `false`.

### Networks
- Fork Ethereum, Base, Arbitrum, Optimism, Polygon, Sepolia or any RPC. Each saved network keeps its own state and resumes where you left it.
- *Test RPC* checks a URL before it is used, and only its host is ever shown.
- A fork can use the source chain's own id; personal keystores are then blocked.
- Verified contracts can be opened by address, including through common proxies.
- Timeline snapshots, time, balance and storage changes, and a history of every call.
- **Live Wallet** sends a native-asset transfer on an external network after a local review.

### Macros and AI control
- The macro list is in the sidebar, with *New macro* and *Import JSON*. The page shows one macro: its steps, *Add step* below them, and the selected step with its result.
- **Run checks the macro first.** When something is wrong it opens that step, says what to fix and runs nothing. *Try without sending* and *Group sends in one block* are under the arrow beside Run.
- Steps read as `Bank.deposit()` when the contract is known, and a result is one sentence with the JSON under *Show details*. A revert that was not checked says *Not verified*.
- A field offers only values from earlier steps that it accepts, by readable name.
- Changes to a macro are saved when you stop typing. Before, they were saved only by Validate.
- **Delete** removes a saved macro after a question. A new macro never repeats the name of one that is still there.
- Build macros from a form or from saved calls. Results say what was confirmed and what stayed applied.
- The AI skill has a quickstart: how to connect a client, and the commands to deploy, call, debug, read state and fork. It installs with Chasm.
- Opt-in local API and MCP server with three permission tiers. No tier can read keys, and sensitive actions need local approval.

### Interface
- The document tabs and the toolbar row are gone. The sidebar leads to every open contract, tabs only switch between parts of a page, and the page icons have names. *Recompile* is in the menu bar; the other buttons were already in the menus or the sidebar.
- Functions are listed once, in the sidebar. The page lists them only while the sidebar is hidden.
- View and pure functions have only **Read**; others have **Send** and **Try without sending**, right under the inputs.
- A result starts with what happened. Raw JSON, trace, Copy and Save are under *Show details*. In a narrow window the result goes below the inputs.
- The buttons to float, move and hide a panel show when the pointer or keyboard focus is on it.
- The step debugger opens on the code, the variables and the console. The rarer steps are under **More**, and **View** has the opcode list with *Find*. No key changed.
- The menu bar shows the account in use and its balance on the project's network. A click opens the Wallet.
- Menus are shorter: entries that repeated the toolbar, the sidebar or a page's own buttons are gone, and so is the Run menu. The debuggers and their panels are named by what they do.
- Panels dock, float and hide. The debugger fits small windows.
- Example text in an empty field no longer looks like a typed value.
- Icons match their action, and the app has its own icon.

### Fixes
- The debugger shows the numbers in a custom error in decimal, like the contract page. They were in hex, without a `0x`.
- Negative numbers have a minus sign in the debugger.
- `info locals` works in the step debugger's console, like `locals`.
- On macOS, cancelling a debugger session no longer reports a cleanup error after the process has ended.
- An AI client can select a function with the ID that `contracts.view` lists. It was always refused.
- Choosing a folder on the first screen opens it. It used to stay on *Opening project…* forever.
- Keyboard shortcuts work right after a project opens, without a click first.
- **ether to wei** and similar helpers show the converted value in the field.
- The block number follows every change of the chain.
- An old revert message disappears when the inputs change.
- The debugger opens with the failing line and the current opcode in view, at any window height.
- Moving a panel to its own window no longer collapses the main window.
- A busy port 3000 no longer stops a project from opening.
- Trusted Foundry Build finds `forge` in PATH, and works with newer Foundry versions that refuse `--root` with `--config-path`.
- A missing Anvil names Foundry and where to get it.
- A project whose state cannot be saved or verified is kept as it was instead of being overwritten.

### Development
- The test debugger starts in builds made with newer Cargo versions, which moved their build folder.
- CI tests the app on Windows, macOS and Linux. A version tag builds the release packages as a draft.
- `tests/live/ui_flows.py` clicks through the real app and checks the results.
- The README is split into a user guide and developer notes, and there is a [demo guide](docs/DEMO.md) with its own contract.
