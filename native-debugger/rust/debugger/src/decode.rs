//! Revert data decoding, ported from `decode_revert` in
//! `src/chasm_debugger/decode.py`.
//!
//! Custom errors are matched against the artifact ABI by selector; anything else falls
//! back to the first 64 bytes of raw output, as the Python frontend prints it.

use revm::primitives::{U256, keccak256};
use serde_json::Value;

fn panic_reason(code: U256) -> &'static str {
    match u64::try_from(code) {
        Ok(0x00) => "generic compiler panic",
        Ok(0x01) => "assert(false)",
        Ok(0x11) => "arithmetic overflow or underflow",
        Ok(0x12) => "division or modulo by zero",
        Ok(0x21) => "invalid enum conversion",
        Ok(0x22) => "invalid storage byte array encoding",
        Ok(0x31) => "pop() on an empty array",
        Ok(0x32) => "array index out of bounds",
        Ok(0x41) => "out of memory",
        Ok(0x51) => "call to an uninitialised internal function",
        _ => "unknown panic",
    }
}

fn word(data: &[u8], index: usize) -> Option<U256> {
    let start = index.checked_mul(32)?;
    data.get(start..start + 32).map(U256::from_be_slice)
}

/// ABI-decode a single `string` from a payload (head word is the offset).
fn decode_string(payload: &[u8]) -> Option<String> {
    let offset = usize::try_from(word(payload, 0)?).ok()?;
    let length = usize::try_from(U256::from_be_slice(payload.get(offset..offset.checked_add(32)?)?)).ok()?;
    let start = offset.checked_add(32)?;
    let bytes = payload.get(start..start.checked_add(length)?)?;
    String::from_utf8(bytes.to_vec()).ok()
}

/// Python's `f"{code:02x}"`: lower-case hex, at least two digits.
fn hex2(code: U256) -> String {
    let text = format!("{code:x}");
    if text.len() < 2 { format!("0{text}") } else { text }
}

fn error_selector(entry: &Value) -> Option<[u8; 4]> {
    let name = entry.get("name")?.as_str()?;
    let inputs = entry.get("inputs").and_then(Value::as_array).cloned().unwrap_or_default();
    let types: Vec<String> = inputs.iter().map(canonical_type).collect::<Option<Vec<_>>>()?;
    let signature = format!("{name}({})", types.join(","));
    let hash = keccak256(signature.as_bytes());
    let mut selector = [0u8; 4];
    selector.copy_from_slice(&hash.0[..4]);
    Some(selector)
}

pub fn canonical_type(input: &Value) -> Option<String> {
    let kind = input.get("type")?.as_str()?;
    if let Some(suffix) = kind.strip_prefix("tuple") {
        let components = input.get("components")?.as_array()?;
        let inner: Vec<String> = components.iter().map(canonical_type).collect::<Option<Vec<_>>>()?;
        return Some(format!("({}){suffix}", inner.join(",")));
    }
    Some(kind.to_string())
}

/// Decode static-word arguments of a custom error the way Python's `str()` prints them.
/// Dynamic or unsupported argument types return `None`, which falls through to the next
/// ABI entry exactly as a Python decode failure does.
fn decode_static_args(entry: &Value, payload: &[u8]) -> Option<String> {
    let inputs = entry.get("inputs").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut values = Vec::new();
    for (index, input) in inputs.iter().enumerate() {
        let kind = input.get("type")?.as_str()?;
        let value = word(payload, index)?;
        let rendered = if kind == "bool" {
            match u8::try_from(value) {
                Ok(0) => "False".to_string(),
                Ok(1) => "True".to_string(),
                _ => return None,
            }
        } else if kind == "address" {
            let bytes = value.to_be_bytes::<32>();
            if bytes[..12].iter().any(|byte| *byte != 0) {
                return None;
            }
            checksum_address(&bytes[12..])
        } else if let Some(width) = kind.strip_prefix("uint") {
            let bits: usize = if width.is_empty() { 256 } else { width.parse().ok()? };
            if bits < 256 && value >> bits != U256::ZERO {
                return None;
            }
            value.to_string()
        } else if let Some(width) = kind.strip_prefix("int") {
            let bits: usize = if width.is_empty() { 256 } else { width.parse().ok()? };
            signed_to_string(value, bits)?
        } else if let Some(width) = kind.strip_prefix("bytes") {
            let size: usize = width.parse().ok()?;
            if !(1..=32).contains(&size) {
                return None;
            }
            let bytes = value.to_be_bytes::<32>();
            if bytes[size..].iter().any(|byte| *byte != 0) {
                return None;
            }
            python_bytes_repr(&bytes[..size])
        } else {
            return None;
        };
        values.push(rendered);
    }
    Some(values.join(", "))
}

