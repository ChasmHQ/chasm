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

import chasm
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

    def account(self):
        """The account and balance in the menu bar, or None before one is chosen."""
        return next((label for label in self.labels() if label.startswith("Active account ")), None)

    def balance(self, address):
        """What the menu bar should show for the node's balance."""
        whole, fraction = divmod(int(rpc("eth_getBalance", address, "latest"), 16), 10**18)
        return f"{whole}.{fraction:018d}"[:-12].rstrip("0").rstrip(".") + " ETH"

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
        self.click("Deploy")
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
        check("no account is shown before one is chosen", u.account() is None, u.account())
        u.fill("Constructor _name (string)", "My Vault")
        u.fill("Constructor _minDeposit (uint256)", "abc")
        check("an invalid constructor is named", u.has("marked in red"))
        u.fill("Constructor _minDeposit (uint256)", "1000000000000000000")
        u.click("Choose account…")
        time.sleep(0.5)
        rows = {item["label"]: item["y"] for item in u.shown()}
        check("dev accounts come before Live Wallet", rows["Anvil development accounts"] < rows["Live Wallet · native transfer"])
        u.click("Anvil dev key #0")
        time.sleep(1.5)
        check("the menu bar shows the account and its balance", u.account() == "Active account 0xf39F…2266, 10000 ETH", u.account())
        u.click("Deploy SimpleVault")
        time.sleep(0.5)
        check("the draft survives the Wallet", u.value("Constructor _name (string)") == "My Vault")
        check("the sender is shown", u.has("Sender: Anvil #0"))
        field = u.find("Constructor _name (string)", role="TextInput", nth=1) or u.find("Constructor _name (string)", role="TextInput")
        check("input fields fill their row", field["w"] > 300, field)
        u.click("Deploy")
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
        time.sleep(1.5)
        left = u.balance("0x" + OWNER)
        check("the balance follows a payment", left.startswith("9997.99") and u.account().endswith(", " + left), (u.account(), left))
        rpc("anvil_setBalance", "0x" + OWNER, hex(1234567891234567891))
        time.sleep(4.5)
        check("a change made outside the app shows up, cut to six decimals", u.account().endswith(", 1.234567 ETH"), u.account())
        rpc("anvil_setBalance", "0x" + OWNER, hex(10000 * 10**18))
        check("the result is not marked stale", not u.has("inputs changed since"))
        check("the result says what happened, once", u.labels().count("Transaction confirmed") == 1 and u.has("SimpleVault.deposit()"), u.labels())
        u.click("Show details")
        right = max(item["x"] + item["w"] for item in u.shown() if item["label"] in ("Debug", "Copy", "Save..."))
        check("result actions fit the pane", right <= 1360, right)
        u.click("Hide details")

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
        u.click("Show details")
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
        u.click("Run options")
        u.click("Try without sending")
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
        time.sleep(1)
        check("the menu bar follows the account", u.account() == "Active account 0x7099…79C8, 10000 ETH", u.account())
        chip = u.click(u.account())
        check("clicking the account opens the Wallet", chip["x"] + chip["w"] <= 1360 and u.has("Anvil development accounts"), chip)
        u.click("Contracts")
        time.sleep(0.5)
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


