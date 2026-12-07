"""Exercise installer preflight on disposable paths; never install or change user PATH.

Every target and sentinel is created inside one fresh temporary directory. A linked
parent must be rejected before either script can create or remove any installation.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class InstallerSafetyTests(unittest.TestCase):
    def test_linked_parent_fails_before_any_installer_or_uninstaller_write(self):
        with tempfile.TemporaryDirectory(prefix="chasm-preflight-") as directory:
            root = Path(directory)
            real = root / "real"
            real.mkdir()
            link = root / "linked"
            env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "USERPROFILE", "HOME", "TEMP", "TMP", "PATH") if key in os.environ}
            if os.name == "nt":
                powershell = Path(env["SystemRoot"]) / "System32" / "WindowsPowerShell" / "v1.0" / "powershell.exe"
                env["CHASM_TEST_LINK"] = str(link)
                env["CHASM_TEST_TARGET"] = str(real)
                setup = subprocess.run(
                    [str(powershell), "-NoProfile", "-Command",
                     "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:CHASM_TEST_LINK -Target $env:CHASM_TEST_TARGET | Out-Null"],
                    env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=15, check=False,
                )
                if setup.returncode:
                    self.skipTest("the system does not permit test junction creation")
                install_root = real / "Chasm"
                install_root.mkdir()
                worker = install_root / "debugger"
                worker.mkdir()
                (worker / ".chasm-installed").write_text("chasm-desktop-worker-v1\n", encoding="ascii")
                sentinel = worker / "sentinel.txt"
                sentinel.write_text("keep", encoding="ascii")
                env["LOCALAPPDATA"] = str(link)
                install = [str(powershell), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(ROOT / "install.ps1"), "-NativeOnly", "-NoPath"]
                uninstall = [str(powershell), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(ROOT / "uninstall.ps1"), "-WorkerOnly"]
                expected = b"linked path"
            else:
                try:
                    link.symlink_to(real, target_is_directory=True)
                except OSError:
                    self.skipTest("the system does not permit test symlink creation")
                worker = real / "share" / "chasm" / "debugger"
                worker.mkdir(parents=True)
                (worker / ".chasm-installed").write_text("chasm-desktop-worker-v1\n", encoding="ascii")
                sentinel = worker / "sentinel.txt"
                sentinel.write_text("keep", encoding="ascii")
                install = ["bash", str(ROOT / "install.sh"), "--with-debugger", "--prefix", str(link)]
                uninstall = ["bash", str(ROOT / "uninstall.sh"), "--worker-only", "--prefix", str(link)]
                expected = b"symbolic link"
            for command in (install, uninstall):
                result = subprocess.run(command, env=env, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=20, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(expected, result.stdout + result.stderr)
                self.assertEqual(sentinel.read_text(encoding="ascii"), "keep")


if __name__ == "__main__":
    unittest.main()
