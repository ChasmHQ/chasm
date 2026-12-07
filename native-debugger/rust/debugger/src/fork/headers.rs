//! Retained header/environment consistency for offline replay: `fork/headers.py`.

use super::metadata::{block_context, synthetic_context};
use super::validation::{ForkResult, fail, hash32, integer_u64, obj};
use crate::web::json::Json;

const CONTEXT_FIELDS: [&str; 7] = ["number", "timestamp", "beneficiary", "gas_limit", "base_fee", "prevrandao", "excess_blob_gas"];

pub fn validate_headers(metadata: &Json) -> ForkResult<Json> {
    let anchor = metadata.get("anchor").cloned().unwrap_or(Json::Null);
    let parent = obj(metadata.get("parent_header").unwrap_or(&Json::Null), "parent header")?.clone();
    let target = obj(metadata.get("target_header").unwrap_or(&Json::Null), "target header")?.clone();
    let common = ["number", "hash", "parent_hash", "timestamp"];
    let target_fields = ["number", "hash", "parent_hash", "timestamp", "context", "gas_used", "blob_gas_used", "beacon_root", "transaction_count"];
    if !parent.has_exactly(&common) || !target.has_exactly(&target_fields) {
        return fail("invalid retained header fields");
    }
    let field = |header: &Json, key: &str| header.get(key).cloned().unwrap_or(Json::Null);
    for header in [&parent, &target] {
        integer_u64(&field(header, "number"), "header number")?;
        integer_u64(&field(header, "timestamp"), "header timestamp")?;
        hash32(&field(header, "hash"), "header hash")?;
        hash32(&field(header, "parent_hash"), "header parent hash")?;
    }
    let number = |header: &Json, key: &str| header.get(key).and_then(Json::as_u64).unwrap_or(0);
    if target.get("parent_hash") != parent.get("hash") || number(&parent, "number").checked_add(1) != Some(number(&target, "number")) || number(&target, "timestamp") <= number(&parent, "timestamp") {
        return fail("retained target/parent header ancestry mismatch");
    }
    let root = hash32(&field(&target, "beacon_root"), "retained beacon root")?.to_string();
    let context = obj(&field(&target, "context"), "retained block context")?.clone();
    if !context.has_exactly(&CONTEXT_FIELDS) {
        return fail("invalid retained context fields");
    }
    let context_number = integer_u64(&field(&context, "number"), "context number")?;
    let timestamp = integer_u64(&field(&context, "timestamp"), "context timestamp")?;
    if context_number != number(&target, "number") || timestamp != number(&target, "timestamp") {
        return fail("retained target header/context identity mismatch");
    }
    let used = integer_u64(&field(&target, "gas_used"), "header gas_used")?;
    let blob_used = integer_u64(&field(&target, "blob_gas_used"), "header blob_gas_used")?;
    integer_u64(&field(&target, "transaction_count"), "header transaction_count")?;
    let gas_limit = integer_u64(&field(&context, "gas_limit"), "context gas_limit")?;
    let excess = integer_u64(&field(&context, "excess_blob_gas"), "context excess_blob_gas")?;
    let rebuilt = Json::obj([
        ("number", Json::from(format!("{context_number:#x}"))),
        ("hash", field(&target, "hash")),
        ("timestamp", Json::from(format!("{timestamp:#x}"))),
        ("miner", field(&context, "beneficiary")),
        ("gasLimit", Json::from(format!("{gas_limit:#x}"))),
        ("baseFeePerGas", field(&context, "base_fee")),
        ("mixHash", field(&context, "prevrandao")),
        ("excessBlobGas", Json::from(format!("{excess:#x}"))),
        ("gasUsed", Json::from(format!("{used:#x}"))),
        ("blobGasUsed", Json::from(format!("{blob_used:#x}"))),
        ("parentBeaconBlockRoot", Json::from(root.clone())),
    ]);
    let validated_context = block_context(&rebuilt)?;
    // Python compares dicts, which ignores key order.
    if context.sorted() != validated_context.sorted() {
        return fail("retained target context differs from normalized header");
    }
    let replay = metadata.get("kind").and_then(Json::as_str) == Some("replay");
    let selected = if replay { &parent } else { &target };
    if anchor.get("hash") != selected.get("hash") || anchor.get("number") != selected.get("number") {
        return fail("anchor differs from retained header");
    }
    let expected = if replay { context.clone() } else { synthetic_context(&context, used, blob_used)? };
    if metadata.get("block").map(Json::sorted) != Some(expected.sorted()) {
        return fail("execution block context differs from retained target header");
    }
    if replay && metadata.get("beacon_root").and_then(Json::as_str) != Some(root.as_str()) {
        return fail("beacon transition root differs from retained target header");
    }
    Ok(target)
}
