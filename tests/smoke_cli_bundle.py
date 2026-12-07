"""Verify the staged native CLI from a disposable installed-layout directory.

No installer runs and no system or user PATH is changed. The Python process is only a
harness; the child PATH has no Python. The local test fixture is synthetic and `--no-cache`
prevents project artifacts. The staging executable never uses the desktop's installed name.
Use --stage and --native-dir to test binaries built in an isolated target directory.
"""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXT = ".exe" if os.name == "nt" else ""
STAGE = ROOT / "target" / "debug" / f"chasm-desktop-stage{EXT}"
SOURCE = ROOT / "native-debugger" / "target" / "debug"
FIXTURE = ROOT / "debugger" / "tests" / "foundry_project" / "test" / "Token.t.sol"


def run(executable, args, env, input_bytes=b""):
    return subprocess.run([str(executable), *args], input=input_bytes, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, cwd=ROOT, env=env, timeout=120, check=False)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage", type=Path, default=STAGE, help="desktop staging executable")
    parser.add_argument("--native-dir", type=Path, default=SOURCE, help="directory containing the native CLI and worker")
    args = parser.parse_args()
    stage = args.stage.resolve(strict=True)
    source = args.native_dir.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="chasm-stage-bundle-") as temporary:
        root = Path(temporary)
        bin_dir = root / "bin"
        bin_dir.mkdir()
        staged = bin_dir / f"chasm-desktop-stage{EXT}"
        shutil.copy2(stage, staged)
        native = bin_dir / "native-debugger" if os.name == "nt" else root / "share" / "chasm" / "native-debugger" / "bin"
        native.mkdir(parents=True)
        for name in ("chasm-native", "chasm-native-worker"):
            shutil.copy2(source / f"{name}{EXT}", native / f"{name}{EXT}")

        env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "USERPROFILE", "HOME", "TEMP", "TMP") if key in os.environ}
        empty_path = root / "empty-path"
        empty_path.mkdir()
        env["PATH"] = str(empty_path)
        env["CHASM_PYTHON"] = str(empty_path / "missing-python")
        env["CHASM_DEBUGGER_PYTHON"] = str(empty_path / "missing-python")

        gui_help = run(staged, ["--help"], env)
        assert gui_help.returncode == 0 and b"desktop workbench" in gui_help.stdout, "GUI launcher help changed"
        help_result = run(staged, ["cli", "run", "--help"], env)
        assert help_result.returncode == 0 and b"--console" in help_result.stdout, "bundled CLI help failed"
        bad_command = run(staged, ["cli", "not-a-command"], env)
        assert bad_command.returncode == 2 and b"invalid choice" in bad_command.stderr, "CLI error/exit code not forwarded"
        worker = run(native / f"chasm-native-worker{EXT}", [], env,
                     b'{"id":"hello","method":"hello","params":{}}\n')
        assert worker.returncode == 0, "bundled worker failed"
        messages = worker.stdout.splitlines()
        assert len(messages) == 1, "worker emitted non-protocol stdout"
        assert json.loads(messages[0])["result"]["protocol"] == "chasm-web-debugger/1", "worker handshake changed"
        session = run(staged, ["cli", "run", "--console", "--no-install", "--no-cache", "-m", "testMintAsOwner", str(FIXTURE)],
                      env, b"next\nquit\n")
        assert session.returncode == 0, f"bundled session failed: {session.stderr.decode(errors='replace')}"
        assert b"Token.t.sol:18" in session.stdout and b"Token.t.sol:19" in session.stdout, "bundled session did not step"

        # A second fresh staging tree intentionally lacks the CLI; no fallback to PATH or
        # Python is allowed. The first tree is left untouched until its own cleanup.
        missing_dir = root / "missing"
        missing_dir.mkdir()
        missing = missing_dir / f"chasm-desktop-stage{EXT}"
        shutil.copy2(stage, missing)
        failed = run(missing, ["cli", "--help"], env)
        assert failed.returncode != 0, "missing bundled debugger unexpectedly succeeded"
        assert b"Native debugger is unavailable" in failed.stderr, "missing payload error not reported"
    print("Staged installed-layout CLI: local payload, no Python child PATH, step and missing-payload refusal OK")


if __name__ == "__main__":
    main()
