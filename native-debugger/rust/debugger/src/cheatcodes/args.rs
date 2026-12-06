//! Parsing and encoding cheat arguments typed at the prompt.
//!
//! Ported from `src/chasm_debugger/cheatcodes/args.py`. An argument is either a plain
//! literal (an integer, `1 ether`, a 0x address or bytes value, `true`/`false`, a
//! quoted string) or a Solidity expression the caller already evaluated. An evaluated
//! argument carries solc's ABI type and picks the overload directly; a literal is
//! ranked against the declared types.

use num_bigint::{BigInt, Sign};
use revm::primitives::U256;

use crate::abi::{AbiType, AbiValue};

use super::abi as strict_abi;
use super::registry::{CheatError, CheatSpec, spec_by_name, specs_by_name};
use super::util::{address_array, bigint_from_word, bytes_repr, canonical_address, fromhex, hex_lower, int_base, str_repr, word_from_bigint};

const ETHER_UNITS: [(&str, u64); 5] = [
    ("wei", 1),
    ("gwei", 1_000_000_000),
    ("szabo", 1_000_000_000_000),
    ("finney", 1_000_000_000_000_000),
    ("ether", 1_000_000_000_000_000_000),
];

/// Rank for a declared type that does not match solc's type for the argument at all.
const MISMATCH: u32 = 50;

/// One argument value, in the shapes `args.py` passes around as plain Python values: a
/// literal is a bool, int or str; an evaluated expression may also be `bytes`, a tuple
/// (an array) or `None` (a void call).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgValue {
    Bool(bool),
    Int(BigInt),
    Text(String),
    Bytes(Vec<u8>),
    List(Vec<ArgValue>),
    None,
}

impl ArgValue {
    /// Python's `repr(value)`.
    fn repr(&self) -> String {
        match self {
            ArgValue::Text(text) => str_repr(text),
            other => other.render(),
        }
    }

    /// Python's `str(value)`.
    fn render(&self) -> String {
        match self {
            ArgValue::Bool(true) => "True".to_string(),
            ArgValue::Bool(false) => "False".to_string(),
            ArgValue::Int(value) => value.to_string(),
            ArgValue::Text(text) => text.clone(),
            ArgValue::Bytes(bytes) => bytes_repr(bytes),
            ArgValue::List(items) if items.len() == 1 => format!("({},)", items[0].repr()),
            ArgValue::List(items) => format!("({})", items.iter().map(ArgValue::repr).collect::<Vec<_>>().join(", ")),
            ArgValue::None => "None".to_string(),
        }
    }

    /// `isinstance(value, int)`, which a bool also is.
    fn as_int(&self) -> Option<BigInt> {
        match self {
            ArgValue::Int(number) => Some(number.clone()),
            ArgValue::Bool(flag) => Some(BigInt::from(u8::from(*flag))),
            _ => None,
        }
    }
}

/// One argument on its way into a cheat call.
///
/// `abi_type` is set only when solc typed the argument (an evaluated Solidity
/// expression); a literal leaves it `None` and is ranked against the declared types
/// instead. `text` and `note` exist for the error message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheatArg {
    pub value: ArgValue,
    /// solc's ABI type text, as the evaluator reports it (`""` for a void call).
    pub abi_type: Option<String>,
    pub text: String,
    pub note: String,
}

impl CheatArg {
    pub fn plain(value: ArgValue) -> Self {
        Self { value, abi_type: None, text: String::new(), note: String::new() }
    }

    /// A literal as `_cheat_arg` builds it: the typed text kept for the error message.
    pub fn literal(value: ArgValue, text: impl Into<String>, note: impl Into<String>) -> Self {
        Self { value, abi_type: None, text: text.into(), note: note.into() }
    }

    pub fn typed(value: ArgValue, abi_type: impl Into<String>, text: impl Into<String>, note: impl Into<String>) -> Self {
        Self { value, abi_type: Some(abi_type.into()), text: text.into(), note: note.into() }
    }

    pub fn shown(&self) -> String {
        if self.text.is_empty() { self.value.render() } else { self.text.clone() }
    }
}