def ai(options):
    """The recipes of the AI skill's quickstart, over the control API."""
    token = options.work / "token.txt"

    def body(u):
        u.wait("Deploy SimpleVault", 120)
        chasm.TOKEN_FILE = str(token)
        state = lambda: chasm.query("app.state")
        view = lambda: chasm.query("contracts.view")
        trace = lambda: chasm.query("debugger.state")["debugger"]["trace"]

        def eventually(ready, what, seconds=30):
            end = time.time() + seconds
            while time.time() < end:
                if ready():
                    return True
                time.sleep(0.3)
            raise SystemExit(f"timed out waiting for {what}")

        def approved(action, **params):
            """A sensitive action: refused until the user approves it in the window."""
            asked = chasm.command_raw(action, **params)
            check(f"{action} asks the user", asked.get("status") == "pending_approval", asked)
            u.wait("Approve once")
            u.click("Approve once")
            status = lambda: chasm.call(f"/api/v1/requests/{asked['requestId']}")
            eventually(lambda: status().get("status") != "pending_approval", f"the approval of {action}")
            check(f"{action} runs once approved", status().get("status") == "completed", status())
            chasm.settle()

        def select(name):
            found = next(item["id"] for item in view()["functions"] if item["name"] == name)
            chasm.command("contracts.function.select", id=found)

        def job(result):
            check("a call starts a job", result.get("effect") == "job_started", result)
            find = lambda: next(item for item in chasm.query("jobs.list")["jobs"] if item["id"] == result["jobId"])
            eventually(lambda: find()["status"] != "running", "the job")
            return find()

        eventually(lambda: state()["workspaceReady"], "the workspace")
        artifact = next(item for item in chasm.query("workspace.artifacts")["artifacts"] if item["name"] == "SimpleVault")
        chasm.command("contracts.select", id=artifact["id"])
        chasm.command("wallet.dev_account", index=0)
        chasm.command("contracts.deploy.open")
        chasm.command("contracts.constructor.edit", index=0, value="My Vault")
        check("an incomplete form says why", not chasm.query("contracts.deploy_form")["ready"] and chasm.query("contracts.deploy_form")["blockReason"])
        chasm.command("contracts.constructor.edit", index=1, value="1000")
        check("the deploy form is ready", chasm.query("contracts.deploy_form")["ready"], chasm.query("contracts.deploy_form"))
        approved("contracts.deploy")
        eventually(lambda: state()["deployments"], "the deployment")
        check("the deployment is listed", state()["deployments"][0]["address"].lower() == VAULT, state()["deployments"])

        chasm.command("deployments.select", id=state()["deployments"][0]["id"])
        select("minDeposit")
        done = job(chasm.command("contracts.simulate"))
        check("a read returns its value", "1000" in done["summary"], done)
        select("deposit")
        chasm.command("contracts.request.edit", value="5000")
        approved("contracts.send")
        eventually(lambda: node() == 2, "the deposit")
        check("the send is reported", "Success" in view()["simple"], view()["simple"])

        select("withdraw")
        chasm.command("contracts.request.edit", arguments=json.dumps(["999999"]), value="0")
        done = job(chasm.command("contracts.simulate"))
        check("the revert reason is decoded", done["status"] == "failed" and "Insufficient balance" in done["summary"] and "Insufficient balance" in view()["simple"], done)
        chasm.command("debugger.trace")
        eventually(lambda: trace()["loaded"] and not trace()["busy"], "the trace")
        chasm.command("debugger.trace.seek", step=trace()["total"] - 1)
        check("the failing line is found", "Insufficient balance" in (trace()["sourceLine"] or {}).get("text", ""), trace()["sourceLine"])
        last = trace()["step"]
        chasm.command("debugger.trace.step", action="step-back")
        check("stepping back moves", trace()["step"] < last, trace()["step"])
        for tab, rows, text in ((4, "variables", "amount"), (3, "calls", "SimpleVault.withdraw")):
            chasm.command("debugger.trace.view", tab=tab)
            check(f"the {rows} tab fills {rows}", text in json.dumps(trace()[rows]), trace()[rows])
        u.shot("trace")

        chasm.command("deployments.select", id=state()["deployments"][0]["id"])
        chasm.command("contracts.storage.variables")
        eventually(lambda: view()["variables"] and not view()["variablesBusy"], "the variables")
        check("state variables have names", any(item["name"] == "minDeposit" for item in view()["variables"]), view()["variables"])
        chasm.command("contracts.storage.mapping", variable="balanceOf", key="0x" + OWNER)
        eventually(lambda: "5000" in view()["mappingEntry"]["value"], "the mapping entry")

        other = "0x70997970C51812dc3A010C7d01b50e0d17dc79C8"
        chasm.command("chain.cheat", action="deal", address=other, value="10")
        chasm.settle()
        eventually(lambda: int(rpc("eth_getBalance", other, "latest"), 16) == 10 * 10**18, "the new balance")
        read = chasm.call("/api/v1/analyze", {"op": "chain", "context": state()["context"], "request": {"op": "account", "address": other, "block": "latest"}})
        check("an account balance can be read", "0x8ac7230489e80000" in json.dumps(read), read)
        check("the change can be undone", state()["timeline"][0]["label"].startswith("before deal"), state()["timeline"][:2])
        chasm.command("chain.timeline.revert", index=0)
        chasm.settle()
        eventually(lambda: int(rpc("eth_getBalance", other, "latest"), 16) == 10000 * 10**18, "the old balance")
        chasm.command("wallet.impersonate", address=other)
        check("acting as an address needs no key", state()["wallet"]["impersonated"], state()["wallet"])

        stale = chasm.call("/api/v1/command", {"requestId": "old", "context": {"workspaceId": "workspace-old", "networkEpoch": 1, "viewRevision": 0}, "command": {"actionId": "contracts.simulate", "params": {}}})
        check("an old context is refused", "stale_context" in json.dumps(stale), stale)

    session(options, "ai", body, env={"CHASM_UX_TOKEN_FILE": str(token)})


