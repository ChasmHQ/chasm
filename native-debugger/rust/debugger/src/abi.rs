//! Strict ABI encoding and decoding, the pieces the evaluator and the cheatcodes need.
//!
//! Python uses `eth_abi`, whose decoder is strict: every read must be in bounds, dynamic
//! lengths must fit the data, and padding must be zero. This module mirrors that for the
//! type grammar solc can report, so a decoded value is byte-for-byte what `eth_abi`
//! would have produced. Type names the grammar does not cover (a struct named `Foo`)
//! fail the same way `eth_abi` fails on them: not a recognised type.

use revm::primitives::U256;

/// An ABI type as `eth_abi` spells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiType {
    Uint(usize),
    Int(usize),
    Bool,
    Address,
    /// `bytesN`, 1..=32
    FixedBytes(usize),
    Bytes,
    String,
    Array(Box<AbiType>),
    FixedArray(Box<AbiType>, usize),
    Tuple(Vec<AbiType>),
}

/// A decoded ABI value. `Int` keeps the two's-complement word so a `int8` of -1 decodes
/// the same way `eth_abi`'s Python int does once the width is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiValue {
    Uint(U256),
    /// Two's complement in the full 32-byte word, with its declared width.
    Int(U256, usize),
    Bool(bool),
    Address([u8; 20]),
    FixedBytes(Vec<u8>),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<AbiValue>),
    Tuple(Vec<AbiValue>),
}

impl AbiType {
    /// Parse `text` as `eth_abi` would: `uint256`, `int8`, `bool`, `address`,
    /// `bytes32`, `bytes`, `string`, `T[]`, `T[3]`, `(T1,T2)`.
    ///
    /// A type the registry does not know is an error with `eth_abi`'s message, because
    /// the evaluator shows that message to the user when a struct comes back.
    pub fn parse(text: &str) -> Result<AbiType, String> {
        parse_type(text, 0).map(|(abi_type, _)| abi_type)
    }

    pub fn is_dynamic(&self) -> bool {
        match self {
            AbiType::Bytes | AbiType::String | AbiType::Array(_) => true,
            AbiType::FixedArray(element, _) => element.is_dynamic(),
            AbiType::Tuple(members) => members.iter().any(AbiType::is_dynamic),
            _ => false,
        }
    }

    /// Bytes this type occupies in an enclosing tuple's head.
    pub fn head_size(&self) -> usize {
        if self.is_dynamic() { 32 } else { self.static_size() }
    }

    pub fn static_size(&self) -> usize {
        match self {
            AbiType::FixedArray(element, length) => element.static_size() * length,
            AbiType::Tuple(members) => members.iter().map(AbiType::static_size).sum(),
            _ => 32,
        }
    }
}

/// The characters `eth_abi`'s identifier token accepts.
fn ident_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

fn parse_error(text: &str, position: usize) -> String {
    let remaining: String = text.chars().skip(position).take(5).collect();
    format!("Parse error at '{remaining}' (column {}) in type string '{text}'", position + 1)
}

fn parse_type(text: &str, position: usize) -> Result<(AbiType, usize), String> {
    let characters: Vec<char> = text.chars().collect();
    if characters.get(position) == Some(&'(') {
        let mut members = Vec::new();
        let mut cursor = position + 1;
        if characters.get(cursor) == Some(&')') {
            return Ok((AbiType::Tuple(members), cursor + 1));
        }
        loop {
            let (member, next) = parse_type(text, cursor)?;
            members.push(member);
            match characters.get(next) {
                Some(',') => cursor = next + 1,
                Some(')') => return Ok((AbiType::Tuple(members), next + 1)),
                _ => return Err(parse_error(text, next)),
            }
        }
    }
    let start = position;
    let mut cursor = position;
    while characters.get(cursor).is_some_and(|character| ident_char(*character)) {
        cursor += 1;
    }
    if cursor == start {
        return Err(parse_error(text, start));
    }
    let identifier: String = characters[start..cursor].iter().collect();
    // A base name is followed only by a suffix, a separator, or the end.
    if !matches!(characters.get(cursor), None | Some('[') | Some(',') | Some(')')) {
        return Err(parse_error(text, cursor));
    }
    let mut abi_type = base_type(&identifier, text, start)?;
    while characters.get(cursor) == Some(&'[') {
        let open = cursor;
        let mut close = open + 1;
        while characters.get(close).is_some_and(char::is_ascii_digit) {
            close += 1;
        }
        if characters.get(close) != Some(&']') {
            return Err(parse_error(text, open));
        }
        let digits: String = characters[open + 1..close].iter().collect();
        abi_type = if digits.is_empty() {
            AbiType::Array(Box::new(abi_type))
        } else {
            AbiType::FixedArray(Box::new(abi_type), digits.parse().map_err(|_| parse_error(text, open))?)
        };
        cursor = close + 1;
    }
    Ok((abi_type, cursor))
}

