//! Turning values into the Rich markup both frontends render.
//!
//! Ported from `src/chasm_debugger/commands/render.py`, which documents escaping as
//! two-tier: `escape` protects user text spliced into markup we built, while
//! `escape_markup` (owned by the frontend) is for a string that is wholly the user's.
//! Only the two helpers the command layer calls are ported here.

use revm::primitives::U256;

/// Keep user text and source code from being read as Rich markup.
///
/// This is exactly Python's `re.sub(r"\[(/?[a-zA-Z#][^\]]*)\]", r"\\[\1]", text)`:
/// a bracket only starts a tag when its first character is an ASCII letter or `#`
/// (after an optional `/`), and the tag ends at the first `]`. An unmatched bracket
/// is ordinary text, and a bracket nested inside a tag stays inside it.
pub fn escape(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '[' {
            if let Some(close) = tag_end(&chars, index) {
                out.push_str("\\[");
                out.extend(chars[index + 1..close].iter());
                out.push(']');
                index = close + 1;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// The index of the `]` closing a Rich tag that starts at `start`, if this is one.
fn tag_end(chars: &[char], start: usize) -> Option<usize> {
    let mut position = start + 1;
    if chars.get(position) == Some(&'/') {
        position += 1;
    }
    match chars.get(position) {
        Some(ch) if ch.is_ascii_alphabetic() || *ch == '#' => {}
        _ => return None,
    }
    position += 1;
    while position < chars.len() && chars[position] != ']' {
        position += 1;
    }
    (position < chars.len()).then_some(position)
}

/// A 256-bit result, in hex plus decimal while decimal still means anything.
///
/// Below 2^64 the decimal is grouped with commas, matching Python's `f"{value:,}"`;
/// at 2^64 and above the hex stands alone, as it does in the reference.
pub fn word(value: U256) -> String {
    let text = format!("0x{value:x}");
    if value < U256::from(1u128 << 64) {
        format!("{text} ({})", grouped_decimal(value.to_string()))
    } else {
        text
    }
}

fn grouped_decimal(decimal: String) -> String {
    let mut out = String::with_capacity(decimal.len() + decimal.len() / 3);
    for (index, ch) in decimal.chars().enumerate() {
        if index > 0 && (decimal.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_protects_only_real_tags() {
        assert_eq!(escape("plain"), "plain");
        assert_eq!(escape("[bold]x[/bold]"), "\\[bold]x\\[/bold]");
        assert_eq!(escape("[/]"), "[/]");
        assert_eq!(escape("[1abc]"), "[1abc]");
        assert_eq!(escape("[[x]]"), "[\\[x]]");
    }

    #[test]
    fn word_groups_decimal_below_two_to_the_sixty_four() {
        assert_eq!(word(U256::from(0u8)), "0x0 (0)");
        assert_eq!(word(U256::from(1000u16)), "0x3e8 (1,000)");
        assert_eq!(
            word(U256::from(u64::MAX)),
            "0xffffffffffffffff (18,446,744,073,709,551,615)"
        );
        assert_eq!(
            word(U256::from(1u128 << 64)),
            "0x10000000000000000"
        );
    }
}