def debugger(options):
    """The failing line and opcode are in view, small windows, floating panels."""
    def body(u):
        u.wait("Deploy SimpleVault", 120)
        u.deploy()
        u.debug_revert()
        # Lists settle over a few frames, and only a rendered frame counts headlessly.
        u.shot("opening")
        check("the first view is code, variables and console", bool(u.find("716 REVERT")) is False and u.has("Trace console") and u.has("amount"), u.labels())
        check("rare steps wait in a menu", not u.find("← Into") and not u.find("Step instruction") and bool(u.find("← Over")))
        u.click("More steps")
        u.shot("more")
        check("the menu names their keys", bool(u.find("← Into")) and bool(u.find("Step instruction")))
        u.key("esc")
        u.click("Debugger view")
        u.click("Opcodes")
        time.sleep(0.5)
        check("Step instruction comes with the opcodes", bool(u.find("Step instruction")) and bool(u.find("Next")))
        u.shot("debugger")
        # 720 is the height a new window opens with.
        for height in (720, 790, 820):
            u.send("resize", w=1360, h=height)
            time.sleep(0.8)
            u.shot(f"debugger-high-{height}")
            time.sleep(0.3)
            bottom = min(item["y"] for item in u.shown() if item["label"] == "Trace console")
            rows = [item for item in u.shown() if item["label"] == "716 REVERT"]
            check(f"the current opcode is a whole row in view, {height} px high", bool(rows) and all(170 < row["y"] and row["y"] + row["h"] <= bottom for row in rows), (rows, bottom))
        lines = [item for item in u.shown() if "require(balanceOf[msg.sender]" in item["label"]]
        check("the failing line is in view", any(170 < line["y"] < bottom for line in lines), lines)
        check("the revert reason is readable", any("Insufficient balance" in item["label"] and item["w"] > 300 for item in u.shown()))
        for width, height in ((1100, 700), (900, 600), (760, 520)):
            u.send("resize", w=width, h=height)
            time.sleep(0.8)
            chip = u.find(u.account())
            check(f"the account fits a {width} px window", chip["x"] > u.find("Help")["x"] and chip["x"] + chip["w"] <= width, chip)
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


def debugger_views(options):
    """One click always opens the same debugger, whatever was hidden, arranged or saved before."""
    def workshop(root):
        return shutil.copytree(REPO / "examples" / "debugger", root / "sources")

    def test_view(u, when):
        """The test debugger is on screen, and nothing of another page is."""
        labels = u.labels()
        check(f"the test debugger shows {when}", "Debug a Foundry test" in labels and "Add step" not in labels and "No contract open" not in labels, labels)

    def first(u):
        u.wait("Deploy WorkshopVault", 120)
        u.click("Macros")
        u.click("Debugger")
        u.click("Foundry test or capture")
        time.sleep(0.6)
        u.shot("after-macros")
        test_view(u, "after Macros")
        u.menu("Panels", "Reset layout")
        time.sleep(0.8)
        test_view(u, "after Reset layout")
        for page in ("Contracts", "Explorer", "Converter", "Macros"):
            u.click(page)
            u.click("Debugger")
            time.sleep(0.4)
            test_view(u, f"coming from {page}")
        for entry, title in (("Step debugger layout", "Nothing loaded"), ("Test debugger layout", "Debug a Foundry test")):
            u.click("Contracts")
            u.menu("Panels", entry)
            time.sleep(0.8)
            check(f"{entry} opens its debugger", u.has(title), u.labels())
        check("the sidebar stays", bool(u.find("Choose a transaction")))
        u.click("Contracts")
        time.sleep(0.5)
        u.shot("contracts")
        check("the contract list stays", bool(u.find("Deploy WorkshopVault")))
        u.menu("View", "Show sidebar")
        time.sleep(0.5)
        check("Show sidebar hides it", not u.find("Deploy WorkshopVault"))
        u.menu("View", "Show sidebar")
        time.sleep(0.5)
        check("and shows it again", bool(u.find("Deploy WorkshopVault")))
        u.click("Hide panel")
        time.sleep(0.5)
        check("its own button hides it", not u.find("Deploy WorkshopVault"))
        u.menu("View", "Show sidebar")
        time.sleep(0.5)
        check("Show sidebar undoes that too", bool(u.find("Deploy WorkshopVault")))
        u.click("Debugger")
        u.click("Foundry test or capture")

    def second(u):
        u.wait("3 contracts", 120)
        time.sleep(3)
        settings = json.loads((u.workspace / ".chasm" / "desktop-settings.json").read_text(encoding="utf-8"))
        check("the layout was saved", "layout" in settings, settings)
        u.click("Contracts")
        time.sleep(0.5)
        check("a sidebar an older version hid is back", bool(u.find("Deploy WorkshopVault")))
        u.click("Macros")
        u.click("Debugger")
        u.click("Foundry test or capture")
        time.sleep(0.6)
        test_view(u, "with a layout an older version saved")

    root = session(options, "debugger-views", first, sources=workshop)
    # What `Test debugger layout` and Hide saved before: no sidebar and no Code.
    path = root / "workspace" / ".chasm" / "desktop-settings.json"
    settings = json.loads(path.read_text(encoding="utf-8"))
    for pane in settings["layout"]["panes"]:
        if pane["id"]["kind"] in ("navigation", "debug_code"):
            pane["placement"] = {"mode": "hidden", "return_zone": "left" if pane["id"]["kind"] == "navigation" else "center"}
            settings["layout"]["active"] = {zone: key for zone, key in settings["layout"]["active"].items() if key != pane["id"]["kind"]}
    path.write_text(json.dumps(settings), encoding="utf-8")
    session(options, "debugger-views-reopen", second, root=root)