fn signed_to_string(value: U256, bits: usize) -> Option<String> {
    let negative = value.bit(255);
    if !negative {
        if bits < 256 && value >> (bits - 1) != U256::ZERO {
            return None;
        }
        return Some(value.to_string());
    }
    let magnitude = (!value).wrapping_add(U256::from(1u8));
    if bits < 256 && magnitude > (U256::from(1u8) << (bits - 1)) {
        return None;
    }
    Some(format!("-{magnitude}"))
}

fn checksum_address(bytes: &[u8]) -> String {
    let lower = crate::artifact::hex_lower(bytes);
    let hash = keccak256(lower.as_bytes());
    let mut out = String::from("0x");
    for (index, character) in lower.chars().enumerate() {
        let nibble = (hash.0[index / 2] >> (if index % 2 == 0 { 4 } else { 0 })) & 0x0f;
        if character.is_ascii_alphabetic() && nibble >= 8 {
            out.push(character.to_ascii_uppercase());
        } else {
            out.push(character);
        }
    }
    out
}

/// Turn revert output into something a human can act on.
pub fn decode_revert(output: &[u8], abi: Option<&[Value]>) -> String {
    if output.is_empty() {
        return "reverted without a reason".to_string();
    }
    let selector = &output[..output.len().min(4)];
    let payload = output.get(4..).unwrap_or(&[]);
    if selector == [0x08, 0xc3, 0x79, 0xa0] {
        return match decode_string(payload) {
            Some(reason) => format!("reverted: \"{reason}\""),
            None => "reverted: <undecodable Error(string)>".to_string(),
        };
    }
    if selector == [0x4e, 0x48, 0x7b, 0x71] {
        return match word(payload, 0) {
            Some(code) => format!("panic 0x{}: {}", hex2(code), panic_reason(code)),
            None => "reverted: <undecodable Panic>".to_string(),
        };
    }
    if let Some(abi) = abi.filter(|abi| !abi.is_empty()) {
        for entry in abi {
            if entry.get("type").and_then(Value::as_str) != Some("error") {
                continue;
            }
            let Some(entry_selector) = error_selector(entry) else { continue };
            if entry_selector.as_slice() != selector {
                continue;
            }
            if let Some(args) = decode_static_args(entry, payload) {
                let name = entry.get("name").and_then(Value::as_str).unwrap_or_default();
                return format!("reverted: {name}({args})");
            }
        }
    }
    format!("reverted: 0x{}", crate::artifact::hex_lower(&output[..output.len().min(64)]))
}

// ======================================================================
// StorageDecoder (decode.py), the ABI calldata helper, and slot arithmetic
// ======================================================================

/// Cap on how much of a dynamic container we walk before summarising.
pub const MAX_ELEMENTS: usize = 64;

/// A decoded Solidity value plus how it should be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedValue {
    pub type_label: String,
    /// Python's `value`: the atom a struct/array recursion carries.
    pub value: DecodeAtom,
    pub display: String,
    pub slot: Option<U256>,
    pub offset: i64,
    pub children: Vec<DecodedValue>,
    pub truncated: bool,
}

/// The subset of Python values a decoded storage variable can hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeAtom {
    Null,
    Bool(bool),
    Word(U256),
    Bytes(Vec<u8>),
    Text(String),
    List(Vec<DecodeAtom>),
}

