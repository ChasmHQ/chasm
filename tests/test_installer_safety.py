"""Exercise installer preflight on disposable paths; never install or change user PATH.

Every target and sentinel is created inside one fresh temporary directory. A linked
parent must be rejected before either script can create or remove any installation.
"""

import functools
import hashlib
import http.server
import io
import os
import platform
import shutil
import subprocess
import tarfile
import tempfile
import threading
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


MARKER = b"chasm-install-package-v1\n"
# The first PowerShell on a fresh CI machine can take more than 15 seconds to start.
TIMEOUT = 180


class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


class ReleaseDownloadTests(unittest.TestCase):
    """The no-argument installer against a local stand-in for the release page."""

    def setUp(self):
        windows = os.name == "nt"
        if not windows and (platform.system(), platform.machine()) not in {("Darwin", "arm64"), ("Linux", "x86_64")}:
            self.skipTest("no release package exists for this platform")
        temporary = tempfile.TemporaryDirectory(prefix="chasm-release-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.site = self.root / "site"
        self.home = self.root / "home"
        self.site.mkdir()
        self.home.mkdir()
        handler = functools.partial(QuietHandler, directory=str(self.site))
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        keep = ("SystemRoot", "WINDIR", "SystemDrive", "PATH", "PATHEXT", "PSModulePath", "PROCESSOR_ARCHITECTURE", "ProgramFiles")
        self.env = {key: os.environ[key] for key in keep if key in os.environ}
        self.env.update(CHASM_RELEASE_URL=f"http://127.0.0.1:{server.server_port}", HOME=str(self.home), USERPROFILE=str(self.home),
                        LOCALAPPDATA=str(self.home), TEMP=str(self.root), TMP=str(self.root), TMPDIR=str(self.root))
        if windows:
            self.archive = self.site / "chasm-windows-x64.zip"
            powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
            self.command = [str(powershell), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(ROOT / "install.ps1"), "-NoPath"]
        else:
            name = "chasm-macos-arm64" if platform.system() == "Darwin" else "chasm-linux-x64"
            self.archive = self.site / f"{name}.tar.gz"
            self.command = ["bash", str(ROOT / "install.sh")]

    def publish(self, checksum=None):
        """A package whose installer only records that it ran."""
        if os.name == "nt":
            script = b"param([switch]$NoPath)\nSet-Content -LiteralPath (Join-Path $env:LOCALAPPDATA 'ran.txt') -Value 'yes'\n"
            with zipfile.ZipFile(self.archive, "w") as package:
                package.writestr("chasm-test/chasm-package.txt", MARKER)
                package.writestr("chasm-test/install.ps1", script)
        else:
            with tarfile.open(self.archive, "w:gz") as package:
                for name, data in (("chasm-package.txt", MARKER), ("install.sh", b'echo yes > "$HOME/ran.txt"\n')):
                    entry = tarfile.TarInfo(f"chasm-test/{name}")
                    entry.size = len(data)
                    package.addfile(entry, io.BytesIO(data))
        digest = checksum or hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.archive.with_name(self.archive.name + ".sha256").write_text(f"{digest}  {self.archive.name}\n", encoding="ascii")

    def install(self):
        result = subprocess.run(self.command, env=self.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=TIMEOUT, check=False)
        return result.returncode, " ".join(result.stdout.decode(errors="replace").split()), (self.home / "ran.txt").exists()

    def test_a_matching_package_is_installed(self):
        self.publish()
        code, output, ran = self.install()
        self.assertEqual((code, ran), (0, True), output)
        self.assertEqual([path.name for path in self.root.iterdir() if path.name not in {"site", "home"}], [], "the download was left behind")

    def test_a_changed_package_is_refused(self):
        self.publish(checksum="0" * 64)
        code, output, ran = self.install()
        self.assertNotEqual(code, 0)
        self.assertFalse(ran)
        self.assertIn("does not match its SHA-256", output)

    def test_a_missing_release_points_to_the_source_build(self):
        code, output, ran = self.install()
        self.assertNotEqual(code, 0)
        self.assertFalse(ran)
        self.assertIn("build from source", output)


class PackageRoundTripTests(unittest.TestCase):
    """An extracted package of stand-in files, installed and removed again."""

    def test_everything_installed_is_removed_again(self):
        windows = os.name == "nt"
        with tempfile.TemporaryDirectory(prefix="chasm-package-") as directory:
            root = Path(directory).resolve()
            package, home, tools = root / "package", root / "home", root / "tools"
            share = package if windows else package / "share/chasm"
            native = share / ("native-debugger" if windows else "native-debugger/bin")
            suffix = ".exe" if windows else ""
            assets = ["mainnet/synthetic-replay.json", "web-debugger/source-replay.json", "web-debugger/build-info.json", "web-debugger/WorkshopVault.sol"]
            skill = ["SKILL.md", "references/quickstart.md", "references/native-workspace.md"]
            files = [package / "chasm.exe" if windows else package / "bin/chasm", native / f"chasm-native{suffix}", native / f"chasm-native-worker{suffix}"]
            files += [share / "debugger/examples" / name for name in assets] + [share / "skills/chasm-bugbounty" / name for name in skill]
            files += [tools / (name + (".cmd" if windows else "")) for name in ("forge", "anvil", "cast", "git")]
            for file in files:
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text("stand-in", encoding="ascii")
                file.chmod(0o755)
            (package / "chasm-package.txt").write_bytes(MARKER)
            home.mkdir()
            for name in ("install", "uninstall"):
                shutil.copy(ROOT / (name + (".ps1" if windows else ".sh")), package)
            env = dict(os.environ, HOME=str(home), LOCALAPPDATA=str(home), PATH=str(tools) + os.pathsep + os.environ["PATH"])

            def run(name, *options, env=env):
                if windows:
                    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
                    command = [str(powershell), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(package / f"{name}.ps1"), *options]
                else:
                    command = ["bash", str(package / f"{name}.sh"), "--prefix", str(home / "Chasm")]
                result = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=TIMEOUT, check=False)
                return result.returncode, result.stdout.decode(errors="replace")

            # Foundry is missing and nobody can answer the question: stop, and say so.
            bare = dict(env, PATH=str(Path(os.environ["SystemRoot"]) / "System32") if windows else "/usr/bin:/bin")
            code, output = run("install", *(["-NoPath"] if windows else []), env=bare)
            self.assertNotEqual(code, 0, "installed without an answer")
            self.assertIn("Installation cancelled", output)
            self.assertEqual([path for path in home.rglob("*") if path.is_file()], [], output)
            code, output = run("install", *(["-NoPath"] if windows else []))
            self.assertEqual(code, 0, output)
            installed = home / "Chasm" / ("" if windows else "share/chasm")
            for name in skill:
                self.assertTrue((installed / "skills/chasm-bugbounty" / name).is_file(), output)
            code, output = run("install", *(["-NoPath"] if windows else []))
            self.assertNotEqual(code, 0, "a second install replaced the first")
            code, output = run("uninstall")
            self.assertEqual(code, 0, output)
            self.assertEqual([path for path in home.rglob("*") if path.is_file()], [], output)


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
                    env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=TIMEOUT, check=False,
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
                # The installer may first ask about missing tools.
                result = subprocess.run(command, env=env, cwd=ROOT, input=b"y\n", stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=TIMEOUT, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(expected, result.stdout + result.stderr)
                self.assertEqual(sentinel.read_text(encoding="ascii"), "keep")


if __name__ == "__main__":
    unittest.main()