def test_debugger(options):
    """Choose a test, run it, stop in a function, close it: without the Panels menu."""
    def workshop(root):
        return shutil.copytree(REPO / "examples" / "debugger", root / "sources")

    def button(u, label):
        return u.find(label, role="Button")

    def body(u):
        u.wait("Deploy WorkshopVault", 120)
        u.click("Debugger")
        u.click("Foundry test or capture")
        time.sleep(0.5)
        u.shot("1-form")
        check("the project's test file is offered", bool(button(u, "test/WorkshopVault.t.sol")))
        check("Start waits for a file and says so", button(u, "Start test")["enabled"] is False and u.has("Choose a test file first."))
        u.click("test/WorkshopVault.t.sol")
        check("its tests are offered", bool(button(u, "testWithdraw")) and not button(u, "setUp"), u.labels())
        check("then it waits for trust", button(u, "Start test")["enabled"] is False and u.has("Tick the box above to start."))
        u.click("testWithdraw")
        u.click("I trust this project. The test runs code on this computer.")
        u.shot("2-ready")
        check("now it can start", button(u, "Start test")["enabled"] is not False)
        u.click("Start test")
        u.wait("Paused at", 90)
        for _ in range(6):  # Only a rendered frame counts headlessly.
            u.shot("3-paused")
            time.sleep(0.1)
        here = [item for item in u.shown() if item["label"] == ">"]
        prompt = u.find("Debugger console command", role="TextInput")
        check("the stopped line is marked and in view", len(here) == 1 and 100 < here[0]["y"] < prompt["y"] - 60, here)
        check("the toolbar says where it stopped", u.has("Paused at WorkshopVault.t.sol:21"))
        check("the form is gone", not button(u, "Start test"))
        for width in (1360, 1180, 1100, 900):
            u.send("resize", w=width, h=820)
            time.sleep(0.6)
            u.shot(f"3-paused-{width}")
            stop = button(u, "Stop and close")
            check(f"Stop and close is in view at {width} px", stop and stop["x"] + stop["w"] <= width + 1, stop)
            tabs = {name: button(u, name) for name in ("Variables", "State", "Session")}
            check(f"the pane tabs are whole at {width} px", all(tab and tab["w"] >= 45 for tab in tabs.values()), tabs)
        u.send("resize", w=1360, h=820)

        u.fill("Debugger console command", "b withd")
        u.key("tab")
        check("Tab finds a function by its own name", u.value("Debugger console command") == "b WorkshopVault.withdraw", u.value("Debugger console command"))
        u.key("enter")
        time.sleep(1.5)
        u.key("f5")
        u.wait("Paused at WorkshopVault.sol", 30)
        u.shot("4-in-function")
        check("Continue (F5) stops in that function", u.has("Paused at WorkshopVault.sol:"))
        before = u.labels()
        u.key("f10")
        time.sleep(1.5)
        check("F10 steps over", u.labels() != before and u.has("Paused at WorkshopVault.sol:"))
        u.fill("Debugger console command", "info b")
        u.key("enter")
        time.sleep(0.6)
        check("info b lists it", "function WorkshopVault.withdraw" in (u.value("Debugger console transcript") or ""), u.value("Debugger console transcript"))
        for _ in range(3):
            u.shot("4-console")
            time.sleep(0.1)
        u.fill("Debugger console command", "b nothere")
        u.key("tab")
        check("Tab says when nothing matches", u.has("Nothing starts with nothere."), u.labels())
        u.shot("5-no-match")
        u.key("esc")

        u.click("State")
        time.sleep(0.4)
        panes = {"Stack": ("stack", "0x"), "Memory": ("memory", "free memory pointer"), "Storage": ("storage", "owner"), "Calldata": ("calldata", "withdraw(uint256)"),
                 "Logs": ("logs", "No events"), "Gas": ("gas", "by source line"), "Changes": ("last-stop diff", "gas used"), "Output": ("output", "")}
        for width in (1360, 1100, 900):
            u.send("resize", w=width, h=820)
            time.sleep(0.6)
            u.shot(f"5-state-{width}")
            tabs = {name: button(u, name) for name in panes}
            check(f"every State tab is in view at {width} px", all(tab and tab["x"] + tab["w"] <= width + 1 for tab in tabs.values()), tabs)
        u.send("resize", w=1360, h=820)
        time.sleep(0.6)
        for name, (label, expected) in panes.items():
            u.click(name)
            time.sleep(0.3)
            u.shot(f"5-state-{name.lower()}")
            text = u.value(f"Debugger {label}") or ""
            check(f"{name} reads as text", expected in text and '"' not in text.split("by source line")[0] and "{" not in text.split("by source line")[0], text[:300])
        u.click("Variables")

        u.click("Contracts")
        time.sleep(0.4)
        check("another page shows none of the run", not u.find("Debugger console command") and not button(u, "Stop and close"))
        u.click("Debugger")
        time.sleep(0.4)
        check("coming back shows the run", u.has("Paused at WorkshopVault.sol:"))
        u.click("Stop and close")
        u.until(lambda labels: "Debug a Foundry test" in labels, 30, "the form")
        time.sleep(1)
        u.shot("6-closed")
        check("Stop and close leaves only the form", not button(u, "Continue") and not u.find("Debugger console command") and not u.has("WorkshopVault.withdraw"), u.labels())
        check("what was chosen is kept", button(u, "Start test")["enabled"] is not False, button(u, "Start test"))

        broken = u.workspace / "test" / "WorkshopVault.t.sol"
        good = broken.read_text(encoding="utf-8")
        broken.write_text(good.replace("vault.withdraw(1000);", "vault.missing(1000);"), encoding="utf-8")
        u.click("Start test")
        u.until(lambda labels: any("Why the last run" in label for label in labels), 90, "the reason")
        time.sleep(0.5)
        u.shot("7-compile-error")
        check("a compile error is shown in the form", "missing" in (u.value("Why the last run did not start") or ""), u.value("Why the last run did not start"))
        broken.write_text(good, encoding="utf-8")
        u.click("Start test")
        u.wait("Paused at", 90)
        check("Start works again after it", u.has("Paused at WorkshopVault.t.sol:21"))
        u.click("Stop and close")
        u.until(lambda labels: "Debug a Foundry test" in labels, 30, "the form")

    session(options, "test-debugger", body, sources=workshop)