fn base_type(identifier: &str, text: &str, at: usize) -> Result<AbiType, String> {
    if let Some(bits) = identifier.strip_prefix("uint").or_else(|| identifier.strip_prefix("int")) {
        if bits.chars().all(|character| character.is_ascii_digit()) {
            let width = if bits.is_empty() { 256 } else { bits.parse().unwrap_or(0) };
            if width % 8 == 0 && (8..=256).contains(&width) {
                return Ok(if identifier.starts_with('u') { AbiType::Uint(width) } else { AbiType::Int(width) });
            }
            return Err(format!("For '{identifier}' type at column {} in '{text}': integer size out of bounds (max 256 bits)", at + 1));
        }
    }
    if identifier == "bytes" {
        return Ok(AbiType::Bytes);
    }
    if let Some(size) = identifier.strip_prefix("bytes") {
        if !size.is_empty() {
            // `bytes0` is a parse error at the digit, not a zero-width size.
            if size.starts_with('0') || !size.chars().all(|character| character.is_ascii_digit()) {
                return Err(parse_error(text, at + "bytes".len()));
            }
            let size: usize = size.parse().map_err(|_| parse_error(text, at + "bytes".len()))?;
            if size > 32 {
                return Err(format!("For '{identifier}' type at column {} in '{text}': maximum 32 bytes for fixed-length bytes", at + 1));
            }
            return Ok(AbiType::FixedBytes(size));
        }
    }
    match identifier {
        "bool" => Ok(AbiType::Bool),
        "address" => Ok(AbiType::Address),
        "string" => Ok(AbiType::String),
        "function" => Ok(AbiType::FixedBytes(24)),
        other => Err(format!("No matching entries for '{other}' in decoder registry")),
    }
}



/// Serialise the values a binding carries into calldata.
pub fn encode(types: &[AbiType], values: &[AbiValue]) -> Result<Vec<u8>, String> {
    if types.len() != values.len() {
        return Err("wrong number of arguments".to_string());
    }
    for (abi_type, value) in types.iter().zip(values) {
        check(abi_type, value)?;
    }
    Ok(encode_sequence(types, values))
}

fn check(abi_type: &AbiType, value: &AbiValue) -> Result<(), String> {
    let fits = match (abi_type, value) {
        (AbiType::Uint(bits), AbiValue::Uint(word)) => word.bit_len() <= *bits,
        (AbiType::Int(bits), AbiValue::Int(word, width)) => *width == *bits && fits_signed(word, *bits),
        (AbiType::Bool, AbiValue::Bool(_)) => true,
        (AbiType::Address, AbiValue::Address(_)) => true,
        (AbiType::FixedBytes(size), AbiValue::FixedBytes(bytes)) => bytes.len() == *size,
        (AbiType::Bytes, AbiValue::Bytes(_)) => true,
        (AbiType::String, AbiValue::Text(_)) => true,
        (AbiType::Array(element), AbiValue::Array(items)) => return items.iter().try_for_each(|item| check(element, item)),
        (AbiType::FixedArray(element, length), AbiValue::Array(items)) => {
            if items.len() != *length {
                return Err(format!("expected {length} items, got {}", items.len()));
            }
            return items.iter().try_for_each(|item| check(element, item));
        }
        (AbiType::Tuple(members), AbiValue::Tuple(items)) => {
            if members.len() != items.len() {
                return Err("wrong number of tuple members".to_string());
            }
            return members.iter().zip(items).try_for_each(|(member, item)| check(member, item));
        }
        _ => false,
    };
    if fits { Ok(()) } else { Err(format!("value does not fit {abi_type:?}")) }
}

