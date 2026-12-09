"""Local JSONL fixture: no network, native engine, or Foundry required."""
import json
import os
import subprocess
import sys
import time
from pathlib import Path

record = Path(sys.argv[0]).with_suffix(".record")
breakpoints = []
def snapshot(params=None):
    return {"status": {"state": "paused", "stopped": True}, "pc": 0,
            "capabilities": {"source": True, "restart": False}, "panes": {},
            "breakpoints": {"breakpoints": breakpoints}, "params": params,
            "workerPid": os.getpid()}

for line in sys.stdin:
    request = json.loads(line)
    with record.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps({**request, "workerPid": os.getpid()}) + "\n")
    method = request["method"]
    params = request.get("params", {})
    if method == "hello":
        result = {"protocol": "chasm-web-debugger/1", "available": True}
    elif method == "start":
        if params.get("mode") == "foundry":
            breakpoints = [{"id": number, "description": f"{number} pc {spec}",
                            "enabled": True, "temporary": False, "condition": None}
                           for number, spec in enumerate(params.get("breakpoints", []), 1)]
            result = snapshot(params)
        else:
            capture = json.loads(Path(params["capture_path"]).read_text(encoding="utf-8"))
            if capture.get("mockStartFailure"):
                print(json.dumps({"id": request["id"], "error": {"code": "start_failed", "message": "synthetic start failure"}}), flush=True)
                continue
            if capture.get("mockHoldStart"):
                for _ in range(1000):
                    if record.with_suffix(".release").exists():
                        break
                    time.sleep(0.01)
            result = {"status": {"state": "paused"}, "pc": 0, "params": params, "workerPid": os.getpid()}
    elif params.get("action") == "hang":
        # Verify independent cancellation kills a descendant, not just the service.
        descendant = subprocess.Popen([sys.executable, "-I", "-c", "import time; time.sleep(120)"])
        record.with_suffix(".child").write_text(str(descendant.pid), encoding="ascii")
        time.sleep(120)
        result = {}
    elif params.get("action") == "crash":
        os._exit(23)
    elif params.get("action") == "oversized":
        sys.stdout.write("x" * (16 * 1024 * 1024 + 1))
        sys.stdout.flush()
        time.sleep(120)
    elif params.get("action") == "error":
        print(json.dumps({"id": request["id"], "error": {"code": "operation_failed", "message": "mock rejected https://secret.example/token"}}), flush=True)
        continue
    elif method == "breakpoint" and params.get("action") == "add":
        number = max([row["id"] for row in breakpoints], default=0) + 1
        spec = params["location"]
        breakpoints.append({"id": number, "description": f"{number} pc {spec}",
                            "enabled": True, "temporary": False, "condition": params.get("condition")})
        result = {"snapshot": snapshot(), "breakpoints": {"breakpoints": breakpoints}}
    elif method == "breakpoint" and params.get("action") == "delete":
        breakpoints = [row for row in breakpoints if row["id"] != params["id"]]
        result = {"snapshot": snapshot(), "breakpoints": {"breakpoints": breakpoints}}
    elif method == "breakpoint":
        result = {"snapshot": snapshot(), "breakpoints": {"breakpoints": breakpoints}}
    elif method == "snapshot":
        result = snapshot()
    elif method == "evaluate":
        result = {"evaluation": {"value": "42"}, "snapshot": {"status": {"state": "paused"}, "pc": 1}}
    elif method == "export_capture":
        result = {"capture": "mock", "steps": []}
    else:
        result = {"status": {"state": "finished" if params.get("action") == "finish" else "paused"}, "pc": 1}
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
