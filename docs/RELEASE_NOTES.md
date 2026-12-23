Chasm is now a desktop app. The web interface is gone; the app does the same work without a
browser, and adds a debugger that steps through any call line by line in the source.

This is a prototype: expect bugs, and keep valuable keys away from it.

## Highlights

- **Deploy and call contracts from forms**, on a local Anvil node that Chasm starts for you.
- **See why a call reverts** before it is sent, and open the failing line with one click.
- **Step forward and back** through any transaction, with variables, named storage, the call tree and gas per line.
- **Undo any change** to the local chain from a timeline.
- **Fork a live network** and keep the state of each one separately.
- **Debug Foundry tests** with breakpoints.
- **Let an AI client work in Chasm**, if you turn it on. It can never read a key, and you approve every transaction.

The [demo guide](https://github.com/ChasmHQ/chasm/blob/native-ui/docs/DEMO.md) shows most of this in 5 to 10 minutes.

## Install

You need [Foundry](https://getfoundry.sh) and Git. In PowerShell on Windows x64:

```powershell
iwr -useb https://raw.githubusercontent.com/ChasmHQ/chasm/native-ui/install.ps1 | iex
```

Or download `chasm-windows-x64.zip`, extract it and run `chasm.exe`. The package is not
signed, so Windows may show a warning; compare the file with its `.sha256`.

## Known limits

- **Windows is the only system ready for daily use.** The macOS and Linux packages can open projects and debug saved traces, but Deploy and Send are disabled there and there are no file dialogs.
- **Live Wallet** sends only native-asset transfers on a public network, not contract calls.
- **Replaying a real mainnet transaction** by its hash is temporarily unavailable. Saved captures still replay offline.
- **Coming from v0.1.0-alpha:** the web UI, its server and recompiling on save are gone. Press **Recompile** after editing a contract.

Every change is in the [changelog](https://github.com/ChasmHQ/chasm/blob/native-ui/CHANGELOG.md).
