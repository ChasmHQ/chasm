//! Replay/fork plans, deterministic chains and baseline results: `fork/plans.py`.

use super::execution::{compare_receipt, drain_transaction, export_witness};
use super::headers::validate_headers;
use super::metadata::{fork_metadata, replay_metadata};
use super::rpc::{CapabilityRpc, MetadataRpc, Rpc};
use super::validation::{
    ForkError, ForkResult, MAINNET_GENESIS, address, cancun, fail, hash32, integer, integer_u64, logs, native_request, obj, quantity_word, required, sequence,
};
use crate::web::json::Json;

/// `BaselineResult`: the report and the remote-state witness the run touched.
#[derive(Clone, Debug)]
pub struct BaselineResult {
    pub report: Json,
    pub witness: Json,
}

/// `ReceiptMismatch(ForkError)`: the report travels with the error.
#[derive(Clone, Debug)]
pub struct ReceiptMismatch {
    pub report: Json,
}

pub const RECEIPT_MISMATCH: &str = "receipt comparison failed; historical replay is unvalidated";

#[derive(Clone, Debug)]
pub enum PlanError {
    Fork(ForkError),
    Mismatch(ReceiptMismatch),
}

impl PlanError {
    pub fn message(&self) -> String {
        match self {
            PlanError::Fork(error) => error.0.clone(),
            PlanError::Mismatch(_) => RECEIPT_MISMATCH.to_string(),
        }
    }
}

impl From<ForkError> for PlanError {
    fn from(error: ForkError) -> Self {
        PlanError::Fork(error)
    }
}

pub type PlanResult<T> = Result<T, PlanError>;

pub fn native_chain(config: &str) -> ForkResult<chasm_revm_core::DebugEngine> {
    let invalid = || ForkError("cannot construct strict fork chain (endpoint details redacted)".to_string());
    let config = chasm_revm_core::ForkConfig::from_json(config).map_err(|_| invalid())?;
    chasm_revm_core::DebugEngine::fork(config).map_err(|_| invalid())
}

const PLAN_FIELDS: [&str; 8] = ["kind", "anchor", "parent_header", "target_header", "block", "beacon_root", "prefix", "target_record"];
const BLOCK_FIELDS: [&str; 7] = ["number", "timestamp", "beneficiary", "gas_limit", "base_fee", "prevrandao", "excess_blob_gas"];

