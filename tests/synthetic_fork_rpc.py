"""Synthetic loopback RPC for the native gateway integration test, never mainnet.

This is a test-only oracle. The native worker does not run Python: the Rust test starts
this fixture separately and gives it a loopback URL on an OS-selected port.
"""

import copy
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "debugger" / "tests"))
from test_fork import PARENT_HASH, TARGET_HASH, fake_rpc_result, metadata_fixture  # noqa: E402
from test_fork_native import STOP_ADDRESS, synthetic_reference  # noqa: E402

STATE_METHODS = {"eth_getBalance", "eth_getTransactionCount", "eth_getCode", "eth_getStorageAt"}
CALLER_CONTRACT = "0x" + "45" * 20
CALLER_CODE = "0x5f5f5f5f5f73" + STOP_ADDRESS[2:] + "5af100"
FAILING_STORAGE_CONTRACT = "0x" + "46" * 20


def serve():
    chain = metadata_fixture()
    chain["block"]["transactions"][1]["to"] = STOP_ADDRESS
    chain["receipts"][TARGET_HASH]["to"] = STOP_ADDRESS
    parent = chain["parent"]
    for key in ("miner", "gasLimit", "baseFeePerGas", "mixHash", "excessBlobGas", "blobGasUsed", "parentBeaconBlockRoot"):
        parent.setdefault(key, chain["block"][key])
    parent.setdefault("gasUsed", "0x0")
    parent.setdefault("transactions", [])
    chain["grandparent"] = {"number": "0xc6", "hash": parent["parentHash"], "parentHash": "0x" + "ee" * 32,
                            "timestamp": hex(int(parent["timestamp"], 16) - 12)}
    _, witness = synthetic_reference()
    witness["accounts"][CALLER_CONTRACT] = {"balance": "0x0", "nonce": 1, "code": CALLER_CODE}
    witness["accounts"][FAILING_STORAGE_CONTRACT] = {"balance": "0x0", "nonce": 1, "code": "0x60015400"}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            if self.path == "/stall":
                # Tell the Rust test the worker is inside this request; it then checks
                # that cancellation does not wait for the blocked JSONL worker.
                print("RPC_STALLED", flush=True)
                threading.Event().wait(120)
                return
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            method, params = payload["method"], payload["params"]
            try:
                if method in STATE_METHODS:
                    if params[-1] != {"blockHash": PARENT_HASH, "requireCanonical": True}:
                        raise ValueError("state read not pinned to the parent block")
                    if (self.path == "/fail-slot" and method == "eth_getStorageAt"
                            and params[0].lower() == FAILING_STORAGE_CONTRACT and int(params[1], 16) == 1):
                        print("RPC_STORAGE_FAILED", flush=True)
                        raise ValueError("synthetic storage failure")
                    account = witness["accounts"].get(params[0], {"balance": "0x0", "nonce": 0, "code": "0x"})
                    result = {"eth_getBalance": account["balance"], "eth_getTransactionCount": hex(account["nonce"]),
                              "eth_getCode": account["code"], "eth_getStorageAt": "0x" + "00" * 32}[method]
                elif method == "eth_getBlockByHash" and params[0] == chain["grandparent"]["hash"]:
                    result = copy.deepcopy(chain["grandparent"])
                elif method == "eth_getBlockByNumber" and params[0] == chain["grandparent"]["number"]:
                    result = copy.deepcopy(chain["grandparent"])
                else:
                    result = copy.deepcopy(fake_rpc_result(chain, method, params))
                reply = {"jsonrpc": "2.0", "id": payload["id"], "result": result}
            except Exception:
                reply = {"jsonrpc": "2.0", "id": payload.get("id"), "error": {"code": -32000, "message": "fixture error"}}
            raw = json.dumps(reply).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


if __name__ == "__main__":
    rpc = serve()
    print(f"http://127.0.0.1:{rpc.server_port}", flush=True)
    sys.stdin.read()
    rpc.shutdown()