/// One prompt literal, or `None` if the text is not one.
fn parse_literal(text: &str) -> Option<ArgValue> {
    let text = crate::commands::parsing::python_strip(text);
    let quoted = (text.starts_with('"') && text.ends_with('"')) || (text.starts_with('\'') && text.ends_with('\''));
    if quoted {
        let inner = if text.len() >= 2 { &text[1..text.len() - 1] } else { "" };
        return Some(ArgValue::Text(inner.to_string()));
    }
    let lowered = text.to_lowercase();
    for (unit, multiplier) in ETHER_UNITS {
        if lowered.ends_with(unit) {
            let head = crate::commands::parsing::python_strip(&lowered[..lowered.len() - unit.len()]);
            let digits = head.replace('_', "");
            if !digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit()) {
                if let Ok(value) = digits.parse::<BigInt>() {
                    return Some(ArgValue::Int(value * BigInt::from(multiplier)));
                }
            }
        }
    }
    if text.starts_with("0x") || text.starts_with("0X") {
        return Some(ArgValue::Text(text.to_string()));
    }
    if lowered == "true" {
        return Some(ArgValue::Bool(true));
    }
    if lowered == "false" {
        return Some(ArgValue::Bool(false));
    }
    int_base(text, 10).ok().map(ArgValue::Int)
}

/// Parse one interactive argument: `1 ether`, an address/bytes hex, an int, or a quoted
/// string. Text that is none of those comes back unchanged.
pub fn parse_cheat_arg(text: &str) -> ArgValue {
    parse_literal(text).unwrap_or_else(|| ArgValue::Text(crate::commands::parsing::python_strip(text).to_string()))
}

/// Whether the text is a prompt literal. If it is not, it may be Solidity.
pub fn is_cheat_literal(text: &str) -> bool {
    parse_literal(text).is_some()
}

/// Zero-pad a short hex literal to 20 bytes, as Solidity's `address(0xcafe)` does.
fn as_address(text: &str) -> String {
    if text.to_lowercase().starts_with("0x") && text.len() < 42 {
        format!("0x{:0>40}", &text[2..])
    } else {
        text.to_string()
    }
}

/// `bytes.fromhex` after an optional `0x`.
fn hex_payload(text: &str) -> Result<Vec<u8>, String> {
    fromhex(if text.to_lowercase().starts_with("0x") { &text[2..] } else { text })
}

/// `int(value)` for a non-str value: a bool is an int, `bytes` parse as ASCII decimal.
fn python_int(value: &ArgValue) -> Result<BigInt, String> {
    match value {
        ArgValue::Bytes(bytes) => {
            // CPython strips ASCII whitespace from bytes, then reads a base-10 literal.
            let text = std::str::from_utf8(bytes).ok().filter(|text| text.is_ascii()).ok_or("invalid literal for int()")?;
            let trimmed = text.trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
            if !trimmed.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'_' | b'+' | b'-')) {
                return Err("invalid literal for int()".to_string());
            }
            int_base(trimmed, 10)
        }
        other => other.as_int().ok_or_else(|| format!("int() argument must not be {}", other.repr())),
    }
}

/// `bytes(value)` for a non-str value.
fn python_bytes(value: &ArgValue) -> Result<Vec<u8>, String> {
    match value {
        ArgValue::Bytes(bytes) => Ok(bytes.clone()),
        // `bytes(n)` is n zero bytes; Python's allocation fails long before 2**32.
        ArgValue::Int(_) | ArgValue::Bool(_) => {
            let count = value.as_int().and_then(|number| u32::try_from(number).ok()).ok_or("negative or oversized count")?;
            Ok(vec![0u8; count as usize])
        }
        ArgValue::List(items) => items.iter().map(|item| item.as_int().and_then(|number| u8::try_from(number).ok()).ok_or_else(|| "bytes must be in range(0, 256)".to_string())).collect(),
        _ => Err(format!("cannot convert {} to bytes", value.repr())),
    }
}