pub fn validate_metadata(metadata: &Json) -> ForkResult<&Json> {
    let metadata = obj(metadata, "plan")?;
    if !metadata.has_exactly(&PLAN_FIELDS) {
        return fail("plan has missing or unsupported fields");
    }
    let field = |key: &str| metadata.get(key).expect("checked above");
    let kind = field("kind").as_str().unwrap_or("");
    if kind != "replay" && kind != "fork" {
        return fail("unsupported fork plan kind");
    }
    let anchor = obj(field("anchor"), "anchor")?;
    if !anchor.has_exactly(&["chain_id", "number", "hash", "genesis_hash"]) {
        return fail("invalid anchor fields");
    }
    if integer_u64(required(anchor, "chain_id")?, "chain_id")? != 1 || required(anchor, "genesis_hash")?.as_str() != Some(MAINNET_GENESIS) {
        return fail("plan does not anchor Ethereum mainnet");
    }
    let anchor_number = integer_u64(anchor.get("number").expect("checked"), "anchor number")?;
    hash32(anchor.get("hash").expect("checked"), "anchor hash")?;
    let block = obj(field("block"), "block")?;
    if !block.has_exactly(&BLOCK_FIELDS) {
        return fail("invalid block context fields");
    }
    let block_field = |key: &str| block.get(key).expect("checked");
    if u128::from(integer_u64(block_field("number"), "block number")?) != u128::from(anchor_number) + 1 {
        return fail("execution block must follow anchor");
    }
    cancun(integer_u64(block_field("timestamp"), "timestamp")?)?;
    address(block_field("beneficiary"), "beneficiary")?;
    let block_gas = integer_u64(block_field("gas_limit"), "gas_limit")?;
    if block_gas == 0 {
        return fail("block gas limit is zero");
    }
    quantity_word(block_field("base_fee"), "base_fee")?;
    hash32(block_field("prevrandao"), "prevrandao")?;
    integer_u64(block_field("excess_blob_gas"), "excess_blob_gas")?;
    let header = validate_headers(metadata)?;
    let prefix = sequence(field("prefix"), "prefix")?;
    let target = field("target_record");
    if kind == "fork" {
        if !prefix.is_empty() || *target != Json::Null || *field("beacon_root") != Json::Null {
            return fail("sandbox must not claim historical transactions or beacon root");
        }
        return Ok(metadata);
    }
    hash32(field("beacon_root"), "beacon root")?;
    let header_count = header.get("transaction_count").and_then(Json::as_u64).unwrap_or(0);
    if prefix.len() as u64 + 1 > header_count {
        return fail("replay transaction count exceeds retained header");
    }
    let mut cumulative: u128 = 0;
    let mut hashes: Vec<String> = Vec::new();
    let mut block_hash: Option<String> = None;
    let mut blobs = 0usize;
    let block_number = block.get("number").and_then(Json::as_u64).unwrap_or(0);
    for (index, record) in prefix.iter().chain(std::iter::once(target)).enumerate() {
        let record = obj(record, "transaction record")?;
        if !record.has_exactly(&["identity", "request", "receipt"]) {
            return fail("invalid transaction record fields");
        }
        let identity = obj(record.get("identity").expect("checked"), "transaction identity")?;
        if !identity.has_exactly(&["transaction_hash", "block_hash", "block_number", "transaction_index"]) {
            return fail("invalid transaction identity fields");
        }
        let tx_hash = hash32(identity.get("transaction_hash").expect("checked"), "transaction hash")?.to_string();
        if hashes.contains(&tx_hash) {
            return fail("duplicate transaction hash");
        }
        hashes.push(tx_hash);
        let this_hash = hash32(identity.get("block_hash").expect("checked"), "block hash")?.to_string();
        if block_hash.as_ref().is_some_and(|previous| *previous != this_hash) {
            return fail("prefix block hash mismatch");
        }
        if header.get("hash").and_then(Json::as_str) != Some(this_hash.as_str()) {
            return fail("transaction block hash differs from retained header");
        }
        block_hash = Some(this_hash);
        if integer_u64(identity.get("block_number").expect("checked"), "block_number")? != block_number
            || integer_u64(identity.get("transaction_index").expect("checked"), "transaction_index")? != index as u64
        {
            return fail("prefix transaction order mismatch");
        }
        let request = native_request(record.get("request").expect("checked"))?;
        let gas_limit = request.get("gas_limit").and_then(Json::as_u64).unwrap_or(0);
        if u128::from(gas_limit) > u128::from(block_gas).saturating_sub(cumulative) {
            return fail("transaction gas limit exceeds remaining block gas pool");
        }
        blobs += request.get("blob_hashes").and_then(Json::items).map_or(0, <[Json]>::len);
        if blobs > 6 {
            return fail("prefix exceeds Cancun blob gas pool");
        }
        let expected = obj(record.get("receipt").expect("checked"), "receipt")?;
        if !expected.has_exactly(&["status", "gas_used", "cumulative_gas_used", "logs", "contract_address", "identity"]) {
            return fail("invalid expected receipt fields");
        }
        if expected.get("identity").map(Json::sorted) != Some(identity.sorted()) {
            return fail("receipt identity mismatch");
        }
        let status = integer(expected.get("status").expect("checked"), "receipt status", 1)?;
        let used = integer_u64(expected.get("gas_used").expect("checked"), "receipt gas_used")?;
        cumulative += u128::from(used);
        if used > gas_limit || u128::from(integer_u64(expected.get("cumulative_gas_used").expect("checked"), "cumulative_gas_used")?) != cumulative {
            return fail("receipt gas accounting mismatch");
        }
        let result_logs = logs(expected.get("logs").expect("checked"))?;
        let created = expected.get("contract_address").expect("checked");
        if *created != Json::Null {
            address(created, "contract_address")?;
        }
        if status == 0 && (*created != Json::Null || result_logs.items().is_some_and(|items| !items.is_empty())) {
            return fail("reverted receipt contains committed logs or contract creation");
        }
        let is_call = request.get("to") != Some(&Json::Null);
        if is_call && *created != Json::Null {
            return fail("call receipt contains contract creation");
        }
        if !is_call && status == 1 && *created == Json::Null {
            return fail("successful creation has no contract address");
        }
    }
    let header_used = u128::from(header.get("gas_used").and_then(Json::as_u64).unwrap_or(0));
    let header_blobs = u128::from(header.get("blob_gas_used").and_then(Json::as_u64).unwrap_or(0));
    let blob_gas = blobs as u128 * 131_072;
    if cumulative > header_used || blob_gas > header_blobs {
        return fail("prefix gas exceeds retained target header");
    }
    if prefix.len() as u64 + 1 == header_count && (cumulative != header_used || blob_gas != header_blobs) {
        return fail("final prefix gas differs from retained target header");
    }
    Ok(metadata)
}

