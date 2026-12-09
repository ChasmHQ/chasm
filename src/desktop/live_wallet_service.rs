//! Opt-in, manual native-coin transfers to a pinned external EVM endpoint.
//! The controller owns approval and revocation; this service never owns a key.

use ethers::types::{
    transaction::{eip1559::Eip1559TransactionRequest, eip2718::TypedTransaction},
    Address, Bytes, Signature, H256, U256,
};
use serde_json::{json, Value};
use std::{
    str::FromStr,
    time::{Duration, Instant},
};

const GAS_LIMIT: u64 = 21_000;
const DRAFT_LIFETIME: Duration = Duration::from_secs(90);
const MAX_PRIORITY_FEE: u64 = 5_000_000_000; // 5 gwei
const MAX_FEE: u64 = 500_000_000_000; // 500 gwei
const MAX_RPC_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletError {
    InvalidEndpoint,
    InvalidInput,
    GuardChanged,
    Expired,
    WrongService,
    IdentityMismatch,
    StaleDraft,
    FeeOutOfPolicy,
    RpcUnavailable,
    InvalidResponse,
    SignerFailed,
    WrongSigner,
}

impl std::fmt::Display for WalletError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidEndpoint => "Invalid pinned wallet endpoint.",
            Self::InvalidInput => "Enter a nonzero native amount and two distinct addresses.",
            Self::GuardChanged => "Wallet context changed; nothing was submitted.",
            Self::Expired => "Transfer preview expired; prepare a new transfer.",
            Self::WrongService => "Transfer preview belongs to a different wallet session.",
            Self::IdentityMismatch => "Endpoint chain or genesis does not match the pin.",
            Self::StaleDraft => "Account or transaction state changed; prepare a new transfer.",
            Self::FeeOutOfPolicy => "Network fee is outside the manual transfer limit.",
            Self::RpcUnavailable => "Pinned endpoint is unavailable.",
            Self::InvalidResponse => "Pinned endpoint returned an invalid response.",
            Self::SignerFailed => "Transaction signing failed; nothing was submitted.",
            Self::WrongSigner => "Signature does not match the selected account.",
        })
    }
}

impl std::error::Error for WalletError {}

/// Configured by the trusted controller, never by a transaction request.
/// The URL is intentionally not exposed by Debug, status, or preview.
pub struct EndpointPin {
    alias: String,
    url: reqwest::Url,
    chain_id: u64,
    genesis: H256,
}

impl EndpointPin {
    pub fn new(
        alias: String,
        url: String,
        chain_id: u64,
        genesis: H256,
    ) -> Result<Self, WalletError> {
        let suffix = alias.strip_prefix("CHASM_REMOTE_RPC_").unwrap_or("");
        if suffix.is_empty()
            || suffix.len() > 48
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || chain_id == 0
            || genesis == H256::zero()
            || url.trim() != url
        {
            return Err(WalletError::InvalidEndpoint);
        }
        super::chain_read::validate_url(&url).map_err(|_| WalletError::InvalidEndpoint)?;
        let parsed = reqwest::Url::parse(&url).map_err(|_| WalletError::InvalidEndpoint)?;
        let secure_dns = parsed.scheme() == "https"
            && parsed
                .domain()
                .is_some_and(|domain| domain.contains('.') && !domain.ends_with(".local"))
            && parsed.port().is_none_or(|port| port == 443);
        #[cfg(test)]
        let test_loopback = parsed.scheme() == "http"
            && parsed.host_str() == Some("127.0.0.1")
            && parsed.port().is_some();
        #[cfg(not(test))]
        let test_loopback = false;
        if !(secure_dns || test_loopback)
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(WalletError::InvalidEndpoint);
        }
        Ok(Self {
            alias,
            url: parsed,
            chain_id,
            genesis,
        })
    }

    pub fn alias(&self) -> &str {
        &self.alias
    }
    pub fn chain_id(&self) -> u64 {
        self.chain_id
    }
    pub fn genesis(&self) -> H256 {
        self.genesis
    }
}

