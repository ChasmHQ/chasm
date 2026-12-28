# Chasm

Chasm is a desktop workbench for Solidity. Open a folder of contracts, deploy them on a
local Anvil node, call them, and step through any call line by line in the source.

> **Note:** Chasm is still a prototype. Feedback is welcome, and expect bugs.

![A reverted call shows its reason, and Debug this call opens the failing line](screenshots/native/request-revert.png)

## What it does

- **Deploy and call** any contract from a form with one field per argument. *Try without sending* shows what a transaction would do first. No `foundry.toml` is needed; with one, Chasm uses its remappings and compiler settings.
- **Explains reverts.** A call that would revert is stopped before it is sent and shows the decoded reason. *Debug this call* opens the failing line.
- **Steps through transactions**, forward and back, with variables, storage by name, call tree and gas per line.
- **Debugs Foundry tests** live, with breakpoints and Solidity evaluation.
- **Forks a live chain** and keeps the state of each network separately.
- **Undoes chain changes** with snapshots on a timeline, and changes time, balances and storage.
- **Reads storage by name**, including single mapping entries such as `allowance[owner][spender]`.
- **Repeats checks** with macros, from a form or saved calls. A macro is checked before it runs.
- **Optional AI control** through a local API and MCP server. It never returns a private key, mnemonic or password.

The [demo guide](docs/DEMO.md) shows it in 5 to 10 minutes: find out why a call fails, steal a
deposit through a bug, undo it and test the fix. The [user guide](docs/USER_GUIDE.md)
describes every feature and its limits.

<details>
<summary>More screenshots</summary>

![The step debugger with named storage writes](screenshots/native/debugger-variables.png)
![An undeployed tab deploys in place](screenshots/native/inline-deploy.png)
![A macro with its steps and the result of the selected one](screenshots/native/macros.png)
![Opcodes, source, machine state and console as docked panes](screenshots/native/debugger-sevm-layout.png)
![Gas per call and per line](screenshots/native/debugger-gas.png)
![Saved call history with Repeat, Debug and To macro](screenshots/native/history.png)
![Snapshot timeline and local chain cheats](screenshots/native/timeline-cheats.png)
![Pick a public chain to fork, or paste an RPC URL](screenshots/native/fork-network.png)
![Ctrl+K command palette](screenshots/native/command-palette.png)

</details>

## Install

Chasm runs on **Windows (x64)** today. [macOS and Linux](#macos-and-linux) come later.

You need:

- [Foundry](https://getfoundry.sh) (`anvil`, `cast`, `forge`) in PATH.
- Git, to install Solidity libraries.

Python is not needed. Chasm downloads the `solc` version a contract asks for.

### Build from source

There is no published release of this version yet, so build it for now. You also need
[Rust](https://rustup.rs) with the Visual Studio C++ build tools, and about 10 GB of free
memory. In PowerShell:

```powershell
git clone -b native-ui https://github.com/ChasmHQ/chasm
cd chasm
cargo build --release --locked --manifest-path native-debugger/Cargo.toml -p chasm-revm-debugger --bins
cargo build --release --locked -j 6
.\target\release\chasm.exe .\examples\demo
```

To install that build for your user and add it to PATH, run `.\install.ps1 -WithDebugger`.

### Install a release

Once a release is published, this downloads its package, checks the SHA-256 and installs
it. Until then it stops with a message and changes nothing.

```powershell
iwr -useb https://raw.githubusercontent.com/ChasmHQ/chasm/native-ui/install.ps1 | iex
```

To update or remove Chasm, run `uninstall.ps1`. It keeps your projects and wallets.

### macOS and Linux

Not ready for daily use. The automated tests pass on both, but Deploy and Send are disabled,
there are no native file dialogs, and nobody has used the window on a Mac yet. The build
steps and `install.sh` are in the [development notes](docs/DEVELOPMENT.md).

## First steps

1. Start `chasm` and choose a folder with Solidity files, or run `chasm <folder>`.
2. Open **Wallet** and pick an Anvil account.
3. Press **Deploy** beside a contract, fill its constructor, and deploy.
4. Choose a function in the sidebar. **Read** and **Try without sending** change nothing; **Send** makes a transaction on the local node. The result appears beside the form; **Debug** steps through it.
5. If it reverts, press **Debug this call**.

The icons on the left switch pages, and the sidebar lists what is on the page. **Ctrl+K** finds any function, contract or page. **Help** lists the keyboard shortcuts.

There is also a terminal debugger: `chasm cli run tests/Token.t.sol`.

## More

- [Demo guide](docs/DEMO.md): a tour with one small contract
- [User guide](docs/USER_GUIDE.md): features, forks, Live Wallet and their limits
- [DEBUGGER.md](DEBUGGER.md): debugger commands, keys and panes
- [AI quickstart](.agents/skills/chasm-bugbounty/references/quickstart.md): connect an AI client and let it deploy, call and debug. It is part of a skill that installs with Chasm, in its `skills` folder; copy that into your AI client's skills folder
- [AI_CONTROL.md](AI_CONTROL.md): the control API and its permission tiers
- [Development](docs/DEVELOPMENT.md): build, test, package and release
- [CHANGELOG.md](CHANGELOG.md): what changed

## License

Chasm is released under the [MIT License](LICENSE). Its debugger engine in `debugger/` and `native-debugger/` is MIT too, with its own copyright notice.

The interface uses [Slint](https://slint.dev) under the Slint Royalty-free License. Other dependencies keep their own licenses.

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

---
Built for the Ethereum development and security community.