/// `_coerce`: the Python value the declared type turns the argument into. Types it does
/// not know (arrays, `uint32`'s siblings aside) pass the value through for eth_abi.
fn coerce(abi_type: &str, value: &ArgValue) -> Result<ArgValue, String> {
    if abi_type.starts_with("uint") || abi_type.starts_with("int") {
        return match value {
            ArgValue::Text(text) => int_base(text, if text.to_lowercase().starts_with("0x") { 16 } else { 10 }).map(ArgValue::Int),
            other => python_int(other).map(ArgValue::Int),
        };
    }
    match abi_type {
        // Not `bool(value)`: a mistyped name must not become `true`.
        "bool" => match value {
            ArgValue::Bool(flag) => Ok(ArgValue::Bool(*flag)),
            ArgValue::Int(number) if *number == BigInt::from(0) => Ok(ArgValue::Bool(false)),
            ArgValue::Int(number) if *number == BigInt::from(1) => Ok(ArgValue::Bool(true)),
            _ => Err(format!("{} is not a bool", value.repr())),
        },
        "address" => match value {
            ArgValue::Text(text) => Ok(ArgValue::Bytes(address_array(canonical_address(&as_address(text))?).to_vec())),
            other => Ok(other.clone()),
        },
        "bytes32" => match value {
            ArgValue::Int(_) | ArgValue::Bool(_) => {
                let number = value.as_int().unwrap_or_default();
                if number.sign() == Sign::Minus || number.magnitude().bits() > 256 {
                    return Err("int too big to convert".to_string());
                }
                let raw = number.magnitude().to_bytes_be();
                let mut bytes = vec![0u8; 32];
                if number.sign() != Sign::NoSign {
                    bytes[32 - raw.len()..].copy_from_slice(&raw);
                }
                Ok(ArgValue::Bytes(bytes))
            }
            ArgValue::Text(text) => hex_payload(text).map(ArgValue::Bytes),
            // `bytes(value).rjust(32, b"\x00")`: short values are right-aligned.
            other => {
                let bytes = python_bytes(other)?;
                let mut padded = vec![0u8; 32usize.saturating_sub(bytes.len())];
                padded.extend(bytes);
                Ok(ArgValue::Bytes(padded))
            }
        },
        "bytes" => match value {
            ArgValue::Text(text) => hex_payload(text).map(ArgValue::Bytes),
            other => python_bytes(other).map(ArgValue::Bytes),
        },
        "string" => match value {
            ArgValue::Text(text) => Ok(ArgValue::Text(text.clone())),
            _ => Err(format!("{} is not a string", value.repr())),
        },
        _ => Ok(value.clone()),
    }
}

/// eth_abi's `validate_value` for one coerced value, giving the value it encodes.
fn encodable(abi_type: &AbiType, value: &ArgValue) -> Result<AbiValue, ()> {
    match (abi_type, value) {
        (AbiType::Uint(bits), ArgValue::Int(number)) => {
            if number.sign() == Sign::Minus || number.magnitude().bits() > *bits as u64 {
                return Err(());
            }
            Ok(AbiValue::Uint(U256::from_be_slice(&number.magnitude().to_bytes_be())))
        }
        (AbiType::Int(bits), ArgValue::Int(number)) => {
            let limit = BigInt::from(1u8) << (bits - 1);
            if *number < -limit.clone() || *number >= limit {
                return Err(());
            }
            Ok(AbiValue::Int(word_from_bigint(number), *bits))
        }
        (AbiType::Bool, ArgValue::Bool(flag)) => Ok(AbiValue::Bool(*flag)),
        (AbiType::Address, ArgValue::Bytes(bytes)) if bytes.len() == 20 => Ok(AbiValue::Address(bytes.as_slice().try_into().map_err(|_| ())?)),
        // `is_hex_address`: `(0x)?[0-9a-f]{40}`, case-insensitive.
        (AbiType::Address, ArgValue::Text(text)) => {
            let digits = if text.to_lowercase().starts_with("0x") { &text[2..] } else { text.as_str() };
            if digits.len() != 40 || !digits.chars().all(|character| character.is_ascii_hexdigit()) {
                return Err(());
            }
            canonical_address(digits).map(|address| AbiValue::Address(address_array(address))).map_err(|_| ())
        }
        (AbiType::FixedBytes(size), ArgValue::Bytes(bytes)) if bytes.len() <= *size => {
            let mut padded = bytes.clone();
            padded.resize(*size, 0);
            Ok(AbiValue::FixedBytes(padded))
        }
        (AbiType::Bytes, ArgValue::Bytes(bytes)) => Ok(AbiValue::Bytes(bytes.clone())),
        (AbiType::String, ArgValue::Text(text)) => Ok(AbiValue::Text(text.clone())),
        (AbiType::Array(inner), ArgValue::List(items)) => items.iter().map(|item| encodable(inner, item)).collect::<Result<_, _>>().map(AbiValue::Array),
        (AbiType::FixedArray(inner, length), ArgValue::List(items)) if items.len() == *length => {
            items.iter().map(|item| encodable(inner, item)).collect::<Result<_, _>>().map(AbiValue::Array)
        }
        _ => Err(()),
    }
}

