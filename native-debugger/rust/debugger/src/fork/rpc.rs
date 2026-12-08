//! The read-only metadata transport: `fork/rpc.py`.
//!
//! Five allowlisted methods, no redirects, no proxy from the environment, and every
//! provider failure reported without the endpoint (which can carry credentials).

use std::io::Read;
use std::time::Duration;

use super::validation::{ForkResult, fail, obj};
use crate::web::json::Json;

const METHODS: [&str; 5] = ["eth_chainId", "eth_getBlockByNumber", "eth_getBlockByHash", "eth_getTransactionByHash", "eth_getTransactionReceipt"];
pub(super) const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn read_response(reader: impl Read) -> ForkResult<Vec<u8>> {
    let mut body = Vec::new();
    reader.take(MAX_RESPONSE_BYTES + 1).read_to_end(&mut body).map_err(|_| super::validation::ForkError("metadata RPC response read failed (endpoint details redacted)".to_string()))?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return fail("metadata RPC response exceeds size limit");
    }
    Ok(body)
}

/// Something that answers metadata calls: the HTTP reader, or a fixture in a test.
pub trait Rpc {
    fn call(&mut self, method: &str, params: Json) -> ForkResult<Json>;
}

pub(super) struct CapabilityRpc(pub chasm_revm_core::ForkRpcCapability);

impl Rpc for CapabilityRpc {
    fn call(&mut self, method: &str, params: Json) -> ForkResult<Json> {
        if !METHODS.contains(&method) {
            return fail("RPC method is not permitted by the metadata reader");
        }
        let params = serde_json::from_str(&params.dumps_sorted())
            .map_err(|_| super::validation::ForkError("invalid metadata RPC parameters".to_string()))?;
        let result = self.0.call(method, params, Duration::from_secs(30))
            .map_err(|_| super::validation::ForkError(format!("metadata RPC {method} failed (provider details redacted)")))?;
        if result.is_null() {
            return fail(format!("metadata RPC {method} returned no result"));
        }
        Ok(Json::from(&result))
    }
}

pub struct MetadataRpc {
    url: String,
    client: reqwest::blocking::Client,
    counter: u64,
}

impl MetadataRpc {
    pub fn new(url: &str) -> ForkResult<Self> {
        let valid = reqwest::Url::parse(url).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some_and(|host| !host.is_empty()) && parsed.fragment().is_none());
        if !valid {
            return fail("RPC URL must be an explicit HTTP(S) endpoint");
        }
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| super::validation::ForkError("RPC URL must be an explicit HTTP(S) endpoint".to_string()))?;
        Ok(Self { url: url.to_string(), client, counter: 0 })
    }
}

impl Rpc for MetadataRpc {
    fn call(&mut self, method: &str, params: Json) -> ForkResult<Json> {
        if !METHODS.contains(&method) {
            return fail("RPC method is not permitted by the metadata reader");
        }
        self.counter += 1;
        let body = Json::obj([("jsonrpc", Json::from("2.0")), ("id", Json::from(self.counter)), ("method", Json::from(method)), ("params", params)]).dumps_spaced();
        let redacted = || super::validation::ForkError(format!("metadata RPC {method} failed (endpoint details redacted)"));
        let response = self.client.post(&self.url).header("Content-Type", "application/json").body(body).send().map_err(|_| redacted())?;
        let status = response.status().as_u16();
        if status != 200 {
            return fail(format!("metadata RPC {method} returned HTTP {status}"));
        }
        let body = read_response(response)?;
        let text = std::str::from_utf8(&body).map_err(|_| redacted())?;
        let payload = Json::parse(text).map_err(|_| redacted())?;
        let payload = obj(&payload, "RPC response").map_err(|_| redacted())?.clone();
        let identity_ok = payload.get("jsonrpc") == Some(&Json::from("2.0")) && payload.get("id").and_then(Json::as_u64) == Some(self.counter);
        if !identity_ok {
            return fail("invalid metadata RPC response identity");
        }
        if payload.get("error").is_some() || payload.get("result").is_none() {
            return fail(format!("metadata RPC {method} failed (provider details redacted)"));
        }
        match payload.get("result") {
            Some(Json::Null) | None => fail(format!("metadata RPC {method} returned no result")),
            Some(result) => Ok(result.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    #[test]
    fn capability_metadata_allowlist_and_errors() {
        let count = Arc::new(AtomicUsize::new(0));
        let called = Arc::clone(&count);
        let mut rpc = CapabilityRpc(chasm_revm_core::ForkRpcCapability::new(move |method, params, timeout| {
            called.fetch_add(1, Ordering::Relaxed);
            assert_eq!(method, "eth_chainId");
            assert_eq!(params, serde_json::json!([]));
            assert_eq!(timeout, Duration::from_secs(30));
            Err(chasm_revm_core::ForkError("http://127.0.0.1:1/secret".into()))
        }));
        assert!(rpc.call("eth_sendTransaction", Json::Arr(vec![])).is_err());
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let error = rpc.call("eth_chainId", Json::Arr(vec![])).unwrap_err().0;
        assert!(error.contains("redacted"));
        assert!(!error.contains("127.0.0.1"));
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