/// `ForkPlan` / `ReplayPlan` (Python's subclass adds nothing but the name).
#[derive(Clone, Debug)]
pub struct ForkPlan {
    metadata: Json,
    rpc_url: Option<String>,
    rpc: Option<chasm_revm_core::ForkRpcCapability>,
    pub saved_witness: Option<Json>,
    pub baseline_report: Option<Json>,
}

impl ForkPlan {
    pub fn new(metadata: &Json, rpc_url: Option<String>, witness: Option<Json>, baseline_report: Option<Json>) -> ForkResult<Self> {
        let metadata = validate_metadata(metadata)?.clone();
        Ok(Self { metadata, rpc_url, rpc: None, saved_witness: witness, baseline_report })
    }

    pub fn with_rpc(metadata: &Json, rpc: chasm_revm_core::ForkRpcCapability, witness: Option<Json>, baseline_report: Option<Json>) -> ForkResult<Self> {
        let mut plan = Self::new(metadata, None, witness, baseline_report)?;
        let anchor = plan.metadata.get("anchor").ok_or_else(|| ForkError("missing fork anchor".into()))?;
        let anchor = serde_json::from_str(&anchor.dumps_sorted()).map_err(|_| ForkError("invalid fork anchor".into()))?;
        plan.rpc = Some(rpc.with_anchor(anchor).map_err(|_| ForkError("invalid fork anchor".into()))?);
        Ok(plan)
    }

    pub fn kind(&self) -> &str {
        self.metadata.get("kind").and_then(Json::as_str).unwrap_or("")
    }

    pub fn metadata(&self) -> &Json {
        &self.metadata
    }

    pub fn target(&self) -> Option<Json> {
        match self.metadata.get("target_record") {
            Some(Json::Null) | None => None,
            Some(record) => record.get("request").cloned(),
        }
    }

    pub fn identity(&self) -> Json {
        match self.metadata.get("target_record") {
            Some(Json::Null) | None => self.metadata.get("anchor").cloned().unwrap_or(Json::Null),
            Some(record) => record.get("identity").cloned().unwrap_or(Json::Null),
        }
    }

    pub fn report(&self) -> Json {
        let sandbox = self.kind() == "fork";
        Json::obj([
            ("kind", Json::from(self.kind())),
            ("identity", self.identity()),
            ("anchor", self.metadata.get("anchor").cloned().unwrap_or(Json::Null)),
            ("block", self.metadata.get("block").cloned().unwrap_or(Json::Null)),
            ("prefix_count", Json::from(self.metadata.get("prefix").and_then(Json::items).map_or(0, <[Json]>::len))),
            ("sandbox", Json::Bool(sandbox)),
            ("state_validation", Json::Bool(false)),
            ("validated", Json::Bool(false)),
            ("scope", Json::from("receipt comparison only; provider metadata is not a consensus proof")),
            (
                "context",
                Json::from(if sandbox { "synthetic next block; inherited beneficiary/prevrandao; no beacon transition" } else { "historical parent state plus EIP-4788 and ordered transaction prefix" }),
            ),
        ])
    }

    pub fn chain_config(&self, witness: Option<&Json>, offline: bool) -> ForkResult<Json> {
        let witness = witness.or(self.saved_witness.as_ref());
        let offline = offline || (self.rpc_url.is_none() && self.rpc.is_none());
        let empty = witness.is_none_or(|witness| matches!(witness, Json::Obj(entries) if entries.is_empty()) || *witness == Json::Null);
        if offline && empty {
            return fail("offline fork requires a saved remote-state witness");
        }
        if let Some(witness) = witness {
            obj(witness, "witness")?;
        }
        Ok(Json::obj([
            ("rpc_url", if offline { Json::Null } else { Json::from(self.rpc_url.clone()) }),
            ("anchor", self.metadata.get("anchor").cloned().unwrap_or(Json::Null)),
            ("block", self.metadata.get("block").cloned().unwrap_or(Json::Null)),
            ("strict", Json::Bool(true)),
            ("witness", witness.cloned().unwrap_or(Json::Null)),
        ]))
    }

