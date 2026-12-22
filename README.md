# Chasm

Chasm is a desktop workbench for Solidity. Open a folder of contracts, deploy them on a
local Anvil node, call them, and step through any call line by line in the source.

> **Note:** Chasm is still a prototype. Feedback is welcome, and expect bugs.

![A reverted call shows its reason, and Debug this call opens the failing line](screenshots/native/request-revert.png)

## What it does

- **Deploy and call** any contract from a form with one field per argument. No `foundry.toml` is needed; with one, Chasm uses its remappings and compiler settings.
- **Explains reverts.** A call that would revert is stopped before it is sent and shows the decoded reason. *Debug this call* opens the failing line.
- **Steps through transactions**, forward and back, with variables, storage by name, call tree and gas per line.
- **Debugs Foundry tests** live, with breakpoints and Solidity evaluation.
- **Forks a live chain** and keeps the state of each network separately.
- **Undoes chain changes** with snapshots on a timeline, and changes time, balances and storage.
- **Repeats checks** with macros, from a form or saved calls.
- **Optional AI control** through a local API and MCP server. It never returns a private key, mnemonic or password.

The [user guide](docs/USER_GUIDE.md) describes every feature and its limits.

<details>
<summary>More screenshots</summary>

![The step debugger with named storage writes](screenshots/native/debugger-variables.png)
![An undeployed tab deploys in place](screenshots/native/inline-deploy.png)
![Opcodes, source, machine state and console as docked panes](screenshots/native/debugger-sevm-layout.png)
![A mainnet USDC transfer stepped through its verified source](screenshots/native/debugger-sourcify.png)
![Gas per call and per line for a mainnet USDC transfer](screenshots/native/debugger-gas.png)
![Saved call history with Repeat, Debug and To macro](screenshots/native/history.png)
![Snapshot timeline and local chain cheats](screenshots/native/timeline-cheats.png)
![Fork a public chain from a preset; the status bar names it](screenshots/native/fork-network.png)
![Ctrl+K command palette](screenshots/native/command-palette.png)

</details>

## Install

You need:

- [Foundry](https://getfoundry.sh) (`anvil`, `cast`, `forge`) in PATH.
- Git, to install Solidity libraries.

Python is not needed. Chasm downloads the `solc` version a contract asks for. The
installer checks for Foundry and Git and tells you what is missing.

> The first native release is not published yet. Until then the commands below stop with
> a message; [build from source](#build-from-source) instead.

Windows (PowerShell):
```powershell
iwr -useb https://raw.githubusercontent.com/ChasmHQ/chasm/native-ui/install.ps1 | iex
```

macOS (Apple silicon) and Linux (x64):
```bash
curl -fsSL https://raw.githubusercontent.com/ChasmHQ/chasm/native-ui/install.sh | bash
```

The script downloads the latest release package, checks its SHA-256 and installs it for
your user. You can also download the package yourself, extract it, and run its installer
or start `chasm.exe` (`./bin/chasm` on macOS and Linux) in place.

To update or remove Chasm, run `uninstall.ps1` or `uninstall.sh` from the package. It
keeps your projects and wallets.

### macOS and Linux limits

The native app is developed and tested on Windows. The scripts and file paths
were checked on Linux; the app has not been run on a Mac yet. On both systems:

- Deploy and Send are disabled, because Chasm can only confirm that it owns the local Anvil node on Windows.
- There are no native folder, open or save dialogs. Open a project with `chasm <folder>`.

### Build from source

You also need [Rust](https://rustup.rs) and several GB of free memory.

```bash
git clone -b native-ui https://github.com/ChasmHQ/chasm
cd chasm
(cd native-debugger && cargo build --release -p chasm-revm-debugger --bins --locked)
cargo build --release --locked -j 6
./target/release/chasm ./contracts
```

In PowerShell, run the third line as
`cargo build --release --locked --manifest-path native-debugger/Cargo.toml -p chasm-revm-debugger --bins`.

## First steps

1. Run `chasm <folder>`, or start `chasm` and choose a folder with Solidity files.
2. Open **Wallet** and pick an Anvil account.
3. Press **Deploy** beside a contract, fill its constructor, and deploy.
4. Choose a function in the sidebar. **Read / Simulate** changes nothing; **Send** makes a transaction on the local node.
5. If it reverts, press **Debug this call**.

**Ctrl+K** finds any function, contract or page. **Help** lists the keyboard shortcuts.

There is also a terminal debugger: `chasm cli run tests/Token.t.sol`.

## More

- [User guide](docs/USER_GUIDE.md): features, forks, Live Wallet and their limits
- [DEBUGGER.md](DEBUGGER.md): debugger commands, keys and panes
- [AI_CONTROL.md](AI_CONTROL.md): the control API and its permission tiers
- [Development](docs/DEVELOPMENT.md): build, test, package and release
- [CHANGELOG.md](CHANGELOG.md): what changed

---
Built for the Ethereum development and security community.