/// The bits above  must all equal the sign bit, or the value is not that wide.
fn fits_signed(word: &U256, bits: usize) -> bool {
    if bits >= 256 {
        return true;
    }
    let low = (U256::from(1u8) << bits) - U256::from(1u8);
    let upper = *word & !low;
    let negative = (*word >> (bits - 1)) & U256::from(1u8) == U256::from(1u8);
    if negative { upper == !low } else { upper == U256::ZERO }
}

fn encode_sequence(types: &[AbiType], values: &[AbiValue]) -> Vec<u8> {
    let head_size: usize = types.iter().map(AbiType::head_size).sum();
    let mut head = Vec::with_capacity(head_size);
    let mut tail = Vec::new();
    for (abi_type, value) in types.iter().zip(values) {
        if abi_type.is_dynamic() {
            head.extend_from_slice(&word_of(U256::from(head_size + tail.len())));
            tail.extend_from_slice(&encode_value(abi_type, value));
        } else {
            head.extend_from_slice(&encode_value(abi_type, value));
        }
    }
    head.extend_from_slice(&tail);
    head
}

fn word_of(value: U256) -> [u8; 32] {
    value.to_be_bytes::<32>()
}

fn encode_value(abi_type: &AbiType, value: &AbiValue) -> Vec<u8> {
    match (abi_type, value) {
        (AbiType::Uint(_), AbiValue::Uint(word)) | (AbiType::Int(_), AbiValue::Int(word, _)) => word_of(*word).to_vec(),
        (AbiType::Bool, AbiValue::Bool(flag)) => word_of(if *flag { U256::from(1u8) } else { U256::ZERO }).to_vec(),
        (AbiType::Address, AbiValue::Address(bytes)) => {
            let mut word = [0u8; 32];
            word[12..].copy_from_slice(bytes);
            word.to_vec()
        }
        (AbiType::FixedBytes(size), AbiValue::FixedBytes(bytes)) => {
            let mut word = [0u8; 32];
            word[..*size].copy_from_slice(&bytes[..*size]);
            word.to_vec()
        }
        (AbiType::Bytes, AbiValue::Bytes(bytes)) | (AbiType::String, AbiValue::Bytes(bytes)) => encode_bytes(bytes),
        (AbiType::String, AbiValue::Text(text)) => encode_bytes(text.as_bytes()),
        (AbiType::Array(element), AbiValue::Array(items)) => {
            let mut out = word_of(U256::from(items.len())).to_vec();
            out.extend_from_slice(&encode_sequence(&vec![(**element).clone(); items.len()], items));
            out
        }
        (AbiType::FixedArray(element, length), AbiValue::Array(items)) => encode_sequence(&vec![(**element).clone(); *length], items),
        (AbiType::Tuple(members), AbiValue::Tuple(items)) => encode_sequence(members, items),
        _ => Vec::new(),
    }
}

fn encode_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = word_of(U256::from(bytes.len())).to_vec();
    out.extend_from_slice(bytes);
    let pad = (32 - bytes.len() % 32) % 32;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

/// Decode `data` as a tuple of `types`, as `eth_abi.decode` does.
pub fn decode(types: &[AbiType], data: &[u8]) -> Result<Vec<AbiValue>, String> {
    decode_sequence(types, data)
}

fn decode_sequence(types: &[AbiType], data: &[u8]) -> Result<Vec<AbiValue>, String> {
    let head_size: usize = types.iter().map(AbiType::head_size).sum();
    if data.len() < head_size {
        return Err(format!("Attempted to read {} bytes, but only {} bytes are available", head_size, data.len()));
    }
    let mut out = Vec::with_capacity(types.len());
    let mut cursor = 0;
    for abi_type in types {
        if abi_type.is_dynamic() {
            let offset = read_usize(read_word_slice(data, cursor)?)?;
            let tail = data.get(offset..).ok_or_else(|| format!("offset {offset} points past the end of the data"))?;
            out.push(decode_dynamic(abi_type, tail)?);
        } else {
            out.push(decode_static(abi_type, data, cursor)?);
        }
        cursor += abi_type.head_size();
    }
    Ok(out)
}

