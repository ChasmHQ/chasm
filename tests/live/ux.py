"""Drive the real Chasm UI headlessly: pointer and keys in, PNG screenshots out.

The window is the production `run()` inside the ignored test
`desktop::ux_driver_tests::ux_session`, with a disposable workspace, keystore
and case folder. It never attaches to an existing desktop or node: it refuses
to start while port 3000 or 8545 is taken.

    from ux import Session
    with Session(test_exe, sources) as ui:
        ui.click("Deploy"); ui.fill("minDeposit (uint256)", "1"); ui.shot("deploy")
"""
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
from pathlib import Path

TEST = "desktop::ux_driver_tests::ux_session"


def port_free(port):
    with socket.socket() as probe:
        return probe.connect_ex(("127.0.0.1", port)) != 0


class Session:
    def __init__(self, exe, sources, shots, root=None):
        self.exe, self.shots = str(exe), Path(shots)
        self.root = Path(root or tempfile.mkdtemp(prefix="chasm-ux-"))
        self.workspace = self.root / "workspace"
        if not self.workspace.exists():
            shutil.copytree(sources, self.workspace)
        self.shots.mkdir(parents=True, exist_ok=True)
        self.process = None

    def start(self):
        for port in (3000, 8545):
            if not port_free(port):
                raise SystemExit(f"Port {port} is in use; close its owner first.")
        for stale in list(self.root.glob("in-*.json")) + list(self.root.glob("out-*.json")):
            stale.unlink()
        env = dict(os.environ, CHASM_UX_DIR=str(self.root), RUST_MIN_STACK=str(64 << 20))
        for name, folder in (("CHASM_KEYSTORE_DIR", "keystores"), ("CHASM_CASE_DIR", "cases"), ("LOCALAPPDATA", "appdata")):
            (self.root / folder).mkdir(exist_ok=True)
            env[name] = str(self.root / folder)
        self.count = 0
        self.log = open(self.root / "session.log", "ab")
        self.process = subprocess.Popen([self.exe, "--ignored", "--exact", TEST, "--nocapture"], env=env, stdout=self.log, stderr=self.log)
        return self

    __enter__ = start

    def __exit__(self, *_):
        if self.process and self.process.poll() is None:
            self.process.kill()
            self.process.wait(15)
        self.log.close()

    def send(self, op, timeout=60, **params):
        target = self.root / f"in-{self.count}.json"
        pending = target.with_suffix(".tmp")
        pending.write_text(json.dumps({"op": op, **params}), encoding="utf-8")
        pending.replace(target)
        reply = self.root / f"out-{self.count}.json"
        self.count += 1
        end = time.time() + timeout
        while not reply.exists():
            if self.process.poll() is not None:
                raise SystemExit(f"Chasm exited ({self.process.returncode}); see {self.root / 'session.log'}")
            if time.time() > end:
                raise SystemExit(f"{op} timed out")
            time.sleep(0.02)
        while True:
            try:
                out = json.loads(reply.read_text(encoding="utf-8"))
                break
            except PermissionError:  # Windows: the rename has not settled yet
                time.sleep(0.02)
        if "error" in out:
            raise SystemExit(out["error"])
        return out["ok"]

    def dump(self):
        return self.send("dump")

    def texts(self):
        return [item["label"] for item in self.dump()]

    def find(self, label, role=None, nth=0, contains=False):
        """The nth match with a size, or None."""
        found = [i for i in self.dump() if (label in i["label"] if contains else i["label"] == label)
                 and (role is None or i["role"] == role) and i["w"] > 0 and i["h"] > 0]
        return found[nth] if len(found) > nth else None

    def click(self, label, role="Button", nth=0, contains=False, wait=0.3):
        item = self.find(label, role, nth, contains)
        if item is None:
            raise SystemExit(f"no {role} {label!r}")
        if item["enabled"] is False:
            raise SystemExit(f"{label!r} is disabled")
        self.send("click", x=item["x"] + item["w"] / 2, y=item["y"] + item["h"] / 2)
        time.sleep(wait)
        return item

    def fill(self, label, text, nth=0, contains=False):
        self.click(label, role="TextInput", nth=nth, contains=contains, wait=0.05)
        self.send("key", text="ctrl+a")
        self.send("key", text="backspace")
        self.send("type", text=text)
        time.sleep(0.2)

    def key(self, text, wait=0.3):
        self.send("key", text=text)
        time.sleep(wait)

    def until(self, predicate, seconds=30, what="condition"):
        """Poll the labels until predicate(texts) is true; returns the seconds it took."""
        start = time.time()
        while time.time() - start < seconds:
            if predicate(self.texts()):
                return time.time() - start
            time.sleep(0.2)
        raise SystemExit(f"timed out waiting for {what}")

    def shot(self, name):
        self.send("shot", path=str(self.shots / f"{name}.png"))

    def close(self, timeout=60):
        self.send("close")
        return self.process.wait(timeout)
