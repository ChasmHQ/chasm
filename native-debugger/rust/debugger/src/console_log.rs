//! Decoding `console.log` payloads.
//!
//! Ported from `src/chasm_debugger/cheatcodes/console.py`. forge-std's console.sol
//! declares one overload per combination of four types, up to four arguments, plus a
//! few single-argument extras; the table is generated, not listed, because a missing
//! entry silently swallows the user's log line. Decoding follows eth_abi's strict mode:
//! zero padding, in-bounds offsets and valid UTF-8, or the payload is not a log line.

use std::collections::HashMap;
use std::sync::OnceLock;

use revm::primitives::{U256, keccak256};

const COMBO_TYPES: [&str; 4] = ["uint256", "string", "bool", "address"];
const EXTRA_SIGNATURES: [&str; 12] = [
    "log()",
    "log(int256)",
    "log(bytes)",
    "log(bytes32)",
    "logs(bytes)",
    "logInt(int256)",
    "logUint(uint256)",
    "logString(string)",
    "logBool(bool)",
    "logAddress(address)",
    "logBytes(bytes)",
    "logBytes32(bytes32)",
];

pub fn selector(signature: &str) -> [u8; 4] {
    let hash = keccak256(signature.as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

fn arg_types(signature: &str) -> Vec<String> {
    let inner = &signature[signature.find('(').map_or(0, |index| index + 1)..signature.rfind(')').unwrap_or(signature.len())];
    inner.split(',').map(str::trim).filter(|kind| !kind.is_empty()).map(str::to_string).collect()
}

fn table() -> &'static HashMap<[u8; 4], Vec<String>> {
    static TABLE: OnceLock<HashMap<[u8; 4], Vec<String>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = HashMap::new();
        let mut current: Vec<Vec<&str>> = COMBO_TYPES.iter().map(|kind| vec![*kind]).collect();
        for _ in 0..4 {
            for combo in &current {
                let signature = format!("log({})", combo.join(","));
                table.insert(selector(&signature), combo.iter().map(|kind| kind.to_string()).collect());
            }
            current = current.iter().flat_map(|combo| COMBO_TYPES.iter().map(move |kind| [combo.as_slice(), &[*kind]].concat())).collect();
        }
        for signature in EXTRA_SIGNATURES {
            table.insert(selector(signature), arg_types(signature));
        }
        table
    })
}

/// The number of selectors in the table (340 combinations plus the extras).
pub fn table_len() -> usize {
    table().len()
}

fn word(data: &[u8], offset: usize) -> Option<&[u8]> {
    data.get(offset..offset.checked_add(32)?)
}

fn small(word: &[u8]) -> Option<usize> {
    if word[..24].iter().any(|byte| *byte != 0) {
        return None;
    }
    usize::try_from(u64::from_be_bytes(word[24..].try_into().ok()?)).ok()
}

fn dynamic(data: &[u8], head: &[u8]) -> Option<Vec<u8>> {
    let start = small(head)?;
    let length = small(word(data, start)?)?;
    let body = start.checked_add(32)?;
    let padded = length.checked_add(31)? / 32 * 32;
    let bytes = data.get(body..body.checked_add(padded)?)?;
    if bytes[length..].iter().any(|byte| *byte != 0) {
        return None;
    }
    Some(bytes[..length].to_vec())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::from("0x");
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn decode_value(kind: &str, data: &[u8], head: &[u8]) -> Option<String> {
    match kind {
        "uint256" => Some(U256::from_be_slice(head).to_string()),
        "int256" => {
            let value = U256::from_be_slice(head);
            if head[0] & 0x80 != 0 {
                Some(format!("-{}", (!value).wrapping_add(U256::from(1u8))))
            } else {
                Some(value.to_string())
            }
        }
        "bool" => {
            if head[..31].iter().any(|byte| *byte != 0) {
                return None;
            }
            match head[31] {
                0 => Some("false".into()),
                1 => Some("true".into()),
                _ => None,
            }
        }
        "address" => {
            if head[..12].iter().any(|byte| *byte != 0) {
                return None;
            }
            // eth_abi as pinned here returns the address in lowercase.
            Some(hex(&head[12..]))
        }
        "bytes32" => Some(hex(head)),
        "bytes" => dynamic(data, head).map(|bytes| hex(&bytes)),
        "string" => String::from_utf8(dynamic(data, head)?).ok(),
        _ => None,
    }
}

/// Decode a console.log payload to a printable line, or `None` if unrecognised.
pub fn decode_console_log(calldata: &[u8]) -> Option<String> {
    if calldata.len() < 4 {
        return None;
    }
    let types = table().get(&<[u8; 4]>::try_from(&calldata[..4]).ok()?)?;
    let data = &calldata[4..];
    let mut values = Vec::with_capacity(types.len());
    for (index, kind) in types.iter().enumerate() {
        let head = word(data, index * 32)?;
        values.push(decode_value(kind, data, head)?);
    }
    Some(values.join(" "))
}
