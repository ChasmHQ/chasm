//! Value formatting and Rich markup helpers.
//!
//! The rest of `render.py` — the `_addr`/`_calldata`/`_short`/`_wei`/`_memory_region`
//! and `_event_name` helpers plus `describe_amount` and `escape_markup`. They are kept
//! apart from `render.rs` (which the parsing gate pins) so both surfaces stay small.
//!
//! `plain` is Rich's markup renderer reduced to what the plain console and `copy` need:
//! tag removal with the backslash escaping rule from `rich.markup._parse`. Emoji codes
//! are not expanded; no command output the frontends build contains one.

use revm::primitives::U256;
use serde_json::Value;

/// Cycled over the argument words; two is enough to show where each one ends.
const ARG_COLOURS: [&str; 2] = ["magenta", "cyan"];
const WORD_HEX: usize = 64;

/// `_addr`: lowercase hex, `0x0` for nothing.
pub fn addr(raw: &[u8]) -> String {
    if raw.is_empty() {
        return "0x0".to_string();
    }
    format!("0x{}", crate::artifact::hex_lower(raw))
}

/// Calldata with the selector and each 32-byte argument word coloured apart.
///
/// `limit` counts hex digits of arguments; what is cut is reported, never dropped.
pub fn calldata(raw: &[u8], limit: usize) -> String {
    if raw.is_empty() {
        return "[dim]0x (empty)[/dim]".to_string();
    }
    let selector = &raw[..raw.len().min(4)];
    let mut out = format!("[bold yellow]0x{}[/bold yellow]", crate::artifact::hex_lower(selector));
    let args = crate::artifact::hex_lower(&raw[raw.len().min(4)..]);
    let mut start = 0;
    while start < args.len().min(limit) {
        let colour = ARG_COLOURS[(start / WORD_HEX) % ARG_COLOURS.len()];
        let end = (start + WORD_HEX).min(limit).min(args.len());
        out.push_str(&format!("[{colour}]{}[/{colour}]", &args[start..end]));
        start += WORD_HEX;
    }
    if args.len() > limit {
        let cut = (args.len() - limit) / 2;
        if cut > 0 {
            out.push_str(&format!(" [dim]...(+{cut} bytes)[/dim]"));
        }
    }
    out
}

/// `_short`: an address cut to its first and last characters, or whole when short.
pub fn short(raw: &[u8], keep: usize) -> String {
    let text = addr(raw);
    if text.chars().count() <= 2 + keep * 2 + 2 {
        return text;
    }
    let head: String = text.chars().take(2 + keep).collect();
    let tail: String = text.chars().skip(text.chars().count() - keep).collect();
    format!("{head}..{tail}")
}

/// `_wei`: the raw value, annotated with an ether reading only where it is plausible.
pub fn wei(value: U256) -> String {
    if value.is_zero() {
        return "0".to_string();
    }
    let wei_per_ether = U256::from(10u64).pow(U256::from(18u8));
    let low = U256::from(10u64).pow(U256::from(15u8));
    let high = U256::from(10u64).pow(U256::from(27u8));
    if value >= low && value < high {
        let (whole, fraction) = (value / wei_per_ether, value % wei_per_ether);
        if fraction.is_zero() {
            return format!("{value} ({whole} ether)");
        }
        let ethers = whole.to_string().parse::<f64>().unwrap_or(0.0)
            + fraction.to_string().parse::<f64>().unwrap_or(0.0) / 1e18;
        return format!("{value} ({ethers:.6} ether)");
    }
    value.to_string()
}

/// Python's `f"{value:,}"`: thousands separators, sign kept.
pub fn grouped(value: impl ToString) -> String {
    let text = value.to_string();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(character);
    }
    format!("{sign}{out}")
}

/// `describe_amount`: "20 characters" or "3 lines", whichever describes the copy better.
pub fn describe_amount(text: &str) -> String {
    let lines = text.matches('\n').count() + 1;
    if lines > 1 {
        format!("{lines} lines")
    } else {
        format!("{} characters", text.chars().count())
    }
}

/// Solidity's fixed memory layout, annotated so beginners can orient themselves.
pub fn memory_region(offset: usize) -> &'static str {
    if offset < 0x40 {
        "scratch space"
    } else if offset < 0x60 {
        "free memory pointer"
    } else if offset < 0x80 {
        "zero slot"
    } else {
        ""
    }
}