pub struct ManualTransfer {
    pub from: Address,
    pub to: Address,
    pub value_wei: U256,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferPreview {
    pub endpoint_alias: String,
    pub hostname: String,
    pub chain_id: u64,
    pub genesis: H256,
    pub from: Address,
    pub to: Address,
    pub value_wei: U256,
    pub nonce: U256,
    pub gas_limit: u64,
    pub max_priority_fee_per_gas: U256,
    pub max_fee_per_gas: U256,
    pub max_cost_wei: U256,
}

/// Consumed by `submit`; no Clone or public constructor/fields.
pub struct PreparedDraft {
    preview: TransferPreview,
    service_id: u128,
    expires_at: Instant,
}

impl PreparedDraft {
    pub fn preview(&self) -> &TransferPreview {
        &self.preview
    }
    pub fn expires_in(&self) -> Duration {
        self.expires_at.saturating_duration_since(Instant::now())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionOutcome {
    Submitted(H256),
    /// The request may have been accepted. Never retry this draft automatically.
    Unconfirmed(H256),
}

pub struct LiveWalletService {
    pin: EndpointPin,
    http: reqwest::Client,
    service_id: u128,
    #[cfg(test)]
    fake:
        Option<std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<(&'static str, Value)>>>>,
}

impl LiveWalletService {
    pub fn new(pin: EndpointPin) -> Result<Self, WalletError> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| WalletError::InvalidEndpoint)?;
        Ok(Self {
            pin,
            http,
            service_id: rand::random(),
            #[cfg(test)]
            fake: None,
        })
    }

    pub async fn prepare<G: Fn() -> bool>(
        &self,
        request: ManualTransfer,
        guard: &G,
    ) -> Result<PreparedDraft, WalletError> {
        check_guard(guard)?;
        if request.from == Address::zero()
            || request.to == Address::zero()
            || request.from == request.to
            || request.value_wei.is_zero()
        {
            return Err(WalletError::InvalidInput);
        }
        self.verify_identity().await?;
        let base_fee = self.base_fee().await?;
        let priority = quantity(&self.rpc("eth_maxPriorityFeePerGas", json!([])).await?)?;
        if priority.is_zero() || priority > U256::from(MAX_PRIORITY_FEE) {
            return Err(WalletError::FeeOutOfPolicy);
        }
        let max_fee = base_fee
            .checked_mul(U256::from(2))
            .and_then(|fee| fee.checked_add(priority))
            .ok_or(WalletError::FeeOutOfPolicy)?;
        if max_fee > U256::from(MAX_FEE) {
            return Err(WalletError::FeeOutOfPolicy);
        }
        let (nonce, balance) = self.account_state(request.from, request.to).await?;
        let cost = max_cost(request.value_wei, max_fee)?;
        if balance < cost {
            return Err(WalletError::StaleDraft);
        }
        let preview = TransferPreview {
            endpoint_alias: self.pin.alias.clone(),
            hostname: self
                .pin
                .url
                .host_str()
                .ok_or(WalletError::InvalidEndpoint)?
                .to_owned(),
            chain_id: self.pin.chain_id,
            genesis: self.pin.genesis,
            from: request.from,
            to: request.to,
            value_wei: request.value_wei,
            nonce,
            gas_limit: GAS_LIMIT,
            max_priority_fee_per_gas: priority,
            max_fee_per_gas: max_fee,
            max_cost_wei: cost,
        };
        self.check_estimate(&preview).await?;
        check_guard(guard)?;
        Ok(PreparedDraft {
            preview,
            service_id: self.service_id,
            expires_at: Instant::now() + DRAFT_LIFETIME,
        })
    }

    /// A signer gets only the immutable EIP-1559 transaction; the independent
    /// contextual guard is invoked again immediately before signing and sending.
    /// Exactly one send is attempted, and no signed bytes leave this method.
    pub async fn submit<G, S>(
        &self,
        draft: PreparedDraft,
        guard: &G,
        signer: S,
    ) -> Result<SubmissionOutcome, WalletError>
    where
        G: Fn() -> bool,
        S: FnOnce(&TypedTransaction) -> Result<Signature, ()>,
    {
        if draft.service_id != self.service_id {
            return Err(WalletError::WrongService);
        }
        self.check_draft(&draft, guard).await?;
        check_guard(guard)?;
        check_expiry(&draft)?;
        let preview = &draft.preview;
        let typed: TypedTransaction = Eip1559TransactionRequest::new()
            .from(preview.from)
            .to(preview.to)
            .value(preview.value_wei)
            .nonce(preview.nonce)
            .gas(preview.gas_limit)
            .max_priority_fee_per_gas(preview.max_priority_fee_per_gas)
            .max_fee_per_gas(preview.max_fee_per_gas)
            .chain_id(preview.chain_id)
            .data(Bytes::default())
            .into();
        let signature = signer(&typed).map_err(|_| WalletError::SignerFailed)?;
        if signature
            .recover(typed.sighash())
            .map_err(|_| WalletError::WrongSigner)?
            != preview.from
        {
            return Err(WalletError::WrongSigner);
        }
        // Do not send if anything changed while the signer callback was running.
        self.check_draft(&draft, guard).await?;
        check_guard(guard)?;
        check_expiry(&draft)?;
        let signed = typed.rlp_signed(&signature);
        let public_hash = H256::from(ethers::utils::keccak256(signed.as_ref()));
        check_guard(guard)?;
        check_expiry(&draft)?;
        // Once send begins, any transport/RPC ambiguity must remain unknown.
        Ok(self.submit_once(
            public_hash,
            json!([format!("0x{}", ethers::utils::hex::encode(signed.as_ref()))]),
        ).await)
    }

    async fn submit_once(&self, public_hash: H256, params: Value) -> SubmissionOutcome {
        let result = self.rpc("eth_sendRawTransaction", params).await;
        classify_submission(public_hash, result)
    }

    async fn check_draft<G: Fn() -> bool>(
        &self,
        draft: &PreparedDraft,
        guard: &G,
    ) -> Result<(), WalletError> {
        check_guard(guard)?;
        check_expiry(draft)?;
        if draft.preview.chain_id != self.pin.chain_id
            || draft.preview.genesis != self.pin.genesis
            || draft.preview.endpoint_alias != self.pin.alias
        {
            return Err(WalletError::WrongService);
        }
        self.verify_identity().await?;
        let preview = &draft.preview;
        let base_fee = self.base_fee().await?;
        if base_fee
            .checked_add(preview.max_priority_fee_per_gas)
            .is_none_or(|required| required > preview.max_fee_per_gas)
        {
            return Err(WalletError::StaleDraft);
        }
        let (nonce, balance) = self.account_state(preview.from, preview.to).await?;
        if nonce != preview.nonce || balance < preview.max_cost_wei {
            return Err(WalletError::StaleDraft);
        }
        self.check_estimate(preview).await?;
        check_guard(guard)?;
        check_expiry(draft)
    }

    async fn verify_identity(&self) -> Result<(), WalletError> {
        let chain = quantity(&self.rpc("eth_chainId", json!([])).await?)?;
        let block = self
            .rpc("eth_getBlockByNumber", json!(["0x0", false]))
            .await?;
        let genesis = hash(block.get("hash").ok_or(WalletError::InvalidResponse)?)?;
        let block_number = quantity(block.get("number").ok_or(WalletError::InvalidResponse)?)?;
        if chain != U256::from(self.pin.chain_id)
            || genesis != self.pin.genesis
            || !block_number.is_zero()
        {
            return Err(WalletError::IdentityMismatch);
        }
        Ok(())
    }

    async fn base_fee(&self) -> Result<U256, WalletError> {
        let block = self
            .rpc("eth_getBlockByNumber", json!(["latest", false]))
            .await?;
        let fee = quantity(
            block
                .get("baseFeePerGas")
                .ok_or(WalletError::InvalidResponse)?,
        )?;
        if fee > U256::from(MAX_FEE) {
            return Err(WalletError::FeeOutOfPolicy);
        }
        Ok(fee)
    }

    async fn account_state(&self, from: Address, to: Address) -> Result<(U256, U256), WalletError> {
        for address in [from, to] {
            let code = self
                .rpc("eth_getCode", json!([format!("{address:#x}"), "latest"]))
                .await?;
            if code.as_str() != Some("0x") {
                return Err(WalletError::StaleDraft);
            }
        }
        let addr = format!("{from:#x}");
        let nonce = quantity(
            &self
                .rpc("eth_getTransactionCount", json!([addr, "pending"]))
                .await?,
        )?;
        if nonce > U256::from(u64::MAX) {
            return Err(WalletError::InvalidResponse);
        }
        let balance = quantity(&self.rpc("eth_getBalance", json!([addr, "pending"])).await?)?;
        Ok((nonce, balance))
    }

    async fn check_estimate(&self, preview: &TransferPreview) -> Result<(), WalletError> {
        let estimate = self
            .rpc(
                "eth_estimateGas",
                json!([{
                    "from": format!("{:#x}", preview.from),
                    "to": format!("{:#x}", preview.to),
                    "value": format!("{:#x}", preview.value_wei),
                    "data": "0x", "type": "0x2",
                    "nonce": format!("{:#x}", preview.nonce),
                    "maxFeePerGas": format!("{:#x}", preview.max_fee_per_gas),
                    "maxPriorityFeePerGas": format!("{:#x}", preview.max_priority_fee_per_gas),
                }]),
            )
            .await?;
        if quantity(&estimate)? != U256::from(GAS_LIMIT) {
            return Err(WalletError::StaleDraft);
        }
        Ok(())
    }

    async fn rpc(&self, method: &'static str, params: Value) -> Result<Value, WalletError> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            let (expected, value) = fake
                .lock()
                .map_err(|_| WalletError::RpcUnavailable)?
                .pop_front()
                .ok_or(WalletError::RpcUnavailable)?;
            if expected != method {
                return Err(WalletError::InvalidResponse);
            }
            return Ok(value);
        }
        let response = self
            .http
            .post(self.pin.url.clone())
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .map_err(|_| WalletError::RpcUnavailable)?;
        if !response.status().is_success() {
            return Err(WalletError::RpcUnavailable);
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_RPC_BYTES as u64)
        {
            return Err(WalletError::InvalidResponse);
        }
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| WalletError::RpcUnavailable)?
        {
            if chunk.len() > MAX_RPC_BYTES - bytes.len() {
                return Err(WalletError::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            jsonrpc: String,
            id: u64,
            result: Value,
        }
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| WalletError::InvalidResponse)?;
        if reply.jsonrpc != "2.0" || reply.id != 1 || reply.result.is_null() {
            return Err(WalletError::InvalidResponse);
        }
        Ok(reply.result)
    }
}

fn classify_submission(public_hash: H256, result: Result<Value, WalletError>) -> SubmissionOutcome {
    match result {
        Ok(value) if hash(&value).ok() == Some(public_hash) => {
            SubmissionOutcome::Submitted(public_hash)
        }
        _ => SubmissionOutcome::Unconfirmed(public_hash),
    }
}

fn check_guard<G: Fn() -> bool>(guard: &G) -> Result<(), WalletError> {
    if guard() {
        Ok(())
    } else {
        Err(WalletError::GuardChanged)
    }
}

fn check_expiry(draft: &PreparedDraft) -> Result<(), WalletError> {
    if Instant::now() < draft.expires_at {
        Ok(())
    } else {
        Err(WalletError::Expired)
    }
}

fn quantity(value: &Value) -> Result<U256, WalletError> {
    let raw = value.as_str().ok_or(WalletError::InvalidResponse)?;
    let hex = raw.strip_prefix("0x").ok_or(WalletError::InvalidResponse)?;
    if hex.is_empty()
        || hex.len() > 64
        || (hex.len() > 1 && hex.starts_with('0'))
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(WalletError::InvalidResponse);
    }
    U256::from_str_radix(hex, 16).map_err(|_| WalletError::InvalidResponse)
}

