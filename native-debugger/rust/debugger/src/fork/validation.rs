//! Canonical field validation and the supported mainnet interval: `fork/validation.py`.
//!
//! Values are [`Json`], so a validated record keeps its key order and re-serialises the
//! way Python's dict does. Every refusal is a [`ForkError`] with Python's text.

use revm::primitives::U256;

use crate::web::json::Json;

pub const CANCUN_TIMESTAMP: u64 = 1_710_338_135;
pub const PRAGUE_TIMESTAMP: u64 = 1_746_612_311;
pub const MAINNET_GENESIS: &str = "0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3";

/// Python's `ForkError(ValueError)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkError(pub String);

impl std::fmt::Display for ForkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

pub type ForkResult<T> = Result<T, ForkError>;

pub fn fail<T>(message: impl Into<String>) -> ForkResult<T> {
    Err(ForkError(message.into()))
}

pub fn obj<'a>(value: &'a Json, name: &str) -> ForkResult<&'a Json> {
    match value {
        Json::Obj(_) => Ok(value),
        _ => fail(format!("{name} must be an object")),
    }
}

pub fn required<'a>(value: &'a Json, name: &str) -> ForkResult<&'a Json> {
    value.get(name).ok_or_else(|| ForkError(format!("missing required field {name}")))
}

/// `type(value) is int and 0 <= value <= maximum`. A JSON bool is not an int here.
pub fn integer(value: &Json, name: &str, maximum: u64) -> ForkResult<u64> {
    match value {
        Json::Int(digits) if !digits.starts_with('-') => match digits.parse::<u64>() {
            Ok(number) if number <= maximum => Ok(number),
            _ => fail(format!("invalid {name}: expected unsigned integer")),
        },
        _ => fail(format!("invalid {name}: expected unsigned integer")),
    }
}

pub fn integer_u64(value: &Json, name: &str) -> ForkResult<u64> {
    integer(value, name, u64::MAX)
}

/// `0x(?:0|[1-9a-f][0-9a-f]*)`, then the bound.
pub fn quantity(value: &Json, name: &str, maximum: U256) -> ForkResult<U256> {
    let Some(text) = value.as_str() else { return fail(format!("invalid canonical quantity {name}")) };
    let shaped = text.strip_prefix("0x").is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) && (digits == "0" || !digits.starts_with('0'))
    });
    if !shaped {
        return fail(format!("invalid canonical quantity {name}"));
    }
    let result = U256::from_str_radix(&text[2..], 16).map_err(|_| ForkError(format!("{name} exceeds supported range")))?;
    if result > maximum {
        return fail(format!("{name} exceeds supported range"));
    }
    Ok(result)
}

pub fn quantity_u64(value: &Json, name: &str) -> ForkResult<u64> {
    quantity(value, name, U256::from(u64::MAX)).map(|value| value.to::<u64>())
}

pub fn quantity_word(value: &Json, name: &str) -> ForkResult<U256> {
    quantity(value, name, U256::MAX)
}

/// `0x(?:[0-9a-f]{2})*` with an optional byte size.
pub fn data<'a>(value: &'a Json, name: &str, size: Option<usize>) -> ForkResult<&'a str> {
    let Some(text) = value.as_str() else { return fail(format!("invalid canonical hex data {name}")) };
    let shaped = text.strip_prefix("0x").is_some_and(|digits| digits.len() % 2 == 0 && digits.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    if !shaped {
        return fail(format!("invalid canonical hex data {name}"));
    }
    if let Some(size) = size {
        if text.len() != 2 + size * 2 {
            return fail(format!("invalid {name}: expected {size} bytes"));
        }
    }
    Ok(text)
}

pub fn address<'a>(value: &'a Json, name: &str) -> ForkResult<&'a str> {
    data(value, name, Some(20))
}

pub fn hash32<'a>(value: &'a Json, name: &str) -> ForkResult<&'a str> {
    data(value, name, Some(32))
}

pub fn sequence<'a>(value: &'a Json, name: &str) -> ForkResult<&'a [Json]> {
    value.items().ok_or_else(|| ForkError(format!("{name} must be an array")))
}

pub fn cancun(timestamp: u64) -> ForkResult<()> {
    if !(CANCUN_TIMESTAMP..PRAGUE_TIMESTAMP).contains(&timestamp) {
        return fail("only Ethereum mainnet Cancun timestamps before Prague are supported");
    }
    Ok(())
}

pub fn reject_newer(value: &Json) -> ForkResult<()> {
    for key in ["authorizationList", "authorization_list", "requestsHash", "executionRequests"] {
        if value.get(key).is_some() {
            return fail(format!("unsupported post-Cancun field {key}"));
        }
    }
    Ok(())
}

