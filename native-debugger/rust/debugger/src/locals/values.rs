//! The decoding half: a stack word plus a type becomes a value.
//!
//! Ported from `src/chasm_debugger/locals/values.py`. Nothing here guesses. A local
//! whose slot was never observed, or that is outside its scope, reports `<unavailable>`
//! with a reason: a plausible wrong number is worse than a gap.
//!
//! ABI payloads are held as JSON-safe values: `bool` stays a JSON boolean, an
//! address/string/bytes becomes a string, and an integer becomes its decimal string,
//! because a 256-bit word does not fit a JSON number. Arrays recurse.

use revm::primitives::U256;
use serde_json::Value;

use super::index::LocalVar;
use super::layout::{base_type, is_value_type};

/// Reads `size` bytes of EVM memory starting at `start`. Unwritten memory must read as
/// zero, as it does on chain; a read past the end returns zeros rather than failing.
pub type MemoryReader<'a> = &'a dyn Fn(usize, usize) -> Vec<u8>;

const ETHER: u128 = 1_000_000_000_000_000_000;
const ETHER_FLOOR: u128 = 1_000_000_000_000_000;
const ETHER_CEILING: u128 = 1_000_000_000_000_000_000_000_000_000;

/// One row of `info locals`.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalValue {
    pub name: String,
    pub type_label: String,
    pub display: String,
    pub available: bool,
    pub reason: String,
    pub kind: String,
    /// Set when the value can be handed to the evaluator as a function argument.
    pub abi_type: String,
    pub abi_value: Option<Value>,
    pub words: Vec<U256>,
    /// Absolute stack position of the first word, counted from the bottom as Python's
    /// frame-local code does.
    pub position: Option<i64>,
    /// True only when the stack word *is* the value. A memory or calldata local holds a
    /// pointer, so writing its slot corrupts the reference instead of changing the value.
    pub writable: bool,
}

impl LocalValue {
    pub fn bindable(&self) -> bool {
        self.available && !self.name.is_empty() && !self.abi_type.is_empty()
    }
}