impl DecodedValue {
    fn new(type_label: impl Into<String>, value: DecodeAtom, display: impl Into<String>) -> Self {
        Self { type_label: type_label.into(), value, display: display.into(), slot: None, offset: 0, children: Vec::new(), truncated: false }
    }
}

/// One state variable from solc's `storageLayout`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateVariable {
    pub name: String,
    pub type_id: String,
    pub type_label: String,
    pub slot: U256,
    pub offset: i64,
    pub contract: String,
}

fn slot_bytes(reader: &mut dyn FnMut(U256) -> Result<U256, String>, slot: U256) -> Result<[u8; 32], String> {
    Ok(reader(slot)?.to_be_bytes())
}

fn keccak_slot(slot: U256) -> U256 {
    U256::from_be_bytes(keccak256(slot.to_be_bytes::<32>()).0)
}

/// Reads a contract's state variables out of storage using solc's layout output.
#[derive(Clone, Debug, Default)]
pub struct StorageDecoder {
    types: serde_json::Map<String, Value>,
    entries: Vec<Value>,
    variables: Vec<StateVariable>,
}

impl StorageDecoder {
    pub fn new(storage_layout: Option<&Value>) -> Self {
        let layout = storage_layout.unwrap_or(&Value::Null);
        let types = layout.get("types").and_then(Value::as_object).cloned().unwrap_or_default();
        let entries = layout.get("storage").and_then(Value::as_array).cloned().unwrap_or_default();
        let variables = entries
            .iter()
            .map(|entry| {
                let type_id = entry.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                let type_label = types
                    .get(&type_id)
                    .and_then(|info| info.get("label"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| type_id.clone());
                StateVariable {
                    name: entry.get("label").and_then(Value::as_str).unwrap_or("").to_string(),
                    type_id,
                    type_label,
                    slot: json_u256(entry.get("slot")),
                    offset: json_i64(entry.get("offset")),
                    contract: entry.get("contract").and_then(Value::as_str).unwrap_or("").to_string(),
                }
            })
            .collect();
        Self { types, entries, variables }
    }

    /// Python's `__bool__`: true when the layout declares any variable.
    pub fn is_empty(&self) -> bool {
        self.variables.is_empty()
    }

    pub fn entries(&self) -> &[Value] {
        &self.entries
    }

    pub fn get(&self, name: &str) -> Option<&StateVariable> {
        self.variables.iter().find(|variable| variable.name == name)
    }

    /// The solc `encoding` for a type id: `mapping`, `dynamic_array`, `bytes` or `inplace`.
    pub fn type_encoding(&self, type_id: &str) -> Option<String> {
        self.types.get(type_id).and_then(|info| info.get("encoding")).and_then(Value::as_str).map(str::to_string)
    }

    pub fn variables(&self) -> &[StateVariable] {
        &self.variables
    }

    /// Python's `read_variable`.
    pub fn read_variable(&self, reader: &mut dyn FnMut(U256) -> Result<U256, String>, variable: &StateVariable) -> Result<DecodedValue, String> {
        let mut value = self.read(reader, &variable.type_id, variable.slot, variable.offset, 0)?;
        value.slot = Some(variable.slot);
        value.offset = variable.offset;
        Ok(value)
    }

    /// Python's `read_all`: a failing variable becomes `<error: ...>`, not a failed table.
    pub fn read_all(&self, mut reader: impl FnMut(U256) -> Result<U256, String>) -> Vec<(StateVariable, DecodedValue)> {
        let mut out = Vec::with_capacity(self.variables.len());
        for variable in &self.variables {
            match self.read_variable(&mut reader, variable) {
                Ok(value) => out.push((variable.clone(), value)),
                Err(error) => out.push((
                    variable.clone(),
                    DecodedValue::new(variable.type_label.clone(), DecodeAtom::Null, format!("<error: {error}>")),
                )),
            }
        }
        out
    }

    fn type_info(&self, type_id: &str) -> Option<&Value> {
        self.types.get(type_id)
    }

    fn read(&self, reader: &mut dyn FnMut(U256) -> Result<U256, String>, type_id: &str, slot: U256, offset: i64, depth: usize) -> Result<DecodedValue, String> {
        let Some(info) = self.type_info(type_id) else {
            return Ok(DecodedValue::new(type_id, DecodeAtom::Null, "<unknown type>"));
        };
        let encoding = info.get("encoding").and_then(Value::as_str).unwrap_or("inplace");
        let label = info.get("label").and_then(Value::as_str).unwrap_or(type_id).to_string();
        let num_bytes = info.get("numberOfBytes").and_then(Value::as_u64).unwrap_or(32) as i64;
        if depth > 6 {
            return Ok(DecodedValue::new(label, DecodeAtom::Null, "<nested too deep>"));
        }
        if encoding == "mapping" {
            return Ok(DecodedValue::new(label, DecodeAtom::Null, "<mapping: query a key>"));
        }
        if encoding == "bytes" {
            return self.read_bytes_like(reader, slot, &label);
        }
        if encoding == "dynamic_array" {
            return self.read_dynamic_array(reader, info, slot, depth);
        }
        if info.get("members").is_some() {
            return self.read_struct(reader, info, slot, depth);
        }
        if info.get("base").is_some() {
            return self.read_fixed_array(reader, info, slot, num_bytes, depth);
        }
        let word = slot_bytes(reader, slot)?;
        Ok(decode_primitive(&label, &word, offset, num_bytes.min(32) as usize))
    }

    fn read_struct(&self, reader: &mut dyn FnMut(U256) -> Result<U256, String>, info: &Value, slot: U256, depth: usize) -> Result<DecodedValue, String> {
        let mut children: Vec<DecodedValue> = Vec::new();
        for member in info.get("members").and_then(Value::as_array).cloned().unwrap_or_default() {
            let member_type = member.get("type").and_then(Value::as_str).unwrap_or("");
            let member_slot = slot.wrapping_add(U256::from(json_i64(member.get("slot"))));
            let mut child = self.read(reader, member_type, member_slot, json_i64(member.get("offset")), depth + 1)?;
            child.slot = Some(member_slot);
            let member_label = member.get("label").and_then(Value::as_str).unwrap_or("");
            children.push(DecodedValue {
                type_label: child.type_label.clone(),
                value: child.value.clone(),
                display: format!("{member_label}: {}", child.display),
                slot: child.slot,
                offset: child.offset,
                children: child.children.clone(),
                truncated: child.truncated,
            });
        }
        let body = children.iter().map(|child| child.display.as_str()).collect::<Vec<_>>().join(", ");
        let label = info.get("label").and_then(Value::as_str).unwrap_or("struct").to_string();
        Ok(DecodedValue {
            type_label: label,
            value: DecodeAtom::List(children.iter().map(|child| child.value.clone()).collect()),
            display: format!("{{{body}}}"),
            slot: None,
            offset: 0,
            children,
            truncated: false,
        })
    }

    fn read_fixed_array(&self, reader: &mut dyn FnMut(U256) -> Result<U256, String>, info: &Value, slot: U256, num_bytes: i64, depth: usize) -> Result<DecodedValue, String> {
        let base_id = info.get("base").and_then(Value::as_str).unwrap_or("");
        let base = self.type_info(base_id);
        let base_bytes = base.and_then(|base| base.get("numberOfBytes")).and_then(Value::as_u64).unwrap_or(32) as i64;
        let count = num_bytes / base_bytes.max(1);
        let label = info.get("label").and_then(Value::as_str).unwrap_or("array").to_string();
        self.read_elements(reader, base_id, base_bytes, slot, count.max(0) as u64, depth, &label)
    }

    fn read_dynamic_array(&self, reader: &mut dyn FnMut(U256) -> Result<U256, String>, info: &Value, slot: U256, depth: usize) -> Result<DecodedValue, String> {
        let length = reader(slot)?;
        let length_count = u64::try_from(length).unwrap_or(u64::MAX);
        let base_id = info.get("base").and_then(Value::as_str).unwrap_or("");
        let base = self.type_info(base_id);
        let base_bytes = base.and_then(|base| base.get("numberOfBytes")).and_then(Value::as_u64).unwrap_or(32) as i64;
        let data_slot = keccak_slot(slot);
        let label = info.get("label").and_then(Value::as_str).unwrap_or("array").to_string();
        let mut result = self.read_elements(reader, base_id, base_bytes, data_slot, length_count, depth, &label)?;
        result.display = format!("[{length_count} items] {}", result.display);
        Ok(result)
    }

    fn read_elements(
        &self,
        reader: &mut dyn FnMut(U256) -> Result<U256, String>,
        base_id: &str,
        base_bytes: i64,
        base_slot: U256,
        count: u64,
        depth: usize,
        label: &str,
    ) -> Result<DecodedValue, String> {
        let shown = count.min(MAX_ELEMENTS as u64);
        let per_slot = if base_bytes <= 32 { (32 / base_bytes.max(1)) as u64 } else { 1 };
        let mut children: Vec<DecodedValue> = Vec::new();
        let mut index = 0u64;
        while index < shown {
            let (slot, offset) = if base_bytes <= 32 {
                (base_slot.wrapping_add(U256::from(index / per_slot)), ((index % per_slot) * base_bytes as u64) as i64)
            } else {
                (base_slot.wrapping_add(U256::from(index * (base_bytes as u64 / 32))), 0)
            };
            children.push(self.read(reader, base_id, slot, offset, depth + 1)?);
            index += 1;
        }
        let mut body = children.iter().map(|child| child.display.as_str()).collect::<Vec<_>>().join(", ");
        if count > shown {
            body.push_str(&format!(", ... (+{} more)", count - shown));
        }
        Ok(DecodedValue {
            type_label: label.to_string(),
            value: DecodeAtom::List(children.iter().map(|child| child.value.clone()).collect()),
            display: format!("[{body}]"),
            slot: None,
            offset: 0,
            children,
            truncated: count > shown,
        })
    }

    /// `string` and `bytes` share the short/long storage trick.
    fn read_bytes_like(&self, reader: &mut dyn FnMut(U256) -> Result<U256, String>, slot: U256, label: &str) -> Result<DecodedValue, String> {
        let word = slot_bytes(reader, slot)?;
        let marker = word[31];
        let data: Vec<u8> = if marker % 2 == 0 {
            let length = (marker / 2) as usize;
            word[..length.min(32)].to_vec()
        } else {
            let length = (U256::from_be_bytes(word).saturating_sub(U256::from(1u8)) / U256::from(2u8)).to::<usize>();
            let data_slot = keccak_slot(slot);
            let mut chunks: Vec<u8> = Vec::new();
            let mut index = 0usize;
            while index < (length + 31) / 32 {
                chunks.extend_from_slice(&slot_bytes(reader, data_slot.wrapping_add(U256::from(index)))?);
                index += 1;
            }
            chunks[..length.min(chunks.len())].to_vec()
        };
        if label == "string" {
            if let Ok(text) = String::from_utf8(data.clone()) {
                return Ok(DecodedValue::new(label, DecodeAtom::Text(text.clone()), format!("\"{text}\"")));
            }
        }
        Ok(DecodedValue::new(label, DecodeAtom::Bytes(data.clone()), format!("0x{}", crate::artifact::hex_lower(&data))))
    }
}

fn decode_primitive(label: &str, word: &[u8; 32], offset: i64, num_bytes: usize) -> DecodedValue {
    let end = (32 - offset).clamp(0, 32) as usize;
    let start = end.saturating_sub(num_bytes);
    let chunk = &word[start..end];
    if label == "bool" {
        let value = chunk.last().is_some_and(|byte| *byte != 0);
        return DecodedValue::new(label, DecodeAtom::Bool(value), if value { "true" } else { "false" });
    }
    if label == "address" || label.starts_with("contract ") {
        let tail = &chunk[chunk.len().saturating_sub(20)..];
        let text = format!("0x{}", crate::artifact::hex_lower(tail));
        return DecodedValue::new(label, DecodeAtom::Bytes(tail.to_vec()), text);
    }
    if label.starts_with("bytes") && label != "bytes" {
        return DecodedValue::new(label, DecodeAtom::Bytes(chunk.to_vec()), format!("0x{}", crate::artifact::hex_lower(chunk)));
    }
    if label.starts_with("int") && !label.starts_with("uint") {
        let signed = signed_word(chunk);
        return DecodedValue::new(label, DecodeAtom::Word(U256::from_be_slice(chunk)), signed.to_string());
    }
    if label.starts_with("enum ") {
        let value = U256::from_be_slice(chunk);
        return DecodedValue::new(label, DecodeAtom::Word(value), value.to_string());
    }
    let value = U256::from_be_slice(chunk);
    DecodedValue::new(label, DecodeAtom::Word(value), value.to_string())
}

/// Two's-complement interpretation of a packed `intN` chunk of any width.
fn signed_word(chunk: &[u8]) -> num_bigint::BigInt {
    let raw = num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, chunk);
    if chunk.first().is_some_and(|byte| byte & 0x80 != 0) { raw - (num_bigint::BigInt::from(1u8) << (chunk.len() * 8)) } else { raw }
}

