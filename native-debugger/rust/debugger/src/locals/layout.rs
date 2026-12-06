//! How wide a local is on the stack.
//!
//! Ported from `src/chasm_debugger/locals/layout.py`. Legacy (non-via-IR) codegen uses
//! one word per value, one pointer per memory reference, one slot per storage reference.
//! `None` for anything unrecognised is deliberate: an unknown width would shift every
//! slot below it, so `<unavailable>` is better than misreading the neighbours.

/// Collapse runs of whitespace and trim, as `re.sub(r"\s+", " ", text.strip())`.
fn collapse(type_string: &str) -> String {
    type_string.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How many stack slots a local of this type occupies, or `None` if we cannot say.
pub fn stack_slots(type_string: &str, location: &str) -> Option<usize> {
    let kind = collapse(type_string);
    if kind.is_empty() {
        return None;
    }
    if kind.starts_with("function ") {
        // `function () external ...` is (address, selector); internal is a code offset.
        return Some(if kind.contains(" external") { 2 } else { 1 });
    }
    if location == "calldata" {
        // Dynamic calldata arrays, `string`/`bytes`: pointer plus length.
        return Some(if kind.ends_with("[]") || kind == "string" || kind == "bytes" { 2 } else { 1 });
    }
    Some(1)
}

/// Strip solc's location and pointer-ness suffixes off a type string.
pub fn base_type(type_string: &str) -> String {
    let kind = collapse(type_string);
    let mut tokens: Vec<&str> = kind.split(' ').collect();
    if tokens.len() >= 2 {
        let last = tokens[tokens.len() - 1];
        if matches!(last, "ref" | "pointer" | "slice") {
            let location = tokens[tokens.len() - 2];
            if matches!(location, "storage" | "memory" | "calldata") {
                tokens.truncate(tokens.len() - 2);
                return tokens.join(" ");
            }
        }
        if matches!(last, "storage" | "memory" | "calldata") {
            tokens.truncate(tokens.len() - 1);
            return tokens.join(" ");
        }
    }
    kind
}

/// True when the type lives entirely in one stack word.
pub fn is_value_type(type_string: &str) -> bool {
    let kind = base_type(type_string);
    if matches!(kind.as_str(), "bool" | "address" | "address payable" | "string" | "bytes") {
        return !matches!(kind.as_str(), "string" | "bytes");
    }
    if (kind.starts_with("uint") || kind.starts_with("int")) && !kind.contains('[') {
        return true;
    }
    if let Some(width) = kind.strip_prefix("bytes") {
        if !width.is_empty() && !width.starts_with('0') {
            if let Ok(size) = width.parse::<u32>() {
                if (1..=32).contains(&size) {
                    return true;
                }
            }
        }
    }
    kind.starts_with("contract ") || kind.starts_with("enum ")
}
