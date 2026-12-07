//! Block ancestry, strict transaction envelopes and receipt identities: `fork/metadata.py`.

use revm::primitives::U256;

use super::rpc::Rpc;
use super::validation::{
    ForkError, ForkResult, MAINNET_GENESIS, access_list, address, cancun, data, fail, hash32, hex, integer_u64, logs, native_request, obj, quantity, quantity_u64, quantity_word,
    reject_newer, required, sequence,
};
use crate::web::json::Json;

const U64: u64 = u64::MAX;

fn q64(value: &Json, name: &str) -> ForkResult<u64> {
    quantity(value, name, U256::from(U64)).map(|value| value.to::<u64>())
}

pub fn mainnet(rpc: &mut dyn Rpc) -> ForkResult<()> {
    if quantity_word(&rpc.call("eth_chainId", Json::Arr(vec![]))?, "chainId")? != U256::from(1u8) {
        return fail("only Ethereum mainnet chain ID 1 is supported");
    }
    let genesis = rpc.call("eth_getBlockByNumber", Json::Arr(vec![Json::from("0x0"), Json::Bool(false)]))?;
    let genesis = obj(&genesis, "genesis")?;
    if hash32(required(genesis, "hash")?, "genesis hash")? != MAINNET_GENESIS {
        return fail("mainnet genesis hash mismatch");
    }
    if quantity_word(required(genesis, "number")?, "genesis number")? != U256::ZERO {
        return fail("invalid genesis block number");
    }
    Ok(())
}

pub fn block_identity(block: &Json) -> ForkResult<Json> {
    Ok(Json::obj([
        ("chain_id", Json::from(1u64)),
        ("number", Json::from(q64(required(block, "number")?, "block number")?)),
        ("hash", Json::from(hash32(required(block, "hash")?, "block hash")?)),
        ("genesis_hash", Json::from(MAINNET_GENESIS)),
    ]))
}

pub fn block_context(block: &Json) -> ForkResult<Json> {
    reject_newer(block)?;
    let identity = block_identity(block)?;
    let timestamp = q64(required(block, "timestamp")?, "timestamp")?;
    cancun(timestamp)?;
    let gas_limit = q64(required(block, "gasLimit")?, "block gasLimit")?;
    let result = Json::obj([
        ("number", identity.get("number").cloned().unwrap_or(Json::Null)),
        ("timestamp", Json::from(timestamp)),
        ("beneficiary", Json::from(address(required(block, "miner")?, "miner")?)),
        ("gas_limit", Json::from(gas_limit)),
        ("base_fee", Json::from(hex(quantity_word(required(block, "baseFeePerGas")?, "baseFeePerGas")?))),
        ("prevrandao", Json::from(hash32(required(block, "mixHash")?, "mixHash")?)),
        ("excess_blob_gas", Json::from(q64(required(block, "excessBlobGas")?, "excessBlobGas")?)),
    ]);
    let used = q64(required(block, "gasUsed")?, "block gasUsed")?;
    if gas_limit == 0 || used > gas_limit {
        return fail("invalid block gas accounting");
    }
    let blob_used = q64(required(block, "blobGasUsed")?, "blobGasUsed")?;
    if blob_used > 6 * 131_072 || blob_used % 131_072 != 0 {
        return fail("invalid Cancun blob gas accounting");
    }
    hash32(required(block, "parentBeaconBlockRoot")?, "parentBeaconBlockRoot")?;
    Ok(result)
}

pub fn pinned_block(rpc: &mut dyn Rpc, block: &Json) -> ForkResult<()> {
    let identity = block_identity(block)?;
    let number = identity.get("number").and_then(Json::as_u64).unwrap_or(0);
    let canonical = rpc.call("eth_getBlockByNumber", Json::Arr(vec![Json::from(format!("{number:#x}")), Json::Bool(false)]))?;
    if block_identity(obj(&canonical, "canonical block")?)? != identity {
        return fail("block is no longer canonical at its claimed height");
    }
    Ok(())
}

