//! Terminal cell widths, ported from `rich.cells` (Rich 14).
//!
//! Rich measures per grapheme rather than per character: a zero-width joiner swallows
//! the character after it, and variation selector 16 widens a narrow character that has
//! an emoji form. So the width of a string is not the sum of its characters' widths, and
//! text is cut and wrapped on grapheme boundaries. The width table is generated from
//! Rich itself (`tests/parity/gen_cell_table.py`).

use super::cell_table::{NARROW_TO_WIDE, WIDTHS};

const ZWJ: char = '\u{200D}';
const VS16: char = '\u{FE0F}';

/// Characters Rich treats as one cell without consulting the table
/// (`_SINGLE_CELL_UNICODE_RANGES`).
fn is_single_cell(ch: char) -> bool {
    matches!(ch as u32,
        0x20..=0x7E | 0xA0..=0xAC | 0xAE..=0x2FF | 0x370..=0x482 | 0x2500..=0x25FC | 0x2800..=0x28FF)
}

/// `get_character_cell_size`: 0, 1 or 2 cells for one character.
pub fn character_width(ch: char) -> usize {
    let code = ch as u32;
    if (code != 0 && code < 32) || (0x7F..0xA0).contains(&code) {
        return 0;
    }
    // Rich looks NUL up in the table, where it is zero width.
    match WIDTHS.binary_search_by(|&(start, end, _)| {
        if code < start {
            std::cmp::Ordering::Greater
        } else if code > end {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(index) => usize::from(WIDTHS[index].2),
        Err(_) => 1,
    }
}

fn widens_with_vs16(ch: char) -> bool {
    NARROW_TO_WIDE.binary_search(&(ch as u32)).is_ok()
}

/// `rich.cells.cell_len`.
pub fn cell_len(text: &[char]) -> usize {
    if text.iter().all(|&ch| is_single_cell(ch)) {
        return text.len();
    }
    if !text.iter().any(|&ch| ch == ZWJ || ch == VS16) {
        return text.iter().map(|&ch| character_width(ch)).sum();
    }
    let mut total = 0usize;
    let mut last: Option<char> = None;
    let mut index = 0usize;
    while index < text.len() {
        let ch = text[index];
        if ch == ZWJ || ch == VS16 {
            if ch == ZWJ {
                // The joined character adds nothing.
                index += 1;
            } else if let Some(previous) = last {
                total += usize::from(widens_with_vs16(previous));
                last = None;
            }
        } else {
            let width = character_width(ch);
            if width != 0 {
                last = Some(ch);
                total += width;
            }
        }
        index += 1;
    }
    total
}

/// One grapheme: the characters `[start, end)` and the cells they take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grapheme {
    pub start: usize,
    pub end: usize,
    pub width: usize,
}

/// `rich.cells.split_graphemes`: spans that cover every character, and the total width.
pub fn split_graphemes(text: &[char]) -> (Vec<Grapheme>, usize) {
    let mut spans: Vec<Grapheme> = Vec::new();
    let mut total = 0usize;
    let mut last: Option<char> = None;
    let mut index = 0usize;
    while index < text.len() {
        let ch = text[index];
        if ch == ZWJ || ch == VS16 {
            if spans.is_empty() {
                // A joiner or selector with nothing before it.
                spans.push(Grapheme { start: index, end: index + 1, width: 0 });
                index += 1;
                continue;
            }
            let span = spans.last_mut().expect("a span precedes the joiner");
            if ch == ZWJ {
                // A joiner at the end of the string has nothing to join.
                index += if index + 1 < text.len() { 2 } else { 1 };
                span.end = index;
            } else {
                index += 1;
                if let Some(previous) = last {
                    if widens_with_vs16(previous) {
                        last = None;
                        span.width += 1;
                        total += 1;
                    }
                }
                span.end = index;
            }
            continue;
        }
        let width = character_width(ch);
        if width != 0 {
            last = Some(ch);
            spans.push(Grapheme { start: index, end: index + 1, width });
            index += 1;
            total += width;
        } else if let Some(span) = spans.last_mut() {
            // A zero-width character belongs to the grapheme before it.
            index += 1;
            span.end = index;
        } else {
            spans.push(Grapheme { start: index, end: index + 1, width: 0 });
            index += 1;
        }
    }
    (spans, total)
}

/// The longest prefix that fits in `cells`, cut on a grapheme boundary
/// (`set_cell_size` / `_split_text` without the space padding).
pub fn take_cells(text: &[char], cells: usize) -> Vec<char> {
    if text.iter().all(|&ch| is_single_cell(ch)) {
        return text[..cells.min(text.len())].to_vec();
    }
    let (spans, _) = split_graphemes(text);
    let mut used = 0usize;
    let mut end = 0usize;
    for span in spans {
        if used + span.width > cells {
            break;
        }
        used += span.width;
        end = span.end;
    }
    text[..end].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    #[test]
    fn widths_follow_rich() {
        assert_eq!(cell_len(&chars("abc")), 3);
        assert_eq!(cell_len(&chars("名前")), 4);
        assert_eq!(cell_len(&chars("e\u{301}")), 1);
        assert_eq!(cell_len(&chars("🙂")), 2);
        assert_eq!(cell_len(&chars("👨\u{200D}👩\u{200D}👧")), 2);
        assert_eq!(cell_len(&chars("1\u{FE0F}\u{20E3}")), 2);
        assert_eq!(cell_len(&chars("\u{2764}\u{FE0F}")), 2);
        assert_eq!(cell_len(&chars("\u{2764}\u{FE0E}")), 1);
        assert_eq!(cell_len(&chars("a\u{200D}b")), 1);
    }

    /// Widths Rich 14.3 reports (`rich.cells.cell_len`) for sequences the TUI corpus
    /// does not draw, so the string-wide measure is pinned apart from the renderer.
    #[test]
    fn string_width_matches_recorded_rich_values() {
        let cases: [(&str, usize); 14] = [
            ("\u{1F1EF}\u{1F1F5}", 2),
            ("\u{1F44D}\u{1F3FD}", 2),
            ("\u{2764}\u{FE0F}", 2),
            ("\u{2764}\u{FE0E}", 1),
            ("\u{1F1EF}", 1),
            ("a\u{FE0F}", 1),
            ("\u{FE0F}", 0),
            ("1\u{FE0F}\u{20E3}", 2),
            ("\u{1100}\u{1161}\u{11A8}", 2),
            ("x\u{2764}\u{FE0F}y\u{2764}\u{FE0F}", 6),
            ("\u{2764}\u{FE0F}\u{FE0F}", 2),
            ("\u{200D}", 0),
            ("a\u{200D}b", 1),
            ("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}x", 3),
        ];
        for (text, expected) in cases {
            let text = chars(text);
            assert_eq!(cell_len(&text), expected, "cell_len {text:?}");
            assert_eq!(split_graphemes(&text).1, expected, "split_graphemes {text:?}");
        }
    }

    #[test]
    fn lone_joiner_swallows_the_next_character() {
        // Rich: a space, a joiner and a space are one grapheme, and so is `a<ZWJ>b`.
        let text = chars(" lone \u{200D} joiner a\u{200D}b and \u{FE0F} selector");
        let (spans, total) = split_graphemes(&text);
        let shown: Vec<String> = spans.iter().map(|span| text[span.start..span.end].iter().collect()).collect();
        assert!(shown.contains(&" \u{200D} ".to_string()), "{shown:?}");
        assert!(shown.contains(&"a\u{200D}b".to_string()), "{shown:?}");
        assert_eq!(total, 28);
    }

    #[test]
    fn graphemes_cover_every_character() {
        let text = chars("a👍\u{1F3FD}\u{2764}\u{FE0F}e\u{301}\u{200D}");
        let (spans, total) = split_graphemes(&text);
        assert_eq!(spans.first().map(|span| span.start), Some(0));
        assert_eq!(spans.last().map(|span| span.end), Some(text.len()));
        assert!(spans.windows(2).all(|pair| pair[0].end == pair[1].start));
        assert_eq!(total, spans.iter().map(|span| span.width).sum::<usize>());
    }
}
