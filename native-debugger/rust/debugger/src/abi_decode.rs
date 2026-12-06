//! `eth_abi.decode(types, data)` in strict mode, as `decode_calldata` uses it.
//!
//! Head/tail framing, pointer validation, padding checks and UTF-8 strings follow
//! `eth_abi/decoding.py`; values render as Python's `str()` of the decoded object
//! (tuples, `b'..'` bytes, lowercase addresses, unbounded ints).

use num_bigint::{BigInt, BigUint, Sign};

/// One parsed ABI type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiType {
    Uint(usize),
    Int(usize),
    Address,
    Bool,
    FixedBytes(usize),
    Bytes,
    String,
    Tuple(Vec<AbiType>),
    Array(Box<AbiType>, Option<usize>),
}

/// A decoded value, shaped as eth_abi returns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiValue {
    Int(BigInt),
    Bool(bool),
    /// Lowercase `0x` address text, as `to_normalized_address` returns it.
    Address(String),
    Bytes(Vec<u8>),
    Text(String),
    Tuple(Vec<AbiValue>),
}

impl AbiType {
    pub fn parse(text: &str) -> Option<AbiType> {
        let text = text.trim();
        if let Some(open) = text.rfind('[') {
            if text.ends_with(']') && !text[open..].contains(')') {
                let inner = AbiType::parse(&text[..open])?;
                let size = &text[open + 1..text.len() - 1];
                let size = if size.is_empty() { None } else { Some(size.parse().ok().filter(|size| *size > 0)?) };
                return Some(AbiType::Array(Box::new(inner), size));
            }
        }
        if let Some(body) = text.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')) {
            if body.is_empty() {
                return Some(AbiType::Tuple(Vec::new()));
            }
            let mut parts = Vec::new();
            let mut depth = 0i32;
            let mut start = 0;
            for (index, character) in body.char_indices() {
                match character {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    ',' if depth == 0 => {
                        parts.push(AbiType::parse(&body[start..index])?);
                        start = index + 1;
                    }
                    _ => {}
                }
            }
            parts.push(AbiType::parse(&body[start..])?);
            return Some(AbiType::Tuple(parts));
        }
        let bits = |rest: &str| -> Option<usize> {
            let value: usize = if rest.is_empty() { 256 } else { rest.parse().ok()? };
            (value > 0 && value <= 256 && value % 8 == 0 && (rest.is_empty() || !rest.starts_with('0'))).then_some(value)
        };
        match text {
            "address" => Some(AbiType::Address),
            "bool" => Some(AbiType::Bool),
            "bytes" => Some(AbiType::Bytes),
            "string" => Some(AbiType::String),
            _ => {
                if let Some(rest) = text.strip_prefix("uint") {
                    bits(rest).map(AbiType::Uint)
                } else if let Some(rest) = text.strip_prefix("int") {
                    bits(rest).map(AbiType::Int)
                } else if let Some(rest) = text.strip_prefix("bytes") {
                    let size: usize = rest.parse().ok()?;
                    ((1..=32).contains(&size) && !rest.starts_with('0')).then_some(AbiType::FixedBytes(size))
                } else {
                    None
                }
            }
        }
    }

    fn is_dynamic(&self) -> bool {
        match self {
            AbiType::Bytes | AbiType::String => true,
            AbiType::Array(_, None) => true,
            AbiType::Array(inner, Some(_)) => inner.is_dynamic(),
            AbiType::Tuple(parts) => parts.iter().any(AbiType::is_dynamic),
            _ => false,
        }
    }

    /// Head words a static item occupies (`array_size` in eth_abi's pointer check counts
    /// a sized array as its length, every other decoder as one).
    fn head_slots(&self) -> usize {
        match self {
            AbiType::Array(_, Some(size)) => *size,
            _ => 1,
        }
    }
}

/// A byte stream with eth_abi's frame stack.
struct Stream<'a> {
    data: &'a [u8],
    at: usize,
    frames: Vec<(usize, usize)>,
    total: usize,
}

type Decoded<T> = Result<T, ()>;