pub fn parent_block(rpc: &mut dyn Rpc, block: &Json) -> ForkResult<Json> {
    let expected_hash = hash32(required(block, "parentHash")?, "parentHash")?.to_string();
    let parent = rpc.call("eth_getBlockByHash", Json::Arr(vec![Json::from(expected_hash.clone()), Json::Bool(false)]))?;
    let parent = obj(&parent, "parent block")?.clone();
    let parent_id = block_identity(&parent)?;
    let child_number = block_identity(block)?.get("number").and_then(Json::as_u64).unwrap_or(0);
    if parent_id.get("hash").and_then(Json::as_str) != Some(expected_hash.as_str()) || parent_id.get("number").and_then(Json::as_u64).and_then(|number| number.checked_add(1)) != Some(child_number) {
        return fail("target block ancestry mismatch");
    }
    if quantity_word(required(&parent, "timestamp")?, "parent timestamp")? >= quantity_word(required(block, "timestamp")?, "timestamp")? {
        return fail("parent timestamp must precede target");
    }
    pinned_block(rpc, &parent)?;
    Ok(parent)
}

pub fn transaction(tx: &Json, block: &Json, index: u64) -> ForkResult<(Json, Json)> {
    let tx = obj(tx, "full transaction")?;
    reject_newer(tx)?;
    let identity = Json::obj([
        ("transaction_hash", Json::from(hash32(required(tx, "hash")?, "transaction hash")?)),
        ("block_hash", Json::from(hash32(required(tx, "blockHash")?, "transaction blockHash")?)),
        ("block_number", Json::from(q64(required(tx, "blockNumber")?, "transaction blockNumber")?)),
        ("transaction_index", Json::from(q64(required(tx, "transactionIndex")?, "transactionIndex")?)),
    ]);
    let block_number = quantity_word(block.get("number").unwrap_or(&Json::Null), "block number")?;
    if identity.get("block_hash") != block.get("hash")
        || identity.get("block_number").and_then(Json::as_u64).map(U256::from) != Some(block_number)
        || identity.get("transaction_index").and_then(Json::as_u64) != Some(index)
    {
        return fail("transaction block/index identity mismatch");
    }
    let kind = quantity(required(tx, "type")?, "transaction type", U256::from(3u8))?.to::<u64>();
    if quantity_word(required(tx, "chainId")?, "transaction chainId")? != U256::from(1u8) {
        return fail("transaction chainId is not mainnet");
    }
    let dynamic = kind == 2 || kind == 3;
    for field in ["maxFeePerGas", "maxPriorityFeePerGas"] {
        if !dynamic && tx.get(field).is_some() {
            return fail(format!("unexpected {field} on transaction type {kind}"));
        }
    }
    for field in ["blobVersionedHashes", "maxFeePerBlobGas"] {
        if kind != 3 && tx.get(field).is_some() {
            return fail(format!("unexpected {field} on non-blob transaction"));
        }
    }
    if kind == 0 && tx.get("accessList").is_some_and(|list| *list != Json::Arr(vec![])) {
        return fail("legacy transaction contains accessList");
    }
    let to = match required(tx, "to")? {
        Json::Null => Json::Null,
        other => Json::from(address(other, "to")?),
    };
    let request = Json::obj([
        ("caller", Json::from(address(required(tx, "from")?, "from")?)),
        ("to", to),
        ("data", Json::from(data(required(tx, "input")?, "input", None)?)),
        ("value", Json::from(hex(quantity_word(required(tx, "value")?, "value")?))),
        ("gas_limit", Json::from(q64(required(tx, "gas")?, "gas")?)),
        ("nonce", Json::from(q64(required(tx, "nonce")?, "nonce")?)),
        ("chain_id", Json::from(1u64)),
        ("tx_type", Json::from(kind)),
        ("gas_price", Json::from(hex(quantity_word(required(tx, if dynamic { "maxFeePerGas" } else { "gasPrice" })?, "gas price")?))),
        (
            "max_priority_fee_per_gas",
            if dynamic { Json::from(hex(quantity_word(required(tx, "maxPriorityFeePerGas")?, "priority fee")?)) } else { Json::Null },
        ),
        ("access_list", if kind != 0 { access_list(required(tx, "accessList")?)? } else { Json::Arr(vec![]) }),
        (
            "blob_hashes",
            if kind == 3 {
                Json::Arr(
                    sequence(required(tx, "blobVersionedHashes")?, "blobVersionedHashes")?
                        .iter()
                        .map(|item| hash32(item, "blob hash").map(Json::from))
                        .collect::<ForkResult<Vec<_>>>()?,
                )
            } else {
                Json::Arr(vec![])
            },
        ),
        (
            "max_fee_per_blob_gas",
            if kind == 3 { Json::from(hex(quantity_word(required(tx, "maxFeePerBlobGas")?, "blob fee")?)) } else { Json::Null },
        ),
        ("commit", Json::Bool(true)),
    ]);
    native_request(&request)?;
    Ok((identity, request))
}

