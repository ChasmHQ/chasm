//! Pure conversion and string cheats: `toString`, `parse*`, base64, case/trim/split, and
//! the CREATE / CREATE2 address computations.
//!
//! Ported from `src/chasm_debugger/cheatcodes/convert.py`. None of these touch VM state;
//! they are deterministic transforms of their arguments.

use num_bigint::{BigInt, BigUint, Sign};
use revm::primitives::{Address, U256, keccak256};

use crate::abi::AbiValue;

use super::cheats::{arg_address, arg_bytes, arg_text, arg_uint, hex_prefixed};
use super::registry::{CheatContext, CheatError, CheatSpec, handler, push};
use super::util::{CREATE2_DEPLOYER, address_array, canonical_address, checksum_address, fromhex, int_base0, rlp_create, str_repr, word_from_bigint};

fn text_arg(context: &CheatContext<'_>, index: usize) -> Result<String, CheatError> {
    arg_text(context, index)
}

fn value_error(message: impl Into<String>) -> CheatError {
    CheatError::classed("ValueError", message)
}

// ---- base64 ---------------------------------------------------------------

fn base64_encode(bytes: &[u8], url: bool) -> String {
    const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let alphabet = if url { URL } else { STANDARD };
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0] as u32;
        let second = chunk.get(1).copied().unwrap_or(0) as u32;
        let third = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (first << 16) | (second << 8) | third;
        out.push(alphabet[(triple >> 18) as usize & 0x3f] as char);
        out.push(alphabet[(triple >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(alphabet[(triple >> 6) as usize & 0x3f] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[triple as usize & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

// ---- string helpers -------------------------------------------------------

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn rounded_address(address: Address) -> AbiValue {
    AbiValue::Address(address_array(address))
}

fn unsigned(value: &BigInt) -> BigUint {
    value.magnitude().clone()
}

fn signed_value(value: &BigInt) -> AbiValue {
    AbiValue::Int(word_from_bigint(value), 256)
}

fn uint_value(value: &BigUint) -> AbiValue {
    AbiValue::Uint(U256::from_be_slice(&value.to_bytes_be()))
}

pub fn register(specs: &mut Vec<CheatSpec>) {
    // ---- toString ---------------------------------------------------------

    push(specs, "toString(address)", &["string"], "value to its string form", "toString", handler(|context| {
        let address = arg_address(context, 0)?;
        Ok(Some(vec![AbiValue::Text(checksum_address(address))]))
    }));
    push(specs, "toString(uint256)", &["string"], "value to its string form", "toString", handler(|context| {
        Ok(Some(vec![AbiValue::Text(arg_uint(context, 0)?.to_string())]))
    }));
    push(specs, "toString(int256)", &["string"], "value to its string form", "toString", handler(|context| {
        let value = super::cheats::arg_int(context, 0)?;
        Ok(Some(vec![AbiValue::Text(value.to_string())]))
    }));
    push(specs, "toString(bytes32)", &["string"], "value to its string form", "toString", handler(|context| {
        Ok(Some(vec![AbiValue::Text(hex_prefixed(&arg_bytes(context, 0)?))]))
    }));
    push(specs, "toString(bytes)", &["string"], "value to its string form", "toString", handler(|context| {
        Ok(Some(vec![AbiValue::Text(hex_prefixed(&arg_bytes(context, 0)?))]))
    }));
    push(specs, "toString(bool)", &["string"], "value to its string form", "toString", handler(|context| {
        Ok(Some(vec![AbiValue::Text(if super::cheats::arg_bool(context, 0)? { "true" } else { "false" }.to_string())]))
    }));

    // ---- parse ------------------------------------------------------------

    push(specs, "parseUint(string)", &["uint256"], "parse a string as that type", "parse", handler(|context| {
        let text = text_arg(context, 0)?;
        let value = int_base0(crate::commands::parsing::python_strip(&text)).map_err(value_error)?;
        if value.sign() == Sign::Minus {
            return Err(CheatError::classed(
                "ValueOutOfBounds",
                format!("Value `{}` of type <class 'int'> cannot be encoded by UnsignedIntegerEncoder: Cannot be encoded in 256 bits. Must be bounded between [0, 115792089237316195423570985008687907853269984665640564039457584007913129639935].", value),
            ));
        }
        Ok(Some(vec![uint_value(&unsigned(&value))]))
    }));
    push(specs, "parseInt(string)", &["int256"], "parse a string as that type", "parse", handler(|context| {
        let text = text_arg(context, 0)?;
        let value = int_base0(crate::commands::parsing::python_strip(&text)).map_err(value_error)?;
        let bound = BigInt::from(1u32) << 255;
        if value >= bound || value < -bound.clone() {
            return Err(CheatError::classed(
                "ValueOutOfBounds",
                format!("Value `{}` of type <class 'int'> cannot be encoded by SignedIntegerEncoder: Cannot be encoded in 256 bits. Must be bounded between [-57896044618658097711785492504343953926634992332820282019728792003956564819968, 57896044618658097711785492504343953926634992332820282019728792003956564819967].", value),
            ));
        }
        Ok(Some(vec![signed_value(&value)]))
    }));
    push(specs, "parseBool(string)", &["bool"], "parse a string as that type", "parse", handler(|context| {
        let text = text_arg(context, 0)?;
        let lowered = crate::commands::parsing::python_strip(&text).to_lowercase();
        if lowered != "true" && lowered != "false" {
            return Err(CheatError::new(format!("parseBool: {} is not a bool", str_repr(&text))));
        }
        Ok(Some(vec![AbiValue::Bool(lowered == "true")]))
    }));
    push(specs, "parseAddress(string)", &["address"], "parse a string as that type", "parse", handler(|context| {
        let text = text_arg(context, 0)?;
        let address = canonical_address(crate::commands::parsing::python_strip(&text)).map_err(value_error)?;
        Ok(Some(vec![rounded_address(address)]))
    }));
    push(specs, "parseBytes(string)", &["bytes"], "parse a string as that type", "parse", handler(|context| {
        let text = text_arg(context, 0)?;
        let trimmed = crate::commands::parsing::python_strip(&text);
        let digits = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
        Ok(Some(vec![AbiValue::Bytes(fromhex(digits).map_err(value_error)?)]))
    }));
    push(specs, "parseBytes32(string)", &["bytes32"], "parse a string as that type", "parse", handler(|context| {
        let text = text_arg(context, 0)?;
        let trimmed = crate::commands::parsing::python_strip(&text);
        let digits = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
        let bytes = fromhex(digits).map_err(value_error)?;
        // forge rejects any other length rather than padding.
        if bytes.len() != 32 {
            return Err(CheatError::new(format!("parseBytes32: {} is not 32 bytes", str_repr(&text))));
        }
        Ok(Some(vec![AbiValue::FixedBytes(bytes)]))
    }));

    // ---- base64 -----------------------------------------------------------

    push(specs, "toBase64(bytes)", &["string"], "standard base64 encode", "toBase64", handler(|context| {
        let bytes = arg_bytes(context, 0)?;
        Ok(Some(vec![AbiValue::Text(base64_encode(&bytes, false))]))
    }));
    push(specs, "toBase64(string)", &["string"], "standard base64 encode", "toBase64", handler(|context| {
        let text = text_arg(context, 0)?;
        Ok(Some(vec![AbiValue::Text(base64_encode(text.as_bytes(), false))]))
    }));
    push(specs, "toBase64URL(bytes)", &["string"], "url-safe base64 encode", "toBase64", handler(|context| {
        let bytes = arg_bytes(context, 0)?;
        Ok(Some(vec![AbiValue::Text(base64_encode(&bytes, true))]))
    }));
    push(specs, "toBase64URL(string)", &["string"], "url-safe base64 encode", "toBase64", handler(|context| {
        let text = text_arg(context, 0)?;
        Ok(Some(vec![AbiValue::Text(base64_encode(text.as_bytes(), true))]))
    }));

    // ---- string utilities -------------------------------------------------

    push(specs, "toLowercase(string)", &["string"], "string manipulation", "strops", handler(|context| {
        Ok(Some(vec![AbiValue::Text(text_arg(context, 0)?.to_lowercase())]))
    }));
    push(specs, "toUppercase(string)", &["string"], "string manipulation", "strops", handler(|context| {
        Ok(Some(vec![AbiValue::Text(text_arg(context, 0)?.to_uppercase())]))
    }));
    push(specs, "trim(string)", &["string"], "string manipulation", "strops", handler(|context| {
        Ok(Some(vec![AbiValue::Text(crate::commands::parsing::python_strip(&text_arg(context, 0)?).to_string())]))
    }));
    push(specs, "replace(string,string,string)", &["string"], "string manipulation", "strops", handler(|context| {
        let text = text_arg(context, 0)?;
        let from = text_arg(context, 1)?;
        let to = text_arg(context, 2)?;
        Ok(Some(vec![AbiValue::Text(text.replace(&from, &to))]))
    }));
    push(specs, "contains(string,string)", &["bool"], "string manipulation", "strops", handler(|context| {
        let haystack = text_arg(context, 0)?;
        let needle = text_arg(context, 1)?;
        Ok(Some(vec![AbiValue::Bool(haystack.contains(&needle))]))
    }));
    push(specs, "indexOf(string,string)", &["uint256"], "string manipulation", "strops", handler(|context| {
        let haystack = text_arg(context, 0)?;
        let needle = text_arg(context, 1)?;
        // A byte offset, not a character one: Solidity indexes `string` as UTF-8 bytes.
        let found = find_bytes(haystack.as_bytes(), needle.as_bytes());
        let index = match found {
            Some(index) => U256::from(index),
            // forge returns type(uint256).max when the key is absent.
            None => U256::MAX,
        };
        Ok(Some(vec![AbiValue::Uint(index)]))
    }));
    push(specs, "split(string,string)", &["string[]"], "string manipulation", "strops", handler(|context| {
        let text = text_arg(context, 0)?;
        let separator = text_arg(context, 1)?;
        if separator.is_empty() {
            return Err(value_error("empty separator"));
        }
        Ok(Some(vec![AbiValue::Array(text.split(separator.as_str()).map(|part| AbiValue::Text(part.to_string())).collect())]))
    }));

    // ---- CREATE / CREATE2 address computation -----------------------------

    push(specs, "computeCreateAddress(address,uint256)", &["address"], "the address a CREATE from (deployer, nonce) lands at", "", handler(|context| {
        let deployer = arg_address(context, 0)?;
        let nonce = arg_uint(context, 1)?;
        let mut bytes = [0u8; 20];
        bytes.copy_from_slice(deployer.as_slice());
        let hash = keccak256(rlp_create(&bytes, nonce));
        let address = Address::from_slice(&hash[12..]);
        Ok(Some(vec![rounded_address(address)]))
    }));
    push(specs, "computeCreate2Address(bytes32,bytes32,address)", &["address"], "the address a CREATE2 (salt, initCodeHash, deployer) lands at", "", handler(|context| {
        let salt = arg_bytes(context, 0)?;
        let init_code_hash = arg_bytes(context, 1)?;
        let deployer = arg_address(context, 2)?;
        Ok(Some(vec![rounded_address(create2_address(&salt, &init_code_hash, deployer))]))
    }));
    push(specs, "computeCreate2Address(bytes32,bytes32)", &["address"], "CREATE2 address using the default deterministic deployer", "", handler(|context| {
        let salt = arg_bytes(context, 0)?;
        let init_code_hash = arg_bytes(context, 1)?;
        let deployer = Address::from(CREATE2_DEPLOYER);
        Ok(Some(vec![rounded_address(create2_address(&salt, &init_code_hash, deployer))]))
    }));
}

fn create2_address(salt: &[u8], init_code_hash: &[u8], deployer: Address) -> Address {
    let mut preimage = Vec::with_capacity(85);
    preimage.push(0xff);
    preimage.extend_from_slice(deployer.as_slice());
    preimage.extend_from_slice(salt);
    preimage.extend_from_slice(init_code_hash);
    Address::from_slice(&keccak256(&preimage)[12..])
}