impl Stream<'_> {
    fn read(&mut self, count: usize) -> &[u8] {
        let start = self.at.min(self.data.len());
        let end = self.at.saturating_add(count).min(self.data.len());
        self.at = self.at.saturating_add(count);
        &self.data[start..end]
    }

    fn uint256(&mut self) -> Decoded<BigUint> {
        let word = self.read(32);
        if word.len() != 32 {
            return Err(());
        }
        Ok(BigUint::from_bytes_be(word))
    }

    fn push_frame(&mut self, offset: usize) {
        self.frames.push((offset, self.at));
        self.total = self.total.saturating_add(offset);
        self.at = self.total;
    }

    fn pop_frame(&mut self) {
        if let Some((offset, back)) = self.frames.pop() {
            self.total = self.total.saturating_sub(offset);
            self.at = back;
        }
    }
}

fn to_usize(value: &BigUint) -> Decoded<usize> {
    usize::try_from(value).map_err(|_| ())
}

/// One head pointer checked as `validate_pointers` does: it must land after the offsets
/// and inside the payload.
fn check_pointer(stream: &mut Stream<'_>, current: usize, end_of_offsets: usize) -> Decoded<()> {
    let offset = to_usize(&stream.uint256()?)?;
    let indicated = current.saturating_add(offset);
    if indicated < end_of_offsets || indicated >= stream.data.len() {
        return Err(());
    }
    Ok(())
}

/// `TupleDecoder.validate_pointers`.
fn validate_pointers(stream: &mut Stream<'_>, items: &[AbiType]) -> Decoded<()> {
    let current = stream.at;
    let head: usize = items.iter().map(|item| if item.is_dynamic() { 1 } else { item.head_slots() }).sum();
    let end_of_offsets = current.saturating_add(head.saturating_mul(32));
    for item in items {
        if item.is_dynamic() {
            check_pointer(stream, current, end_of_offsets)?;
        } else {
            decode(item, stream)?;
        }
    }
    stream.at = current;
    Ok(())
}

/// `BaseArrayDecoder.validate_pointers`: `count` comes from the payload, so walk it
/// rather than materialise it.
fn validate_array_pointers(stream: &mut Stream<'_>, count: usize) -> Decoded<()> {
    let current = stream.at;
    let end_of_offsets = current.saturating_add(count.saturating_mul(32));
    for _ in 0..count {
        check_pointer(stream, current, end_of_offsets)?;
    }
    stream.at = current;
    Ok(())
}

fn decode_item(item: &AbiType, stream: &mut Stream<'_>) -> Decoded<AbiValue> {
    if item.is_dynamic() {
        let start = to_usize(&stream.uint256()?)?;
        stream.push_frame(start);
        let value = decode(item, stream);
        stream.pop_frame();
        value
    } else {
        decode(item, stream)
    }
}

fn decode(kind: &AbiType, stream: &mut Stream<'_>) -> Decoded<AbiValue> {
    match kind {
        AbiType::Tuple(parts) => {
            validate_pointers(stream, parts)?;
            parts.iter().map(|part| decode_item(part, stream)).collect::<Decoded<Vec<_>>>().map(AbiValue::Tuple)
        }
        AbiType::Array(inner, size) => {
            let count = match size {
                Some(size) => *size,
                None => to_usize(&stream.uint256()?)?,
            };
            if size.is_none() {
                stream.push_frame(32);
            }
            let result = (|| {
                if inner.is_dynamic() {
                    validate_array_pointers(stream, count)?;
                }
                (0..count).map(|_| decode_item(inner, stream)).collect::<Decoded<Vec<_>>>()
            })();
            if size.is_none() {
                stream.pop_frame();
            }
            result.map(AbiValue::Tuple)
        }
        AbiType::Bytes | AbiType::String => {
            let length = to_usize(&stream.uint256()?)?;
            let padded = length.div_ceil(32) * 32;
            let data = stream.read(padded).to_vec();
            if data.len() < padded || data[length..].iter().any(|byte| *byte != 0) {
                return Err(());
            }
            let bytes = data[..length].to_vec();
            if *kind == AbiType::String {
                return String::from_utf8(bytes).map(AbiValue::Text).map_err(|_| ());
            }
            Ok(AbiValue::Bytes(bytes))
        }
        _ => {
            let word = stream.read(32).to_vec();
            if word.len() != 32 {
                return Err(());
            }
            match kind {
                AbiType::Bool => match (&word[..31].iter().all(|byte| *byte == 0), word[31]) {
                    (true, 0) => Ok(AbiValue::Bool(false)),
                    (true, 1) => Ok(AbiValue::Bool(true)),
                    _ => Err(()),
                },
                AbiType::Address => {
                    if word[..12].iter().any(|byte| *byte != 0) {
                        return Err(());
                    }
                    Ok(AbiValue::Address(format!("0x{}", crate::artifact::hex_lower(&word[12..]))))
                }
                AbiType::FixedBytes(size) => {
                    if word[*size..].iter().any(|byte| *byte != 0) {
                        return Err(());
                    }
                    Ok(AbiValue::Bytes(word[..*size].to_vec()))
                }
                AbiType::Uint(bits) => {
                    let padding = 32 - bits / 8;
                    if word[..padding].iter().any(|byte| *byte != 0) {
                        return Err(());
                    }
                    Ok(AbiValue::Int(BigInt::from_biguint(Sign::Plus, BigUint::from_bytes_be(&word[padding..]))))
                }
                AbiType::Int(bits) => {
                    let padding = 32 - bits / 8;
                    let data = &word[padding..];
                    let raw = BigUint::from_bytes_be(data);
                    let negative = raw >= (BigUint::from(1u8) << (bits - 1));
                    let value = if negative { BigInt::from_biguint(Sign::Plus, raw) - (BigInt::from(1u8) << *bits) } else { BigInt::from_biguint(Sign::Plus, raw) };
                    let expected = if negative { 0xff } else { 0x00 };
                    if word[..padding].iter().any(|byte| *byte != expected) {
                        return Err(());
                    }
                    Ok(AbiValue::Int(value))
                }
                _ => Err(()),
            }
        }
    }
}