/// A value that lives in the head: read in place at `at`.
fn decode_static(abi_type: &AbiType, data: &[u8], at: usize) -> Result<AbiValue, String> {
    match abi_type {
        AbiType::FixedArray(element, length) => {
            let mut items = Vec::with_capacity(*length);
            let mut cursor = at;
            for _ in 0..*length {
                items.push(decode_static(element, data, cursor)?);
                cursor += element.static_size();
            }
            Ok(AbiValue::Array(items))
        }
        AbiType::Tuple(members) => {
            let mut items = Vec::with_capacity(members.len());
            let mut cursor = at;
            for member in members {
                items.push(decode_static(member, data, cursor)?);
                cursor += member.static_size();
            }
            Ok(AbiValue::Tuple(items))
        }
        _ => decode_word(abi_type, read_word(data, at)?),
    }
}

/// A value at the start of its own encoding (a tail, or a whole standalone value).
fn decode_dynamic(abi_type: &AbiType, data: &[u8]) -> Result<AbiValue, String> {
    match abi_type {
        AbiType::Bytes => Ok(AbiValue::Bytes(read_bytes(data)?)),
        AbiType::String => {
            let bytes = read_bytes(data)?;
            String::from_utf8(bytes).map(AbiValue::Text).map_err(|error| format!("invalid UTF-8: {error}"))
        }
        AbiType::Array(element) => {
            let length = read_usize(read_word_slice(data, 0)?)?;
            let body = data.get(32..).ok_or("array length word is truncated")?;
            let count = bounded_count(length, body.len())?;
            decode_sequence(&vec![(**element).clone(); count], body).map(AbiValue::Array)
        }
        AbiType::FixedArray(element, length) => decode_sequence(&vec![(**element).clone(); *length], data).map(AbiValue::Array),
        AbiType::Tuple(members) => decode_sequence(members, data).map(AbiValue::Tuple),
        other => Err(format!("{other:?} is not a dynamic type")),
    }
}

/// Interpret one 32-byte word as `abi_type`.
fn decode_word(abi_type: &AbiType, word: U256) -> Result<AbiValue, String> {
    match abi_type {
        AbiType::Uint(bits) => Ok(AbiValue::Uint(word & mask(*bits))),
        AbiType::Int(bits) => Ok(AbiValue::Int(sign_extend(word, *bits), *bits)),
        AbiType::Bool => {
            if word > U256::from(1u8) {
                return Err(format!("bool must be 0 or 1, got {word}"));
            }
            Ok(AbiValue::Bool(word == U256::from(1u8)))
        }
        AbiType::Address => {
            if word >> 160 != U256::ZERO {
                return Err(format!("address has dirty upper bits: {word}"));
            }
            let mut bytes = [0u8; 20];
            bytes.copy_from_slice(&word.to_be_bytes::<32>()[12..]);
            Ok(AbiValue::Address(bytes))
        }
        AbiType::FixedBytes(size) => Ok(AbiValue::FixedBytes(word.to_be_bytes::<32>()[..*size].to_vec())),
        other => Err(format!("{other:?} is not a static type")),
    }
}

fn bounded_count(length: usize, available: usize) -> Result<usize, String> {
    if length.checked_mul(32).is_none_or(|bytes| bytes > available) {
        return Err(format!("array length {length} does not fit {} bytes", available));
    }
    Ok(length)
}

fn mask(bits: usize) -> U256 {
    if bits >= 256 { U256::MAX } else { (U256::from(1u8) << bits) - U256::from(1u8) }
}

fn sign_extend(word: U256, bits: usize) -> U256 {
    if bits >= 256 {
        return word;
    }
    let value = word & mask(bits);
    if (value >> (bits - 1)) & U256::from(1u8) == U256::from(1u8) {
        value | !mask(bits)
    } else {
        value
    }
}

fn read_usize(word: &[u8]) -> Result<usize, String> {
    let value = U256::from_be_slice(word);
    usize::try_from(value).map_err(|_| format!("{value} is too large for an offset"))
}

fn read_word_slice(data: &[u8], offset: usize) -> Result<&[u8], String> {
    data.get(offset..offset + 32).ok_or_else(|| format!("Attempted to read 32 bytes, but only {} bytes are available", data.len().saturating_sub(offset)))
}

