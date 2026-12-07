//! The `vm.env*` family: read process environment variables into Solidity values.
//!
//! Ported from `src/chasm_debugger/cheatcodes/env.py`. Each type has a scalar form and
//! a `(name, delimiter)` array form; `envOr` returns a caller-supplied default instead
//! of reverting when the key is absent. The environment lives on the `CheatHost`, so
//! the live engine reads session writes first, then the current process environment;
//! the parity fake reads a fixed map.

use num_bigint::{BigInt, Sign};

use crate::abi::AbiValue;

use super::cheats::{arg_text, u256_from_biguint};
use super::registry::{CheatContext, CheatError, CheatSpec, handler, push};
use super::util::{canonical_address, fromhex, int_base0, str_repr};

const SOL_TYPES: [&str; 7] = ["uint256", "int256", "address", "bool", "bytes32", "bytes", "string"];

fn env_name(value: &str) -> String {
    match value {
        "uint256" => "Uint",
        "int256" => "Int",
        "address" => "Address",
        "bool" => "Bool",
        "bytes32" => "Bytes32",
        "bytes" => "Bytes",
        _ => "String",
    }
    .to_string()
}

fn read(context: &CheatContext<'_>, name: &str) -> Result<String, CheatError> {
    context.state.env_get(name).ok_or_else(|| CheatError::new(format!("environment variable {} not found", str_repr(name))))
}

fn value_error(message: impl Into<String>) -> CheatError {
    CheatError::classed("ValueError", message)
}

fn uint_bounds(value: &BigInt) -> CheatError {
    CheatError::classed(
        "ValueOutOfBounds",
        format!("Value `{}` of type <class 'int'> cannot be encoded by UnsignedIntegerEncoder: Cannot be encoded in 256 bits. Must be bounded between [0, 115792089237316195423570985008687907853269984665640564039457584007913129639935].", value),
    )
}

fn int_bounds(value: &BigInt) -> CheatError {
    CheatError::classed(
        "ValueOutOfBounds",
        format!("Value `{}` of type <class 'int'> cannot be encoded by SignedIntegerEncoder: Cannot be encoded in 256 bits. Must be bounded between [-57896044618658097711785492504343953926634992332820282019728792003956564819968, 57896044618658097711785492504343953926634992332820282019728792003956564819967].", value),
    )
}

fn parse_scalar(abi_type: &str, raw: &str) -> Result<AbiValue, CheatError> {
    let raw = crate::commands::parsing::python_strip(raw);
    match abi_type {
        "bool" => match raw.to_lowercase().as_str() {
            "true" | "1" => Ok(AbiValue::Bool(true)),
            "false" | "0" => Ok(AbiValue::Bool(false)),
            _ => Err(CheatError::new(format!("env value {} is not a bool", str_repr(raw)))),
        },
        "uint256" => {
            let value = int_base0(raw).map_err(value_error)?;
            if value.sign() == Sign::Minus || value.magnitude().bits() > 256 {
                return Err(uint_bounds(&value));
            }
            Ok(AbiValue::Uint(u256_from_biguint(value.magnitude())))
        }
        "int256" => {
            let value = int_base0(raw).map_err(value_error)?;
            let bound = BigInt::from(1u32) << 255;
            if value >= bound || value < -bound {
                return Err(int_bounds(&value));
            }
            Ok(AbiValue::Int(super::util::word_from_bigint(&value), 256))
        }
        "address" => {
            let address = canonical_address(raw).map_err(value_error)?;
            Ok(AbiValue::Address(super::util::address_array(address)))
        }
        "bytes32" => {
            let digits = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
            let bytes = fromhex(digits).map_err(value_error)?;
            if bytes.len() != 32 {
                return Err(CheatError::new(format!("env value {} is not 32 bytes", str_repr(raw))));
            }
            Ok(AbiValue::FixedBytes(bytes))
        }
        "bytes" => {
            let digits = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
            Ok(AbiValue::Bytes(fromhex(digits).map_err(value_error)?))
        }
        _ => Ok(AbiValue::Text(raw.to_string())),
    }
}