    pub fn check_gas_pool(&self, request: &Json, consumed: u64) -> ForkResult<()> {
        let limit = self.metadata.get("block").and_then(|block| block.get("gas_limit")).and_then(Json::as_u64).unwrap_or(0);
        if u128::from(request.get("gas_limit").and_then(Json::as_u64).unwrap_or(0)) > u128::from(limit).saturating_sub(u128::from(consumed)) {
            return fail("transaction gas limit exceeds remaining block gas pool");
        }
        Ok(())
    }

    pub fn prepare_chain(&self, chain: &chasm_revm_core::DebugEngine, enforce: bool) -> PlanResult<Json> {
        if let Some(root) = self.metadata.get("beacon_root").and_then(Json::as_str) {
            let bytes = crate::artifact::hex_decode(&root[2..]).unwrap_or_default();
            chain.apply_beacon_root(bytes.into()).map_err(|_| ForkError("beacon system transition failed (endpoint details redacted)".to_string()))?;
        }
        let mut comparisons = Vec::new();
        let mut cumulative: u64 = 0;
        for record in self.metadata.get("prefix").and_then(Json::items).unwrap_or(&[]) {
            let request = record.get("request").cloned().unwrap_or(Json::Null);
            self.check_gas_pool(&request, cumulative)?;
            let actual = drain_transaction(chain, &request)?;
            cumulative = cumulative.saturating_add(actual.get("gas_used").and_then(Json::as_u64).unwrap_or(0));
            let comparison = compare_receipt(record.get("receipt").unwrap_or(&Json::Null), &actual);
            let matched = comparison.get("matched") == Some(&Json::Bool(true));
            comparisons.push(comparison);
            if enforce && !matched {
                return Err(PlanError::Mismatch(ReceiptMismatch {
                    report: Json::obj([("validated", Json::Bool(false)), ("transactions", Json::Arr(comparisons)), ("state_validation", Json::Bool(false))]),
                }));
            }
        }
        if let Some(target) = self.target() {
            self.check_gas_pool(&target, cumulative)?;
        }
        let validated = comparisons.iter().all(|item| item.get("matched") == Some(&Json::Bool(true)));
        Ok(Json::obj([
            ("validated", Json::Bool(validated)),
            ("transactions", Json::Arr(comparisons)),
            ("gas_used", Json::from(cumulative)),
            ("state_validation", Json::Bool(false)),
        ]))
    }

    fn build_chain(&self, witness: Option<&Json>, offline: bool) -> ForkResult<chasm_revm_core::DebugEngine> {
        let config = self.chain_config(witness, offline)?.dumps_sorted();
        if !offline {
            if let Some(rpc) = &self.rpc {
                let invalid = || ForkError("cannot construct strict fork chain (endpoint details redacted)".to_string());
                let config = chasm_revm_core::ForkConfig::from_json(&config).map_err(|_| invalid())?;
                return chasm_revm_core::DebugEngine::fork_with_rpc(config, rpc.clone()).map_err(|_| invalid());
            }
        }
        native_chain(&config)
    }

    pub fn new_chain(&self, witness: Option<&Json>, offline: bool, enforce: bool) -> PlanResult<chasm_revm_core::DebugEngine> {
        let chain = self.build_chain(witness, offline)?;
        self.prepare_chain(&chain, enforce)?;
        Ok(chain)
    }

    pub fn run_baseline(&mut self, target: Option<&Json>, witness: Option<&Json>, offline: bool, enforce: bool) -> PlanResult<BaselineResult> {
        if target.is_some() && self.kind() == "replay" {
            return Err(ForkError("historical baseline cannot override the target transaction".to_string()).into());
        }
        let chain = self.build_chain(witness, offline)?;
        let prefix = self.prepare_chain(&chain, enforce)?;
        let request = match target {
            Some(target) => Some(native_request(target)?.clone()),
            None => self.target(),
        };
        let mut comparisons: Vec<Json> = prefix.get("transactions").and_then(Json::items).map(<[Json]>::to_vec).unwrap_or_default();
        let mut execution = Json::Null;
        if let Some(request) = request {
            self.check_gas_pool(&request, prefix.get("gas_used").and_then(Json::as_u64).unwrap_or(0))?;
            execution = drain_transaction(&chain, &request)?;
            if let Some(record) = self.metadata.get("target_record").filter(|record| **record != Json::Null) {
                comparisons.push(compare_receipt(record.get("receipt").unwrap_or(&Json::Null), &execution));
            }
        }
        let validated = self.kind() == "replay" && comparisons.iter().all(|item| item.get("matched") == Some(&Json::Bool(true)));
        let mut report = self.report();
        report.set("validated", Json::Bool(validated));
        report.set("validation", Json::from(if validated { "matched_receipts" } else { "unvalidated" }));
        report.set("transactions", Json::Arr(comparisons));
        report.set("execution", execution);
        self.baseline_report = Some(report.clone());
        if enforce && self.kind() == "replay" && !validated {
            return Err(PlanError::Mismatch(ReceiptMismatch { report }));
        }
        Ok(BaselineResult { report, witness: export_witness(&chain)? })
    }
}

