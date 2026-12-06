//! Small Python-compatible helpers the cheatcodes share.
//!
//! The parity contract fixes user-visible text, and much of that text is produced by
//! Python itself: `int(text, 0)` errors, `bytes.fromhex` errors, `repr(str)`, EIP-55
//! checksums. These helpers reproduce those spellings instead of inventing new ones.

use num_bigint::{BigInt, BigUint, Sign};
use revm::primitives::{Address, U256, keccak256};

/// `bytes.hex()`: lower-case, unprefixed.
pub fn hex_lower(bytes: &[u8]) -> String {
    crate::artifact::hex_lower(bytes)
}

/// The 20 raw bytes of an address.
pub fn address_array(address: Address) -> [u8; 20] {
    let mut out = [0u8; 20];
    out.copy_from_slice(address.as_slice());
    out
}

/// EIP-55 checksum form of an address, as `eth_utils.to_checksum_address`.
pub fn checksum_address(address: Address) -> String {
    let lower = hex_lower(address.as_slice());
    let hash = keccak256(lower.as_bytes());
    let mut out = String::with_capacity(42);
    out.push_str("0x");
    for (index, character) in lower.chars().enumerate() {
        let nibble = (hash[index / 2] >> (if index % 2 == 0 { 4 } else { 0 })) & 0x0f;
        if character.is_ascii_alphabetic() && nibble >= 8 {
            out.push(character.to_ascii_uppercase());
        } else {
            out.push(character);
        }
    }
    out
}

/// `eth_utils.to_canonical_address` for the string forms the cheats accept.
pub fn canonical_address(text: &str) -> Result<Address, String> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    if !digits.chars().all(|character| character.is_ascii_hexdigit()) {
        return Err(format!("when sending a str, it must be a hex string. Got: {}", str_repr(text)));
    }
    if digits.len() != 40 {
        return Err(format!("Unknown format {}, attempted to normalize to {}", str_repr(text), str_repr(text)));
    }
    let mut bytes = [0u8; 20];
    for index in 0..20 {
        bytes[index] = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).expect("validated hex");
    }
    Ok(Address::from(bytes))
}

/// Python's `repr` for a `str`, including the quote-choice rule.
pub fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if character == quote => {
                out.push('\\');
                out.push(character);
            }
            _ if (character as u32) < 0x20 || character as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", character as u32));
            }
            _ => out.push(character),
        }
    }
    out.push(quote);
    out
}