def menus(options):
    """Every row of the Panels and View menus that can be clicked changes the page."""
    def body(u):
        def state():
            return sorted((item["label"], round(item["x"]), round(item["y"])) for item in u.shown())

        def rows(menu):
            closed = {(item["label"], round(item["y"])) for item in u.shown() if item["role"] == "Button"}
            u.click(menu)
            time.sleep(0.2)
            found = [item for item in u.shown() if item["role"] == "Button" and (item["label"], round(item["y"])) not in closed]
            u.shot(f"{menu.lower()}-{page.lower()}")
            u.key("esc")
            time.sleep(0.2)
            return found

        u.wait("Deploy SimpleVault", 120)
        u.deploy()
        for page in ("Contracts", "Explorer", "Converter", "Macros", "Debugger"):
            u.click(page)
            time.sleep(0.6)
            for menu in ("Panels", "View"):
                for row in rows(menu):
                    if row["enabled"] is False or row["label"].endswith("%") or "layout" in row["label"].lower():
                        continue

                    def choose():
                        # By position: the page can have a button of the same name.
                        u.click(menu)
                        u.send("click", x=row["x"] + row["w"] / 2, y=row["y"] + row["h"] / 2)
                        time.sleep(0.6)

                    before = state()
                    choose()
                    check(f"{page}: {menu} > {row['label']} does something", state() != before, u.labels()[-12:])
                    choose()
                    check(f"{page}: and undoes it", state() == before, sorted(set(state()) ^ set(before))[:8])

    session(options, "menus", body)


