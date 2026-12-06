"""Exercise `chasm cli` through the staged launcher in a private Windows ConPTY.

Build `chasm-desktop-stage` and the native-debugger binaries first. This uses the
synthetic Foundry fixture, no RPC, no desktop clipboard and no fixed port.
"""

import ctypes as c
import os
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes as w
from pathlib import Path
from threading import Condition, Thread

ROOT = Path(__file__).resolve().parents[1]


def child(argv):
    import msvcrt

    with open("CONIN$", "rb", buffering=0) as inp, open("CONOUT$", "wb", buffering=0) as out:
        def mode():
            flags = w.DWORD()
            if not c.windll.kernel32.GetConsoleMode(w.HANDLE(msvcrt.get_osfhandle(inp.fileno())), c.byref(flags)):
                raise c.WinError()
            return flags.value

        before = mode()
        code = subprocess.call(argv, stdin=inp, stdout=out, stderr=out)
        assert mode() == before, "debugger did not restore console input flags"
        return code


def smoke(mouse):
    import msvcrt

    kernel = c.WinDLL("kernel32", use_last_error=True)
    handle, ptr, size = w.HANDLE, c.c_void_p, c.c_size_t

    class Coord(c.Structure):
        _fields_ = [("x", c.c_short), ("y", c.c_short)]

    class Startup(c.Structure):
        _fields_ = [("cb", w.DWORD), ("reserved", ptr), ("desktop", ptr), ("title", ptr),
                    *[(key, w.DWORD) for key in ("x", "y", "width", "height", "cx", "cy", "fill", "flags")],
                    ("show", w.WORD), ("len_reserved", w.WORD), ("reserved2", ptr),
                    ("stdin", handle), ("stdout", handle), ("stderr", handle), ("attrs", ptr)]

    class Process(c.Structure):
        _fields_ = [("process", handle), ("thread", handle), ("pid", w.DWORD), ("tid", w.DWORD)]

    def bind(name, result, *args):
        fn = getattr(kernel, name)
        fn.restype, fn.argtypes = result, args
        return fn

    def check(ok):
        if not ok:
            raise c.WinError(c.get_last_error())

    create = bind("CreatePseudoConsole", c.c_long, Coord, handle, handle, w.DWORD, c.POINTER(handle))
    close = bind("ClosePseudoConsole", None, handle)
    resize = bind("ResizePseudoConsole", c.c_long, handle, Coord)
    init = bind("InitializeProcThreadAttributeList", w.BOOL, ptr, w.DWORD, w.DWORD, c.POINTER(size))
    update = bind("UpdateProcThreadAttribute", w.BOOL, ptr, w.DWORD, size, ptr, size, ptr, ptr)
    delete = bind("DeleteProcThreadAttributeList", None, ptr)
    spawn = bind("CreateProcessW", w.BOOL, w.LPCWSTR, w.LPWSTR, ptr, ptr, w.BOOL, w.DWORD,
                 ptr, w.LPCWSTR, c.POINTER(Startup), c.POINTER(Process))
    wait = bind("WaitForSingleObject", w.DWORD, handle, w.DWORD)
    exit_code = bind("GetExitCodeProcess", w.BOOL, handle, c.POINTER(w.DWORD))
    release = bind("CloseHandle", w.BOOL, handle)
    terminate = bind("TerminateProcess", w.BOOL, handle, w.DWORD)
    input_read, input_write = os.pipe()
    output_read, output_write = os.pipe()
    pc, proc = handle(), Process()
    data, condition = bytearray(), Condition()

    def drain():
        with os.fdopen(output_read, "rb", buffering=0) as reader:
            while chunk := reader.read(65536):
                with condition:
                    data.extend(chunk)
                    condition.notify_all()

    def see(marker, start=0):
        deadline = time.monotonic() + 30
        with condition:
            while data.find(marker, start) == -1:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or wait(proc.process, 0) == 0:
                    raise AssertionError(f"missing {marker!r}; last terminal bytes: {bytes(data[-200:])!r}")
                condition.wait(min(remaining, 0.5))
            return len(data)

    reader = Thread(target=drain, daemon=True)
    reader.start()
    try:
        hr = create(Coord(150, 46), msvcrt.get_osfhandle(input_read), msvcrt.get_osfhandle(output_write), 0, c.byref(pc))
        if hr:
            raise OSError(f"CreatePseudoConsole HRESULT {hr:#x}")
        length = size()
        init(None, 1, 0, c.byref(length))
        attrs = c.create_string_buffer(length.value)
        check(init(attrs, 1, 0, c.byref(length)))
        try:
            check(update(attrs, 0, 0x20016, pc, c.sizeof(handle), None, None))
            startup = Startup(cb=c.sizeof(Startup), attrs=c.addressof(attrs))
            exe = ROOT / "target/debug/chasm-desktop-stage.exe"
            fixture = ROOT / "debugger/tests/foundry_project/test/Token.t.sol"
            cmd = subprocess.list2cmdline([sys._base_executable, "-I", __file__, "--child", str(exe),
                                           "cli", "run", "--no-install", "--no-cache", *([] if mouse else ["--no-mouse"]),
                                           "-m", "testMintAsOwner", str(fixture)])
            check(spawn(sys._base_executable, c.create_unicode_buffer(cmd), None, None, False, 0x80000,
                        None, str(ROOT), c.byref(startup), c.byref(proc)))
        finally:
            delete(attrs)
        see(b"\x1b[?1049h")
        see(b"testMintAsOwner")
        see(b"SOURCE")
        # Tab must complete without executing; Ctrl+U clears the prompt before quitting.
        start = len(data)
        os.write(input_write, b"cont\t")
        # Ratatui writes only the changed suffix after Tab, not the unchanged `cont`.
        see(b"inue", start)
        if resize(pc, Coord(100, 32)):
            raise OSError("ResizePseudoConsole failed")
        # Exercise both a typed quit and Ctrl+C with no selection.
        os.write(input_write, b"\x15\x03" if mouse else b"\x15quit\r")
        if wait(proc.process, 30000) != 0:
            raise AssertionError("fullscreen runner did not exit")
        status = w.DWORD()
        check(exit_code(proc.process, c.byref(status)))
        assert status.value == 0, status.value
    finally:
        if proc.process:
            if wait(proc.process, 0) == 258:
                terminate(proc.process, 1)
                wait(proc.process, 5000)
            release(proc.thread)
            release(proc.process)
        os.close(input_read)
        os.close(input_write)
        os.close(output_write)
        if pc:
            close(pc)
        reader.join(5)
    assert not reader.is_alive(), "output pipe did not close"
    assert data.find(b"\x1b[?1049l", data.index(b"\x1b[?1049h") + 1) != -1, "alternate screen not restored"
    ending = "Ctrl+C" if mouse else "quit"
    print(f"Chasm CLI ConPTY ({'mouse' if mouse else 'no-mouse'}): rendered, completed Tab, resized, exited with {ending} and restored terminal")


if __name__ == "__main__":
    if os.name != "nt":
        raise SystemExit("Requires Windows ConPTY")
    if sys.argv[1:2] == ["--child"]:
        sys.exit(child(sys.argv[2:]))
    # The Python harness uses its absolute executable; the launched Chasm/debugger
    # sees an empty PATH and deliberately invalid optional Python interpreter paths.
    with tempfile.TemporaryDirectory(prefix="chasm-no-python-") as empty_path:
        os.environ["PATH"] = empty_path
        os.environ["CHASM_PYTHON"] = str(Path(empty_path) / "missing-python")
        os.environ["CHASM_DEBUGGER_PYTHON"] = str(Path(empty_path) / "missing-python")
        smoke(mouse=False)
        smoke(mouse=True)