/// Python's `repr` for `bytes`.
pub fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') { '"' } else { '\'' };
    let mut out = String::from("b");
    out.push(quote);
    for byte in bytes {
        let character = *byte as char;
        match *byte {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            _ if character == quote => {
                out.push('\\');
                out.push(character);
            }
            b' '..=b'~' => out.push(character),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push(quote);
    out
}

/// Python's `bytes.fromhex`, including its error positions.
pub fn fromhex(text: &str) -> Result<Vec<u8>, String> {
    let mut digits = Vec::new();
    for (index, character) in text.char_indices() {
        if character.is_ascii_whitespace() {
            continue;
        }
        if !character.is_ascii_hexdigit() {
            return Err(format!("non-hexadecimal number found in fromhex() arg at position {index}"));
        }
        digits.push(character);
    }
    if digits.len() % 2 != 0 {
        return Err(format!("non-hexadecimal number found in fromhex() arg at position {}", text.len()));
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    let rebuilt: String = digits.into_iter().collect();
    for index in (0..rebuilt.len()).step_by(2) {
        out.push(u8::from_str_radix(&rebuilt[index..index + 2], 16).expect("hex digits"));
    }
    Ok(out)
}

fn invalid_literal(text: &str, base: u32) -> String {
    format!("invalid literal for int() with base {base}: {}", str_repr(text))
}

/// `int(text, base)` for base 10/16, with Python's underscores and prefixes.
pub fn int_base(text: &str, base: u32) -> Result<BigInt, String> {
    let trimmed = crate::commands::parsing::python_strip(text);
    if trimmed.is_empty() {
        return Err(invalid_literal(text, base));
    }
    let (negative, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let digits = if base == 16 {
        rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")).unwrap_or(rest)
    } else {
        rest
    };
    let value = parse_digits(digits, base).ok_or_else(|| invalid_literal(text, base))?;
    Ok(BigInt::from_biguint(if negative { Sign::Minus } else { Sign::Plus }, value))
}

/// `int(text, 0)` as the cheats use it (decimal, `0x`, `0o`, `0b`, signs, underscores).
///
/// Python's base-0 rules are not "strip the prefix": a decimal literal may not carry a
/// leading zero unless every digit is zero (`"010"` fails, `"00"` is 0), and one
/// underscore right after a base prefix is allowed (`"0x_1"` is 1, `"0x_"` fails).
pub fn int_base0(text: &str) -> Result<BigInt, String> {
    let trimmed = crate::commands::parsing::python_strip(text);
    if trimmed.is_empty() {
        return Err(invalid_literal(text, 0));
    }
    let (negative, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let lower = rest.to_ascii_lowercase();
    let (base, digits) = if lower.starts_with("0x") {
        (16, &rest[2..])
    } else if lower.starts_with("0o") {
        (8, &rest[2..])
    } else if lower.starts_with("0b") {
        (2, &rest[2..])
    } else {
        (10, rest)
    };
    let digits = if base == 10 { digits } else { digits.strip_prefix('_').unwrap_or(digits) };
    if base == 10 {
        let bare: Vec<char> = digits.chars().filter(|character| *character != '_').collect();
        if bare.len() > 1 && bare[0] == '0' && bare.iter().any(|character| *character != '0') {
            return Err(invalid_literal(text, 0));
        }
    }
    let value = parse_digits(digits, base).ok_or_else(|| invalid_literal(text, 0))?;
    Ok(BigInt::from_biguint(if negative { Sign::Minus } else { Sign::Plus }, value))
}

fn parse_digits(digits: &str, base: u32) -> Option<BigUint> {
    if digits.is_empty() {
        return None;
    }
    let mut value = BigUint::from(0u32);
    let radix = BigUint::from(base);
    let mut previous_underscore = true; // a leading underscore is invalid
    for character in digits.chars() {
        if character == '_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        // `int()` takes any Unicode decimal digit in base 10 and above (Nd category).
        let digit = character.to_digit(base).or_else(|| unicode_decimal(character).filter(|digit| *digit < base))?;
        value = value * &radix + BigUint::from(digit);
        previous_underscore = false;
    }
    if previous_underscore {
        return None;
    }
    Some(value)
}

/// The value of a Unicode decimal digit (general category Nd), as `int()` reads it.
/// Every Nd block is a run of ten consecutive code points starting at a zero.
fn unicode_decimal(character: char) -> Option<u32> {
    // Generated from Python 3's unicodedata (Unicode 15.0): every code point whose
    // category is Nd and whose decimal value is 0; the next nine are 1..9.
    const ZEROS: [u32; 67] = [
        0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80,
        0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10, 0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450,
        0x114d0, 0x11650, 0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16a60, 0x16ac0, 0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140,
        0x1e2f0, 0x1e4f0, 0x1e950, 0x1fbf0,
    ];
    let code = character as u32;
    ZEROS.iter().find(|zero| (**zero..**zero + 10).contains(&code)).map(|zero| code - zero)
}

/// `str(int)` for a 256-bit two's-complement word of `bits` width.
pub fn bigint_from_word(word: U256, bits: usize) -> BigInt {
    let value = BigUint::from_bytes_be(&word.to_be_bytes::<32>());
    let two_to_bits = BigUint::from(1u32) << bits;
    if bits < 256 && value >= (BigUint::from(1u32) << (bits - 1)) {
        BigInt::from_biguint(Sign::Minus, two_to_bits - value)
    } else if bits == 256 && value >= (BigUint::from(1u32) << 255) {
        BigInt::from_biguint(Sign::Minus, two_to_bits - value)
    } else {
        BigInt::from_biguint(Sign::Plus, value)
    }
}

/// The 32-byte two's-complement encoding of a Python `int` used with `int256`.
pub fn word_from_bigint(value: &BigInt) -> U256 {
    if value.sign() == Sign::Minus {
        let magnitude = value.magnitude();
        let two_to_256 = BigUint::from(1u32) << 256;
        let complement: BigUint = &two_to_256 - (magnitude % &two_to_256);
        U256::from_be_slice(&complement.to_bytes_be())
    } else {
        U256::from_be_slice(&value.magnitude().to_bytes_be())
    }
}

/// `abs(value)`.
pub fn abs_bigint(value: &BigInt) -> BigInt {
    if value.sign() == Sign::Minus { -value.clone() } else { value.clone() }
}

/// `10 ** exponent`.
pub fn pow10(exponent: u64) -> BigUint {
    let mut value = BigUint::from(1u32);
    let ten = BigUint::from(10u32);
    for _ in 0..exponent {
        value *= &ten;
    }
    value
}

/// `f"{whole}.{frac:0{decimals}d}"` for a non-negative value.
pub fn fixed_decimal(value: &BigUint, decimals: u64) -> String {
    let divisor = pow10(decimals);
    let whole = value / &divisor;
    let fraction = value % &divisor;
    let mut digits = fraction.to_string();
    if digits.len() < decimals as usize {
        digits = format!("{}{}", "0".repeat(decimals as usize - digits.len()), digits);
    }
    format!("{whole}.{digits}")
}

/// Python's UTF-8 decode error text, for the byte lengths the cheat ABI covers.
pub fn utf8_error_message(bytes: &[u8]) -> String {
    let error = match std::str::from_utf8(bytes) {
        Ok(_) => return String::new(),
        Err(error) => error,
    };
    let position = error.valid_up_to();
    let byte = bytes.get(position).copied().unwrap_or(0);
    let reason = match error.error_len() {
        None => "unexpected end of data",
        Some(_) => {
            let valid_start = match byte {
                0xc2..=0xf4 => true,
                _ => false,
            };
            if valid_start { "invalid continuation byte" } else { "invalid start byte" }
        }
    };
    format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {position}: {reason}")
}

/// The deployer forge's two-argument `computeCreate2Address` assumes.
pub const CREATE2_DEPLOYER: [u8; 20] = [0x4e, 0x59, 0xb4, 0x48, 0x47, 0xb3, 0x79, 0x57, 0x85, 0x88, 0x92, 0x0c, 0xa7, 0x8f, 0xbf, 0x26, 0xc0, 0xb4, 0x95, 0x6c];

/// RLP for `[address, nonce]`, as `rlp.encode` produces for CREATE.
pub fn rlp_create(deployer: &[u8; 20], nonce: U256) -> Vec<u8> {
    let mut payload = Vec::with_capacity(64);
    payload.push(0x80 + 20);
    payload.extend_from_slice(deployer);
    let bytes = nonce.to_be_bytes::<32>();
    let first = bytes.iter().position(|byte| *byte != 0).unwrap_or(32);
    let digits = &bytes[first..];
    if digits.is_empty() {
        payload.push(0x80);
    } else if digits.len() == 1 && digits[0] < 0x80 {
        // A single byte below 0x80 is its own RLP encoding, not a length-prefixed string.
        payload.push(digits[0]);
    } else {
        payload.push(0x80 + digits.len() as u8);
        payload.extend_from_slice(digits);
    }
    let mut out = Vec::with_capacity(payload.len() + 1);
    out.push(0xc0 + payload.len() as u8);
    out.extend_from_slice(&payload);
    out
}