pub fn access_list(value: &Json) -> ForkResult<Json> {
    let mut result = Vec::new();
    for item in sequence(value, "accessList")? {
        let entry = obj(item, "accessList entry")?;
        let entry_address = address(required(entry, "address")?, "address")?.to_string();
        let keys = sequence(required(entry, "storageKeys")?, "storageKeys")?
            .iter()
            .map(|key| hash32(key, "storage key").map(|key| Json::from(key)))
            .collect::<ForkResult<Vec<_>>>()?;
        result.push(Json::obj([("address", Json::from(entry_address)), ("storage_keys", Json::Arr(keys))]));
    }
    Ok(Json::Arr(result))
}

const REQUEST_FIELDS: [&str; 14] = [
    "caller", "to", "data", "value", "gas_limit", "nonce", "chain_id", "tx_type", "gas_price", "max_priority_fee_per_gas", "access_list", "blob_hashes", "max_fee_per_blob_gas", "commit",
];

pub fn native_request(value: &Json) -> ForkResult<&Json> {
    let tx = obj(value, "transaction request")?;
    if !tx.has_exactly(&REQUEST_FIELDS) {
        return fail("transaction request has missing or unsupported fields");
    }
    let field = |key: &str| tx.get(key).expect("checked above");
    address(field("caller"), "caller")?;
    if *field("to") != Json::Null {
        address(field("to"), "to")?;
    }
    data(field("data"), "data", None)?;
    quantity_word(field("value"), "value")?;
    integer_u64(field("gas_limit"), "gas_limit")?;
    integer_u64(field("nonce"), "nonce")?;
    if integer_u64(field("chain_id"), "chain_id")? != 1 {
        return fail("only chain_id 1 is supported");
    }
    let kind = integer(field("tx_type"), "tx_type", 3)?;
    let price = quantity_word(field("gas_price"), "gas_price")?;
    let priority = field("max_priority_fee_per_gas");
    if kind >= 2 {
        if quantity_word(priority, "max_priority_fee_per_gas")? > price {
            return fail("priority fee exceeds max fee");
        }
    } else if *priority != Json::Null {
        return fail("legacy/access-list transaction cannot have a priority fee");
    }
    let entries = sequence(field("access_list"), "access_list")?;
    for entry in entries {
        let entry = obj(entry, "access_list entry")?;
        if !entry.has_exactly(&["address", "storage_keys"]) {
            return fail("invalid access_list entry fields");
        }
        address(entry.get("address").expect("checked"), "address")?;
        for key in sequence(entry.get("storage_keys").expect("checked"), "storage_keys")? {
            hash32(key, "storage key")?;
        }
    }
    if kind == 0 && !entries.is_empty() {
        return fail("legacy transaction cannot have an access list");
    }
    let blobs = sequence(field("blob_hashes"), "blob_hashes")?;
    for blob in blobs {
        if &hash32(blob, "blob hash")?[2..4] != "01" {
            return fail("unsupported blob version");
        }
    }
    if kind == 3 {
        if *field("to") == Json::Null || !(1..=6).contains(&blobs.len()) {
            return fail("blob transaction needs a destination and 1..6 blob hashes");
        }
        quantity_word(field("max_fee_per_blob_gas"), "max_fee_per_blob_gas")?;
    } else if !blobs.is_empty() || *field("max_fee_per_blob_gas") != Json::Null {
        return fail("non-blob transaction contains blob fields");
    }
    if *field("commit") != Json::Bool(true) {
        return fail("replay transactions must commit nonce, gas and state");
    }
    Ok(tx)
}

pub fn logs(value: &Json) -> ForkResult<Json> {
    let mut result = Vec::new();
    for item in sequence(value, "logs")? {
        let item = obj(item, "log")?;
        let topics = sequence(required(item, "topics")?, "topics")?
            .iter()
            .map(|topic| hash32(topic, "log topic").map(Json::from))
            .collect::<ForkResult<Vec<_>>>()?;
        if topics.len() > 4 {
            return fail("log has more than four topics");
        }
        let log_address = address(required(item, "address")?, "address")?.to_string();
        let log_data = data(required(item, "data")?, "log data", None)?.to_string();
        result.push(Json::obj([("address", Json::from(log_address)), ("topics", Json::Arr(topics)), ("data", Json::from(log_data))]));
    }
    Ok(Json::Arr(result))
}

/// Python's `hex(int)`.
pub fn hex(value: U256) -> String {
    format!("{value:#x}")
}