def complete(options):
    """Tab in both debugger consoles: commands, variables, mapping keys, breakpoints."""
    def tools(u, prompt):
        def rows():
            return [item["label"] for item in u.shown() if item["role"] == "ListItem"]

        def tab(text):
            u.fill(prompt, text)
            u.key("tab")
            u.shot("list")
            return u.value(prompt), rows()

        return rows, tab

    def step(u):
        prompt = "Trace console command"
        rows, tab = tools(u, prompt)
        u.send("resize", w=1360, h=720)
        u.wait("Deploy SimpleVault", 120)
        u.deploy()
        u.click("PAY deposit")
        u.fill("Call value", "2000")
        u.click("Send")
        u.wait("Transaction confirmed")
        u.click("Debug")
        u.wait(" of ")
        time.sleep(1)
        line, found = tab("p")
        check("Tab fills in a command and lists what follows", line == "print " and any(row.startswith("minDeposit, uint256 = 1") for row in found), (line, found))
        line, found = tab("p bal")
        check("a mapping offers the key this call used", line == "p balanceOf[" and "Anvil #0" in found[0] and "used here" in found[0], (line, found))
        u.key("tab")
        u.key("enter")
        time.sleep(0.5)
        check("the completed line runs", u.has("balanceOf[0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266] (uint256) = ") and u.value(prompt) == "", u.value(prompt))
        line, found = tab("p balanceOf[anvil #1")
        check("an account's name finds its address", line == "p balanceOf[0x70997970C51812dc3A010C7d01b50e0d17dc79C8]" and not found, (line, found))
        line, found = tab("find ss")
        check("only opcodes ahead are offered", line == "find SSTORE" and not found, (line, found))
        line, found = tab("b withd")
        check("a function's name finds it", line == "b SimpleVault.withdraw", (line, found))
        line, found = tab("b depo")
        u.key("enter")
        time.sleep(0.5)
        check("a function takes a breakpoint", u.has("Break in SimpleVault.deposit, entered 1×."), u.labels())
        for command in ("goto 1", "c"):
            u.fill(prompt, command)
            u.key("enter")
            time.sleep(0.5)
        check("Continue stops where it is entered", any("function deposit" in item["label"] and item["y"] > 0 for item in u.shown()), u.labels())
        u.shot("function")
        tab("b ")
        u.key("down")
        u.key("enter")
        check("the arrows and Enter choose", u.value(prompt) == "b entry" and not rows(), u.value(prompt))
        line, found = tab("s")
        u.key("esc")
        check("Escape closes the list", found and not rows() and u.value(prompt) == "s", (found, u.value(prompt)))
        u.key("up")
        check("the arrows still recall commands", u.value(prompt) == "c", u.value(prompt))

    def test(u):
        rows, tab = tools(u, "Debugger console command")
        u.wait("Deploy WorkshopVault", 120)
        u.click("Debugger")
        u.click("Foundry test or capture")
        time.sleep(0.5)
        u.click("test/WorkshopVault.t.sol")
        u.click("testWithdraw")
        u.click("I trust this project. The test runs code on this computer.")
        u.click("Start test")
        u.wait("Paused at", 60)
        line, found = tab("p v")
        check("the test debugger offers state variables", line == "p vault" and not found, (line, found))
        line, found = tab("b ")
        check("breakpoints start at the stopped line", line.startswith("b ") and "vault" in found[0].lower() and not found[0].startswith("WorkshopVault.t.sol:1,"), (line, found))

    def workshop(root):
        return shutil.copytree(REPO / "examples" / "debugger", root / "sources")

    session(options, "complete", step)
    session(options, "complete-test", test, sources=workshop)


def macros(options):
    """Delete a macro: cancel first, then confirm; it stays deleted after a restart."""
    def listed(u):
        return [item["label"] for item in u.shown() if re.fullmatch(r"Macro \d+", item["label"]) and item["role"] == "Button"]

    def saved(u):
        return [item["name"] for item in json.loads((u.workspace / ".chasm" / "desktop-macro-library.json").read_text(encoding="utf-8"))["macros"]]

    def first(u):
        u.wait("Deploy SimpleVault", 120)
        u.click("Macros")
        time.sleep(0.6)
        check("macro actions need a macro", not u.find("Macro actions") and u.find("Run")["enabled"] is False)

        def delete():
            u.click("Macro actions")
            u.click("Delete")
            u.wait("Delete macro?")

        for _ in range(3):
            u.click("New macro")
            time.sleep(0.3)
        u.click("Macro 2")
        delete()
        u.shot("question")
        check("the question names the macro", u.has("Macro 2  ·  0 step(s)"))
        u.click("Cancel")
        time.sleep(0.3)
        check("Cancel keeps it", len(listed(u)) == 3 and not u.has("Delete macro?"), listed(u))
        delete()
        u.key("esc")
        check("Escape keeps it", len(listed(u)) == 3 and not u.has("Delete macro?"), listed(u))
        delete()
        u.click("Delete macro")
        u.wait("Deleted Macro 2.")
        u.shot("deleted")
        check("only that macro is gone", listed(u) == ["Macro 1", "Macro 3"] == saved(u), (listed(u), saved(u)))
        u.click("New macro")
        time.sleep(0.3)
        check("a new macro gets a free name", listed(u) == ["Macro 1", "Macro 3", "Macro 4"], listed(u))
        u.click("Macro 1")
        for _ in range(3):
            delete()
            u.click("Delete macro")
            u.wait("Deleted Macro")
        check("the last one can go too", not listed(u) and saved(u) == [] and not u.find("Macro actions"), listed(u))
        u.shot("empty")
        u.click("New macro")
        time.sleep(0.3)
        for step in ("Take snapshot", "Send transaction"):
            u.click("Add step")
            u.shot("add-step")
            u.click(step)
            time.sleep(0.3)
        u.click("1. Take snapshot")
        u.click("Run")
        u.wait("Nothing was run. Step 2, Contract address")
        check("Run opens the step that is wrong", any(item["label"] == "2. Send transaction" and item["role"] != "Button" for item in u.shown()))
        u.shot("wrong-step")
        u.click("Add step")
        u.key("esc")
        check("Escape closes the menu", not u.has("Go back to snapshot"))
        time.sleep(1)

    def second(u):
        u.wait("Deploy SimpleVault", 120)
        u.click("Macros")
        time.sleep(0.6)
        check("deleted macros stay deleted", listed(u) == ["Macro 1"], listed(u))
        check("steps are kept without a separate save", bool(u.find("2. Send transaction")), u.labels())

    session(options, "macros-reopen", second, root=session(options, "macros", first))