const IDENTITY_FIELDS: [(&str, &str, bool); 4] =
    [("transactionHash", "transaction_hash", true), ("blockHash", "block_hash", true), ("blockNumber", "block_number", false), ("transactionIndex", "transaction_index", false)];

fn identity_field_matches(value: &Json, field: &str, key: &str, is_hash: bool, identity: &Json) -> ForkResult<bool> {
    let raw = required(value, field)?;
    Ok(if is_hash {
        Some(hash32(raw, field)?) == identity.get(key).and_then(Json::as_str)
    } else {
        Some(quantity_word(raw, field)?) == identity.get(key).and_then(Json::as_u64).map(U256::from)
    })
}

pub fn receipt(value: &Json, identity: &Json, request: &Json, prior_gas: u64, prior_logs: u64) -> ForkResult<Json> {
    let value = obj(value, "receipt")?;
    for (field, key, is_hash) in IDENTITY_FIELDS {
        if !identity_field_matches(value, field, key, is_hash, identity)? {
            return fail(format!("receipt {field} identity mismatch"));
        }
    }
    if Some(quantity_word(required(value, "type")?, "receipt type")?) != request.get("tx_type").and_then(Json::as_u64).map(U256::from) {
        return fail("receipt transaction type mismatch");
    }
    if Some(address(required(value, "from")?, "receipt from")?) != request.get("caller").and_then(Json::as_str) || Some(required(value, "to")?) != request.get("to") {
        return fail("receipt sender/destination identity mismatch");
    }
    let status = quantity(required(value, "status")?, "receipt status", U256::from(1u8))?.to::<u64>();
    let used = q64(required(value, "gasUsed")?, "receipt gasUsed")?;
    let cumulative = q64(required(value, "cumulativeGasUsed")?, "cumulativeGasUsed")?;
    let gas_limit = request.get("gas_limit").and_then(Json::as_u64).unwrap_or(0);
    if used > gas_limit || u128::from(cumulative) != u128::from(prior_gas) + u128::from(used) {
        return fail("receipt gas accounting mismatch");
    }
    let created = required(value, "contractAddress")?.clone();
    if created != Json::Null {
        address(&created, "contractAddress")?;
    }
    let is_call = request.get("to") != Some(&Json::Null);
    if (is_call || status == 0) && created != Json::Null {
        return fail("unexpected contractAddress in receipt");
    }
    if !is_call && status == 1 && created == Json::Null {
        return fail("successful creation receipt has no contractAddress");
    }
    let result_logs = logs(required(value, "logs")?)?;
    if status == 0 && result_logs.items().is_some_and(|items| !items.is_empty()) {
        return fail("reverted receipt contains logs");
    }
    for (offset, log) in value.get("logs").and_then(Json::items).unwrap_or(&[]).iter().enumerate() {
        for (field, key, is_hash) in IDENTITY_FIELDS {
            if !identity_field_matches(log, field, key, is_hash, identity)? {
                return fail("receipt log identity mismatch");
            }
        }
        if *required(log, "removed")? != Json::Bool(false) {
            return fail("receipt contains removed log");
        }
        let expected_index = u64::try_from(offset).ok().and_then(|offset| prior_logs.checked_add(offset)).ok_or_else(|| ForkError("receipt logIndex exceeds supported range".to_string()))?;
        if quantity_word(required(log, "logIndex")?, "logIndex")? != U256::from(expected_index) {
            return fail("receipt logIndex order mismatch");
        }
    }
    Ok(Json::obj([
        ("status", Json::from(status)),
        ("gas_used", Json::from(used)),
        ("cumulative_gas_used", Json::from(cumulative)),
        ("logs", result_logs),
        ("contract_address", created),
        ("identity", identity.clone()),
    ]))
}