pub fn prepare_replay(rpc_url: &str, tx_hash: &str) -> ForkResult<ForkPlan> {
    hash32(&Json::from(tx_hash), "transaction hash")?;
    let mut rpc = MetadataRpc::new(rpc_url)?;
    let metadata = replay_metadata(&mut rpc as &mut dyn Rpc, tx_hash)?;
    ForkPlan::new(&metadata, Some(rpc_url.to_string()), None, None)
}

pub fn prepare_fork(rpc_url: &str, block_number: u64) -> ForkResult<ForkPlan> {
    let mut rpc = MetadataRpc::new(rpc_url)?;
    let metadata = fork_metadata(&mut rpc as &mut dyn Rpc, block_number)?;
    ForkPlan::new(&metadata, Some(rpc_url.to_string()), None, None)
}

pub fn prepare_replay_with_rpc(rpc: chasm_revm_core::ForkRpcCapability, tx_hash: &str) -> ForkResult<ForkPlan> {
    hash32(&Json::from(tx_hash), "transaction hash")?;
    let metadata = replay_metadata(&mut CapabilityRpc(rpc.clone()), tx_hash)?;
    ForkPlan::with_rpc(&metadata, rpc, None, None)
}

pub fn prepare_fork_with_rpc(rpc: chasm_revm_core::ForkRpcCapability, block_number: u64) -> ForkResult<ForkPlan> {
    let metadata = fork_metadata(&mut CapabilityRpc(rpc.clone()), block_number)?;
    ForkPlan::with_rpc(&metadata, rpc, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn capability_fork_keeps_endpoint_out_of_config() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let parent_hash = format!("0x{}", "aa".repeat(32));
        let target_hash = format!("0x{}", "bb".repeat(32));
        let parent = json!({
            "number": format!("{:#x}", 19_999_999u64), "hash": parent_hash,
            "parentHash": format!("0x{}", "cc".repeat(32)), "timestamp": "0x6688a000"
        });
        let target = json!({
            "number": format!("{:#x}", 20_000_000u64), "hash": target_hash,
            "parentHash": parent_hash, "timestamp": "0x6688a00c",
            "miner": format!("0x{}", "11".repeat(20)), "gasLimit": "0x1c9c380",
            "baseFeePerGas": "0x1", "mixHash": format!("0x{}", "22".repeat(32)),
            "excessBlobGas": "0x0", "gasUsed": "0x0", "blobGasUsed": "0x0",
            "parentBeaconBlockRoot": format!("0x{}", "33".repeat(32)), "transactions": []
        });
        let rpc = chasm_revm_core::ForkRpcCapability::new(move |method, params, _| {
            recorded.lock().unwrap().push(method.to_owned());
            match method {
                "eth_chainId" => Ok(json!("0x1")),
                "eth_getBlockByNumber" if params[0] == "0x0" => Ok(json!({"number":"0x0", "hash": MAINNET_GENESIS})),
                "eth_getBlockByNumber" if params[0] == parent["number"] => Ok(parent.clone()),
                "eth_getBlockByNumber" if params[0] == target["number"] => Ok(target.clone()),
                "eth_getBlockByHash" if params[0] == parent["hash"] => Ok(parent.clone()),
                "eth_getBalance" => Ok(json!("0x1")),
                "eth_getTransactionCount" => Ok(json!("0x0")),
                "eth_getCode" => Ok(json!("0x")),
                _ => Err(chasm_revm_core::ForkError("unexpected callback request".into())),
            }
        });
        let plan = prepare_fork_with_rpc(rpc, 20_000_000).unwrap();
        let config = plan.chain_config(None, false).unwrap();
        assert_eq!(config.get("rpc_url"), Some(&Json::Null));
        assert!(!config.dumps_sorted().contains("127.0.0.1"));
        let chain = plan.new_chain(None, false, true).unwrap();
        assert!(chain.export_fork().unwrap().contains("block_hashes"));
        assert!(plan.chain_config(None, true).is_err());
        assert!(calls.lock().unwrap().iter().any(|method| method == "eth_chainId"));
    }
}
