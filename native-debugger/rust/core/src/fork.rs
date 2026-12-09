use reqwest::{blocking::Client, redirect::Policy};
use revm::{
    context::{BlockEnv, TxEnv},
    context_interface::transaction::{AccessList, AccessListItem},
    database_interface::{DBErrorMarker, DatabaseRef},
    primitives::{Address, B256, Bytes, TxKind, U256},
    state::{AccountInfo, Bytecode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    cell::Cell,
    fmt,
    io::{self, Read, Write},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const ANCESTRY_BUDGET: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkAnchor {
    pub chain_id: u64,
    pub number: u64,
    pub hash: String,
    pub genesis_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkBlock {
    pub number: u64,
    pub timestamp: u64,
    pub beneficiary: String,
    pub gas_limit: u64,
    pub base_fee: String,
    pub prevrandao: String,
    pub excess_blob_gas: u64,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkConfig {
    pub rpc_url: Option<String>,
    pub anchor: ForkAnchor,
    pub block: ForkBlock,
    pub strict: bool,
    pub witness: Option<ForkWitness>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WitnessAccount {
    pub balance: String,
    pub nonce: u64,
    pub code: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WitnessHeader {
    pub number: u64,
    pub parent_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkWitness {
    pub version: u32,
    pub anchor: ForkAnchor,
    pub accounts: BTreeMap<String, WitnessAccount>,
    pub storage: BTreeMap<String, BTreeMap<String, String>>,
    pub block_hashes: BTreeMap<String, String>,
    pub headers: BTreeMap<String, WitnessHeader>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkError(pub String);
impl fmt::Display for ForkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ForkError {}
impl DBErrorMarker for ForkError {}
fn error(message: &str) -> ForkError {
    ForkError(message.to_owned())
}

thread_local! {
    static IN_FORK_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

struct CallbackGuard;

impl CallbackGuard {
    fn enter() -> Result<Self, ForkError> {
        IN_FORK_CALLBACK.with(|active| {
            if active.replace(true) {
                Err(error("fork RPC callback reentrancy is not supported"))
            } else {
                Ok(Self)
            }
        })
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        IN_FORK_CALLBACK.with(|active| active.set(false));
    }
}

fn check_callback_reentry() -> Result<(), ForkError> {
    IN_FORK_CALLBACK.with(|active| {
        if active.get() {
            Err(error("fork RPC callback reentrancy is not supported"))
        } else {
            Ok(())
        }
    })
}

struct JsonSizeLimit {
    remaining: u64,
}

impl Write for JsonSizeLimit {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("JSON size limit exceeded"));
        }
        self.remaining -= bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn check_json_size(value: &Value, message: &str) -> Result<(), ForkError> {
    serde_json::to_writer(&mut JsonSizeLimit { remaining: MAX_RESPONSE_BYTES }, value)
        .map_err(|_| error(message))
}

/// Caller must verify its receiver and enforce timeouts; a blocked callback cannot be interrupted here.
#[derive(Clone)]
pub struct ForkRpcCapability {
    call: Arc<dyn Fn(&str, Value, Duration) -> Result<Value, ForkError> + Send + Sync>,
    anchor: Option<ForkAnchor>,
}

fn pinned_request(anchor: &ForkAnchor, method: &str, params: &Value) -> Result<(), ForkError> {
    let items = params.as_array().ok_or_else(|| error("fork RPC parameters must be an array"))?;
    match method {
        "eth_getBalance" | "eth_getTransactionCount" | "eth_getCode" | "eth_getStorageAt" => {
            let expected = if method == "eth_getStorageAt" { 3 } else { 2 };
            if items.len() != expected || !items[0].as_str().is_some_and(|value| address(value).is_ok_and(|address| format!("{address:#x}") == value)) {
                return Err(error("fork RPC address or parameter count is invalid"));
            }
            if method == "eth_getStorageAt" && !items[1].as_str().is_some_and(|slot| quantity(slot).is_ok_and(|value| format!("0x{value:x}") == slot)) {
                return Err(error("fork RPC storage slot is invalid"));
            }
            if items[expected - 1] != json!({"blockHash":anchor.hash,"requireCanonical":true}) {
                return Err(error("fork RPC state read must use the immutable anchor hash"));
            }
        }
        "eth_getBlockByHash" => {
            if items.len() != 2 || items[1] != false || !items[0].as_str().is_some_and(|value| hash(value).is_ok_and(|hash| format!("{hash:#x}") == value)) {
                return Err(error("fork RPC ancestry read must request a canonical hash without transactions"));
            }
        }
        _ => return Err(error("pinned fork RPC method is not permitted")),
    }
    Ok(())
}

impl ForkRpcCapability {
    pub fn new(
        call: impl Fn(&str, Value, Duration) -> Result<Value, ForkError> + Send + Sync + 'static,
    ) -> Self {
        Self { call: Arc::new(call), anchor: None }
    }

    /// Once metadata has been validated, this capability cannot issue mutable/latest state reads.
    pub fn with_anchor(mut self, anchor: ForkAnchor) -> Result<Self, ForkError> {
        if self.anchor.is_some() || anchor.chain_id != 1
            || hash(&anchor.hash).is_err()
            || hash(&anchor.genesis_hash)? != hash("0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3")?
        {
            return Err(error("invalid or already pinned fork RPC anchor"));
        }
        self.anchor = Some(anchor);
        Ok(self)
    }

    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, ForkError> {
        if !matches!(
            method,
            "eth_chainId"
                | "eth_getBlockByNumber"
                | "eth_getBlockByHash"
                | "eth_getTransactionByHash"
                | "eth_getTransactionReceipt"
                | "eth_getBalance"
                | "eth_getTransactionCount"
                | "eth_getCode"
                | "eth_getStorageAt"
        ) {
            return Err(error("RPC method is not read-only allowlisted"));
        }
        if timeout.is_zero() {
            return Err(error("fork RPC deadline exceeded"));
        }
        if let Some(anchor) = &self.anchor {
            pinned_request(anchor, method, &params)?;
        }
        check_json_size(&params, "fork RPC request exceeds size limit")?;
        let _guard = CallbackGuard::enter()?;
        let started = Instant::now();
        let result = (self.call)(method, params.clone(), timeout)?;
        if started.elapsed() >= timeout {
            return Err(error("fork RPC deadline exceeded"));
        }
        check_json_size(&result, "fork RPC response exceeds size limit")?;
        if result.is_null() {
            return Err(error("fork RPC missing result"));
        }
        if let Some(anchor) = &self.anchor {
            if method == "eth_getBlockByHash" {
                let object = result.as_object().ok_or_else(|| error("fork RPC ancestry result must be an object"))?;
                let returned_hash = object.get("hash").and_then(Value::as_str).ok_or_else(|| error("fork RPC ancestry hash missing"))?;
                let number = object.get("number").and_then(Value::as_str).ok_or_else(|| error("fork RPC ancestry number missing"))?;
                if hash(returned_hash)? != hash(params[0].as_str().unwrap_or_default())?
                    || u64_quantity(number).map_or(true, |number| number > anchor.number || anchor.number - number > 256) {
                    return Err(error("fork RPC ancestry is outside the immutable anchor"));
                }
            }
        }
        Ok(result)
    }
}

impl fmt::Debug for ForkRpcCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ForkRpcCapability")
    }
}

pub fn quantity(value: &str) -> Result<U256, ForkError> {
    let digits = value
        .strip_prefix("0x")
        .ok_or_else(|| error("expected hex quantity"))?;
    if digits.is_empty()
        || (digits.len() > 1 && digits.starts_with('0'))
        || !digits.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(error("invalid hex quantity"));
    }
    U256::from_str_radix(digits, 16).map_err(|_| error("hex quantity exceeds 256 bits"))
}
fn u64_quantity(value: &str) -> Result<u64, ForkError> {
    quantity(value)?
        .try_into()
        .map_err(|_| error("quantity exceeds 64 bits"))
}
fn u128_quantity(value: &str) -> Result<u128, ForkError> {
    quantity(value)?
        .try_into()
        .map_err(|_| error("quantity exceeds 128 bits"))
}
pub fn hex_bytes(value: &str) -> Result<Bytes, ForkError> {
    let digits = value
        .strip_prefix("0x")
        .ok_or_else(|| error("expected hex data"))?;
    if digits.len() % 2 != 0 || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(error("invalid hex data"));
    }
    let bytes = digits
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |c: u8| {
                if c <= b'9' {
                    c - b'0'
                } else {
                    c.to_ascii_lowercase() - b'a' + 10
                }
            };
            digit(pair[0]) * 16 + digit(pair[1])
        })
        .collect::<Vec<_>>();
    Ok(bytes.into())
}
fn hash(value: &str) -> Result<B256, ForkError> {
    let bytes = hex_bytes(value)?;
    if bytes.len() != 32 {
        return Err(error("expected 32-byte hash"));
    }
    Ok(B256::from_slice(&bytes))
}
fn address(value: &str) -> Result<Address, ForkError> {
    let bytes = hex_bytes(value)?;
    if bytes.len() != 20 {
        return Err(error("expected 20-byte address"));
    }
    Ok(Address::from_slice(&bytes))
}
fn account_info(account: &WitnessAccount) -> Result<AccountInfo, ForkError> {
    let code = Bytecode::new_raw(hex_bytes(&account.code)?);
    Ok(AccountInfo {
        balance: quantity(&account.balance)?,
        nonce: account.nonce,
        code_hash: code.hash_slow(),
        code: Some(code),
        ..Default::default()
    })
}

impl ForkConfig {
    pub fn from_json(input: &str) -> Result<Self, ForkError> {
        let config: Self =
            serde_json::from_str(input).map_err(|_| error("invalid fork configuration"))?;
        config.validate()?;
        Ok(config)
    }
    fn validate(&self) -> Result<(), ForkError> {
        if !self.strict || self.anchor.chain_id != 1 {
            return Err(error("fork requires strict Ethereum chain_id 1"));
        }
        hash(&self.anchor.hash)?;
        if hash(&self.anchor.genesis_hash)?
            != hash("0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3")?
        {
            return Err(error("fork requires Ethereum mainnet genesis"));
        }
        if !(1_710_338_135..1_746_612_311).contains(&self.block.timestamp) {
            return Err(error("fork supports only the Ethereum Cancun interval"));
        }
        if self.block.number < self.anchor.number || self.block.number - self.anchor.number > 1 {
            return Err(error("block must be anchor or its immediate child"));
        }
        self.block_env()?;
        if let Some(witness) = &self.witness {
            witness.validate(&self.anchor)?;
        }
        if let Some(url) = &self.rpc_url {
            let url = reqwest::Url::parse(url).map_err(|_| error("invalid fork RPC URL"))?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || url.fragment().is_some()
            {
                return Err(error("fork RPC requires an HTTP(S) URL without fragment"));
            }
        }
        Ok(())
    }
    pub fn block_env(&self) -> Result<BlockEnv, ForkError> {
        let mut block = BlockEnv {
            number: U256::from(self.block.number),
            timestamp: U256::from(self.block.timestamp),
            beneficiary: address(&self.block.beneficiary)?,
            gas_limit: self.block.gas_limit,
            basefee: u64_quantity(&self.block.base_fee)?,
            prevrandao: Some(hash(&self.block.prevrandao)?),
            difficulty: U256::ZERO,
            ..Default::default()
        };
        block.set_blob_excess_gas_and_price(self.block.excess_blob_gas, 3_338_477);
        Ok(block)
    }
}

impl ForkWitness {
    fn validate(&self, anchor: &ForkAnchor) -> Result<(), ForkError> {
        if self.version != 1 || &self.anchor != anchor {
            return Err(error("witness version or anchor mismatch"));
        }
        for (addr, account) in &self.accounts {
            if format!("{:#x}", address(addr)?) != *addr {
                return Err(error("noncanonical witness address"));
            }
            account_info(account)?;
        }
        for (addr, slots) in &self.storage {
            if format!("{:#x}", address(addr)?) != *addr {
                return Err(error("noncanonical witness address"));
            }
            for (key, value) in slots {
                quantity(key)?;
                quantity(value)?;
            }
        }
        for (number, value) in &self.block_hashes {
            let number = number
                .parse::<u64>()
                .map_err(|_| error("invalid witness block number"))?;
            if number > anchor.number || anchor.number - number > 256 {
                return Err(error("witness block hash outside anchored window"));
            }
            hash(value)?;
        }
        for (key, header) in &self.headers {
            hash(key)?;
            hash(&header.parent_hash)?;
            if header.number == 0
                || header.number > anchor.number
                || anchor.number - header.number >= 256
            {
                return Err(error("witness header outside anchored window"));
            }
            let current = if header.number == anchor.number {
                Some(&anchor.hash)
            } else {
                self.block_hashes.get(&header.number.to_string())
            };
            if current != Some(key)
                || self.block_hashes.get(&(header.number - 1).to_string())
                    != Some(&header.parent_hash)
            {
                return Err(error("orphan or inconsistent witness header"));
            }
        }
        if self
            .block_hashes
            .get(&anchor.number.to_string())
            .is_some_and(|value| value != &anchor.hash)
        {
            return Err(error("witness anchor hash mismatch"));
        }
        // Every historical hash must have an unbroken path back to the pinned anchor.
        for (number, value) in &self.block_hashes {
            let target = number
                .parse::<u64>()
                .map_err(|_| error("invalid witness block number"))?;
            let mut cursor = anchor.hash.clone();
            let mut expected = anchor.number;
            while expected > target {
                let header = self
                    .headers
                    .get(&cursor)
                    .ok_or_else(|| error("missing witness ancestry"))?;
                if header.number != expected {
                    return Err(error("witness ancestry number mismatch"));
                }
                cursor = header.parent_hash.clone();
                expected -= 1;
            }
            if &cursor != value {
                return Err(error("witness ancestry hash mismatch"));
            }
        }
        Ok(())
    }
}

struct Remote {
    endpoint: Option<String>,
    client: Option<Client>,
    capability: Option<ForkRpcCapability>,
    witness: Mutex<ForkWitness>,
    next_id: AtomicU64,
}

#[derive(Clone, Default)]
pub struct RemoteDb {
    remote: Option<Arc<Remote>>,
    deadline: Option<Instant>,
}
impl fmt::Debug for RemoteDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.remote.is_some() {
            "RemoteDb(pinned)"
        } else {
            "RemoteDb(local)"
        })
    }
}
impl RemoteDb {
    pub fn new(config: &ForkConfig) -> Result<Self, ForkError> {
        Self::with_transport(config, None)
    }
    pub fn with_rpc(config: &ForkConfig, capability: ForkRpcCapability) -> Result<Self, ForkError> {
        if config.rpc_url.is_some() {
            return Err(error("capability-backed fork cannot include an RPC URL"));
        }
        Self::with_transport(config, Some(capability))
    }
    fn with_transport(config: &ForkConfig, capability: Option<ForkRpcCapability>) -> Result<Self, ForkError> {
        config.validate()?;
        if config.rpc_url.is_none() && capability.is_none() && config.witness.is_none() {
            return Err(error("fork requires an RPC transport or saved witness"));
        }
        let mut witness = config.witness.clone().unwrap_or_else(|| ForkWitness {
            version: 1,
            anchor: config.anchor.clone(),
            accounts: BTreeMap::new(),
            storage: BTreeMap::new(),
            block_hashes: BTreeMap::new(),
            headers: BTreeMap::new(),
        });
        witness
            .block_hashes
            .insert(config.anchor.number.to_string(), config.anchor.hash.clone());
        let client = config
            .rpc_url
            .as_ref()
            .map(|_| {
                Client::builder()
                    .redirect(Policy::none())
                    .no_proxy()
                    .connect_timeout(Duration::from_secs(1))
                    .timeout(RPC_TIMEOUT)
                    .build()
                    .map_err(|_| error("could not initialize fork RPC client"))
            })
            .transpose()?;
        Ok(Self {
            remote: Some(Arc::new(Remote {
                endpoint: config.rpc_url.clone(),
                client,
                capability,
                witness: Mutex::new(witness),
                next_id: AtomicU64::new(1),
            })),
            deadline: None,
        })
    }
    pub(crate) fn limit_reads_until(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }
    pub(crate) fn clear_read_limit(&mut self) {
        self.deadline = None;
    }
    fn check_budget(&self) -> Result<(), ForkError> {
        check_callback_reentry()?;
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(error("unsupported_evaluation: remote read budget exceeded"));
        }
        Ok(())
    }
    pub fn export(&self) -> Result<String, ForkError> {
        check_callback_reentry()?;
        let remote = self
            .remote
            .as_ref()
            .ok_or_else(|| error("not a fork session"))?;
        serde_json::to_string(&*remote.lock_witness()?)
        .map_err(|_| error("could not serialize fork witness"))
    }
    pub fn is_fork(&self) -> bool {
        self.remote.is_some()
    }
}
impl Remote {
    fn lock_witness(&self) -> Result<MutexGuard<'_, ForkWitness>, ForkError> {
        // A callback can wait on another thread; that thread must not wait for this lock.
        if self.capability.is_some() {
            self.witness.try_lock().map_err(|_| error("fork witness lock unavailable"))
        } else {
            self.witness.lock().map_err(|_| error("fork witness lock unavailable"))
        }
    }

    fn rpc(
        &self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<Value, ForkError> {
        let timeout = deadline
            .map(|deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(RPC_TIMEOUT)
            })
            .unwrap_or(RPC_TIMEOUT);
        if timeout.is_zero() {
            return Err(error("unsupported_evaluation: remote read budget exceeded"));
        }
        if !matches!(
            method,
            "eth_getBalance"
                | "eth_getTransactionCount"
                | "eth_getCode"
                | "eth_getStorageAt"
                | "eth_getBlockByHash"
        ) {
            return Err(error("RPC method is not read-only allowlisted"));
        }
        if let Some(capability) = &self.capability {
            return capability
                .call(method, params, timeout)
                .map_err(|_| error("fork RPC transport failed"))
                .and_then(|result| {
                    if result.is_null() {
                        Err(error("fork RPC missing result"))
                    } else {
                        Ok(result)
                    }
                });
        }
        let client = self
            .client
            .as_ref()
            .ok_or_else(|| error("missing offline witness data"))?;
        let endpoint = self
            .endpoint
            .as_ref()
            .ok_or_else(|| error("missing offline witness data"))?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let response = client
            .post(endpoint)
            .timeout(timeout)
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .map_err(|_| error("fork RPC transport failed"))?;
        if !response.status().is_success() {
            return Err(error("fork RPC HTTP status failure"));
        }
        let mut body = Vec::new();
        response
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| error("fork RPC response read failed"))?;
        if body.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(error("fork RPC response exceeds size limit"));
        }
        let value: Value =
            serde_json::from_slice(&body).map_err(|_| error("fork RPC returned invalid JSON"))?;
        let object = value
            .as_object()
            .ok_or_else(|| error("fork RPC response must be an object"))?;
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || object.get("id").and_then(Value::as_u64) != Some(id)
        {
            return Err(error("fork RPC response identity mismatch"));
        }
        if object.contains_key("error") {
            return Err(error("fork RPC provider error"));
        }
        object
            .get("result")
            .filter(|v| !v.is_null())
            .cloned()
            .ok_or_else(|| error("fork RPC missing result"))
    }
    fn selector(witness: &ForkWitness) -> Value {
        json!({"blockHash":witness.anchor.hash,"requireCanonical":true})
    }
    fn string_rpc(
        &self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<String, ForkError> {
        self.rpc(method, params, deadline)?
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| error("fork RPC result must be a string"))
    }
}
impl DatabaseRef for RemoteDb {
    type Error = ForkError;
    fn basic_ref(&self, addr: Address) -> Result<Option<AccountInfo>, ForkError> {
        self.check_budget()?;
        let Some(remote) = &self.remote else {
            return Ok(None);
        };
        let key = format!("{addr:#x}");
        let mut witness = remote.lock_witness()?;
        if let Some(account) = witness.accounts.get(&key) {
            return account_info(account).map(Some);
        }
        let selector = Remote::selector(&witness);
        let balance = remote.string_rpc("eth_getBalance", json!([key, selector]), self.deadline)?;
        quantity(&balance)?;
        let nonce = u64_quantity(&remote.string_rpc(
            "eth_getTransactionCount",
            json!([key, selector]),
            self.deadline,
        )?)?;
        let code = remote.string_rpc("eth_getCode", json!([key, selector]), self.deadline)?;
        let account = WitnessAccount {
            balance,
            nonce,
            code,
        };
        let info = account_info(&account)?;
        witness.accounts.insert(key, account);
        Ok(Some(info))
    }
    fn code_by_hash_ref(&self, code_hash: B256) -> Result<Bytecode, ForkError> {
        check_callback_reentry()?;
        if code_hash == revm::primitives::KECCAK_EMPTY || code_hash == B256::ZERO {
            return Ok(Bytecode::default());
        }
        if let Some(remote) = &self.remote {
            let witness = remote.lock_witness()?;
            for account in witness.accounts.values() {
                let info = account_info(account)?;
                if info.code_hash == code_hash {
                    return Ok(info.code.expect("account_info includes code"));
                }
            }
        }
        Err(error("missing witness code hash"))
    }
    fn storage_ref(&self, addr: Address, index: U256) -> Result<U256, ForkError> {
        self.check_budget()?;
        let Some(remote) = &self.remote else {
            return Ok(U256::ZERO);
        };
        let key = format!("{addr:#x}");
        let slot = format!("0x{index:x}");
        let mut witness = remote.lock_witness()?;
        if let Some(value) = witness.storage.get(&key).and_then(|slots| slots.get(&slot)) {
            return quantity(value);
        }
        let result = remote.string_rpc(
            "eth_getStorageAt",
            json!([key, slot, Remote::selector(&witness)]),
            self.deadline,
        )?;
        let bytes = hex_bytes(&result)?;
        if bytes.len() != 32 {
            return Err(error("fork RPC storage result must contain 32 bytes"));
        }
        let value = U256::from_be_slice(&bytes);
        witness
            .storage
            .entry(key)
            .or_default()
            .insert(slot, format!("0x{value:x}"));
        Ok(value)
    }
    fn block_hash_ref(&self, number: u64) -> Result<B256, ForkError> {
        self.check_budget()?;
        let Some(remote) = &self.remote else {
            return Ok(B256::ZERO);
        };
        let mut witness = remote.lock_witness()?;
        if number > witness.anchor.number || witness.anchor.number - number > 256 {
            return Err(error("block hash outside anchored window"));
        }
        if let Some(value) = witness.block_hashes.get(&number.to_string()) {
            return hash(value);
        }
        let started = Instant::now();
        let mut cursor = witness.anchor.hash.clone();
        let anchor_number = witness.anchor.number;
        let mut expected = anchor_number;
        while expected > number {
            if started.elapsed() >= ANCESTRY_BUDGET {
                return Err(error("fork ancestry read budget exceeded"));
            }
            let header = if let Some(header) = witness.headers.get(&cursor) {
                header.clone()
            } else {
                let value =
                    remote.rpc("eth_getBlockByHash", json!([cursor, false]), self.deadline)?;
                let object = value
                    .as_object()
                    .ok_or_else(|| error("fork RPC block result must be an object"))?;
                let text = |name| {
                    object
                        .get(name)
                        .and_then(Value::as_str)
                        .ok_or_else(|| error("fork RPC block header field missing"))
                };
                if hash(text("hash")?)? != hash(&cursor)? {
                    return Err(error("fork RPC block hash mismatch"));
                }
                let header = WitnessHeader {
                    number: u64_quantity(text("number")?)?,
                    parent_hash: format!("{:#x}", hash(text("parentHash")?)?),
                };
                if header.number != expected {
                    return Err(error("fork RPC ancestry number mismatch"));
                }
                witness.headers.insert(cursor.clone(), header.clone());
                header
            };
            if header.number != expected {
                return Err(error("fork ancestry number mismatch"));
            }
            cursor = header.parent_hash;
            witness
                .block_hashes
                .insert((expected - 1).to_string(), cursor.clone());
            expected -= 1;
        }
        hash(&cursor)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransactionJson {
    caller: String,
    to: Option<String>,
    data: String,
    value: String,
    gas_limit: u64,
    nonce: u64,
    chain_id: u64,
    tx_type: u8,
    gas_price: String,
    max_priority_fee_per_gas: Option<String>,
    access_list: Vec<AccessJson>,
    blob_hashes: Vec<String>,
    max_fee_per_blob_gas: Option<String>,
    commit: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessJson {
    address: String,
    storage_keys: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speculative_read_deadline_is_clone_local_and_clearable() {
        let base = RemoteDb::default();
        let mut speculative = base.clone();
        speculative.limit_reads_until(Instant::now() - Duration::from_millis(1));
        assert!(
            speculative
                .basic_ref(Address::ZERO)
                .unwrap_err()
                .to_string()
                .contains("remote read budget")
        );
        assert!(speculative.storage_ref(Address::ZERO, U256::ZERO).is_err());
        assert!(speculative.block_hash_ref(0).is_err());
        assert!(base.basic_ref(Address::ZERO).unwrap().is_none());
        speculative.clear_read_limit();
        assert!(speculative.basic_ref(Address::ZERO).unwrap().is_none());
    }

    fn synthetic_config() -> ForkConfig {
        ForkConfig::from_json(&json!({
            "rpc_url": null,
            "anchor": {
                "chain_id": 1,
                "number": 20_000_000,
                "hash": format!("0x{}", "11".repeat(32)),
                "genesis_hash": "0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3"
            },
            "block": {
                "number": 20_000_001,
                "timestamp": 1_720_000_000,
                "beneficiary": format!("0x{}", "22".repeat(20)),
                "gas_limit": 30_000_000,
                "base_fee": "0x1",
                "prevrandao": format!("0x{}", "33".repeat(32)),
                "excess_blob_gas": 0
            },
            "strict": true,
            "witness": null
        }).to_string()).unwrap()
    }

    #[test]
    fn callback_fork_reads_state_without_an_endpoint() {
        let config = synthetic_config();
        let called = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::clone(&called);
        let rpc = ForkRpcCapability::new(move |method, _, timeout| {
            assert!(timeout > Duration::ZERO && timeout <= RPC_TIMEOUT);
            calls.lock().unwrap().push(method.to_owned());
            Ok(json!(match method {
                "eth_getBalance" => "0x1".to_owned(),
                "eth_getTransactionCount" => "0x0".to_owned(),
                "eth_getCode" => "0x".to_owned(),
                "eth_getStorageAt" => format!("0x{}", "00".repeat(32)),
                _ => panic!("unexpected fork RPC method"),
            }))
        });
        let db = RemoteDb::with_rpc(&config, rpc.clone()).unwrap();
        assert_eq!(db.basic_ref(Address::ZERO).unwrap().unwrap().balance, U256::from(1));
        assert_eq!(db.storage_ref(Address::ZERO, U256::ZERO).unwrap(), U256::ZERO);
        assert_eq!(db.block_hash_ref(config.anchor.number).unwrap(), hash(&config.anchor.hash).unwrap());
        assert_eq!(called.lock().unwrap().as_slice(), ["eth_getBalance", "eth_getTransactionCount", "eth_getCode", "eth_getStorageAt"]);
        assert!(db.export().unwrap().contains("accounts"));
        let mut with_url = config;
        with_url.rpc_url = Some("http://127.0.0.1:1/secret".to_owned());
        assert!(RemoteDb::with_rpc(&with_url, rpc).unwrap_err().0.contains("cannot include an RPC URL"));
    }

    #[test]
    fn callback_rejects_disallowed_methods_and_oversized_values() {
        let calls = Arc::new(AtomicU64::new(0));
        let count = Arc::clone(&calls);
        let rpc = ForkRpcCapability::new(move |_, _, _| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(json!("x".repeat(MAX_RESPONSE_BYTES as usize)))
        });
        assert!(rpc.call("eth_sendTransaction", json!([]), RPC_TIMEOUT).unwrap_err().0.contains("allowlisted"));
        assert!(rpc.call("eth_getBalance", json!([]), Duration::ZERO).unwrap_err().0.contains("deadline"));
        assert!(rpc.call("eth_getBalance", json!(["x".repeat(MAX_RESPONSE_BYTES as usize)]), RPC_TIMEOUT).unwrap_err().0.contains("request exceeds size limit"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(rpc.call("eth_getBalance", json!([]), RPC_TIMEOUT).unwrap_err().0.contains("response exceeds size limit"));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pinned_capability_rejects_latest_mutation_and_wrong_ancestry() {
        let config = synthetic_config();
        let calls = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&calls);
        let rpc = ForkRpcCapability::new(move |method, _, _| {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(if method == "eth_getBlockByHash" {
                json!({"hash": format!("0x{}", "44".repeat(32)), "number": "0x1312d00"})
            } else { json!("0x1") })
        }).with_anchor(config.anchor.clone()).unwrap();
        let address = format!("0x{}", "00".repeat(20));
        let selector = json!({"blockHash":config.anchor.hash,"requireCanonical":true});
        assert!(rpc.call("eth_getBalance", json!([address, "latest"]), RPC_TIMEOUT).is_err());
        assert!(rpc.call("eth_getStorageAt", json!([address, "0x00", selector]), RPC_TIMEOUT).is_err());
        assert!(rpc.call("eth_sendTransaction", json!([]), RPC_TIMEOUT).is_err());
        assert!(rpc.call("eth_chainId", json!([]), RPC_TIMEOUT).is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(rpc.call("eth_getBalance", json!([address, selector]), RPC_TIMEOUT).unwrap(), json!("0x1"));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(rpc.call("eth_getBlockByHash", json!([format!("0x{}", "11".repeat(32)), false]), RPC_TIMEOUT).is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn callback_deadline_rejects_late_result_without_claiming_interruption() {
        let rpc = ForkRpcCapability::new(|_, _, _| {
            std::thread::sleep(Duration::from_millis(3));
            Ok(json!("0x1"))
        });
        assert!(rpc.call("eth_chainId", json!([]), Duration::from_millis(1)).unwrap_err().0.contains("deadline"));
    }

    #[test]
    fn missing_transport_requires_an_explicit_offline_witness() {
        let config = synthetic_config();
        assert!(RemoteDb::new(&config).unwrap_err().0.contains("transport or saved witness"));
        let mut offline = config.clone();
        offline.witness = Some(ForkWitness {
            version: 1,
            anchor: config.anchor.clone(),
            accounts: BTreeMap::new(),
            storage: BTreeMap::new(),
            block_hashes: BTreeMap::new(),
            headers: BTreeMap::new(),
        });
        let db = RemoteDb::new(&offline).unwrap();
        assert!(db.basic_ref(Address::ZERO).unwrap_err().0.contains("missing offline witness data"));
        assert!(RemoteDb::with_rpc(&config, ForkRpcCapability::new(|_, _, _| Ok(json!("0x1")))).is_ok());
    }

    #[test]
    fn callback_reentry_fails_before_blocking_on_witness() {
        let slot = Arc::new(Mutex::new(None::<std::sync::Weak<RemoteDb>>));
        let held = Arc::clone(&slot);
        let rpc = ForkRpcCapability::new(move |method, _, _| {
            if method == "eth_getBalance" {
                let db = held.lock().unwrap().as_ref().unwrap().upgrade().unwrap();
                assert!(db.basic_ref(Address::ZERO).unwrap_err().0.contains("reentrancy"));
                assert!(db.export().unwrap_err().0.contains("reentrancy"));
                assert!(db.code_by_hash_ref(B256::ZERO).unwrap_err().0.contains("reentrancy"));
                let (tx, rx) = std::sync::mpsc::channel();
                let in_thread = std::thread::spawn(move || {
                    tx.send(db.storage_ref(Address::ZERO, U256::ZERO).unwrap_err()).unwrap();
                });
                assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap().0.contains("lock unavailable"));
                in_thread.join().unwrap();
            }
            Ok(json!(match method {
                "eth_getBalance" => "0x1",
                "eth_getTransactionCount" => "0x0",
                "eth_getCode" => "0x",
                _ => panic!("unexpected callback method"),
            }))
        });
        let db = Arc::new(RemoteDb::with_rpc(&synthetic_config(), rpc).unwrap());
        *slot.lock().unwrap() = Some(Arc::downgrade(&db));
        assert_eq!(db.basic_ref(Address::ZERO).unwrap().unwrap().balance, U256::from(1));
        assert!(db.export().is_ok());
    }
}

pub fn transaction_from_json(input: &str) -> Result<(TxEnv, bool), ForkError> {
    let request: TransactionJson =
        serde_json::from_str(input).map_err(|_| error("invalid transaction envelope"))?;
    if request.chain_id != 1 || request.tx_type > 3 {
        return Err(error(
            "only Ethereum transaction types 0/1/2/3 are supported",
        ));
    }
    if request.tx_type == 0 && !request.access_list.is_empty() {
        return Err(error("legacy transaction cannot carry access list"));
    }
    if request.tx_type < 2 && request.max_priority_fee_per_gas.is_some() {
        return Err(error(
            "legacy/access-list transaction cannot carry priority fee",
        ));
    }
    if request.tx_type >= 2 && request.max_priority_fee_per_gas.is_none() {
        return Err(error("dynamic fee transaction requires priority fee"));
    }
    if request.tx_type != 3
        && (!request.blob_hashes.is_empty() || request.max_fee_per_blob_gas.is_some())
    {
        return Err(error("non-blob transaction cannot carry blob fields"));
    }
    if request.tx_type == 3
        && (request.to.is_none()
            || request.blob_hashes.is_empty()
            || request.max_fee_per_blob_gas.is_none())
    {
        return Err(error(
            "blob transaction requires destination, hashes and blob fee",
        ));
    }
    let access_list = request
        .access_list
        .into_iter()
        .map(|item| {
            Ok(AccessListItem {
                address: address(&item.address)?,
                storage_keys: item
                    .storage_keys
                    .iter()
                    .map(|key| hash(key))
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, ForkError>>()?;
    let tx = TxEnv {
        tx_type: request.tx_type,
        caller: address(&request.caller)?,
        kind: request
            .to
            .as_deref()
            .map(address)
            .transpose()?
            .map_or(TxKind::Create, TxKind::Call),
        data: hex_bytes(&request.data)?,
        value: quantity(&request.value)?,
        gas_limit: request.gas_limit,
        nonce: request.nonce,
        chain_id: Some(request.chain_id),
        gas_price: u128_quantity(&request.gas_price)?,
        gas_priority_fee: request
            .max_priority_fee_per_gas
            .as_deref()
            .map(u128_quantity)
            .transpose()?,
        access_list: AccessList(access_list),
        blob_hashes: request
            .blob_hashes
            .iter()
            .map(|h| hash(h))
            .collect::<Result<_, _>>()?,
        max_fee_per_blob_gas: request
            .max_fee_per_blob_gas
            .as_deref()
            .map(u128_quantity)
            .transpose()?
            .unwrap_or(0),
        ..Default::default()
    };
    Ok((tx, request.commit))
}