/// `_event_name`: match topic0 against the ABI's events, else the raw topic.
pub fn event_name(abi: &[Value], topics: &[U256]) -> String {
    let Some(first) = topics.first() else {
        return "<anonymous event>".to_string();
    };
    for entry in abi {
        if entry.get("type").and_then(Value::as_str) != Some("event") {
            continue;
        }
        let Some(name) = entry.get("name").and_then(Value::as_str) else { continue };
        let inputs = entry.get("inputs").and_then(Value::as_array).cloned().unwrap_or_default();
        let types: Vec<String> = inputs.iter().filter_map(crate::decode::canonical_type).collect();
        let signature = format!("{name}({})", types.join(","));
        let hash = revm::primitives::keccak256(signature.as_bytes());
        if U256::from_be_bytes(hash.0) == *first {
            return format!("{name}({})", types.join(","));
        }
    }
    format!("<unknown event 0x{first:064x}>")
}

/// Python's `str(bool)` — the shape `info frame` prints.
pub fn python_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Rich's `rich.markup.escape`: protect every tag-looking bracket.
pub fn escape_markup(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut index = 0;
    while index < chars.len() {
        match next_tag(&chars, index) {
            Some(tag) => {
                out.extend(&chars[index..tag.backslash_start]);
                out.push_str(&"\\".repeat(tag.backslashes * 2));
                out.push('\\');
                out.extend(&chars[tag.bracket..tag.end]);
                index = tag.end;
            }
            None => {
                out.extend(&chars[index..]);
                break;
            }
        }
    }
    if out.ends_with('\\') && !out.ends_with("\\\\") {
        out.push('\\');
    }
    out
}

/// Rich's markup renderer reduced to plain text, as `Text.from_markup(...).plain`.
pub fn plain(markup: &str) -> String {
    let chars: Vec<char> = markup.chars().collect();
    let mut out = String::with_capacity(markup.len());
    let mut index = 0;
    while index < chars.len() {
        match next_tag(&chars, index) {
            Some(tag) => {
                out.push_str(&unescape_brackets(&chars[index..tag.backslash_start]));
                if tag.backslashes % 2 == 1 {
                    out.push_str(&"\\".repeat(tag.backslashes / 2));
                    out.extend(&chars[tag.bracket..tag.end]);
                } else {
                    out.push_str(&"\\".repeat(tag.backslashes / 2));
                }
                index = tag.end;
            }
            None => {
                out.push_str(&unescape_brackets(&chars[index..]));
                break;
            }
        }
    }
    out
}

/// `plain_text.replace("\\[", "[")`, the parser's open-brace unescape.
fn unescape_brackets(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' && chars.get(index + 1) == Some(&'[') {
            out.push('[');
            index += 2;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

struct TagMatch {
    /// Where the backslash run before the bracket starts.
    backslash_start: usize,
    /// Where the `[` sits.
    bracket: usize,
    /// One past the closing `]`.
    end: usize,
    backslashes: usize,
}

/// The first Rich tag at or after `from`: `(\\*)\[[a-z#/@][^[]*?]`.
fn next_tag(chars: &[char], from: usize) -> Option<TagMatch> {
    let mut bracket = from;
    while bracket < chars.len() {
        if chars[bracket] == '[' && is_tag_start(chars.get(bracket + 1).copied()) {
            let mut end = bracket + 2;
            while end < chars.len() && chars[end] != '[' {
                if chars[end] == ']' {
                    let mut start = bracket;
                    while start > from && chars[start - 1] == '\\' {
                        start -= 1;
                    }
                    return Some(TagMatch { backslash_start: start, bracket, end: end + 1, backslashes: bracket - start });
                }
                end += 1;
            }
        }
        bracket += 1;
    }
    None
}

fn is_tag_start(ch: Option<char>) -> bool {
    matches!(ch, Some(ch) if ch.is_ascii_lowercase() || matches!(ch, '#' | '/' | '@'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_removes_tags_and_unescapes_brackets() {
        assert_eq!(plain("[bold]x[/bold]"), "x");
        assert_eq!(plain("a [dim]b[/dim] c"), "a b c");
        assert_eq!(plain("\\[bold]y"), "[bold]y");
        assert_eq!(plain("a [1x] b"), "a [1x] b");
        assert_eq!(plain("a\\[b]"), "a[b]");
    }

    #[test]
    fn escape_markup_only_touches_real_tags() {
        assert_eq!(escape_markup("[bold]x[/bold]"), "\\[bold]x\\[/bold]");
        assert_eq!(escape_markup("a [1x] b"), "a [1x] b");
        assert_eq!(escape_markup("#123456"), "#123456");
        assert_eq!(escape_markup("\\[bold]y"), "\\\\\\[bold]y");
    }

    #[test]
    fn short_and_wei_match_the_reference() {
        let address: Vec<u8> = (0u8..20).collect();
        assert_eq!(short(&address, 4), "0x0001..1213");
        assert_eq!(wei(U256::ZERO), "0");
        assert_eq!(wei(U256::from(10u64).pow(U256::from(18u8))), "1000000000000000000 (1 ether)");
    }
}