fn abi_name(abi_type: &AbiType) -> String {
    match abi_type {
        AbiType::Uint(bits) => format!("uint{bits}"),
        AbiType::Int(bits) => format!("int{bits}"),
        AbiType::Bool => "bool".to_string(),
        AbiType::Address => "address".to_string(),
        AbiType::FixedBytes(size) => format!("bytes{size}"),
        AbiType::Bytes => "bytes".to_string(),
        AbiType::String => "string".to_string(),
        AbiType::Array(inner) => format!("{}[]", abi_name(inner)),
        AbiType::FixedArray(inner, length) => format!("{}[{length}]", abi_name(inner)),
        AbiType::Tuple(members) => format!("({})", members.iter().map(abi_name).collect::<Vec<_>>().join(",")),
    }
}

/// Types that differ only in width, so `uint8` still fits a `uint256` parameter.
fn abi_family(abi_type: &str) -> String {
    if let Some(inner) = abi_type.strip_suffix("[]") {
        return format!("{}[]", abi_family(inner));
    }
    if abi_type.starts_with("uint") {
        "uint".to_string()
    } else if abi_type.starts_with("int") {
        "int".to_string()
    } else if abi_type == "bytes" {
        "bytes".to_string()
    } else if abi_type.starts_with("bytes") {
        "bytes32".to_string()
    } else {
        abi_type.to_string()
    }
}

/// How well a declared parameter type suits one argument; lower is better.
fn type_rank(abi_type: &AbiType, arg: &CheatArg) -> u32 {
    let name = abi_name(abi_type);
    if let Some(typed) = &arg.abi_type {
        if name == *typed {
            return 0;
        }
        return if abi_family(&name) == abi_family(typed) { 1 } else { MISMATCH };
    }
    let order: Vec<&str> = match &arg.value {
        ArgValue::Bool(_) => vec!["bool", "uint256", "int256", "bytes32", "string"],
        ArgValue::Int(number) => {
            let head = if number.sign() == Sign::Minus { "int256" } else { "uint256" };
            vec![head, "int256", "bytes32", "bool", "string"]
        }
        ArgValue::Text(text) if text.to_lowercase().starts_with("0x") => {
            if text.len() == 42 {
                vec!["address", "bytes32", "bytes", "uint256", "string"]
            } else {
                vec!["bytes32", "bytes", "uint256", "address", "string"]
            }
        }
        _ => vec!["string", "bytes"],
    };
    match order.iter().position(|candidate| *candidate == name.as_str()) {
        Some(index) => index as u32,
        None => order.len() as u32,
    }
}

/// Why one overload turned an argument down, kept for the error message.
struct Rejection {
    spec: &'static CheatSpec,
    index: usize,
    arg: CheatArg,
    abi_type: String,
}

fn coerce_all(spec: &'static CheatSpec, args: &[CheatArg]) -> Result<Vec<ArgValue>, (usize, String)> {
    let mut coerced = Vec::with_capacity(args.len());
    for (index, (abi_type, arg)) in spec.arg_types.iter().zip(args).enumerate() {
        match coerce(&abi_name(abi_type), &arg.value) {
            Ok(value) => coerced.push(value),
            Err(_) => return Err((index, abi_name(abi_type))),
        }
    }
    Ok(coerced)
}

fn overload_error(name: &str, rejections: &[Rejection]) -> CheatError {
    let best = &rejections[0];
    let mut message = format!("vm.{name}: argument {} ({}) is not a valid {}", best.index + 1, best.arg.shown(), best.abi_type);
    if !best.arg.note.is_empty() {
        message.push_str(&format!(" ({})", best.arg.note));
    }
    if rejections.len() > 1 {
        message.push_str(&format!("; closest of {} overloads is vm.{}", rejections.len(), best.spec.signature));
    }
    CheatError::new(message)
}

