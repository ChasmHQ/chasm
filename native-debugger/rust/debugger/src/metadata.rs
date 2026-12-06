//! Validate solc CBOR tails before excluding them from source matching.
//!
//! Ported from `src/chasm_debugger/compile/metadata.py`: the tail is only stripped when
//! it parses as a complete CBOR map of the keys solc emits, so arbitrary trailing bytes
//! are never silently ignored.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
enum Cbor {
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Map(BTreeMap<String, Cbor>),
    Bool(bool),
}

fn item(data: &[u8], mut offset: usize, depth: usize) -> Result<(Cbor, usize), ()> {
    if depth > 8 || offset >= data.len() {
        return Err(());
    }
    let initial = data[offset];
    offset += 1;
    let (major, mut size) = (initial >> 5, usize::from(initial & 31));
    if size >= 24 {
        let width = match size {
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            _ => return Err(()),
        };
        if offset + width > data.len() {
            return Err(());
        }
        let mut value = 0usize;
        for byte in &data[offset..offset + width] {
            value = (value << 8) | usize::from(*byte);
        }
        size = value;
        offset += width;
    }
    match major {
        0 => Ok((Cbor::Int(size as i128), offset)),
        1 => Ok((Cbor::Int(-1 - size as i128), offset)),
        2 | 3 => {
            let end = offset.checked_add(size).ok_or(())?;
            if end > data.len() {
                return Err(());
            }
            let slice = &data[offset..end];
            if major == 2 {
                Ok((Cbor::Bytes(slice.to_vec()), end))
            } else {
                let text = std::str::from_utf8(slice).map_err(|_| ())?;
                Ok((Cbor::Text(text.to_string()), end))
            }
        }
        5 => {
            if size > data.len() / 2 {
                return Err(());
            }
            let mut entries = BTreeMap::new();
            for _ in 0..size {
                let (key, next) = item(data, offset, depth + 1)?;
                let (value, next) = item(data, next, depth + 1)?;
                offset = next;
                let Cbor::Text(key) = key else { return Err(()) };
                if entries.contains_key(&key) {
                    return Err(());
                }
                entries.insert(key, value);
            }
            Ok((Cbor::Map(entries), offset))
        }
        7 if initial == 0xf4 || initial == 0xf5 => Ok((Cbor::Bool(initial == 0xf5), offset)),
        _ => Err(()),
    }
}

/// The code without a validated solc metadata tail. Unrecognized tails are kept whole.
pub fn strip_metadata(code: &[u8]) -> Vec<u8> {
    if code.len() < 3 {
        return code.to_vec();
    }
    let size = usize::from(u16::from_be_bytes([code[code.len() - 2], code[code.len() - 1]]));
    if size == 0 || size > code.len() - 2 {
        return code.to_vec();
    }
    let tail = &code[code.len() - size - 2..code.len() - 2];
    let Ok((value, end)) = item(tail, 0, 0) else {
        return code.to_vec();
    };
    let Cbor::Map(entries) = value else { return code.to_vec() };
    if end != tail.len() || entries.is_empty() {
        return code.to_vec();
    }
    // Only the keys solc writes, and at least one that identifies the build.
    let allowed = ["solc", "ipfs", "bzzr0", "bzzr1", "experimental"];
    if !entries.keys().all(|key| allowed.contains(&key.as_str())) {
        return code.to_vec();
    }
    if !entries.keys().any(|key| ["solc", "ipfs", "bzzr0", "bzzr1"].contains(&key.as_str())) {
        return code.to_vec();
    }
    for (key, entry) in &entries {
        let valid = match key.as_str() {
            "solc" => matches!(entry, Cbor::Bytes(bytes) if bytes.len() == 3) || matches!(entry, Cbor::Text(_)),
            "experimental" => matches!(entry, Cbor::Bool(_)),
            "ipfs" => matches!(entry, Cbor::Bytes(bytes) if bytes.len() == 34),
            "bzzr0" | "bzzr1" => matches!(entry, Cbor::Bytes(bytes) if bytes.len() == 32),
            _ => false,
        };
        if !valid {
            return code.to_vec();
        }
    }
    code[..code.len() - size - 2].to_vec()
}
