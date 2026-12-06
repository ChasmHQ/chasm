//! Strict `eth_abi.decode` for the types the cheat registry declares.
//!
//! `crate::abi` carries the shared `AbiType`/`AbiValue` model and the encoder. Its
//! decoder is deliberately lenient in places the evaluator wants (it masks integers and
//! does not check every pointer), while a cheatcode call has to behave exactly like
//! Python's `eth_abi.decode`: dirty padding, out-of-range widths, bad bools, invalid
//! pointers and invalid UTF-8 all fail, with the same exception class and message. This
//! module is that strict decoder; it returns `AbiValue` so outputs re-encode through the
//! shared encoder.

use revm::primitives::U256;

use crate::abi::{AbiType, AbiValue};

use super::util::{bytes_repr, utf8_error_message};

/// A Python exception raised while decoding, reproduced as class + message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbiError {
    pub class: &'static str,
    pub message: String,
}

impl AbiError {
    fn new(class: &'static str, message: impl Into<String>) -> Self {
        Self { class, message: message.into() }
    }
}

type Decoded<T> = Result<T, AbiError>;

/// `eth_abi.decode(types, data)` in strict mode.
pub fn decode(types: &[AbiType], data: &[u8]) -> Decoded<Vec<AbiValue>> {
    // TupleDecoder.validate_pointers runs before any value is returned: static members
    // are decoded in place (so their errors surface in argument order) and dynamic
    // members only have their pointers checked.
    let mut cursor = 0usize;
    for abi_type in types {
        if abi_type.is_dynamic() {
            let offset = read_offset(data, cursor)?;
            check_pointer(data, cursor, 0, offset, U256::from(32 * types.len()), "tuple")?;
            cursor += 32;
        } else {
            decode_static(abi_type, data, cursor)?;
            cursor += abi_type.head_size();
        }
    }
    let mut values = Vec::with_capacity(types.len());
    let mut cursor = 0usize;
    for abi_type in types {
        if abi_type.is_dynamic() {
            let offset = read_offset(data, cursor)?;
            let start = usize::try_from(offset).expect("validated pointer fits");
            values.push(decode_dynamic(abi_type, data, start)?);
            cursor += 32;
        } else {
            values.push(decode_static(abi_type, data, cursor)?);
            cursor += abi_type.head_size();
        }
    }
    Ok(values)
}

fn read_word(data: &[u8], position: usize) -> Decoded<&[u8]> {
    let available = data.len().saturating_sub(position);
    if available < 32 || position > data.len() {
        return Err(AbiError::new(
            "InsufficientDataBytes",
            format!("Tried to read 32 bytes, only got {available} bytes."),
        ));
    }
    Ok(&data[position..position + 32])
}

fn read_offset(data: &[u8], position: usize) -> Decoded<U256> {
    Ok(U256::from_be_slice(read_word(data, position)?))
}

/// `TupleDecoder.validate_pointers` / `BaseArrayDecoder.validate_pointers` bounds check.
fn check_pointer(data: &[u8], location: usize, base: usize, offset: U256, end_of_offsets: U256, container: &str) -> Decoded<()> {
    // Offsets are relative to the start of the container (the tuple or the array's
    // element area), while the error names the absolute position of the offset word.
    let indicated = U256::from(base) + offset;
    if indicated < end_of_offsets || indicated >= U256::from(data.len()) {
        return Err(AbiError::new(
            "InvalidPointer",
            format!("Invalid pointer in {container} at location {location} in payload"),
        ));
    }
    Ok(())
}

