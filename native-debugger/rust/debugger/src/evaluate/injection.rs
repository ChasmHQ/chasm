//! Splicing an expression into the contract's source, and formatting what comes back.
//!
//! Ported from `src/chasm_debugger/evaluate/injection.py`. The return type is not known
//! up front: the first attempt compiles as an unreachable struct so solc's error names the
//! real type, because probing with `uint256` would silently widen a `uint96`/`uint8`.

use crate::evaluate::EvalValue;

pub const EVAL_FUNCTION: &str = "__chasm_eval";
pub const PROBE_STRUCT: &str = "__ChasmProbe";
pub const PROBE_DECL: &str = "struct __ChasmProbe { uint8 __chasm_x; }";
pub const PROBE_TYPE: &str = "__ChasmProbe memory";

/// Map a solc type string onto something declarable in a `returns (...)` clause.
pub fn normalise_type(solc_type: &str) -> Result<String, String> {
    let collapsed = solc_type.split_whitespace().collect::<Vec<_>>().join(" ");
    let kind = crate::locals::layout::base_type(&collapsed);
    let fixed = match kind.as_str() {
        "address payable" => "address",
        "bool" => "bool",
        "string" => "string memory",
        "bytes" => "bytes memory",
        _ => "",
    };
    if !fixed.is_empty() {
        return Ok(fixed.to_string());
    }
    if kind.starts_with("int_const") {
        return Ok(if kind.contains('-') { "int256".into() } else { "uint256".into() });
    }
    if kind.starts_with("rational_const") {
        return Ok("uint256".into());
    }
    if kind.starts_with("literal_string") {
        return Ok("string memory".into());
    }
    if kind.starts_with("contract ") {
        return Ok("address".into());
    }
    if kind.starts_with("enum ") {
        return Ok("uint256".into());
    }
    if kind.starts_with("type(") {
        return Err(format!("cannot display a type expression ({kind})"));
    }
    if kind.starts_with("mapping(") {
        return Err("cannot display a whole mapping; index it with a key".into());
    }
    if kind.starts_with("tuple(") {
        return Err("expression returns multiple values; evaluate them one at a time".into());
    }
    if kind.starts_with("function ") {
        return Err("cannot display a function reference; call it instead".into());
    }
    if kind.ends_with(']') || kind.starts_with("struct ") {
        let base = kind.strip_prefix("struct ").unwrap_or(&kind);
        return Ok(format!("{base} memory"));
    }
    Ok(kind)
}

pub fn abi_type_of(declared: &str) -> String {
    declared.replace(" memory", "").replace(" calldata", "").replace(" storage", "").trim().to_string()
}

/// Add the eval function just inside the target contract's closing brace.
///
/// `contract_range` comes from the AST; falling back to the file's last `}` is wrong
/// whenever a file declares more than one contract (the common case).
pub fn inject(source: &str, expression: &str, return_type: Option<&str>, contract_range: (i64, i64), probe: bool, parameters: &str) -> Result<String, String> {
    let characters: Vec<char> = source.chars().collect();
    let (start, end) = contract_range;
    let close = if start >= 0 && end > 0 && end as usize <= characters.len() && characters[end as usize - 1] == '}' {
        end as usize - 1
    } else {
        let trimmed_len = source.trim_end().chars().count();
        characters[..trimmed_len].iter().rposition(|character| *character == '}').ok_or_else(|| "cannot locate the contract body to inject into".to_string())?
    };
    let body = match return_type {
        None => format!("    function {EVAL_FUNCTION}({parameters}) public payable {{ {expression}; }}\n"),
        Some(return_type) => format!("    function {EVAL_FUNCTION}({parameters}) public payable returns ({return_type}) {{ return ({expression}); }}\n"),
    };
    let body = if probe { format!("    {PROBE_DECL}\n{body}") } else { body };
    let mut out: String = characters[..close].iter().collect();
    out.push('\n');
    out.push_str(&body);
    out.extend(characters[close..].iter());
    Ok(out)
}

pub fn format_value(value: &EvalValue, abi_type: &str) -> String {
    match value {
        EvalValue::Bool(flag) => if *flag { "true" } else { "false" }.to_string(),
        EvalValue::Text(text) if abi_type == "string" => format!("\"{text}\""),
        EvalValue::Text(text) => text.clone(),
        EvalValue::Bytes(bytes) => format!("0x{}", crate::artifact::hex_lower(bytes)),
        EvalValue::List(values) => format!("[{}]", values.iter().map(|value| format_value(value, "")).collect::<Vec<_>>().join(", ")),
        EvalValue::Negative(magnitude) => format!("-{magnitude}"),
        EvalValue::Word(word) => {
            // Same ether rule as an i128, wherever the value fits one.
            match i128::try_from(*word) {
                Ok(number) => format_value(&EvalValue::Int(number), abi_type),
                Err(_) => word.to_string(),
            }
        }
        EvalValue::Int(number) => {
            // Only show an ether reading where wei is a plausible reading (0.001 ether to
            // a billion). Above that it is likely a hash, address cast, or uintN max.
            if abi_type.starts_with("uint") && 1_000_000_000_000_000 <= *number && *number < 1_000_000_000_000_000_000_000_000_000 {
                let scale = 1_000_000_000_000_000_000i128;
                let whole = number / scale;
                let frac = number % scale;
                if frac == 0 {
                    format!("{number} ({whole} ether)")
                } else {
                    format!("{number} ({:.6} ether)", *number as f64 / scale as f64)
                }
            } else {
                number.to_string()
            }
        }
    }
}