/// The key shapes a Solidity mapping element can carry.
pub enum MappingKey<'a> {
    Bytes(&'a [u8]),
    Text(&'a str),
    Word(U256),
    DynamicText(&'a str),
}

/// `keccak256(key . slot)` for value-typed keys; `keccak256(key . slot)` for string/bytes.
pub fn mapping_slot(key: MappingKey<'_>, base_slot: U256) -> U256 {
    let key_bytes: Vec<u8> = match key {
        MappingKey::Bytes(bytes) => {
            let mut padded = vec![0u8; 32usize.saturating_sub(bytes.len())];
            padded.extend_from_slice(bytes);
            padded[padded.len().saturating_sub(32)..].to_vec()
        }
        MappingKey::Text(text) => match text.strip_prefix("0x") {
            Some(digits) => match hex_decode_odd(digits) {
                Some(bytes) => {
                    let mut padded = vec![0u8; 32usize.saturating_sub(bytes.len())];
                    padded.extend_from_slice(&bytes);
                    padded[padded.len().saturating_sub(32)..].to_vec()
                }
                None => text.as_bytes().to_vec(),
            },
            None => text.as_bytes().to_vec(),
        },
        MappingKey::Word(value) => value.to_be_bytes::<32>().to_vec(),
        MappingKey::DynamicText(text) => text.as_bytes().to_vec(),
    };
    let mut payload = key_bytes;
    payload.extend_from_slice(&base_slot.to_be_bytes::<32>());
    U256::from_be_bytes(keccak256(payload).0)
}

/// `keccak256(slot)`: the first element of a dynamic array.
pub fn dynamic_array_slot(base_slot: U256) -> U256 {
    keccak_slot(base_slot)
}

fn hex_decode_odd(digits: &str) -> Option<Vec<u8>> {
    if !digits.chars().all(|character| character.is_ascii_hexdigit()) {
        return None;
    }
    let padded = if digits.len() % 2 == 1 { format!("0{digits}") } else { digits.to_string() };
    (0..padded.len()).step_by(2).map(|index| u8::from_str_radix(&padded[index..index + 2], 16).ok()).collect()
}

fn json_u256(value: Option<&Value>) -> U256 {
    match value {
        Some(Value::String(text)) => U256::from_str_radix(text, 10).unwrap_or(U256::ZERO),
        Some(Value::Number(number)) => number.as_u64().map(U256::from).unwrap_or(U256::ZERO),
        _ => U256::ZERO,
    }
}

fn json_i64(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::String(text)) => text.parse().unwrap_or(0),
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

/// Python's `_abi_types`: an ABI input list as canonical Solidity type strings.
pub fn abi_types(items: &[Value]) -> Vec<String> {
    items.iter().map(|item| canonical_type(item).unwrap_or_default()).collect()
}

/// One decoded calldata argument, in the shape `info args` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgValue {
    Word(U256),
    Signed(i128),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Address(Vec<u8>),
    /// Anything else eth_abi returns, already as Python's `str()`: wide ints, tuples,
    /// arrays.
    Shown(String),
}

impl ArgValue {
    pub fn from_abi(value: crate::abi_decode::AbiValue) -> Self {
        use crate::abi_decode::AbiValue;
        match value {
            AbiValue::Bool(flag) => ArgValue::Bool(flag),
            AbiValue::Text(text) => ArgValue::Text(text),
            AbiValue::Bytes(bytes) => ArgValue::Bytes(bytes),
            AbiValue::Address(text) => ArgValue::Text(text),
            other => ArgValue::Shown(other.shown()),
        }
    }
}

impl ArgValue {
    /// Python's `str(value)` (with `_addr` applied for a 20-byte address).
    pub fn shown(&self) -> String {
        match self {
            ArgValue::Word(value) => value.to_string(),
            ArgValue::Signed(value) => value.to_string(),
            ArgValue::Bool(true) => "True".to_string(),
            ArgValue::Bool(false) => "False".to_string(),
            ArgValue::Text(text) => text.clone(),
            ArgValue::Bytes(bytes) => python_bytes_repr(bytes),
            ArgValue::Address(bytes) => format!("0x{}", crate::artifact::hex_lower(bytes)),
            ArgValue::Shown(text) => text.clone(),
        }
    }
}

/// 4-byte selector -> `(signature, [(type, name, value)])`. `None` if unrecognised.
pub fn decode_calldata(abi: &[Value], calldata: &[u8]) -> Option<(String, Vec<(String, String, ArgValue)>)> {
    if calldata.len() < 4 {
        return None;
    }
    let selector = &calldata[..4];
    for entry in abi {
        if entry.get("type").and_then(Value::as_str) != Some("function") {
            continue;
        }
        let Some(name) = entry.get("name").and_then(Value::as_str) else { continue };
        let inputs = entry.get("inputs").and_then(Value::as_array).cloned().unwrap_or_default();
        let types = abi_types(&inputs);
        let signature = format!("{name}({})", types.join(","));
        let hash = keccak256(signature.as_bytes());
        if hash.0[..4] != *selector {
            continue;
        }
        if types.is_empty() {
            return Some((signature, Vec::new()));
        }
        let Some(values) = crate::abi_decode::decode_values(&types, &calldata[4..]) else {
            return Some((signature, Vec::new()));
        };
        return Some((
            signature,
            types
                .into_iter()
                .zip(inputs.iter())
                .zip(values)
                .map(|((kind, input), value)| (kind, input.get("name").and_then(Value::as_str).unwrap_or("").to_string(), ArgValue::from_abi(value)))
                .collect(),
        ));
    }
    None
}

/// Python's `repr(bytes)`, reused by `ArgValue::shown`.
pub fn python_bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') { '"' } else { '\'' };
    let mut out = format!("b{quote}");
    for byte in bytes {
        match *byte {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            byte if byte == quote as u8 => {
                out.push('\\');
                out.push(byte as char);
            }
            0x20..=0x7e => out.push(*byte as char),
            byte => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push(quote);
    out
}

/// A Solidity address, as Python's `_addr` prints it (lowercase, no checksum).
pub fn format_address(raw: &[u8]) -> String {
    format!("0x{}", crate::artifact::hex_lower(&raw[raw.len().saturating_sub(20)..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `int.from_bytes(chunk, "big", signed=True)` for packed `intN` wider than 128 bits.
    #[test]
    fn wide_signed_storage_matches_python() {
        let mut word = [0u8; 32];
        word[0] = 0x80;
        assert_eq!(decode_primitive("int256", &word, 0, 32).display, "-57896044618658097711785492504343953926634992332820282019728792003956564819968");
        assert_eq!(decode_primitive("int256", &[0xff; 32], 0, 32).display, "-1");
        let mut word = [0u8; 32];
        word[..17].fill(0xff);
        word[17] = 0x7f;
        assert_eq!(decode_primitive("int256", &word, 0, 32).display, "-669806294750992764080434026469392384");
        let mut word = [0u8; 32];
        word[7] = 0x80;
        assert_eq!(decode_primitive("int200", &word, 0, 25).display, "-803469022129495137770981046170581301261101496891396417650688");
    }
}
