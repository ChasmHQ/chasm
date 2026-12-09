//! Internal RPC exchange on the already authenticated worker pipe. No endpoint is accepted.
use std::{io, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};

use chasm_revm_core::{ForkError, ForkRpcCapability};
use serde_json::{Value, json};
use tokio::{io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader}, runtime::Runtime};

use super::{jsonl, protocol::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES}};

const MAX_RPC_REPLY: usize = 8 * 1024 * 1024;
const STATE_TIMEOUT: Duration = Duration::from_secs(2);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);

type Input = Arc<Mutex<BufReader<Box<dyn AsyncRead + Unpin + Send>>>>;
type Output = Arc<Mutex<Box<dyn AsyncWrite + Unpin + Send>>>;

struct RequestState {
    id: Option<String>,
    next_rpc_id: u64,
}

pub struct RequestGuard<'a>(&'a RpcBridge);

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) { self.0.leave(); }
}

#[derive(Clone)]
pub struct RpcBridge {
    input: Input,
    output: Output,
    runtime: Arc<Runtime>,
    request: Arc<Mutex<RequestState>>,
    exchange_gate: Arc<Mutex<()>>,
    usable: Arc<AtomicBool>,
}

impl RpcBridge {
    pub fn new<R, W>(input: R, output: W, runtime: Arc<Runtime>) -> Self
    where R: AsyncRead + Unpin + Send + 'static, W: AsyncWrite + Unpin + Send + 'static {
        let input: Box<dyn AsyncRead + Unpin + Send> = Box::new(input);
        let output: Box<dyn AsyncWrite + Unpin + Send> = Box::new(output);
        Self {
            input: Arc::new(Mutex::new(BufReader::new(input))),
            output: Arc::new(Mutex::new(output)), runtime,
            request: Arc::new(Mutex::new(RequestState { id: None, next_rpc_id: 1 })),
            exchange_gate: Arc::new(Mutex::new(())),
            usable: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn enter(&self, request_id: Option<&str>) -> RequestGuard<'_> {
        let _gate = self.exchange_gate.lock().unwrap();
        let mut request = self.request.lock().unwrap();
        request.id = request_id.filter(|id| !id.is_empty() && id.chars().count() <= 256).map(str::to_owned);
        request.next_rpc_id = 1;
        RequestGuard(self)
    }

    fn leave(&self) {
        let _gate = self.exchange_gate.lock().unwrap();
        self.request.lock().unwrap().id = None;
    }

    pub fn revoke(&self) {
        let _gate = self.exchange_gate.lock().unwrap();
        self.usable.store(false, Ordering::Release);
        self.request.lock().unwrap().id = None;
    }

    pub fn revoke_session(&self, active: &AtomicBool) {
        let _gate = self.exchange_gate.lock().unwrap();
        active.store(false, Ordering::Release);
    }

    pub fn session(&self) -> (ForkRpcCapability, Arc<AtomicBool>) {
        let bridge = self.clone();
        let session = Arc::new(AtomicBool::new(true));
        let active = session.clone();
        (ForkRpcCapability::new(move |method, params, deadline| {
            bridge.call(method, params, deadline, &active)
        }), session)
    }

    fn call(&self, method: &str, params: Value, deadline: Duration, active: &AtomicBool) -> Result<Value, ForkError> {
        let _gate = self.exchange_gate.lock().map_err(|_| unavailable())?;
        if !active.load(Ordering::Acquire) || !self.usable.load(Ordering::Acquire) || !params.is_array() || !allowed_method(method) {
            return Err(unavailable());
        }
        let (request_id, rpc_id) = {
            let mut request = self.request.lock().map_err(|_| unavailable())?;
            let id = request.id.clone().ok_or_else(unavailable)?;
            let next = request.next_rpc_id.checked_add(1).ok_or_else(unavailable)?;
            let rpc_id = request.next_rpc_id;
            request.next_rpc_id = next;
            (id, rpc_id)
        };
        let encoded = serde_json::to_vec(&json!({
            "type":"fork_rpc", "request_id":request_id, "rpc_id":rpc_id,
            "method":method, "params":params,
        })).map_err(|_| unavailable())?;
        if encoded.len() + 1 > MAX_REQUEST_BYTES { return Err(unavailable()); }
        let budget = deadline.min(if is_state_method(method) { STATE_TIMEOUT } else { METADATA_TIMEOUT });
        let result = self.runtime.block_on(async {
            tokio::time::timeout(budget, async {
                {
                    let mut output = self.output.lock().map_err(|_| unavailable())?;
                    output.write_all(&encoded).await.map_err(|_| unavailable())?;
                    output.write_all(b"\n").await.map_err(|_| unavailable())?;
                    output.flush().await.map_err(|_| unavailable())?;
                }
                let mut input = self.input.lock().map_err(|_| unavailable())?;
                let line = bounded_line(&mut *input, MAX_RPC_REPLY).await
                    .map_err(|_| unavailable())?.ok_or_else(unavailable)?;
                parse_reply(&line, &request_id, rpc_id)
            }).await.unwrap_or_else(|_| Err(unavailable()))
        });
        if !self.usable.load(Ordering::Acquire) { return Err(unavailable()); }
        if result.is_err() { self.usable.store(false, Ordering::Release); }
        result
    }

    pub fn read_request(&self) -> io::Result<Option<(Vec<u8>, bool)>> {
        let mut input = self.input.lock().map_err(|_| io::Error::other("worker RPC input unavailable"))?;
        self.runtime.block_on(async {
            let line = bounded_line(&mut *input, MAX_REQUEST_BYTES).await?;
            Ok(line.map(|line| (line, false)))
        })
    }

    pub fn write_response(&self, line: &str) -> io::Result<()> {
        if line.len() + 1 > MAX_RESPONSE_BYTES { return Err(io::Error::other("worker response too large")); }
        let mut output = self.output.lock().map_err(|_| io::Error::other("worker RPC output unavailable"))?;
        self.runtime.block_on(async {
            tokio::time::timeout(METADATA_TIMEOUT, async {
                output.write_all(line.as_bytes()).await?;
                output.write_all(b"\n").await?;
                output.flush().await
            }).await.map_err(|_| io::Error::other("worker response deadline exceeded"))?
        })
    }
}

fn unavailable() -> ForkError { ForkError("owned fork RPC unavailable".into()) }

fn is_state_method(method: &str) -> bool {
    matches!(method, "eth_getBalance" | "eth_getTransactionCount" | "eth_getCode" | "eth_getStorageAt")
}

fn allowed_method(method: &str) -> bool {
    is_state_method(method) || matches!(method,
        "eth_chainId" | "eth_getBlockByNumber" | "eth_getBlockByHash"
        | "eth_getTransactionByHash" | "eth_getTransactionReceipt")
}

async fn bounded_line<R: AsyncRead + Unpin>(input: &mut BufReader<R>, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let available = input.fill_buf().await?;
        if available.is_empty() { return if line.is_empty() { Ok(None) } else { Err(io::Error::other("truncated pipe frame")) }; }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let count = newline.map_or(available.len(), |at| at + 1);
        let room = limit.checked_sub(line.len()).ok_or_else(|| io::Error::other("oversized pipe frame"))?;
        if count > room { return Err(io::Error::other("oversized pipe frame")); }
        line.extend_from_slice(&available[..count]);
        input.consume(count);
        if newline.is_some() {
            line.pop();
            return Ok(Some(line));
        }
    }
}