fn hash(value: &Value) -> Result<H256, WalletError> {
    let raw = value.as_str().ok_or(WalletError::InvalidResponse)?;
    if raw.len() != 66 {
        return Err(WalletError::InvalidResponse);
    }
    H256::from_str(raw).map_err(|_| WalletError::InvalidResponse)
}

fn max_cost(value: U256, max_fee: U256) -> Result<U256, WalletError> {
    max_fee
        .checked_mul(U256::from(GAS_LIMIT))
        .and_then(|fee| fee.checked_add(value))
        .ok_or(WalletError::InvalidInput)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    fn fake_service(replies: Vec<(&'static str, Value)>) -> LiveWalletService {
        // Only a test build accepts a loopback endpoint with port zero.
        let pin = EndpointPin::new(
            "CHASM_REMOTE_RPC_TEST".into(),
            "http://127.0.0.1:0".into(),
            11155111,
            H256::repeat_byte(0x77),
        )
        .unwrap();
        let mut service = LiveWalletService::new(pin).unwrap();
        service.fake = Some(Arc::new(Mutex::new(VecDeque::from(replies))));
        service
    }

    fn replies() -> Vec<(&'static str, Value)> {
        vec![
            ("eth_chainId", json!("0xaa36a7")),
            (
                "eth_getBlockByNumber",
                json!({"hash": format!("{:#x}", H256::repeat_byte(0x77)), "number": "0x0"}),
            ),
            (
                "eth_getBlockByNumber",
                json!({"baseFeePerGas": "0x3b9aca00"}),
            ),
            ("eth_maxPriorityFeePerGas", json!("0x3b9aca00")),
            ("eth_getCode", json!("0x")),
            ("eth_getCode", json!("0x")),
            ("eth_getTransactionCount", json!("0x2")),
            ("eth_getBalance", json!("0xde0b6b3a7640000")),
            ("eth_estimateGas", json!("0x5208")),
        ]
    }

    fn request() -> ManualTransfer {
        ManualTransfer {
            from: Address::repeat_byte(0x11),
            to: Address::repeat_byte(0x22),
            value_wei: U256::from(1_000_000u64),
        }
    }

    #[tokio::test]
    async fn pinned_identity_is_checked_over_loopback() {
        use axum::{routing::post, Json, Router};

        let methods = Arc::new(Mutex::new(Vec::new()));
        let record = methods.clone();
        let genesis = H256::repeat_byte(0x77);
        let app = Router::new().route("/", post(move |Json(body): Json<Value>| {
            let record = record.clone();
            async move {
                let method = body["method"].as_str().unwrap_or_default();
                record.lock().unwrap().push(method.to_owned());
                let result = match method {
                    "eth_chainId" => json!("0xaa36a7"),
                    "eth_getBlockByNumber" if body["params"] == json!(["0x0", false]) =>
                        json!({"number":"0x0", "hash":format!("{genesis:#x}")}),
                    _ => Value::Null,
                };
                Json(json!({"jsonrpc":"2.0", "id":1, "result":result}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let pin = EndpointPin::new("CHASM_REMOTE_RPC_TEST".into(), url, 11155111, genesis).unwrap();
        let result = LiveWalletService::new(pin).unwrap().verify_identity().await;
        server.abort();
        let _ = server.await;
        result.unwrap();
        assert_eq!(*methods.lock().unwrap(), ["eth_chainId", "eth_getBlockByNumber"]);
    }

    #[tokio::test]
    async fn ambiguous_submission_leaves_second_reply_unused() {
        let public_hash = H256::repeat_byte(0x33);
        let service = fake_service(vec![
            ("eth_sendRawTransaction", Value::Null),
            ("eth_sendRawTransaction", json!(format!("{public_hash:#x}"))),
        ]);
        let outcome = service.submit_once(public_hash, json!([])).await;
        assert!(matches!(outcome, SubmissionOutcome::Unconfirmed(hash) if hash == public_hash));
        assert_eq!(service.fake.as_ref().unwrap().lock().unwrap().len(), 1);
    }

    #[test]
    fn endpoint_rejects_insecure_and_unpinned_inputs() {
        for url in [
            "http://example.com",
            "https://127.0.0.1",
            "https://example.com:8443",
            "https://user:pass@example.com",
            "https://example.com?token=x",
        ] {
            assert!(matches!(
                EndpointPin::new(
                    "CHASM_REMOTE_RPC_TEST".into(),
                    url.into(),
                    11155111,
                    H256::repeat_byte(1)
                ),
                Err(WalletError::InvalidEndpoint)
            ));
        }
        assert!(matches!(
            EndpointPin::new(
                "CHASM_REMOTE_RPC_TEST".into(),
                "https://example.com".into(),
                0,
                H256::repeat_byte(1)
            ),
            Err(WalletError::InvalidEndpoint)
        ));
        for alias in [
            "sepolia",
            "CHASM_REMOTE_RPC_",
            "CHASM_REMOTE_RPC_lowercase",
            "CHASM_REMOTE_RPC_BAD/PATH",
        ] {
            assert!(matches!(
                EndpointPin::new(
                    alias.into(),
                    "https://example.com".into(),
                    11155111,
                    H256::repeat_byte(1)
                ),
                Err(WalletError::InvalidEndpoint)
            ));
        }
    }

    #[tokio::test]
    async fn preview_is_pinned_and_only_for_native_eoa_transfer() {
        let service = fake_service(replies());
        let draft = service.prepare(request(), &|| true).await.unwrap();
        let preview = draft.preview();
        assert_eq!(preview.chain_id, 11155111);
        assert_eq!(preview.nonce, U256::from(2));
        assert_eq!(preview.gas_limit, GAS_LIMIT);
        assert_eq!(
            preview.max_cost_wei,
            preview.value_wei + U256::from(GAS_LIMIT) * preview.max_fee_per_gas
        );
        assert!(draft.expires_in() <= DRAFT_LIFETIME);
    }

    #[tokio::test]
    async fn identity_change_rejects_before_signer() {
        let mut responses = replies();
        responses.extend([
            ("eth_chainId", json!("0x1")),
            (
                "eth_getBlockByNumber",
                json!({"hash": format!("{:#x}", H256::repeat_byte(0x77)), "number": "0x0"}),
            ),
        ]);
        let service = fake_service(responses);
        let draft = service.prepare(request(), &|| true).await.unwrap();
        let mut invoked = false;
        let result = service
            .submit(draft, &|| true, |_| {
                invoked = true;
                Err(())
            })
            .await;
        assert!(matches!(result, Err(WalletError::IdentityMismatch)));
        assert!(!invoked);
    }

    #[tokio::test]
    async fn revoked_or_expired_draft_never_invokes_signer() {
        let service = fake_service(replies());
        let draft = service.prepare(request(), &|| true).await.unwrap();
        let result = service
            .submit(draft, &|| false, |_| panic!("signer must not run"))
            .await;
        assert!(matches!(result, Err(WalletError::GuardChanged)));
        let service = fake_service(replies());
        let mut draft = service.prepare(request(), &|| true).await.unwrap();
        draft.expires_at = Instant::now() - Duration::from_secs(1);
        assert!(matches!(
            service
                .submit(draft, &|| true, |_| panic!("signer must not run"))
                .await,
            Err(WalletError::Expired)
        ));
    }

    #[tokio::test]
    async fn stale_nonce_or_contract_rejects_before_signer() {
        let mut responses = replies();
        responses.extend([
            ("eth_chainId", json!("0xaa36a7")),
            (
                "eth_getBlockByNumber",
                json!({"hash": format!("{:#x}", H256::repeat_byte(0x77)), "number": "0x0"}),
            ),
            (
                "eth_getBlockByNumber",
                json!({"baseFeePerGas": "0x3b9aca00"}),
            ),
            ("eth_getCode", json!("0x")),
            ("eth_getCode", json!("0x")),
            ("eth_getTransactionCount", json!("0x3")),
            ("eth_getBalance", json!("0xde0b6b3a7640000")),
        ]);
        let service = fake_service(responses);
        let draft = service.prepare(request(), &|| true).await.unwrap();
        assert!(matches!(
            service
                .submit(draft, &|| true, |_| panic!("signer must not run"))
                .await,
            Err(WalletError::StaleDraft)
        ));

        let mut responses = replies();
        responses.extend([
            ("eth_chainId", json!("0xaa36a7")),
            (
                "eth_getBlockByNumber",
                json!({"hash": format!("{:#x}", H256::repeat_byte(0x77)), "number": "0x0"}),
            ),
            (
                "eth_getBlockByNumber",
                json!({"baseFeePerGas": "0x3b9aca00"}),
            ),
            ("eth_getCode", json!("0x6000")),
        ]);
        let service = fake_service(responses);
        let draft = service.prepare(request(), &|| true).await.unwrap();
        assert!(matches!(
            service
                .submit(draft, &|| true, |_| panic!("signer must not run"))
                .await,
            Err(WalletError::StaleDraft)
        ));
    }

    #[test]
    fn ambiguous_send_reports_only_public_hash_without_retry() {
        let public_hash = H256::repeat_byte(0x31);
        assert_eq!(
            classify_submission(public_hash, Err(WalletError::RpcUnavailable)),
            SubmissionOutcome::Unconfirmed(public_hash)
        );
        assert_eq!(
            classify_submission(
                public_hash,
                Ok(json!(format!("{:#x}", H256::repeat_byte(0x32))))
            ),
            SubmissionOutcome::Unconfirmed(public_hash)
        );
        assert_eq!(
            classify_submission(public_hash, Ok(json!(format!("{public_hash:#x}")))),
            SubmissionOutcome::Submitted(public_hash)
        );
    }
}