/// `eth_abi.decode(types, data)`; `None` on any decoding error.
pub fn decode_values(types: &[String], data: &[u8]) -> Option<Vec<AbiValue>> {
    let parsed = types.iter().map(|text| AbiType::parse(text)).collect::<Option<Vec<_>>>()?;
    let mut stream = Stream { data, at: 0, frames: Vec::new(), total: 0 };
    match decode(&AbiType::Tuple(parsed), &mut stream).ok()? {
        AbiValue::Tuple(values) => Some(values),
        _ => None,
    }
}

impl AbiValue {
    /// Python's `repr()` of the decoded object.
    pub fn repr(&self) -> String {
        match self {
            AbiValue::Int(value) => value.to_string(),
            AbiValue::Bool(true) => "True".to_string(),
            AbiValue::Bool(false) => "False".to_string(),
            AbiValue::Address(text) | AbiValue::Text(text) => crate::cheatcodes::util::str_repr(text),
            AbiValue::Bytes(bytes) => crate::decode::python_bytes_repr(bytes),
            AbiValue::Tuple(items) if items.len() == 1 => format!("({},)", items[0].repr()),
            AbiValue::Tuple(items) => format!("({})", items.iter().map(AbiValue::repr).collect::<Vec<_>>().join(", ")),
        }
    }

    /// Python's `str()`: a top-level string or address prints bare, everything else as
    /// its repr.
    pub fn shown(&self) -> String {
        match self {
            AbiValue::Address(text) | AbiValue::Text(text) => text.clone(),
            other => other.repr(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(value: u64) -> Vec<u8> {
        let mut out = vec![0u8; 24];
        out.extend_from_slice(&value.to_be_bytes());
        out
    }

    /// Pinned from `eth_abi.decode` (5.x, strict).
    #[test]
    fn decodes_like_eth_abi() {
        let mut data = Vec::new();
        data.extend(word(32));
        data.extend(word(2));
        data.extend(b"\xc3\xa9");
        data.extend([0u8; 30]);
        let values = decode_values(&["string".to_string()], &data).unwrap();
        assert_eq!(values[0].shown(), "é");
        let mut data = vec![0xffu8; 31];
        data.push(0x80);
        assert_eq!(decode_values(&["int8".to_string()], &data).unwrap()[0].repr(), "-128");
        let mut data = vec![0u8; 31];
        data.push(0x80);
        assert_eq!(decode_values(&["int8".to_string()], &data), None);
        assert_eq!(decode_values(&["uint8".to_string()], &word(256)), None);
        assert_eq!(decode_values(&["bool".to_string()], &word(2)), None);
        assert_eq!(decode_values(&["uint256".to_string()], &[0u8; 31]), None);
        let mut data = word(64);
        data.extend(word(0));
        data.extend(word(1));
        data.extend(word(5));
        assert_eq!(decode_values(&["uint256[]".to_string()], &data).unwrap()[0].repr(), "(5,)");
        let mut data = word(1);
        data.extend(word(2));
        data.extend(word(3));
        assert_eq!(decode_values(&["uint256".to_string(), "uint256".to_string()], &data).unwrap().len(), 2);
    }
}