fn parse_reply(line: &[u8], request_id: &str, rpc_id: u64) -> Result<Value, ForkError> {
    let text = std::str::from_utf8(line).map_err(|_| unavailable())?;
    let value = jsonl::parse_request(text).map_err(|_| unavailable())?;
    let object = value.as_object().ok_or_else(unavailable)?;
    if object.get("type").and_then(Value::as_str) != Some("fork_rpc_result")
        || object.get("request_id").and_then(Value::as_str) != Some(request_id)
        || object.get("rpc_id").and_then(Value::as_u64) != Some(rpc_id)
        || object.len() != 4 {
        return Err(unavailable());
    }
    if let Some(result) = object.get("result") { return Ok(result.clone()); }
    if object.get("error").and_then(Value::as_str) == Some("unavailable") { return Err(unavailable()); }
    Err(unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_reply_requires_exact_id_shape_and_unique_keys() {
        let good = br#"{"type":"fork_rpc_result","request_id":"outer","rpc_id":1,"result":"0x1"}"#;
        assert_eq!(parse_reply(good, "outer", 1).unwrap(), json!("0x1"));
        for bad in [
            &br#"{"type":"fork_rpc_result","request_id":"outer","rpc_id":2,"result":"0x1"}"#[..],
            &br#"{"type":"fork_rpc_result","request_id":"outer","rpc_id":1,"result":"0x1","error":"unavailable"}"#[..],
            &br#"{"type":"fork_rpc_result","request_id":"other","rpc_id":1,"result":"0x1"}"#[..],
            &br#"{"type":"fork_rpc_result","request_id":"outer","rpc_id":1,"rpc_id":1,"result":"0x1"}"#[..],
            &br#"{"type":"fork_rpc_result","request_id":"outer","rpc_id":1,"error":"http://outside"}"#[..],
        ] { assert!(parse_reply(bad, "outer", 1).is_err()); }
        assert!(parse_reply(br#"{"type":"fork_rpc_result","request_id":"outer","rpc_id":1,"error":"unavailable"}"#, "outer", 1).is_err());
    }

    #[test]
    fn late_callback_after_scope_or_revocation_never_writes() {
        let runtime = Arc::new(tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap());
        let bridge = RpcBridge::new(tokio::io::empty(), tokio::io::sink(), runtime);
        let (rpc, active) = bridge.session();
        assert!(rpc.call("eth_chainId", json!([]), Duration::from_secs(1)).is_err());
        let guard = bridge.enter(Some("outer"));
        let (send, wait) = std::sync::mpsc::channel();
        let foreign = rpc.clone();
        let late = std::thread::spawn(move || {
            wait.recv().unwrap();
            foreign.call("eth_chainId", json!([]), Duration::from_secs(1)).is_err()
        });
        drop(guard);
        send.send(()).unwrap();
        assert!(late.join().unwrap());
        bridge.revoke_session(&active);
        let _next = bridge.enter(Some("next"));
        assert!(rpc.call("eth_chainId", json!([]), Duration::from_secs(1)).is_err());
    }

    #[test]
    fn synthetic_duplex_roundtrip_uses_one_bounded_scoped_exchange() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (worker, host) = tokio::io::duplex(4096);
        let (input, output) = tokio::io::split(worker);
        let runtime = Arc::new(tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap());
        let bridge = RpcBridge::new(input, output, runtime);
        let peer = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async move {
                let (reader, mut writer) = tokio::io::split(host);
                let mut reader = BufReader::new(reader);
                let mut line = Vec::new();
                reader.read_until(b'\n', &mut line).await.unwrap();
                let request: Value = serde_json::from_slice(&line).unwrap();
                assert_eq!(request, json!({"type":"fork_rpc", "request_id":"outer", "rpc_id":1,
                    "method":"eth_chainId", "params":[]}));
                writer.write_all(b"{\"type\":\"fork_rpc_result\",\"request_id\":\"outer\",\"rpc_id\":1,\"result\":\"0x1\"}\n").await.unwrap();
            });
        });
        let (rpc, _) = bridge.session();
        let guard = bridge.enter(Some("outer"));
        assert_eq!(rpc.call("eth_chainId", json!([]), Duration::from_secs(1)).unwrap(), json!("0x1"));
        drop(guard);
        peer.join().unwrap();
        assert!(rpc.call("eth_chainId", json!([]), Duration::from_secs(1)).is_err());
    }

    #[test]
    fn internal_methods_exclude_mutation_and_unbounded_rpc() {
        for method in ["eth_sendTransaction", "eth_call", "debug_traceCall", "anvil_setBalance", ""] { assert!(!allowed_method(method)); }
        for method in ["eth_getBlockByHash", "eth_getTransactionReceipt", "eth_getStorageAt"] { assert!(allowed_method(method)); }
    }
}