fn decode_static(abi_type: &AbiType, data: &[u8], position: usize) -> Decoded<AbiValue> {
    let word = read_word(data, position)?;
    match abi_type {
        AbiType::Bool => {
            if word[..31].iter().any(|byte| *byte != 0) {
                return Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Padding bytes were not empty: {}", bytes_repr(&word[..31])),
                ));
            }
            match word[31] {
                0 => Ok(AbiValue::Bool(false)),
                1 => Ok(AbiValue::Bool(true)),
                other => Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Boolean must be either 0x0 or 0x1.  Got: {}", bytes_repr(&[other])),
                )),
            }
        }
        AbiType::Uint(bits) => {
            let padding = 32 - bits / 8;
            if word[..padding].iter().any(|byte| *byte != 0) {
                return Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Padding bytes were not empty: {}", bytes_repr(&word[..padding])),
                ));
            }
            Ok(AbiValue::Uint(U256::from_be_slice(&word[padding..])))
        }
        AbiType::Int(bits) => {
            let padding = 32 - bits / 8;
            let value_bytes = &word[padding..];
            let negative = value_bytes[0] & 0x80 != 0;
            let expected = if negative { 0xff } else { 0x00 };
            if word[..padding].iter().any(|byte| *byte != expected) {
                return Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Padding bytes were not empty: {}", bytes_repr(&word[..padding])),
                ));
            }
            let mut value = U256::from_be_slice(value_bytes);
            if negative {
                let mask = (U256::from(1u8) << (bits - 1)) - U256::from(1u8);
                value = value | !mask;
            }
            Ok(AbiValue::Int(value, *bits))
        }
        AbiType::Address => {
            if word[..12].iter().any(|byte| *byte != 0) {
                return Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Padding bytes were not empty: {}", bytes_repr(&word[..12])),
                ));
            }
            let mut bytes = [0u8; 20];
            bytes.copy_from_slice(&word[12..]);
            Ok(AbiValue::Address(bytes))
        }
        AbiType::FixedBytes(size) => {
            if word[*size..].iter().any(|byte| *byte != 0) {
                return Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Padding bytes were not empty: {}", bytes_repr(&word[*size..])),
                ));
            }
            Ok(AbiValue::FixedBytes(word[..*size].to_vec()))
        }
        other => Err(AbiError::new("TypeError", format!("unsupported static type {other:?}"))),
    }
}

fn decode_dynamic(abi_type: &AbiType, data: &[u8], position: usize) -> Decoded<AbiValue> {
    match abi_type {
        AbiType::Bytes | AbiType::String => {
            let length_word = read_word(data, position)?;
            let length = U256::from_be_slice(length_word);
            let padded = length
                .checked_add(U256::from(31u8))
                .map(|value| value / U256::from(32u8) * U256::from(32u8))
                .unwrap_or(U256::MAX);
            let body = position + 32;
            let available = data.len().saturating_sub(body);
            if padded > U256::from(available) {
                return Err(AbiError::new(
                    "InsufficientDataBytes",
                    format!("Tried to read {padded} bytes, only got {available} bytes"),
                ));
            }
            let padded: usize = padded.try_into().map_err(|_| AbiError::new("InsufficientDataBytes", "length does not fit memory"))?;
            let length: usize = length.try_into().map_err(|_| AbiError::new("InsufficientDataBytes", "length does not fit memory"))?;
            let bytes = &data[body..body + padded];
            if bytes[length..].iter().any(|byte| *byte != 0) {
                return Err(AbiError::new(
                    "NonEmptyPaddingBytes",
                    format!("Padding bytes were not empty: {}", bytes_repr(&bytes[length..])),
                ));
            }
            let value = &bytes[..length];
            if matches!(abi_type, AbiType::Bytes) {
                return Ok(AbiValue::Bytes(value.to_vec()));
            }
            match std::str::from_utf8(value) {
                Ok(text) => Ok(AbiValue::Text(text.to_string())),
                Err(_) => Err(AbiError::new("UnicodeDecodeError", utf8_error_message(value))),
            }
        }
        AbiType::Array(element) => {
            let length = U256::from_be_slice(read_word(data, position)?);
            let base = position + 32;
            let available_words = data.len().saturating_sub(base) / 32;
            let cap = available_words.saturating_add(1);
            let length_usize = usize::try_from(length).unwrap_or(usize::MAX);
            if element.is_dynamic() {
                // Python validates every pointer against the full declared length first;
                // a huge length therefore points the end of the offset table past the
                // data and the first pointer is rejected rather than read past the end.
                let end_of_offsets = U256::from(base) + U256::from(32u8) * length;
                let mut index = 0usize;
                while index < length_usize && index < cap {
                    let head = base + index * 32;
                    let offset = read_offset(data, head)?;
                    check_pointer(data, head, base, offset, end_of_offsets, "array")?;
                    index += 1;
                }
                let mut items = Vec::new();
                let mut index = 0usize;
                while index < length_usize && index < cap {
                    let head = base + index * 32;
                    let offset = read_offset(data, head)?;
                    let start = base + usize::try_from(offset).expect("validated pointer fits");
                    items.push(decode_dynamic(element, data, start)?);
                    index += 1;
                }
                Ok(AbiValue::Array(items))
            } else {
                let mut items = Vec::new();
                let mut index = 0usize;
                while index < length_usize && index < cap {
                    items.push(decode_static(element, data, base + index * 32)?);
                    index += 1;
                }
                Ok(AbiValue::Array(items))
            }
        }
        other => Err(AbiError::new("TypeError", format!("unsupported dynamic type {other:?}"))),
    }
}