/// `int.to_bytes(32, "big")`: the word as solc laid it out on the stack.
fn word_bytes(value: U256) -> [u8; 32] {
    value.to_be_bytes::<32>()
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Ether-format a plausible wei amount, exactly as the Python frontend does.
fn format_int(value: U256, type_label: &str) -> String {
    if type_label.starts_with("uint") && value >= U256::from(ETHER_FLOOR) && value < U256::from(ETHER_CEILING) {
        let ether = U256::from(ETHER);
        let whole = value / ether;
        let fraction = value % ether;
        if fraction.is_zero() {
            return format!("{value} ({whole} ether)");
        }
        // Python divides the int by 10**18 with a correctly rounded big-int division, not
        // by converting both to doubles first; the port has to round the same way.
        return format!("{value} ({:.6} ether)", ether_float(value));
    }
    value.to_string()
}

/// The double nearest to `value / 10**18`, rounded once, half to even.
///
/// The value is always in the ether format band (`[10**15, 10**27)`), so the quotient is
/// in `[0.001, 10**9)` and a normal, non-subnormal double decides every case. Scaling by
/// 2**64 leaves at least 55 significant bits to round a 53-bit significand from.
fn ether_float(value: U256) -> f64 {
    let (scaled, remainder) = (value << 64usize).div_rem(U256::from(ETHER));
    let bits = scaled.bit_len();
    let mut shift = bits - 53;
    let mut significand = scaled >> shift;

    let guard = scaled.bit(shift - 1);
    let lower_mask = (U256::from(1u8) << (shift - 1)) - U256::from(1u8);
    let sticky = !(scaled & lower_mask).is_zero() || !remainder.is_zero();
    if guard && (sticky || significand.bit(0)) {
        significand += U256::from(1u8);
        if significand.bit_len() > 53 {
            // Rounding carried into a new binade.
            significand >>= 1;
            shift += 1;
        }
    }

    // candidate = significand * 2**(shift - 64), with significand's high bit at 2**52.
    let biased_exponent = (shift + 1011) as u64;
    let mantissa = significand.to::<u64>() - (1u64 << 52);
    f64::from_bits((biased_exponent << 52) | mantissa)
}

/// `(display, abi_type, json-safe value)` for a type that lives entirely in one word.
pub fn decode_value_type(word: U256, type_string: &str) -> (String, String, Value) {
    let base = base_type(type_string);
    let raw = word_bytes(word);
    if base == "bool" {
        let value = !word.is_zero();
        return (if value { "true".to_string() } else { "false".to_string() }, "bool".to_string(), Value::Bool(value));
    }
    if base == "address" || base == "address payable" || base.starts_with("contract ") {
        let address = format!("0x{}", hex_lower(&raw[12..]));
        return (address.clone(), "address".to_string(), Value::String(address));
    }
    if let Some(size) = fixed_bytes_size(&base) {
        // bytesN is left-aligned on the stack.
        let shown = format!("0x{}", hex_lower(&raw[..size]));
        return (shown.clone(), base.clone(), Value::String(shown));
    }
    if base.starts_with("enum ") {
        let value = word.to_string();
        return (value.clone(), "uint256".to_string(), Value::String(value));
    }
    if base.starts_with("int") && !base.starts_with("uint") {
        let signed = signed_decimal(word);
        let width = base.strip_prefix("int").filter(|width| !width.is_empty()).unwrap_or("256");
        return (signed.clone(), format!("int{width}"), Value::String(signed));
    }
    let width = if base.starts_with("uint") {
        let rest = base.strip_prefix("uint").unwrap_or("");
        if rest.is_empty() { "256" } else { rest }
    } else {
        "256"
    };
    (format_int(word, &base), format!("uint{width}"), Value::String(word.to_string()))
}

/// The regex `bytes([1-9]|[12][0-9]|3[0-2])`: canonical fixed-bytes widths only.
fn fixed_bytes_size(base: &str) -> Option<usize> {
    let digits = base.strip_prefix("bytes")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let size = digits.parse::<usize>().ok()?;
    (1..=32).contains(&size).then_some(size)
}

/// `int.from_bytes(word, "big", signed=True)` as decimal text.
fn signed_decimal(word: U256) -> String {
    let raw = word_bytes(word);
    if raw[0] & 0x80 == 0 {
        return word.to_string();
    }
    let magnitude = (!word).wrapping_add(U256::from(1u8));
    format!("-{magnitude}")
}

/// Python integers index memory directly; a word too large for `usize` can only point
/// past every real memory, where a conforming reader returns zeros.
fn as_index(value: U256) -> usize {
    if value > U256::from(usize::MAX as u64) {
        usize::MAX
    } else {
        value.to::<u64>() as usize
    }
}

fn add_offset(value: U256, offset: usize) -> U256 {
    value.saturating_add(U256::from(offset as u64))
}

fn read_word(read: MemoryReader<'_>, pointer: U256) -> U256 {
    U256::from_be_slice(&read(as_index(pointer), 32))
}

fn read_memory_bytes(read: MemoryReader<'_>, pointer: U256) -> Result<Vec<u8>, String> {
    let length = read_word(read, pointer);
    if length > U256::from(1u64 << 20) {
        // A pointer into uninitialised memory, not a real string.
        return Err(format!("implausible length {length}"));
    }
    Ok(read(as_index(add_offset(pointer, 32)), length.to::<usize>()))
}

/// Decode a memory reference type by following its pointer.
///
/// Solidity's memory layout is uniform: a dynamic array/string is a length word followed
/// by elements; a struct/fixed array is its members in order; every member is one word
/// holding either a value or another pointer.
fn decode_memory(
    read: MemoryReader<'_>,
    pointer: U256,
    type_string: &str,
    depth: usize,
) -> Result<(String, String, Value), String> {
    let base = base_type(type_string);
    if depth > 3 {
        return Err("nested too deeply to display".to_string());
    }

    if base == "string" || base == "bytes" {
        let data = read_memory_bytes(read, pointer)?;
        if base == "string" {
            if let Ok(text) = std::str::from_utf8(&data) {
                return Ok((format!("\"{text}\""), "string".to_string(), Value::String(text.to_string())));
            }
        }
        let shown = format!("0x{}", hex_lower(&data));
        return Ok((shown.clone(), "bytes".to_string(), Value::String(shown)));
    }

    if let Some((element, fixed)) = split_array(&base) {
        let element = element.trim();
        let element_is_value = is_value_type(element);
        let (count, base_pointer) = if fixed.is_empty() {
            let count = read_word(read, pointer);
            if count > U256::from(256u64) {
                return Err(format!("{count} elements is too many to display"));
            }
            (count.to::<usize>(), add_offset(pointer, 32))
        } else {
            let count = match fixed_array_count(fixed) {
                Ok(count) => count,
                Err(count) => return Err(format!("{count} elements is too many to display")),
            };
            (count, pointer)
        };
        let mut displays = Vec::with_capacity(count);
        let mut values = Vec::with_capacity(count);
        for index in 0..count {
            let word = read_word(read, add_offset(base_pointer, 32 * index));
            if element_is_value {
                let (shown, _, value) = decode_value_type(word, element);
                displays.push(shown);
                values.push(value);
            } else {
                let (shown, _, value) = decode_memory(read, word, element, depth + 1)?;
                displays.push(shown);
                values.push(value);
            }
        }
        let abi_element = if element_is_value { decode_value_type(U256::ZERO, element).1 } else { String::new() };
        let suffix = if fixed.is_empty() { "[]".to_string() } else { format!("[{fixed}]") };
        let abi_type = if abi_element.is_empty() { String::new() } else { format!("{abi_element}{suffix}") };
        return Ok((format!("[{count} items] [{}]", displays.join(", ")), abi_type, Value::Array(values)));
    }

    Err(format!("cannot decode {base} from memory yet"))
}

/// The regex `(.+)\[(\d*)\]`, split into element type and the literal fixed size.
fn split_array(base: &str) -> Option<(&str, &str)> {
    if !base.ends_with(']') {
        return None;
    }
    let open = base.rfind('[')?;
    let element = &base[..open];
    if element.is_empty() {
        return None;
    }
    let fixed = &base[open + 1..base.len() - 1];
    if !fixed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((element, fixed))
}

/// `int(fixed)` for a `\d*` size. A size too large for a machine word is still just a
/// decimal string, so the "too many to display" error says exactly what Python's would.
fn fixed_array_count(fixed: &str) -> Result<usize, String> {
    let normalized = fixed.trim_start_matches('0');
    let normalized = if normalized.is_empty() { "0" } else { normalized };
    if normalized.len() > 3 || (normalized.len() == 3 && normalized > "256") {
        return Err(normalized.to_string());
    }
    Ok(normalized.parse::<usize>().unwrap_or(0))
}

/// Turn the raw stack words of one local into a displayable, bindable value.
pub fn read_local(var: &LocalVar, words: &[U256], read_memory: MemoryReader<'_>) -> LocalValue {
    let name = if var.name.is_empty() { format!("<{}>", var.kind) } else { var.name.clone() };
    let label = var.display_type();

    if var.location == "storage" {
        let slot = words[0];
        let shown = if slot > U256::from(0xFFFFu64) { format!("0x{slot:x}") } else { slot.to_string() };
        return LocalValue {
            name,
            type_label: label,
            display: format!("<storage pointer -> slot {shown}>"),
            available: true,
            reason: "storage pointers are not dereferenced; index the state variable instead".to_string(),
            kind: var.kind.clone(),
            abi_type: String::new(),
            abi_value: None,
            words: words.to_vec(),
            position: None,
            writable: false,
        };
    }

    if var.location == "calldata" {
        let references = words.iter().map(|word| format!("0x{word:x}")).collect::<Vec<_>>().join(", ");
        return LocalValue {
            name,
            type_label: label,
            display: format!("<calldata reference: {references}>"),
            available: true,
            reason: "calldata references are not decoded; `info args` decodes the call's arguments".to_string(),
            kind: var.kind.clone(),
            abi_type: String::new(),
            abi_value: None,
            words: words.to_vec(),
            position: None,
            writable: false,
        };
    }

    if is_value_type(&var.type_string) {
        let (display, abi_type, abi_value) = decode_value_type(words[0], &var.type_string);
        return LocalValue {
            name,
            type_label: label,
            display,
            available: true,
            reason: String::new(),
            kind: var.kind.clone(),
            abi_type,
            abi_value: Some(abi_value),
            words: words.to_vec(),
            position: None,
            writable: true,
        };
    }

    if var.location == "memory" {
        return match decode_memory(read_memory, words[0], &var.type_string, 0) {
            Ok((display, abi_type, abi_value)) => LocalValue {
                name,
                type_label: label,
                display,
                available: true,
                reason: String::new(),
                kind: var.kind.clone(),
                abi_type,
                abi_value: Some(abi_value),
                words: words.to_vec(),
                position: None,
                writable: false,
            },
            Err(reason) => LocalValue {
                name,
                type_label: label,
                display: "<unavailable>".to_string(),
                available: false,
                reason,
                kind: var.kind.clone(),
                abi_type: String::new(),
                abi_value: None,
                words: words.to_vec(),
                position: None,
                writable: false,
            },
        };
    }

    LocalValue {
        name,
        type_label: label.clone(),
        display: "<unavailable>".to_string(),
        available: false,
        reason: format!("no decoder for {label}"),
        kind: var.kind.clone(),
        abi_type: String::new(),
        abi_value: None,
        words: words.to_vec(),
        position: None,
        writable: false,
    }
}
