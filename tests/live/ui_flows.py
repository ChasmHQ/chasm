"""UI flows on the real app: clicks and keys in, checks and screenshots out.

Each flow starts its own headless Chasm (see ux.py) in a disposable folder with
a real Anvil, gateway and solc. Windows only: Deploy and Send need a node that
Chasm can prove it owns.

    SLINT_EMIT_DEBUG_INFO=1 cargo test --locked --no-run
    cargo build --locked                          # the foundry flow starts forge through it
    python tests/live/ui_flows.py                 # every flow
    python tests/live/ui_flows.py contract fork   # some of them
"""
import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

import ux
from ux import Session, port_free

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
VAULT = "0x5fbdb2315678afecb367f032d93f642f64180aa3"  # first deployment of Anvil account #0
OWNER = "f39fd6e51aad88f6f4ce6ab8827279cfffb92266"
UPSTREAM_PORT = 18545
failed = []


def check(name, ok, detail=""):
    print(("  PASS " if ok else "  FAIL ") + name + (f"  [{str(detail)[:600]}]" if not ok else ""), flush=True)
    if not ok:
        failed.append(name)


def rpc(method, *params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    request = urllib.request.Request("http://127.0.0.1:8545", body, {"Content-Type": "application/json"})
    return json.loads(urllib.request.urlopen(request, timeout=20).read())["result"]


def node():
    return int(rpc("eth_blockNumber"), 16)


class App(Session):
    def shown(self):
        return [item for item in self.dump() if item["w"] > 0 and item["h"] > 0]

    def labels(self):
        return [item["label"] for item in self.shown()]

    def has(self, text):
        return any(text in label for label in self.labels())

    def value(self, label):
        return next((item["value"] for item in self.shown() if item["label"] == label), None)

    def wait(self, text, seconds=30):
        self.until(lambda labels: any(text in label for label in labels), seconds, text)
        time.sleep(0.5)

    def block(self):
        return next(label for label in self.labels() if label.startswith("block "))

    def menu(self, name, entry):
        self.click(name)
        self.click(entry)

    def deploy(self, name="Vault", minimum="1"):
        self.click("Wallet")
        self.click("Anvil dev key #0")
        self.click("Deploy SimpleVault")
        time.sleep(0.4)
        self.fill("Constructor _name (string)", name)
        self.fill("Constructor _minDeposit (uint256)", minimum)
        self.click("Deploy", nth=1)
        self.wait("Connected instance")
        time.sleep(0.5)

    def debug_revert(self):
        self.click("TX withdraw")
        self.fill("amount (uint256)", "5")
        self.click("Send")
        self.wait("Reverted before sending")
        self.click("Debug this call")
        self.wait(" of ")
        time.sleep(1)


def vault_sources(root):
    (root / "sources").mkdir()
    shutil.copy(HERE / "fixtures" / "SimpleVault.sol", root / "sources")
    return root / "sources"


def foundry_sources(root):
    """The same vault as a Foundry project with one test contract."""
    sources = root / "sources"
    for folder in ("src", "test"):
        (sources / folder).mkdir(parents=True)
    shutil.copy(HERE / "fixtures" / "SimpleVault.sol", sources / "src")
    (sources / "foundry.toml").write_text('[profile.default]\nsrc = "src"\nout = "out"\nsolc = "0.8.28"\nevm_version = "cancun"\n')
    (sources / "test" / "SimpleVault.t.sol").write_text(
        "// SPDX-License-Identifier: MIT\npragma solidity 0.8.28;\n"
        'import {SimpleVault} from "../src/SimpleVault.sol";\n'
        "contract SimpleVaultTest {\n    function testMinimum() public {\n"
        '        require(new SimpleVault("t", 1).minDeposit() == 1);\n    }\n}\n')
    return sources


def session(options, name, body, sources=vault_sources, root=None, env=None):
    """Run one flow in its own app, then check that it closes and frees its ports."""
    if root is None:
        root = Path(tempfile.mkdtemp(prefix=f"chasm-ui-{name}-", dir=options.work))
        origin = sources(root)
    else:
        origin = root / "sources"
    before = dict(os.environ)
    os.environ.update(env or {})
    app = App(options.exe, origin, options.shots / name, root)
    try:
        app.start()
        app.send("resize", w=1360, h=820)
        body(app)
    except SystemExit as error:
        check(f"{name} finished", False, error)
        if app.process and app.process.poll() is None:
            app.shot("stopped")
    finally:
        os.environ.clear()
        os.environ.update(before)
        if app.process and app.process.poll() is None:
            try:
                check("closes cleanly", app.close(90) == 0)
            except (SystemExit, subprocess.TimeoutExpired) as error:
                check("closes cleanly", False, error)
        app.__exit__()
    return root


def contract(options):
    """Deploy, send, revert, debug, storage, cheats, history, macro, then reopen."""
    def first(u):
        u.wait("Deploy SimpleVault", 120)
        u.click("Deploy SimpleVault")
        time.sleep(0.5)
        check("a missing account is offered", bool(u.find("Choose account…")))
        u.fill("Constructor _name (string)", "My Vault")
        u.fill("Constructor _minDeposit (uint256)", "abc")
        check("an invalid constructor is named", u.has("marked in red"))
        u.fill("Constructor _minDeposit (uint256)", "1000000000000000000")
        u.click("Choose account…")
        time.sleep(0.5)
        rows = {item["label"]: item["y"] for item in u.shown()}
        check("dev accounts come before Live Wallet", rows["Anvil development accounts"] < rows["Live Wallet · native transfer"])
        u.click("Anvil dev key #0")
        u.click("Deploy SimpleVault")
        time.sleep(0.5)
        check("the draft survives the Wallet", u.value("Constructor _name (string)") == "My Vault")
        check("the sender is shown", u.has("Sender: Anvil #0"))
        field = u.find("Constructor _name (string)", role="TextInput", nth=1) or u.find("Constructor _name (string)", role="TextInput")
        check("input fields fill their row", field["w"] > 300, field)
        u.click("Deploy", nth=1)
        u.wait("Connected instance")
        time.sleep(0.5)
        u.shot("deployed")
        check("block after deploy", u.block() == f"block {node()}" == "block 1", (u.block(), node()))

        u.click("PAY deposit")
        u.click("ether")
        u.fill("Call value", "2")
        u.click("Send")
        u.wait("Transaction confirmed")
        check("block after send", u.block() == "block 2" and node() == 2, (u.block(), node()))
        check("the result is not marked stale", not u.has("inputs changed since"))
        right = max(item["x"] + item["w"] for item in u.shown() if item["label"] in ("Debug steps", "Copy", "Save..."))
        check("result actions fit the pane", right <= 1360, right)

        u.click("TX withdraw")
        u.fill("amount (uint256)", "3")
        u.click("ether to wei")
        check("ether to wei is visible", u.value("amount (uint256)") == "3" + "0" * 18, u.value("amount (uint256)"))
        check("the result is marked stale after an edit", u.has("inputs changed since"))
        u.click("Send")
        u.wait("Reverted before sending")
        u.shot("revert")
        check("nothing was broadcast", node() == 2)
        u.click("Debug this call")
        u.wait(" of ")
        time.sleep(1)
        u.click("Variables")
        time.sleep(0.6)
        check("Variables is filled on open", u.has("amount") and not u.has("No arguments decoded"))
        u.click("Calls")
        time.sleep(0.6)
        check("Calls is filled on open", u.has("SimpleVault.withdraw"))
        u.click("Gas")
        time.sleep(0.6)
        check("Gas is filled on open", not u.has("No steps recorded"))
        u.click("Stack")

        u.click("Contracts")
        time.sleep(0.5)
        u.fill("amount (uint256)", "1000000000000000000")
        check("the old revert is gone after an edit", not u.has("Reverted before sending") and not u.find("Debug this call"))
        u.click("Send")
        u.wait("Transaction confirmed")
        check("withdraw", node() == 3 and u.block() == "block 3", (node(), u.block()))
        u.click("Trace")
        u.click("Load trace")
        time.sleep(4)
        check("the call trace loads", any("CALL from" in (item["value"] or "") for item in u.shown()))
        u.click("Storage")
        time.sleep(1.5)
        check("storage is decoded", u.has("5 variable(s)"))
        u.click("Interact")

        u.click("Explorer")
        time.sleep(1)
        u.click("Timeline")
        u.click("Mine")
        apply = max((item for item in u.shown() if item["label"] == "Apply"), key=lambda item: item["y"])
        u.send("click", x=apply["x"] + 20, y=apply["y"] - 25)
        u.send("type", text="2")
        u.click("Apply")
        u.wait("Done: mine 2")
        time.sleep(0.5)
        check("mine two blocks", node() == 5 and u.block() == "block 5", (node(), u.block()))
        u.click("Revert to here")
        u.wait("Reverted to before")
        time.sleep(0.5)
        check("revert to a snapshot", node() == 3 and u.block() == "block 3", (node(), u.block()))

        u.click("History", nth=1 if u.find("History", role="Button", nth=1) else 0)
        time.sleep(0.6)
        u.click("Repeat", nth=1)
        time.sleep(0.8)
        check("Repeat refills the request", u.has("Request refilled") and not u.find("Debug this call"))
        u.click("Explorer")
        time.sleep(0.6)
        u.click("To macro", nth=0)
        time.sleep(0.6)
        u.click("Macros")
        time.sleep(1)
        u.click("Validate")
        time.sleep(1.5)
        u.click("Dry run")
        u.wait("nothing was signed or sent")
        check("a dry run sends nothing", node() == 3)
        u.click("Run")
        u.wait("transaction receipt was confirmed")
        time.sleep(1)
        u.shot("macro")
        check("block after a macro", u.block() == f"block {node()}" == "block 4", (u.block(), node()))

        u.click("Wallet")
        time.sleep(0.5)
        u.click("Anvil dev key #1")
        u.click("TX setMinDeposit")
        time.sleep(0.5)
        check("the sender follows the account", u.has("Sender: Anvil #1"))
        u.fill("value (uint256)", "5")
        u.click("Send")
        u.wait("Not owner")
        check("a caller who is not the owner is refused", node() == 4)

    def second(u):
        u.wait("Connected instance", 120)
        time.sleep(3)
        check("the block is restored", node() == 4 and u.block() == "block 4", (node(), u.block()))
        check("the sender is restored", u.has("Sender: Anvil #1"))
        balance = rpc("eth_call", {"to": VAULT, "data": "0x70a08231" + "0" * 24 + OWNER}, "latest")
        check("the contract state is restored", int(balance, 16) == 0, balance)

    session(options, "reopen", second, root=session(options, "contract", first))


def welcome(options):
    """Start without a folder: cancel, a failed open, a retry, then another project."""
    def pick(u, folder):
        (u.root / "pick.txt").write_text(str(folder), encoding="utf-8")

    def body(u):
        u.wait("Open a project to begin", 30)
        u.click("Open Project / Folder")
        time.sleep(1)
        check("cancelling the dialog changes nothing", u.has("Open a project to begin") and u.find("Open Project / Folder")["enabled"] is not False)

        pick(u, u.workspace)
        with socket.socket() as owner:
            owner.bind(("127.0.0.1", 8545))
            owner.listen()
            u.click("Open Project / Folder")
            u.wait("8545 is already in use", 60)
        check("a failed open can be retried", u.has("Could not open project"))
        u.click("Open Project / Folder")
        u.wait("Deploy SimpleVault", 120)
        check("a folder chosen on the first screen opens", True)

        other = u.root / "other"
        other.mkdir()
        (other / "Second.sol").write_text("// SPDX-License-Identifier: MIT\npragma solidity 0.8.28;\ncontract Second { uint256 public value; }\n")
        pick(u, other)
        u.key("ctrl+o")
        u.wait("Open another project?")
        u.click("Open project", nth=1 if u.find("Open project", role="Button", nth=1) else 0)
        u.wait("Deploy Second", 120)
        check("another project replaces the first", not u.has("Deploy SimpleVault"))
        u.shot("second")

    session(options, "welcome", body, env={"CHASM_UX_WELCOME": "1"})


def debugger(options):
    """The failing line and opcode are in view, small windows, floating panels."""
    def body(u):
        u.wait("Deploy SimpleVault", 120)
        u.deploy()
        u.debug_revert()
        # Lists settle over a few frames, and only a rendered frame counts headlessly.
        u.shot("opening")
        time.sleep(0.5)
        u.shot("debugger")
        bottom = min(item["y"] for item in u.shown() if item["label"] == "Trace console")
        rows = [item for item in u.shown() if item["label"] == "716 REVERT"]
        check("the current opcode is a whole row in view", bool(rows) and all(170 < row["y"] and row["y"] + row["h"] <= bottom for row in rows), (rows, bottom))
        lines = [item for item in u.shown() if "require(balanceOf[msg.sender]" in item["label"]]
        check("the failing line is in view", any(170 < line["y"] < bottom for line in lines), lines)
        check("the revert reason is readable", any("Insufficient balance" in item["label"] and item["w"] > 300 for item in u.shown()))
        for width, height in ((1100, 700), (900, 600), (760, 520)):
            u.send("resize", w=width, h=height)
            time.sleep(0.8)
            u.shot(f"debugger-{width}")
        before = u.labels()
        u.click("Back", contains=True)
        time.sleep(0.6)
        check("stepping works in a small window", before != u.labels())
        u.send("resize", w=1360, h=820)
        time.sleep(0.5)

        u.click("Contracts")
        time.sleep(0.5)
        u.click("Undock panel", nth=1)
        time.sleep(1.5)
        u.shot("floated")
        status = u.find("Debugger ready", contains=True)
        check("a floated panel leaves the window filled", status["y"] > 750, status)
        u.menu("Panels", "Reset layout")
        time.sleep(1)
        check("Reset layout restores the contract", u.has("Connected instance"))

    session(options, "debugger", body)


def pages(options):
    """Every page and menu opens; compile errors and custom errors are explained."""
    def body(u):
        u.wait("Deploy SimpleVault", 120)
        source = u.workspace / "SimpleVault.sol"
        good = source.read_text(encoding="utf-8")
        source.write_text(good.replace("name = _name;", "name = _nam;"), encoding="utf-8")
        u.click("Recompile")
        u.wait("Compile failed", 60)
        check("a compile error names the identifier", u.has("_nam"))
        u.shot("compile-error")
        source.write_text(good, encoding="utf-8")
        u.click("Recompile")
        u.wait("1 contract", 60)
        check("the banner is gone after the fix", not u.has("Undeclared"))

        u.deploy()
        u.click("VIEW minDeposit")
        u.click("Read / Simulate")
        time.sleep(2)
        check("a read returns its value", any("Return 1: 1" in (item["value"] or item["label"]) for item in u.shown()))
        u.click("PAY deposit")
        u.fill("Call value", "0")
        u.click("Send")
        u.wait("BelowMinimum")
        check("a custom error is decoded", True)

        for name in ("Explorer", "Converter", "Macros", "Wallet", "Debugger"):
            u.click(name)
            time.sleep(0.6)
            u.shot(f"page-{name}")
        u.click("Converter")
        u.click("Keccak")
        time.sleep(0.4)
        check("the status bar names the converter tool", u.has("Converter · Keccak"))
        u.click("Wallet")
        u.click("Contracts")
        time.sleep(0.3)
        check("Contracts leaves the Wallet", u.has("Connected instance"))
        for name in ("File", "Workspace", "View", "Panels", "Tools", "Help"):
            u.click(name)
            time.sleep(0.3)
            u.shot(f"menu-{name}")
            u.key("esc")
        u.key("ctrl+k")
        u.send("type", text="wall")
        time.sleep(0.5)
        check("Ctrl+K finds the Wallet", u.has("Wallet and accounts"))
        u.key("esc")

        u.menu("View", "150%")
        u.key("esc")
        for name in ("Contracts", "Debugger", "Wallet"):
            u.click(name)
            time.sleep(0.6)
            u.shot(f"zoom150-{name}")

    session(options, "pages", body)


def keystore(options):
    """Create an encrypted keystore from a random key in the session folder."""
    def body(u):
        u.wait("Deploy SimpleVault", 120)
        u.click("Wallet")
        time.sleep(0.5)
        for _ in range(14):
            u.send("scroll", x=800, y=500, dy=-200)
        time.sleep(0.5)
        # The first match of each name is its caption.
        for name, text in (("Keystore name", "demo"), ("New keystore password", "test-only-1"), ("Confirm password", "test-only-1")):
            u.fill(name, text, nth=1)
        u.click("Create keystore")
        u.wait("Created keystore demo")
        u.shot("created")
        check("the keystore file exists", [path.name for path in (u.root / "keystores").iterdir()] == ["demo"])

    session(options, "keystore", body)


def busy_ports(options):
    """Port 3000 has a fallback; port 8545 is explained."""
    def taken(port, name, body):
        real = ux.port_free
        with socket.socket() as owner:
            owner.bind(("127.0.0.1", port))
            owner.listen()
            ux.port_free = lambda other: other == port or real(other)
            try:
                session(options, name, body)
            finally:
                ux.port_free = real

    def gateway(u):
        u.wait("Debugger ready", 120)
        check("the project opens while port 3000 is taken", u.has("Deploy SimpleVault"))

    def anvil(u):
        u.wait("8545 is already in use", 60)
        check("a taken Anvil port is explained", True)

    taken(3000, "busy-3000", gateway)
    taken(8545, "busy-8545", anvil)


def no_foundry(options):
    """Without Foundry in PATH the message says what to install."""
    def body(u):
        u.wait("getfoundry.sh", 60)
        check("a missing Foundry is explained", True)
        u.shot("no-foundry")

    def without(folder):
        return folder and not any((Path(folder) / f"anvil{suffix}").exists() for suffix in ("", ".exe"))

    path = os.pathsep.join(filter(without, os.environ["PATH"].split(os.pathsep)))
    session(options, "no-foundry", body, env={"PATH": path})


def foundry(options):
    """A Foundry project compiles, and Trusted Foundry Build runs forge."""
    # The app starts forge through a second copy of itself; a test binary cannot be that copy.
    # Newer Cargo versions keep test binaries deeper than target/debug/deps.
    folder = next(parent for parent in options.exe.parents if parent.name == "debug")
    app = next((folder / name for name in ("chasm.exe", "chasm-desktop-stage.exe") if (folder / name).exists()), None)
    if app is None:
        raise SystemExit(f"No app binary in {folder}. Run: cargo build --locked")

    def body(u):
        u.wait("Deploy SimpleVault", 120)
        check("the test contract compiles too", u.has("SimpleVaultTest"))
        u.menu("Tools", "Trusted Foundry Build")
        time.sleep(0.5)
        u.click("Review profile")
        u.wait("Review 1 digest", 30)
        u.click("Confirm local trust")
        time.sleep(0.5)
        u.click("Build reviewed digest")
        u.until(lambda labels: any(label.startswith("Phase: ") and label not in ("Phase: Building", "Phase: Trusted") for label in labels), 120, "the build to end")
        u.shot("built")
        check("the trusted build succeeds", not u.has("Phase: Failed"), [label for label in u.labels() if "Phase" in label or "orge" in label])

    session(options, "foundry", body, sources=foundry_sources, env={"TEST_CHASM_LAUNCHER_EXE": str(app)})


def fork(options):
    """Save a network profile and switch the project to a fork of a local node."""
    if not port_free(UPSTREAM_PORT):
        raise SystemExit(f"Port {UPSTREAM_PORT} is in use; close its owner first.")
    upstream = subprocess.Popen(["anvil", "--port", str(UPSTREAM_PORT), "--chain-id", "11155111", "--silent"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def body(u):
        u.wait("Deploy SimpleVault", 120)
        u.menu("Workspace", "Compiler and libraries…")
        time.sleep(0.5)
        u.fill("name for a new profile", "local up", contains=True)
        u.click("New profile")
        time.sleep(0.6)
        u.fill("RPC to fork", f"http://127.0.0.1:{UPSTREAM_PORT}", contains=True)
        u.click("Test RPC")
        u.wait("11155111")
        check("Test RPC names the chain", True)
        u.click("Save profile")
        u.wait("Saved profile")
        u.shot("saved")
        switch = [item for item in u.shown() if item["label"] == "Switch" and item["role"] == "Button" and item["enabled"] is not False]
        check("only the new profile can be switched to", len(switch) == 1, switch)
        u.send("click", x=switch[0]["x"] + switch[0]["w"] / 2, y=switch[0]["y"] + switch[0]["h"] / 2)
        time.sleep(3)
        u.until(lambda labels: any("Fork of Sepolia" in label for label in labels), 90, "the fork to open")
        time.sleep(2)
        u.shot("switched")
        check("the fork keeps the local chain id", int(rpc("eth_chainId"), 16) == 31337)
        u.deploy()
        check("deploy works on the fork", node() == 1, node())

    try:
        time.sleep(2)
        session(options, "fork", body)
    finally:
        upstream.kill()
        upstream.wait(15)


FLOWS = {flow.__name__: flow for flow in (welcome, contract, debugger, pages, keystore, busy_ports, no_foundry, foundry, fork)}


def newest_test_binary():
    places = ("deps", "build/chainsmith/*/out")
    found = [path for target in ("target", "target/*") for place in places for path in REPO.glob(f"{target}/debug/{place}/chasm*.exe")
             if re.search(r"-[0-9a-f]{16}$", path.stem)]
    if not found:
        raise SystemExit("No test binary. Run: SLINT_EMIT_DEBUG_INFO=1 cargo test --locked --no-run")
    return max(found, key=lambda path: path.stat().st_mtime)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("flows", nargs="*", help=", ".join(FLOWS))
    parser.add_argument("--exe", type=Path, help="test binary; default: the newest one under target/")
    parser.add_argument("--shots", type=Path, help="screenshot folder; default: a new temporary folder")
    options = parser.parse_args()
    if sys.platform != "win32":
        raise SystemExit("These flows deploy and send, which Chasm supports only on Windows.")
    unknown = set(options.flows) - set(FLOWS)
    if unknown:
        parser.error(f"unknown flow: {', '.join(sorted(unknown))}")
    options.exe = (options.exe or newest_test_binary()).resolve()
    options.work = Path(tempfile.mkdtemp(prefix="chasm-ui-flows-"))
    options.shots = (options.shots or Path(tempfile.mkdtemp(prefix="chasm-ui-shots-"))).resolve()
    print(f"{options.exe}\nscreenshots: {options.shots}")
    for name in options.flows or FLOWS:
        print(f"{name}: {FLOWS[name].__doc__}", flush=True)
        FLOWS[name](options)
    if failed:
        print(f"{len(failed)} failed: {failed}\nsession folders kept in {options.work}")
        return 1
    shutil.rmtree(options.work, ignore_errors=True)
    print("All checks passed.")
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.exit(main())