pub fn replay_metadata(rpc: &mut dyn Rpc, tx_hash: &str) -> ForkResult<Json> {
    mainnet(rpc)?;
    let target_tx = rpc.call("eth_getTransactionByHash", Json::Arr(vec![Json::from(tx_hash)]))?;
    let target_tx = obj(&target_tx, "target transaction")?.clone();
    if hash32(required(&target_tx, "hash")?, "transaction hash")? != tx_hash {
        return fail("requested transaction hash mismatch");
    }
    let target_hash = hash32(required(&target_tx, "blockHash")?, "target blockHash")?.to_string();
    let block = rpc.call("eth_getBlockByHash", Json::Arr(vec![Json::from(target_hash.clone()), Json::Bool(true)]))?;
    let block = obj(&block, "target block")?.clone();
    if block_identity(&block)?.get("hash").and_then(Json::as_str) != Some(target_hash.as_str()) {
        return fail("requested block hash mismatch");
    }
    let context = block_context(&block)?;
    pinned_block(rpc, &block)?;
    let parent = parent_block(rpc, &block)?;
    let index = q64(required(&target_tx, "transactionIndex")?, "target transactionIndex")?;
    let transactions = sequence(required(&block, "transactions")?, "block transactions")?;
    if index >= transactions.len() as u64 {
        return fail("target index is outside block transactions");
    }
    let mut records: Vec<Json> = Vec::new();
    let mut cumulative: u64 = 0;
    let mut seen: Vec<String> = Vec::new();
    let mut blob_count = 0usize;
    let mut log_count: u64 = 0;
    let gas_limit = context.get("gas_limit").and_then(Json::as_u64).unwrap_or(0);
    for (offset, tx) in transactions[..=index as usize].iter().enumerate() {
        let (identity, request) = transaction(tx, &block, offset as u64)?;
        let tx_hash = identity.get("transaction_hash").and_then(Json::as_str).unwrap_or("").to_string();
        if seen.contains(&tx_hash) {
            return fail("duplicate transaction in ordered prefix");
        }
        seen.push(tx_hash.clone());
        if request.get("gas_limit").and_then(Json::as_u64).unwrap_or(0) > gas_limit.saturating_sub(cumulative) {
            return fail("transaction gas limit exceeds remaining block gas pool");
        }
        blob_count += request.get("blob_hashes").and_then(Json::items).map_or(0, <[Json]>::len);
        if blob_count > 6 {
            return fail("prefix exceeds Cancun block blob gas pool");
        }
        let raw = rpc.call("eth_getTransactionReceipt", Json::Arr(vec![Json::from(tx_hash)]))?;
        let expected = receipt(&raw, &identity, &request, cumulative, log_count)?;
        cumulative = expected.get("cumulative_gas_used").and_then(Json::as_u64).unwrap_or(0);
        let added_logs = u64::try_from(expected.get("logs").and_then(Json::items).map_or(0, <[Json]>::len)).map_err(|_| ForkError("receipt log count exceeds supported range".to_string()))?;
        log_count = log_count.checked_add(added_logs).ok_or_else(|| ForkError("receipt log count exceeds supported range".to_string()))?;
        records.push(Json::obj([("identity", identity), ("request", request), ("receipt", expected)]));
    }
    let last = records.last().cloned().expect("index is inside the block");
    if transaction(&target_tx, &block, index)? != (last.get("identity").cloned().unwrap_or(Json::Null), last.get("request").cloned().unwrap_or(Json::Null)) {
        return fail("target transaction differs from full block transaction");
    }
    let block_used = quantity_word(block.get("gasUsed").unwrap_or(&Json::Null), "block gasUsed")?;
    if U256::from(cumulative) > block_used {
        return fail("prefix cumulative gas exceeds block gasUsed");
    }
    if index == transactions.len() as u64 - 1 && U256::from(cumulative) != block_used {
        return fail("final receipt cumulative gas differs from block gasUsed");
    }
    pinned_block(rpc, &block)?;
    let target_record = records.pop().expect("one record at least");
    Ok(Json::obj([
        ("kind", Json::from("replay")),
        ("anchor", block_identity(&parent)?),
        ("parent_header", parent_header(&parent)?),
        ("target_header", target_header(&block)?),
        ("block", context),
        ("beacon_root", Json::from(hash32(block.get("parentBeaconBlockRoot").unwrap_or(&Json::Null), "parentBeaconBlockRoot")?)),
        ("prefix", Json::Arr(records)),
        ("target_record", target_record),
    ]))
}