fn read_word(data: &[u8], offset: usize) -> Result<U256, String> {
    read_word_slice(data, offset).map(U256::from_be_slice)
}

fn read_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    let length = read_usize(read_word_slice(data, 0)?)?;
    let body = data.get(32..).ok_or("bytes length word is truncated")?;
    let padded = length.checked_add(31).ok_or("string length overflows")? / 32 * 32;
    let bytes = body.get(..padded).ok_or_else(|| format!("Attempted to read {padded} bytes, but only {} bytes are available", body.len()))?;
    if bytes[length..].iter().any(|byte| *byte != 0) {
        return Err("padding bytes are not zero".to_string());
    }
    Ok(bytes[..length].to_vec())
}

impl AbiValue {
    /// Python's `str(value)` for the value: a decimal int, a hex string for bytes, a bool.
    pub fn display(&self) -> String {
        match self {
            AbiValue::Uint(word) => word.to_string(),
            AbiValue::Int(word, bits) => signed_decimal(word, *bits),
            AbiValue::Bool(flag) => if *flag { "true" } else { "false" }.to_string(),
            AbiValue::Address(bytes) => format!("0x{}", crate::artifact::hex_lower(bytes)),
            AbiValue::FixedBytes(bytes) | AbiValue::Bytes(bytes) => format!("0x{}", crate::artifact::hex_lower(bytes)),
            AbiValue::Text(text) => text.clone(),
            AbiValue::Array(items) | AbiValue::Tuple(items) => format!("[{}]", items.iter().map(AbiValue::display).collect::<Vec<_>>().join(", ")),
        }
    }
}

fn signed_decimal(word: &U256, bits: usize) -> String {
    let value = sign_extend(*word, bits);
    if value >> 255 == U256::from(1u8) {
        let magnitude = (!value).wrapping_add(U256::from(1u8));
        format!("-{magnitude}")
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_static_and_dynamic_values() {
        let types = vec![AbiType::Uint(256), AbiType::String, AbiType::Bool, AbiType::Address];
        let values = vec![
            AbiValue::Uint(U256::from(7u8)),
            AbiValue::Text("hello world".to_string()),
            AbiValue::Bool(true),
            AbiValue::Address([0x11; 20]),
        ];
        let data = encode(&types, &values).unwrap();
        assert_eq!(decode(&types, &data).unwrap(), values);
    }

    #[test]
    fn signed_values_round_trip_with_their_width() {
        let types = vec![AbiType::Int(8), AbiType::Int(256)];
        let values = vec![AbiValue::Int(U256::MAX, 8), AbiValue::Int(U256::from(5u8), 256)];
        let data = encode(&types, &values).unwrap();
        let decoded = decode(&types, &data).unwrap();
        assert_eq!(decoded[0], AbiValue::Int(U256::MAX, 8));
        assert_eq!(decoded[0].display(), "-1");
        assert_eq!(decoded[1].display(), "5");
    }

    #[test]
    fn arrays_and_tuples_round_trip() {
        let types = vec![AbiType::Array(Box::new(AbiType::Uint(8))), AbiType::Tuple(vec![AbiType::Bool, AbiType::String])];
        let values = vec![
            AbiValue::Array(vec![AbiValue::Uint(U256::from(1u8)), AbiValue::Uint(U256::from(2u8))]),
            AbiValue::Tuple(vec![AbiValue::Bool(false), AbiValue::Text("x".to_string())]),
        ];
        let data = encode(&types, &values).unwrap();
        assert_eq!(decode(&types, &data).unwrap(), values);
    }

    #[test]
    fn rejects_dirty_padding_and_short_data() {
        let types = vec![AbiType::String];
        let mut data = encode(&types, &[AbiValue::Text("ab".to_string())]).unwrap();
        let last = data.len() - 1;
        data[last] = 1;
        assert!(decode(&types, &data).is_err());
        assert!(decode(&[AbiType::Uint(256)], &[0u8; 31]).is_err());
        assert!(decode(&[AbiType::Bool], &{
            let mut word = [0u8; 32];
            word[31] = 2;
            word
        })
        .is_err());
    }
}