def ledger_sources(root):
    """The vault, which has one mapping, and a contract with a mapping of mappings."""
    sources = vault_sources(root)
    (sources / "Ledger.sol").write_text(
        "// SPDX-License-Identifier: MIT\npragma solidity ^0.8.13;\ncontract Ledger {\n"
        "    mapping(address => uint256) public balanceOf;\n    mapping(address => mapping(address => uint256)) public allowance;\n"
        "    constructor() {\n        balanceOf[msg.sender] = 5;\n        allowance[msg.sender][address(1)] = 7;\n    }\n}\n", encoding="utf-8")
    return sources


def storage(options):
    """Read one entry of a mapping, and of a mapping of mappings, by clicks and keys."""
    def body(u):
        u.wait("Deploy Ledger", 120)
        u.deploy()
        u.click("Storage")
        u.wait("5 variable(s)")
        check("the only mapping has its field ready", bool(u.find("Key of balanceOf (address)", role="TextInput")) and not u.has("Read key"))
        u.fill("Key of balanceOf (address)", "0x" + OWNER)
        check("typing keeps the field", u.value("Key of balanceOf (address)") == "0x" + OWNER, u.value("Key of balanceOf (address)"))
        u.key("enter")
        u.wait("] = 0")
        u.shot("one-mapping")

        u.click("Deploy Ledger")
        time.sleep(0.5)
        u.click("Deploy")
        u.wait("Connected instance")
        u.click("Storage")
        u.wait("2 variable(s)")
        check("two mappings wait for a choice", not u.find("Key of balanceOf (address)", role="TextInput"))
        u.click("Read key of balanceOf")
        u.send("type", text="0x" + OWNER)
        u.key("enter")
        u.wait("] = 5")
        check("Read key puts the cursor in the field", True)
        u.click("Read key of allowance")
        u.send("type", text="0x" + OWNER)
        u.click("Read entry")
        u.wait("Key 2: enter a value of type address.")
        check("one key of two gives no value", not u.has("allowance[0x"))
        u.fill("Key 2 of allowance (address)", "0x" + "1".rjust(40, "0"))
        u.click("Read entry")
        u.wait("] = 7")
        u.shot("two-keys")

    session(options, "storage", body, sources=ledger_sources)


def navigation(options):
    """Every open contract is reachable from the sidebar, and the result has a place at every size."""
    def body(u):
        u.wait("Deploy SimpleVault", 120)
        u.deploy()
        check("no document tabs and no toolbar", not u.find("Layout") and len([item for item in u.shown() if item["label"] == "SimpleVault" and item["role"] == "Button"]) == 1, u.labels())
        check("the functions are listed once", not u.has("Functions"))
        u.click("VIEW owner")
        check("a view function only has Read", bool(u.find("Read")) and not u.find("Send") and not u.find("Try without sending"))
        u.click("Read")
        u.wait("Value read")
        u.click("PAY deposit")
        check("other functions have Send and a try", bool(u.find("Send")) and bool(u.find("Try without sending")) and not u.find("Read"))
        u.click("Try without sending")
        u.until(lambda _: any("BelowMinimum(sent: 0, minimum: 1)" in (item["value"] or "") for item in u.shown()), 30, "the revert reason")
        u.fill("Call value", "5")
        u.click("Try without sending")
        u.wait("It would succeed. Nothing was sent.")
        check("trying sends nothing", node() == 1, node())
        u.shot("tried")

        u.click("Deploy SimpleVault")
        u.click("Details")
        u.fill("Address to attach", VAULT)
        u.click("Attach")
        u.wait("Also open")
        u.click("Explorer")
        u.click("Chain")
        check("the sidebar and the tab agree on Chain", len([item for item in u.shown() if item["label"] == "Chain"]) == 2)
        u.click("Contracts")
        rows = [item for item in u.shown() if item["label"].startswith("SimpleVault at ")]
        check("both open contracts are in the sidebar", len(rows) == 2, u.labels())
        u.click(rows[0]["label"])
        u.click("PAY deposit")
        check("its input and result are kept", u.value("Call value") == "5" and u.has("It would succeed"), u.value("Call value"))
        u.shot("also-open")
        u.click("Close SimpleVault")
        time.sleep(0.4)
        check("closing it stays on this page", not u.has("Also open") and u.has("Connected instance"), u.labels())

        u.click("Hide panel")
        time.sleep(0.5)
        check("without the sidebar the page lists the functions", u.has("Functions"))
        u.menu("View", "Show sidebar")
        time.sleep(0.5)
        check("and not beside it", not u.has("Functions"))

        for width in (1100, 900):
            u.send("resize", w=width, h=720)
            time.sleep(0.8)
            result = next((item for item in u.shown() if item["label"].startswith("It would succeed")), None)
            if result is None:
                u.click("Result")
                result = next((item for item in u.shown() if item["label"].startswith("It would succeed")), None)
                u.shot(f"result-{width}")
                u.click("Interact")
            send = u.find("Send")
            u.shot(f"narrow-{width}")
            check(f"at {width} px the inputs and the result fit", bool(result) and bool(send) and send["x"] + send["w"] <= width and result["x"] + result["w"] <= width, (send, result))

    session(options, "navigation", body)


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
        u.click("Read")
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