pub fn fork_metadata(rpc: &mut dyn Rpc, block_number: u64) -> ForkResult<Json> {
    mainnet(rpc)?;
    let block = rpc.call("eth_getBlockByNumber", Json::Arr(vec![Json::from(format!("{block_number:#x}")), Json::Bool(false)]))?;
    let block = obj(&block, "fork block")?.clone();
    if block_identity(&block)?.get("number").and_then(Json::as_u64) != Some(block_number) {
        return fail("fork block number mismatch");
    }
    let context = block_context(&block)?;
    let parent = parent_block(rpc, &block)?;
    pinned_block(rpc, &block)?;
    let next_context = synthetic_context(
        &context,
        quantity_u64(block.get("gasUsed").unwrap_or(&Json::Null), "gasUsed")?,
        quantity_u64(block.get("blobGasUsed").unwrap_or(&Json::Null), "blobGasUsed")?,
    )?;
    Ok(Json::obj([
        ("kind", Json::from("fork")),
        ("anchor", block_identity(&block)?),
        ("parent_header", parent_header(&parent)?),
        ("target_header", target_header(&block)?),
        ("block", next_context),
        ("beacon_root", Json::Null),
        ("prefix", Json::Arr(vec![])),
        ("target_record", Json::Null),
    ]))
}

pub fn synthetic_context(context: &Json, used: u64, blob_used: u64) -> ForkResult<Json> {
    let field = |key: &str| context.get(key).and_then(Json::as_u64).unwrap_or(0);
    let timestamp = field("timestamp").checked_add(12).ok_or_else(|| ForkError("synthetic timestamp exceeds supported range".to_string()))?;
    let number = field("number").checked_add(1).ok_or_else(|| ForkError("synthetic block number exceeds supported range".to_string()))?;
    cancun(timestamp)?;
    let gas_target = field("gas_limit") / 2;
    if gas_target == 0 {
        return fail("block gas target is zero");
    }
    let base_fee = U256::from_str_radix(context.get("base_fee").and_then(Json::as_str).unwrap_or("0x0").trim_start_matches("0x"), 16).unwrap_or(U256::ZERO);
    let difference = U256::from(used.abs_diff(gas_target));
    let delta = base_fee.checked_mul(difference).ok_or_else(|| ForkError("synthetic base fee exceeds supported range".to_string()))? / U256::from(gas_target) / U256::from(8u8);
    let next_fee = if used > gas_target { base_fee.checked_add(delta.max(U256::from(1u8))) } else { base_fee.checked_sub(delta) }
        .ok_or_else(|| ForkError("synthetic base fee exceeds supported range".to_string()))?;
    let excess = (u128::from(field("excess_blob_gas")) + u128::from(blob_used)).saturating_sub(393_216);
    let excess = u64::try_from(excess).map_err(|_| ForkError("synthetic excess blob gas exceeds supported range".to_string()))?;
    let mut next = context.clone();
    next.set("number", Json::from(number));
    next.set("timestamp", Json::from(timestamp));
    next.set("base_fee", Json::from(hex(next_fee)));
    next.set("excess_blob_gas", Json::from(excess));
    Ok(next)
}

pub fn parent_header(block: &Json) -> ForkResult<Json> {
    Ok(Json::obj([
        ("number", block_identity(block)?.get("number").cloned().unwrap_or(Json::Null)),
        ("hash", Json::from(hash32(required(block, "hash")?, "header hash")?)),
        ("parent_hash", Json::from(hash32(required(block, "parentHash")?, "header parentHash")?)),
        ("timestamp", Json::from(q64(required(block, "timestamp")?, "header timestamp")?)),
    ]))
}

pub fn target_header(block: &Json) -> ForkResult<Json> {
    let mut header = parent_header(block)?;
    header.set("context", block_context(block)?);
    header.set("gas_used", Json::from(q64(block.get("gasUsed").unwrap_or(&Json::Null), "header gasUsed")?));
    header.set("blob_gas_used", Json::from(q64(block.get("blobGasUsed").unwrap_or(&Json::Null), "header blobGasUsed")?));
    header.set("beacon_root", Json::from(hash32(block.get("parentBeaconBlockRoot").unwrap_or(&Json::Null), "header parentBeaconBlockRoot")?));
    header.set("transaction_count", Json::from(sequence(required(block, "transactions")?, "transactions")?.len()));
    Ok(header)
}

/// `integer(value, name)` for a header field the caller already parsed.
pub fn header_integer(value: &Json, name: &str) -> ForkResult<u64> {
    integer_u64(value, name)
}

impl From<ForkError> for String {
    fn from(error: ForkError) -> Self {
        error.0
    }
}