fn select_overload(name: &str, args: &[CheatArg]) -> Result<(&'static CheatSpec, Vec<AbiValue>), CheatError> {
    let candidates = specs_by_name(name);
    if candidates.is_empty() {
        return Err(CheatError::new(format!("unknown or unimplemented cheatcode: vm.{name}")));
    }
    let mut fitting: Vec<&'static CheatSpec> = candidates.into_iter().filter(|spec| spec.arg_types.len() == args.len()).collect();
    if fitting.is_empty() {
        let mut arities: Vec<usize> = specs_by_name(name).iter().map(|spec| spec.arg_types.len()).collect();
        arities.sort_unstable();
        arities.dedup();
        let listed = arities.iter().map(usize::to_string).collect::<Vec<_>>().join(" or ");
        return Err(CheatError::new(format!("vm.{name} takes {listed} argument(s), got {}", args.len())));
    }
    fitting.sort_by_key(|spec| {
        let rank: u32 = spec.arg_types.iter().zip(args).map(|(abi_type, arg)| type_rank(abi_type, arg)).sum();
        (rank, spec.signature.clone())
    });
    let mut rejections: Vec<Rejection> = Vec::new();
    for spec in fitting {
        let outcome = match coerce_all(spec, args) {
            // Coerced but not encodable (out of range, a wrong shape inside an array):
            // Python blames the first argument.
            Ok(coerced) => match spec.arg_types.iter().zip(&coerced).map(|(abi_type, value)| encodable(abi_type, value)).collect::<Result<Vec<_>, _>>() {
                Ok(values) if crate::abi::encode(&spec.arg_types, &values).is_ok() => Ok(values),
                _ => Err((0usize, abi_name(&spec.arg_types[0]))),
            },
            Err(failure) => Err(failure),
        };
        match outcome {
            Ok(coerced) => return Ok((spec, coerced)),
            Err((index, abi_type)) => rejections.push(Rejection { spec, index, arg: args[index].clone(), abi_type }),
        }
    }
    Err(overload_error(name, &rejections))
}

/// Build the calldata (selector + ABI args) for an interactive `vm.<name>(...)`.
pub fn encode_cheat_call(name: &str, values: &[CheatArg]) -> Result<Vec<u8>, CheatError> {
    let (spec, coerced) = select_overload(name, values)?;
    let mut calldata = super::registry::selector(&spec.signature).to_vec();
    if !spec.arg_types.is_empty() {
        let encoded = crate::abi::encode(&spec.arg_types, &coerced).map_err(|message| CheatError::classed("ValueOutOfBounds", message))?;
        calldata.extend_from_slice(&encoded);
    }
    Ok(calldata)
}

/// Render a cheat's return value (load/addr/sign) for the prompt.
pub fn format_cheat_result(name: &str, output: &[u8]) -> Result<String, CheatError> {
    let Some(spec) = spec_by_name(name, None) else {
        return Ok("ok".to_string());
    };
    if spec.ret_types.is_empty() {
        return Ok("ok".to_string());
    }
    let values = strict_abi::decode(&spec.ret_types, output)?;
    Ok(values.iter().map(py_str).collect::<Vec<_>>().join(", "))
}

/// Python's `str(value)` for one decoded ABI value.
///
/// `format_cheat_result` renders a top-level bytes value with `.hex()` but a list with
/// `str()`, which prints a tuple and each `bytes` inside it as a `b'...'` repr.
fn py_str(value: &AbiValue) -> String {
    render_value(value, false)
}

fn render_value(value: &AbiValue, nested: bool) -> String {
    match value {
        AbiValue::Uint(word) => word.to_string(),
        AbiValue::Int(word, bits) => bigint_from_word(*word, *bits).to_string(),
        AbiValue::Bool(true) => "True".to_string(),
        AbiValue::Bool(false) => "False".to_string(),
        AbiValue::Address(bytes) => {
            // eth_abi hands Python a hex string, so a nested address is repr'd with quotes.
            let text = format!("0x{}", hex_lower(bytes));
            if nested { str_repr(&text) } else { text }
        }
        AbiValue::FixedBytes(bytes) | AbiValue::Bytes(bytes) => {
            if nested { bytes_repr(bytes) } else { hex_lower(bytes) }
        }
        AbiValue::Text(text) => {
            if nested { str_repr(text) } else { text.clone() }
        }
        AbiValue::Array(items) | AbiValue::Tuple(items) => {
            let rendered: Vec<String> = items.iter().map(|item| render_value(item, true)).collect();
            // Python prints a one-element tuple with a trailing comma.
            if rendered.len() == 1 { format!("({},)", rendered[0]) } else { format!("({})", rendered.join(", ")) }
        }
    }
}