fn parse(abi_type: &str, raw: &str, delimiter: Option<&str>) -> Result<AbiValue, CheatError> {
    let Some(delimiter) = delimiter else {
        return parse_scalar(abi_type, raw);
    };
    let inner = abi_type.strip_suffix("[]").unwrap_or(abi_type);
    if delimiter.is_empty() {
        return Err(value_error("empty separator"));
    }
    let parts: Vec<&str> = if raw.is_empty() { Vec::new() } else { raw.split(delimiter).collect() };
    let mut values = Vec::with_capacity(parts.len());
    for part in parts {
        values.push(parse_scalar(inner, part)?);
    }
    Ok(AbiValue::Array(values))
}

pub fn register(specs: &mut Vec<CheatSpec>) {
    for sol_type in SOL_TYPES {
        let name = format!("env{}", env_name(sol_type));
        let scalar_doc = format!("read env var as {sol_type}");
        let array_doc = format!("read env var as {sol_type}[] split on a delimiter");
        push(specs, &format!("{name}(string)"), &[sol_type], scalar_doc, "env", handler(move |context| {
            let variable = arg_text(context, 0)?;
            let raw = read(context, &variable)?;
            Ok(Some(vec![parse_scalar(sol_type, &raw)?]))
        }));
        let array_type = format!("{sol_type}[]");
        push(specs, &format!("{name}(string,string)"), &[array_type.as_str()], array_doc, "env", handler(move |context| {
            let variable = arg_text(context, 0)?;
            let delimiter = arg_text(context, 1)?;
            let raw = read(context, &variable)?;
            Ok(Some(vec![parse(&format!("{sol_type}[]"), &raw, Some(&delimiter))?]))
        }));
    }

    push(specs, "envExists(string)", &["bool"], "whether an env var is set", "env", handler(|context| {
        let name = arg_text(context, 0)?;
        Ok(Some(vec![AbiValue::Bool(context.state.env_exists(&name))]))
    }));
    push(specs, "setEnv(string,string)", &[], "set a process env var", "env", handler(|context| {
        let name = arg_text(context, 0)?;
        let value = arg_text(context, 1)?;
        context.state.env_set(&name, &value);
        Ok(None)
    }));

    // envOr: the default's decoded value is already the right shape, so on a miss it is
    // handed straight back.
    let scalar: [(&str, &str); 7] = [
        ("envOr(string,bool)", "bool"),
        ("envOr(string,uint256)", "uint256"),
        ("envOr(string,int256)", "int256"),
        ("envOr(string,address)", "address"),
        ("envOr(string,bytes32)", "bytes32"),
        ("envOr(string,bytes)", "bytes"),
        ("envOr(string,string)", "string"),
    ];
    for (signature, abi) in scalar {
        push(specs, signature, &[abi], format!("read env {abi}, or a default"), "env", handler(move |context| {
            let name = arg_text(context, 0)?;
            match context.state.env_get(&name) {
                None => Ok(Some(vec![context.args[1].clone()])),
                Some(raw) => Ok(Some(vec![parse_scalar(abi, &raw)?])),
            }
        }));
    }

    let arrays: [(&str, &str); 7] = [
        ("envOr(string,string,bool[])", "bool[]"),
        ("envOr(string,string,uint256[])", "uint256[]"),
        ("envOr(string,string,int256[])", "int256[]"),
        ("envOr(string,string,address[])", "address[]"),
        ("envOr(string,string,bytes32[])", "bytes32[]"),
        ("envOr(string,string,bytes[])", "bytes[]"),
        ("envOr(string,string,string[])", "string[]"),
    ];
    for (signature, abi) in arrays {
        push(specs, signature, &[abi], format!("read env {abi}, or a default"), "env", handler(move |context| {
            let name = arg_text(context, 0)?;
            match context.state.env_get(&name) {
                None => Ok(Some(vec![context.args[2].clone()])),
                Some(raw) => {
                    let delimiter = arg_text(context, 1)?;
                    Ok(Some(vec![parse(abi, &raw, Some(&delimiter))?]))
                }
            }
        }));
    }
}
