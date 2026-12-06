"""Run a synthetic Chasm CLI console session without Python on the child's PATH.

Python is only the test harness; the staged launcher and the debugger are native Rust.
No RPC, network, secrets, project cache or output artifacts are used.
"""

import os
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main():
    suffix = ".exe" if os.name == "nt" else ""
    launcher = ROOT / "target" / "debug" / f"chasm-desktop-stage{suffix}"
    fixture = ROOT / "debugger" / "tests" / "foundry_project" / "test" / "Token.t.sol"
    with tempfile.TemporaryDirectory(prefix="chasm-no-python-") as empty_path:
        # Do not copy arbitrary environment variables or credentials into the test.
        env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "USERPROFILE", "HOME", "TEMP", "TMP") if key in os.environ}
        env["PATH"] = empty_path
        env["CHASM_PYTHON"] = str(Path(empty_path) / "missing-python")
        env["CHASM_DEBUGGER_PYTHON"] = str(Path(empty_path) / "missing-python")
        result = subprocess.run(
            [str(launcher), "cli", "run", "--console", "--no-install", "--no-cache",
             "-m", "testMintAsOwner", str(fixture)],
            input=b"bt\nnext\ninfo frame\nquit\n", stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, env=env, cwd=ROOT, timeout=120, check=False,
        )
    assert result.returncode == 0, f"CLI exited {result.returncode}: {result.stderr.decode(errors='replace')}"
    output = result.stdout.decode("utf-8", errors="replace")
    assert "testMintAsOwner" in output and "Token.t.sol:18" in output, "first pause missing"
    assert "Token.t.sol:19" in output, "next did not reach the following line"
    assert "gas_remaining" in output, "frame inspection missing"
    print("Chasm CLI console: paused, stepped, inspected and exited with no Python on child PATH")


if __name__ == "__main__":
    main()