def demo(options):
    """The demo guide (docs/DEMO.md): a revert, a theft, undo, and the fix."""
    attacker = "0x70997970C51812dc3A010C7d01b50e0d17dc79C8"

    def sources(root):
        return shutil.copytree(REPO / "examples" / "demo", root / "sources")

    def move(u, amount, nth=0):
        u.click("TX move", nth=nth)
        u.fill("from (address)", "0x" + OWNER)
        u.fill("to (address)", attacker)
        u.fill("amount (uint256)", amount)
        u.click("ether to wei")
        u.click("Send")

    def body(u):
        u.send("resize", w=1360, h=720)
        u.wait("Deploy DemoVault", 120)
        u.click("Wallet")
        u.click("Anvil dev key #0")
        u.click("Deploy DemoVault")
        time.sleep(0.4)
        u.click("Deploy")
        u.wait("Connected instance")
        u.click("PAY deposit")
        u.click("ether")
        u.fill("Call value", "2")
        u.click("Send")
        u.wait("Transaction confirmed")

        u.click("TX withdraw")
        u.fill("amount (uint256)", "5")
        u.click("ether to wei")
        u.click("Send")
        u.wait("Reverted before sending")
        reason = "NotEnough(available: 2000000000000000000, requested: 5000000000000000000)"
        check("the revert names both amounts", u.has(reason) and node() == 2, node())
        u.shot("revert")
        u.click("Debug this call")
        u.wait(" of ")
        time.sleep(1)
        u.click("Variables")
        time.sleep(1)
        check("the debugger names the same amounts", u.has(reason))
        check("the local variable is shown", u.has("available") and u.has("2 ether"))
        u.shot("debug-revert")

        u.click("Wallet")
        u.click("Anvil dev key #1")
        time.sleep(1)
        move(u, "2")
        u.wait("Transaction confirmed")
        u.click("Debug")
        u.wait(" of ")
        time.sleep(1)
        u.click("Variables")
        time.sleep(1)
        u.click("Debugger view")
        u.click("Opcodes")
        time.sleep(0.5)
        u.click("Next")  # the first SSTORE
        time.sleep(0.5)
        u.click("Step instruction", contains=True)
        time.sleep(0.8)
        check("the debugger shows whose balance is moved, and who signed", u.has("(Anvil #0)") and u.has("(Anvil #1, signer)"))
        u.shot("debug-move")
        u.click("Contracts")
        u.click("TX withdraw")
        u.fill("amount (uint256)", "2")
        u.click("ether to wei")
        u.click("Send")
        u.wait("Transaction confirmed")
        time.sleep(2)
        check("the second account took the deposit", int(rpc("eth_getBalance", VAULT, "latest"), 16) == 0 and " 10001.99" in u.account(), u.account())
        u.shot("stolen")

        u.click("Explorer")
        time.sleep(1)
        u.click("Timeline")
        time.sleep(0.5)
        u.shot("timeline")
        row = next(item for item in u.shown() if item["label"].startswith("before DemoVault.move"))
        undo = min((item for item in u.shown() if item["label"] == "Revert to here" and item["role"] == "Button"), key=lambda item: abs(item["y"] - row["y"]))
        u.send("click", x=undo["x"] + undo["w"] / 2, y=undo["y"] + undo["h"] / 2)
        u.wait("Reverted to before")
        time.sleep(1)
        check("the theft is undone", node() == 2 and int(rpc("eth_getBalance", VAULT, "latest"), 16) == 2 * 10**18, node())

        source = u.workspace / "DemoVault.sol"
        text = source.read_text(encoding="utf-8")
        line = "        uint256 available = balanceOf[from];\n"
        assert text.count(line) == 1
        source.write_text(text.replace(line, '        require(msg.sender == from, "Not your deposit");\n' + line), encoding="utf-8")
        u.click("Contracts")
        u.click("Recompile")
        u.wait("artifact is missing or changed", 60)
        u.click("Deploy DemoVault")
        time.sleep(0.5)
        u.click("Deploy")
        u.wait("Deployed DemoVault")
        time.sleep(1)
        move(u, "2", nth=1)  # the old deployment is still listed first
        u.wait("Not your deposit")
        check("the fixed contract refuses the theft", node() == 3, node())
        u.shot("fixed")

    session(options, "demo", body, sources=sources)


FLOWS = {flow.__name__: flow for flow in (welcome, contract, demo, ai, debugger, debugger_views, test_debugger, menus, complete, macros, storage, navigation, pages, keystore, busy_ports, no_foundry, foundry, fork)}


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
