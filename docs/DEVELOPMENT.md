# Development

[CLAUDE.md](../CLAUDE.md) has the architecture, the module map and the rules the
code must keep. This page covers building, testing, packaging and releasing.

## Build

```bash
(cd native-debugger && cargo build -p chasm-revm-debugger --bins --locked)
cargo build --locked
cargo run -- ./contracts
```

There is no Node.js step: the UI is compiled from `ui-slint/`. A debug build of
the generated UI needs several GB of memory; see
[CLAUDE.md](../CLAUDE.md#build-and-run).

### Windows with the memory limiter

In Windows PowerShell 5.1, run the following from the Chasm checkout. It builds the native debugger and a **staging** desktop binary
without replacing an installed desktop. Dependencies must already be cached for offline
builds. This example uses the local workspace's `../.review-scripts/cargo-limited.ps1`;
that helper is not part of the Chasm checkout, so supply its path if it is elsewhere.

```powershell
$limiter = Join-Path (Split-Path -Parent (Get-Location).Path) '.review-scripts\cargo-limited.ps1'
if (-not (Test-Path -LiteralPath $limiter -PathType Leaf)) { throw 'Cargo limiter not found; set $limiter to its path.' }
$nativeManifest = Join-Path (Get-Location).Path 'native-debugger\Cargo.toml'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $limiter build --manifest-path $nativeManifest -p chasm-revm-debugger --bin chasm-native --bin chasm-native-worker --locked --offline -j 8
if ($LASTEXITCODE -ne 0) { throw 'Native debugger build failed.' }
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $limiter build --features staging --bin chasm-desktop-stage --locked --offline -j 8
if ($LASTEXITCODE -ne 0) { throw 'Desktop staging build failed.' }
& .\target\debug\chasm-desktop-stage.exe --help
if ($LASTEXITCODE -ne 0) { throw 'Desktop staging help failed.' }
```

The limiter should run in its own PowerShell process, as above: it attaches that process
to a Windows Job Object. It defaults to a 24 GiB cap; `CHASM_CARGO_GB` can lower that
limit but cannot exceed 24. It resolves the Cargo executable, not a PowerShell alias or
function. The caller still supplies `--offline` and `-j`, and the limiter does not change
Cargo's working directory. The integrated native debugger lives
in `native-debugger/`; a neighboring standalone debugger checkout
is a separate workspace. The displayed output paths assume Cargo's default target
directories; if `CARGO_TARGET_DIR` or Cargo configuration overrides them, the development
launcher does not automatically find a debugger built in a custom directory. Stage the
native payload beside the executable using the installed layout instead. Windows
PowerShell 5.1 can alter empty arguments or embedded quotes when starting another
`powershell.exe`; the commands above use ordinary flags and paths, and the limiter can
preserve only the arguments it actually receives. Neither the staging command nor this
example installs an app or changes PATH.

If you run the checkout's Windows release build from PATH, put the **absolute path** of `target\release` on PATH and open a new terminal. Close the running app before updating it, then rebuild both the desktop and the native debugger payload with `--release` from the same revision. Rebuilding only the desktop can leave an older worker that does not speak its Windows pipe protocol. A debug build updates `target\debug`, not the release executable on PATH.

Verify in PowerShell before opening a project:

```powershell
(Get-Command chasm -CommandType Application).Source   # should end in target\release\chasm.exe
chasm --help                                        # Chasm desktop workbench for Solidity contracts
```

### Debugger backends

The desktop and the native debugger live in this checkout. Native transaction tracing,
the test debugger, and `chasm cli` use Rust without a Python runtime. Build
the `native-debugger/` workspace before starting the desktop. The debugger runs in a
separate local process through the same gateway/session controller; if the native payload
is missing or fails, Chasm reports the error and does not silently switch to Python.

The old Python worker remains an explicit compatibility option: `--debugger-python PATH`
selects a particular interpreter; `--debugger-legacy-python` selects
`CHASM_DEBUGGER_PYTHON` or the worker directory's `.venv`. It is not required for native
sessions. The original Python frontend remains available for regression comparison.
The native CLI currently rejects local/Foundry reset when it cannot reconstruct a fresh
chain; a failed fork execution invalidates that session instead of presenting an old
snapshot as current. See [DEBUGGER.md](../DEBUGGER.md) for cleanup and replay limitations.

For terminal debugging, the same native backend is available through `chasm cli`:

```text
chasm cli run --no-install --no-cache tests/Token.t.sol
chasm cli run --console --no-install --no-cache tests/Token.t.sol
```

The first opens the coloured fullscreen TUI; `--console` is line-oriented. Options go
before the test file. `cli` is reserved for this launcher; to open a workspace literally
named `cli` in the GUI, pass `./cli` (or its absolute path). Build `chasm-native` and
`chasm-native-worker` in the matching `native-debugger/target/<profile>/` directory
before using the checkout launcher. For example, to build only the native payload offline:

```text
cd native-debugger
cargo build -p chasm-revm-debugger --bins --offline
cd ..
```

For local validation without replacing a running desktop executable, the opt-in
`chasm-desktop-stage` target uses the same entrypoint (`--features staging --bin
chasm-desktop-stage`). The GUI and CLI open independent sessions; the recorded node-trace
viewer remains read-only and supports backward navigation. Python `.py` drivers still
require an interpreter.

## Test

| Command | Covers |
|---|---|
| `cargo test --locked` | unit tests and headless UI tests |
| `python tests/live/ui_flows.py` | clicks and keys on the real app with a real Anvil (Windows); see [tests/live](../tests/live/README.md) |
| `python tests/test_installer_safety.py` | the installers, against a local stand-in for the release page |

Set `SLINT_EMIT_DEBUG_INFO=1` when building the tests: the UI tests find elements by
their accessible name. On macOS, also point `TMPDIR` at a folder without links, for example
`mkdir -p ~/chasm-tmp && export TMPDIR=~/chasm-tmp`: the default one is behind the `/var`
link, and Chasm refuses linked folders. `.github/workflows/app.yml` runs all of it on
Windows, macOS and Linux, except the UI flows, which need Windows.

## Install a checkout build

To install the checkout build outside the repository, build `target/release/chasm` (or `chasm.exe`) first, then run **one** of these from the checkout root:

| Platform | Desktop with offline worker | Desktop only |
|---|---|---|
| Windows (PowerShell) | `.\install.ps1 -WithDebugger` | `.\install.ps1 -NativeOnly` |
| Linux / macOS | `bash install.sh --with-debugger` | `bash install.sh --native-only` |

`-WithDebugger` / `--with-debugger` copies the locally built Rust debugger and the
offline fixtures; it does not require Python or uv. Build the `native-debugger` workspace
in release mode as well as the desktop first. `-NativeOnly -WithNativeDebugger` /
`--native-only --with-native-debugger` remains an equivalent explicit native choice;
`-NativeOnly` / `--native-only` without it installs only the desktop.

To install the optional Python compatibility worker too, add
`-WithLegacyPythonDebugger` / `--with-legacy-python-debugger` to `-WithDebugger` /
`--with-debugger`; this legacy option needs uv, Python 3.12 and a native build toolchain,
and may download its dependencies. Existing payload directories are not replaced.
Windows installs under `%LOCALAPPDATA%\Chasm` (`-NoPath` leaves PATH unchanged); Unix
defaults to `~/.local` and accepts `--prefix /absolute/path`. Use `-DryRun` or
`--dry-run` to preview. Development builds need no installation or PATH modification.

## Package

After building the release desktop and native debugger from the same revision,
assemble one package that contains both native binaries, the offline fixtures,
and the install/uninstall scripts:

```powershell
# Windows PowerShell, from the checkout
.\package.ps1
```

```bash
# Linux / macOS, from the checkout
bash package.sh
```

The packagers write `dist/chasm-<revision>-<platform>/` plus a `.zip` (Windows)
or `.tar.gz` (Unix) archive and its `.sha256` file. Extract the archive and run
`.\install.ps1` (Windows) or `bash install.sh` (Unix). Inside a package, the
installer defaults to the bundled desktop and native debugger with no Python
and no download; `-NativeOnly` / `--native-only` still installs only the
desktop, and the optional legacy Python worker is checkout-only. The package
also runs in place: `chasm.exe` on Windows, `./bin/chasm` on Unix. The Windows
package carries the Visual C++ runtime DLLs beside each program, so it does not
need a separate redistributable; `package.ps1` takes them from the installed
Visual Studio build tools. To update an installed copy, run `uninstall.ps1` or
`uninstall.sh` first. It keeps workspaces and wallets. See
`SHA256SUMS.txt` in the package for payload hashes.

For a Windows preview, test the assembled package in a fresh Windows environment as well
as in staging. Include the desktop and matching native debugger binaries, documentation,
and the bundled offline fixtures. Do not archive the checkout: leave out `target/`
intermediates, `.venv/`, Python caches, `.chasm/` workspace state, and `.env` files.
The local Cargo limiter and review logs live outside the repository and are not part of
the installer. Keep a currently used staging target and its generated test fixtures until
you have finished verification. Native UI Automation and Narrator require a dedicated
interactive test session; a staging build does not verify either.

## Checks on GitHub

- **Test the desktop app** runs the unit tests on Windows, macOS and Linux, and the UI flows on Windows. Changes to documents alone do not start it.
- **Verify offline debugger** checks the Python debugger when `debugger/` changes.
- **Build release packages** runs for a version tag, and also when a packaging script changes. It builds, installs and starts each package.

Rust and Foundry are pinned in the workflows, so a new release of either cannot break a check by itself. Raise the versions in a commit of their own.

## Release

1. Update [RELEASE_NOTES.md](RELEASE_NOTES.md), which becomes the text of the release, and
   the version in `Cargo.toml`.
2. Push a tag such as `v0.2.0`. `.github/workflows/release.yml` builds the Windows x64,
   macOS ARM64 and Linux x64 packages and attaches them to a **draft** release.
3. Test the draft's packages on each system.
4. Publish the release as the latest one, not as a pre-release. The install scripts
   download from `releases/latest`, so users get nothing before this step.

## Plans

- [Workspace reliability plan](WORKSPACE_RELIABILITY_PLAN.md) and [network profiles](NETWORK_PROFILES_PLAN.md): goals and acceptance checks.
- [archive/](archive/): finished plans, and the [detailed native change notes](archive/NATIVE_CHANGES.md).
