//! Reading a prompt line: its verb, its arguments, and what the user probably meant.
//!
//! Ported from `src/chasm_debugger/commands/parsing.py`. `CONVENIENCE_PATTERN` and
//! `COMMAND_SHAPED_PATTERN` are the two gdb-borrowed grammars; the rest is argument
//! coercion and the did-you-mean fallback. The Python uses `re` and `difflib`; the
//! crate has neither, so the regexes here are hand-matched and the close-match
//! scoring is a port of CPython's `SequenceMatcher` (see [`sequence_ratio`]). The
//! matching is deliberately literal, shadowing quirks included: `$gasused` matches
//! `$gas`, exactly as Python's first-alternative-wins does.
//!
//! `expand_file_args` takes its file reader as an argument so a caller can supply
//! the real filesystem and tests can supply fixtures without touching the process
//! working directory.

use std::collections::HashMap;
use std::io;

/// The convenience-variable grammar, kept beside the hand-written matcher as the
/// reference. Group 1 is the token; groups 2-5 are the stack index, memory offset,
/// storage slot and value-history index.
pub const CONVENIENCE_PATTERN: &str = concat!(
    r"\$(pc|gas|gasused|depth|sp|step|stack\[(\d+)\]|mem\[(0x[0-9a-fA-F]+|\d+)\]",
    r"|storage\[(0x[0-9a-fA-F]+|\d+)\]|(\d+))",
);

/// A line with no operators, brackets or dots reads as a verb and its arguments.
/// `bt`, `brekapoint 12` and `nonsense` match; `a + b`, `p.x` and `m[k]` do not.
pub const COMMAND_SHAPED_PATTERN: &str = r"[A-Za-z_][A-Za-z0-9_]*(\s+[A-Za-z0-9_:*$/.\[\]-]+)*";

/// `name(...)`, which at this prompt is as likely to be a Yul builtin as a Solidity call.
pub const CALL_SHAPED_PATTERN: &str = r"^[A-Za-z_][A-Za-z0-9_]*\s*\(";

/// The inspect boundary re-raises everything as `<ClassName>: <message>`.
pub const ERROR_PREFIX_PATTERN: &str = r"^[A-Za-z_][A-Za-z0-9_]*Error: ";

/// Split on commas that are not inside quotes or parentheses (for `vm.x(a, b)`).
///
/// Quotes toggle on the quote character itself; Python does not treat a backslash
/// as an escape here, so neither does this. A closing bracket below zero keeps the
/// depth negative and suppresses later splits, exactly as in the reference.
pub fn split_top_level(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut depth: i64 = 0;
    let mut quote: Option<char> = None;
    let mut current = String::new();
    for ch in text.chars() {
        if let Some(open) = quote {
            current.push(ch);
            if ch == open {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            current.push(ch);
        } else if matches!(ch, '(' | '[' | '{') {
            depth += 1;
            current.push(ch);
        } else if matches!(ch, ')' | ']' | '}') {
            depth -= 1;
            current.push(ch);
        } else if ch == ',' && depth == 0 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
        .into_iter()
        .map(|part| python_strip(&part).to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

/// One `$...` convenience-variable match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvenienceMatch {
    /// Byte offset of the `$`.
    pub start: usize,
    /// Byte offset just past the match.
    pub end: usize,
    /// The whole matched text, e.g. `$storage[1]`.
    pub text: String,
    /// Python's group 1, e.g. `storage[1]`.
    pub token: String,
    pub kind: ConvenienceKind,
    /// Group 2: `$stack[N]`.
    pub stack: Option<String>,
    /// Group 3: `$mem[OFFSET]`.
    pub mem: Option<String>,
    /// Group 4: `$storage[SLOT]`.
    pub storage: Option<String>,
    /// Group 5: `$N`.
    pub history: Option<String>,
}

/// Which convenience variable a match names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvenienceKind {
    Pc,
    Gas,
    /// In the grammar, but shadowed by `gas` by first-alternative-wins.
    GasUsed,
    Depth,
    Sp,
    Step,
    Stack,
    Mem,
    Storage,
    History,
}

/// Every convenience-variable match in `expression`, left to right.
///
/// This is the scanner half of Python's `_CONVENIENCE.sub`: a match consumes its
/// text, and a failed attempt consumes one character. Spans are byte offsets, so a
/// caller can splice replacements without rebuilding the string.
pub fn convenience_matches(expression: &str) -> Vec<ConvenienceMatch> {
    let chars: Vec<char> = expression.chars().collect();
    let mut offsets: Vec<usize> = expression.char_indices().map(|(index, _)| index).collect();
    offsets.push(expression.len());

    let mut matches = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '$' {
            if let Some(found) = match_convenience(&chars, index) {
                matches.push(ConvenienceMatch {
                    start: offsets[index],
                    end: offsets[found.end],
                    text: chars[index..found.end].iter().collect(),
                    token: found.token,
                    kind: found.kind,
                    stack: found.stack,
                    mem: found.mem,
                    storage: found.storage,
                    history: found.history,
                });
                index = found.end;
                continue;
            }
        }
        index += 1;
    }
    matches
}

struct ConvenienceHit {
    end: usize,
    token: String,
    kind: ConvenienceKind,
    stack: Option<String>,
    mem: Option<String>,
    storage: Option<String>,
    history: Option<String>,
}

impl ConvenienceHit {
    fn plain(kind: ConvenienceKind, token: &str, end: usize) -> Self {
        Self {
            end,
            token: token.to_string(),
            kind,
            stack: None,
            mem: None,
            storage: None,
            history: None,
        }
    }
}

fn literal_at(chars: &[char], index: usize, literal: &str) -> bool {
    let mut position = index;
    for expected in literal.chars() {
        if chars.get(position) != Some(&expected) {
            return false;
        }
        position += 1;
    }
    true
}

fn take_digits(chars: &[char], start: usize) -> Option<usize> {
    let mut end = start;
    while matches!(chars.get(end), Some(ch) if ch.is_ascii_digit()) {
        end += 1;
    }
    (end > start).then_some(end)
}

/// Match `0x...` or decimal digits followed by `]`, returning the index of the `]`.
fn take_hex_or_decimal(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) == Some(&'0') && chars.get(start + 1) == Some(&'x') {
        let mut end = start + 2;
        while matches!(chars.get(end), Some(ch) if ch.is_ascii_hexdigit()) {
            end += 1;
        }
        if end > start + 2 && chars.get(end) == Some(&']') {
            return Some(end);
        }
        // `0x` without a digit, or a value that does not close, falls through to the
        // decimal alternative; it can only match the leading zero, and then also
        // fails to find `]`.
    }
    let end = take_digits(chars, start)?;
    (chars.get(end) == Some(&']')).then_some(end)
}

/// Match a `$...` form beginning at `index`, following the alternation order.
fn match_convenience(chars: &[char], index: usize) -> Option<ConvenienceHit> {
    let body = index + 1;
    if literal_at(chars, body, "pc") {
        return Some(ConvenienceHit::plain(ConvenienceKind::Pc, "pc", body + 2));
    }
    if literal_at(chars, body, "gas") {
        // Before `gasused`, so `$gasused` is read as `$gas` plus the word `used`.
        return Some(ConvenienceHit::plain(ConvenienceKind::Gas, "gas", body + 3));
    }
    if literal_at(chars, body, "gasused") {
        return Some(ConvenienceHit::plain(ConvenienceKind::GasUsed, "gasused", body + 7));
    }
    if literal_at(chars, body, "depth") {
        return Some(ConvenienceHit::plain(ConvenienceKind::Depth, "depth", body + 5));
    }
    if literal_at(chars, body, "sp") {
        return Some(ConvenienceHit::plain(ConvenienceKind::Sp, "sp", body + 2));
    }
    if literal_at(chars, body, "step") {
        return Some(ConvenienceHit::plain(ConvenienceKind::Step, "step", body + 4));
    }
    if literal_at(chars, body, "stack[") {
        let start = body + 6;
        if let Some(digits_end) = take_digits(chars, start) {
            if chars.get(digits_end) == Some(&']') {
                let digits: String = chars[start..digits_end].iter().collect();
                let mut found =
                    ConvenienceHit::plain(ConvenienceKind::Stack, "", digits_end + 1);
                found.token = format!("stack[{digits}]");
                found.stack = Some(digits);
                return Some(found);
            }
        }
    }
    if literal_at(chars, body, "mem[") {
        let start = body + 4;
        if let Some(end) = take_hex_or_decimal(chars, start) {
            let number: String = chars[start..end].iter().collect();
            let mut found = ConvenienceHit::plain(ConvenienceKind::Mem, "", end + 1);
            found.token = format!("mem[{number}]");
            found.mem = Some(number);
            return Some(found);
        }
    }
    if literal_at(chars, body, "storage[") {
        let start = body + 8;
        if let Some(end) = take_hex_or_decimal(chars, start) {
            let number: String = chars[start..end].iter().collect();
            let mut found = ConvenienceHit::plain(ConvenienceKind::Storage, "", end + 1);
            found.token = format!("storage[{number}]");
            found.storage = Some(number);
            return Some(found);
        }
    }
    if let Some(end) = take_digits(chars, body) {
        let number: String = chars[body..end].iter().collect();
        let mut found = ConvenienceHit::plain(ConvenienceKind::History, "", end);
        found.token = number.clone();
        found.history = Some(number);
        return Some(found);
    }
    None
}

/// True for `name(...)` at the start of the line.
pub fn call_shaped(line: &str) -> bool {
    let mut chars = line.chars().peekable();
    match chars.next() {
        Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {}
        _ => return false,
    }
    while matches!(chars.peek(), Some(ch) if ch.is_ascii_alphanumeric() || *ch == '_') {
        chars.next();
    }
    while matches!(chars.peek(), Some(ch) if is_python_space(*ch)) {
        chars.next();
    }
    chars.next() == Some('(')
}

/// True for a line that reads as a verb and its arguments, not as an expression.
pub fn looks_like_a_command(line: &str) -> bool {
    command_shaped(python_strip(line))
}

fn command_shaped(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    match chars.next() {
        Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {}
        _ => return false,
    }
    while matches!(chars.peek(), Some(ch) if ch.is_ascii_alphanumeric() || *ch == '_') {
        chars.next();
    }
    loop {
        match chars.peek() {
            None => return true,
            Some(ch) if is_python_space(*ch) => {}
            Some(_) => return false,
        }
        while matches!(chars.peek(), Some(ch) if is_python_space(*ch)) {
            chars.next();
        }
        let mut any = false;
        while let Some(&ch) = chars.peek() {
            if !is_command_argument_char(ch) {
                break;
            }
            chars.next();
            any = true;
        }
        if !any {
            return false;
        }
    }
}

fn is_command_argument_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '*' | '$' | '/' | '.' | '[' | ']' | '-')
}

/// The first line of an error, for a message that has room for one clause.
pub fn first_line(text: &str) -> String {
    first_line_with_limit(text, 90)
}

/// [`first_line`] with gdb's one-clause budget made explicit.
///
/// Python's default is 90 and its slicing counts characters, not bytes. `limit == 0`
/// reproduces the reference's `head[:-1] + "…"` (a quirk worth keeping for byte
/// parity); a limit of at least 1 is the sensible use.
pub fn first_line_with_limit(text: &str, limit: usize) -> String {
    let trimmed = python_strip(text);
    let unprefixed = strip_error_prefix(trimmed);
    let head = python_strip(unprefixed.split('\n').next().unwrap_or(""));
    let chars: Vec<char> = head.chars().collect();
    if chars.len() <= limit {
        return head.to_string();
    }
    let keep = if limit == 0 { chars.len() - 1 } else { limit - 1 };
    let mut out: String = chars[..keep].iter().collect();
    out.push('…');
    out
}

/// Apply `^[A-Za-z_][A-Za-z0-9_]*Error: ` once, with the regex's greedy backtracking.
fn strip_error_prefix(text: &str) -> &str {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return text;
    }
    let mut end = 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    for cut in (1..=end).rev() {
        if text[cut..].starts_with("Error: ") {
            return &text[cut + "Error: ".len()..];
        }
    }
    text
}

/// The length of the shared prefix, in characters, as Python's `zip` measures it.
pub fn shared_prefix(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(left, right)| left == right).count()
}

/// The nearest real verbs, gdb-style, or `""` when nothing is close enough.
///
/// One- and two-letter aliases are excluded, since they match almost anything short.
/// Ties on edit distance break by shared prefix, which puts `break` ahead of `print`
/// for `brekpoint`.
pub fn did_you_mean(verb: &str, candidates: &[&str]) -> String {
    let names: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|name| name.chars().count() > 2)
        .collect();
    let matches = get_close_matches(verb, &names, 4, 0.55);
    if matches.is_empty() {
        return String::new();
    }
    let mut ranked: Vec<&String> = matches.iter().collect();
    ranked.sort_by(|left, right| {
        sequence_ratio(verb, right.as_str())
            .total_cmp(&sequence_ratio(verb, left.as_str()))
            .then_with(|| shared_prefix(verb, right).cmp(&shared_prefix(verb, left)))
    });
    ranked.truncate(2);
    let mut out = String::from(" Did you mean ");
    for (index, name) in ranked.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push('`');
        out.push_str(name);
        out.push('`');
    }
    out.push('?');
    out
}

/// Python's `difflib.SequenceMatcher(None, a, b).ratio()`, orientation included.
///
/// The orientation matters: the algorithm keys off the first sequence when two
/// longest matches tie, so `sequence_ratio("aaba", "baaa")` is 0.75 while the
/// reversed call is 0.5.
pub fn sequence_ratio(a: &str, b: &str) -> f64 {
    let left: Vec<char> = a.chars().collect();
    let right: Vec<char> = b.chars().collect();
    let matches = matching_total(&left, &right);
    ratio_of(matches, left.len() + right.len())
}

fn ratio_of(matches: usize, length: usize) -> f64 {
    if length == 0 {
        1.0
    } else {
        2.0 * matches as f64 / length as f64
    }
}

fn real_quick_ratio(a: &[char], b: &[char]) -> f64 {
    ratio_of(a.len().min(b.len()), a.len() + b.len())
}

fn quick_ratio(a: &[char], b: &[char]) -> f64 {
    let mut fullbcount: HashMap<char, usize> = HashMap::new();
    for &ch in b {
        *fullbcount.entry(ch).or_insert(0) += 1;
    }
    let mut avail: HashMap<char, usize> = HashMap::new();
    let mut matches = 0;
    for &ch in a {
        let mut numb = avail.get(&ch).copied().unwrap_or(0);
        if numb == 0 {
            numb = fullbcount.get(&ch).copied().unwrap_or(0);
        }
        if numb > 0 {
            avail.insert(ch, numb - 1);
            matches += 1;
        }
    }
    ratio_of(matches, a.len() + b.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct MatchBlock {
    a: usize,
    b: usize,
    size: usize,
}

fn matching_total(a: &[char], b: &[char]) -> usize {
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (index, &ch) in b.iter().enumerate() {
        b2j.entry(ch).or_default().push(index);
    }
    // SequenceMatcher's autojunk: from 200 elements up, a symbol that appears more
    // than len/100 + 1 times leaves the index and is recovered by the extension loop.
    if b.len() >= 200 {
        let threshold = b.len() / 100 + 1;
        b2j.retain(|_, indexes| indexes.len() <= threshold);
    }

    let mut blocks: Vec<MatchBlock> = Vec::new();
    let mut queue = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let block = find_longest_match(a, b, &b2j, alo, ahi, blo, bhi);
        if block.size > 0 {
            blocks.push(block);
            if alo < block.a && blo < block.b {
                queue.push((alo, block.a, blo, block.b));
            }
            if block.a + block.size < ahi && block.b + block.size < bhi {
                queue.push((block.a + block.size, ahi, block.b + block.size, bhi));
            }
        }
    }
    blocks.sort();

    // Collapse adjacent blocks, then total their sizes. Python's sentinel block has
    // size 0, so it contributes nothing.
    let mut total = 0;
    let mut previous: Option<MatchBlock> = None;
    for block in blocks {
        if let Some(last) = previous {
            if last.a + last.size == block.a && last.b + last.size == block.b {
                previous = Some(MatchBlock {
                    a: last.a,
                    b: last.b,
                    size: last.size + block.size,
                });
                continue;
            }
            total += last.size;
        }
        previous = Some(block);
    }
    if let Some(last) = previous {
        total += last.size;
    }
    total
}

fn find_longest_match(
    a: &[char],
    b: &[char],
    b2j: &HashMap<char, Vec<usize>>,
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> MatchBlock {
    let mut besti = alo;
    let mut bestj = blo;
    let mut bestsize = 0;
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for i in alo..ahi {
        let mut next: HashMap<usize, usize> = HashMap::new();
        if let Some(indexes) = b2j.get(&a[i]) {
            for &j in indexes {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let previous = j
                    .checked_sub(1)
                    .and_then(|earlier| j2len.get(&earlier).copied())
                    .unwrap_or(0);
                let size = previous + 1;
                next.insert(j, size);
                if size > bestsize {
                    besti = i + 1 - size;
                    bestj = j + 1 - size;
                    bestsize = size;
                }
            }
        }
        j2len = next;
    }

    // Extend the best by non-junk elements on each end. No element is junk here, so
    // this matters when a popular symbol was left out of the index above.
    while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
        besti -= 1;
        bestj -= 1;
        bestsize += 1;
    }
    while besti + bestsize < ahi
        && bestj + bestsize < bhi
        && a[besti + bestsize] == b[bestj + bestsize]
    {
        bestsize += 1;
    }
    MatchBlock { a: besti, b: bestj, size: bestsize }
}

/// Python's `difflib.get_close_matches(word, possibilities, n, cutoff)`.
///
/// The reference compares `(candidate, word)` (the word is SequenceMatcher's second
/// sequence) and breaks equal scores by the candidate string descending, because the
/// scoring tuples are sorted whole. `possibilities` order decides only identical
/// candidates.
pub fn get_close_matches(word: &str, possibilities: &[&str], n: usize, cutoff: f64) -> Vec<String> {
    if n == 0 || !(0.0..=1.0).contains(&cutoff) {
        return Vec::new();
    }
    let word_chars: Vec<char> = word.chars().collect();
    let mut scored: Vec<(f64, &str)> = Vec::new();
    for candidate in possibilities {
        let candidate_chars: Vec<char> = candidate.chars().collect();
        if real_quick_ratio(&candidate_chars, &word_chars) < cutoff
            || quick_ratio(&candidate_chars, &word_chars) < cutoff
        {
            continue;
        }
        let ratio = sequence_ratio(candidate, word);
        if ratio >= cutoff {
            scored.push((ratio, candidate));
        }
    }
    scored.sort_by(|left, right| right.0.total_cmp(&left.0).then_with(|| right.1.cmp(left.1)));
    scored.truncate(n);
    scored.into_iter().map(|(_, candidate)| candidate.to_string()).collect()
}

/// Substitute `@path` arguments with the file's whitespace-stripped contents.
///
/// Returns the new argument list, or the same error string Python builds. Payload hex
/// runs past what a Windows console accepts on one input line; `run @payload.hex`
/// reads it instead of typing it.
///
/// The reader is injected: production passes [`read_text_file`], tests pass a closure
/// over fixture files. Only an `Err` triggers the Windows-backslash recovery, which is
/// what Python's `except OSError` does.
pub fn expand_file_args<F>(
    args: &[String],
    rest: &str,
    mut read_file: F,
) -> Result<Vec<String>, String>
where
    F: FnMut(&str) -> io::Result<String>,
{
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        let Some(path) = arg.strip_prefix('@') else {
            out.push(arg.clone());
            continue;
        };
        match read_file(path) {
            Ok(contents) => out.push(python_strip(&contents).to_string()),
            Err(_) => {
                // shlex eats Windows backslashes (`C:\Users\...` arrives as
                // `C:Users...`), so recover the path verbatim from the un-split line
                // before giving up.
                if let Some(recovered) = recover_at_path(rest) {
                    if let Ok(contents) = read_file(&recovered) {
                        out.push(python_strip(&contents).to_string());
                        continue;
                    }
                }
                return Err(format!("cannot read {}: no such file", python_repr(path)));
            }
        }
    }
    Ok(out)
}

/// The first `@path` in the raw command line, quotes respected, backslashes intact.
///
/// Mirrors `re.search(r'"@([^"]+)"|@(\S+)', rest)`: the quoted form only applies when
/// the quote directly precedes the `@`, and the unquoted form keeps a following quote
/// (so `@"x"` yields `"x"` including both quotes).
pub fn recover_at_path(rest: &str) -> Option<String> {
    let chars: Vec<char> = rest.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '"' && chars.get(index + 1) == Some(&'@') {
            if let Some(close) = (index + 2..chars.len()).find(|&position| chars[position] == '"') {
                if close > index + 2 {
                    return Some(chars[index + 2..close].iter().collect());
                }
            }
        }
        if chars[index] == '@' {
            if let Some(&next) = chars.get(index + 1) {
                if !is_python_space(next) {
                    let mut end = index + 1;
                    while matches!(chars.get(end), Some(ch) if !is_python_space(*ch)) {
                        end += 1;
                    }
                    return Some(chars[index + 1..end].iter().collect());
                }
            }
        }
        index += 1;
    }
    None
}

/// Read a UTF-8 file the way Python's `open(path, encoding="utf-8")` does.
///
/// Text mode translates universal newlines, so `\r\n` and a lone `\r` both arrive as
/// `\n`; `expand_file_args` strips the ends afterwards, and an interior line ending
/// must keep matching the reference.
pub fn read_text_file(path: &str) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Python's `repr()` for a string, which the `cannot read ...` message quotes.
///
/// Only the parts a path can reach are reproduced: quote choice, backslash escapes,
/// the three named control escapes, and `\xNN` for the rest of ASCII's controls.
pub fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            _ if ch.is_control() => {
                out.push_str(&format!("\\x{:02x}", ch as u32));
            }
            _ => out.push(ch),
        }
    }
    out.push(quote);
    out
}

/// Python's `str.isspace()` (and `\s`): Unicode White_Space plus the four
/// information separators, which Rust's `char::is_whitespace` excludes.
pub fn is_python_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{1f}')
}

/// Python's `str.strip()` with no argument.
pub fn python_strip(text: &str) -> &str {
    text.trim_matches(is_python_space)
}

// ======================================================================
// argument coercion, the `x` grammar, and the opcode table
// ======================================================================

/// Python's `_count`: the first argument when it is all digits, else 1.
///
/// `"3"` counts; `"0x3"` does not, exactly as `str.isdigit()` decides it. A value wider
/// than `i64` saturates rather than wrapping, which is the closest a counted resume can
/// get to Python's unbounded loop.
pub fn count(args: &[String]) -> i64 {
    match args.first() {
        Some(first) if !first.is_empty() && first.chars().all(|character| character.is_ascii_digit()) => {
            first.parse::<i64>().unwrap_or(i64::MAX)
        }
        _ => 1,
    }
}

/// Python's `int(text, 0)`, with the reference's own error text on failure.
///
/// Accepts a sign, `0x`/`0o`/`0b` prefixes, and underscores between digits. Python's
/// base-0 rule that a leading zero is octal (and `010` is therefore invalid) is kept.
pub fn integer(text: &str, verb: &str) -> Result<i64, crate::commands::result::CmdError> {
    parse_python_int(text)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| crate::commands::result::CmdError::Session(format!("{verb}: {} is not a number", python_repr(text))))
}

fn parse_python_int(text: &str) -> Option<i128> {
    let trimmed = python_strip(text);
    if trimmed.is_empty() {
        return None;
    }
    let (negative, body) = match trimmed.as_bytes()[0] {
        b'-' => (true, &trimmed[1..]),
        b'+' => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if body.is_empty() {
        return None;
    }
    let (radix, digits) = if body.len() > 2 && (body.starts_with("0x") || body.starts_with("0X")) {
        (16u32, &body[2..])
    } else if body.len() > 2 && (body.starts_with("0o") || body.starts_with("0O")) {
        (8u32, &body[2..])
    } else if body.len() > 2 && (body.starts_with("0b") || body.starts_with("0B")) {
        (2u32, &body[2..])
    } else {
        // Base 0 rejects a leading zero unless the whole body is zeros.
        if body.len() > 1 && body.starts_with('0') && body.chars().any(|character| character != '0' && character != '_') {
            return None;
        }
        (10u32, body)
    };
    let cleaned: String = digits.chars().filter(|character| *character != '_').collect();
    if cleaned.is_empty() || cleaned.starts_with('_') || cleaned.ends_with('_') {
        return None;
    }
    let magnitude = i128::from_str_radix(&cleaned, radix).ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Python's `_breakpoint_numbers`: every argument as an integer, or the first bad one.
pub fn breakpoint_numbers(args: &[String], verb: &str) -> Result<Vec<i64>, crate::commands::result::CmdError> {
    args.iter().map(|argument| integer(argument, verb)).collect()
}

/// `_rhs_value`'s fast path: a bare decimal or `0x` literal, with no sign or units.
///
/// Anything else returns `None` and goes to the evaluator, which is what makes a bare
/// `0x<address>` literal usable for `set $stack[0]`.
pub fn unsigned_literal(text: &str) -> Option<revm::primitives::U256> {
    let text = python_strip(text);
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    if let Some(digits) = hex {
        if !digits.is_empty() && digits.chars().all(|character| character.is_ascii_hexdigit()) {
            return revm::primitives::U256::from_str_radix(digits, 16).ok();
        }
        return None;
    }
    if !text.is_empty() && text.chars().all(|character| character.is_ascii_digit()) {
        return revm::primitives::U256::from_str_radix(text, 10).ok();
    }
    None
}

/// The parsed `x/NFU` spec: count (None for the default 8), format and unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XFormat {
    pub count: Option<u64>,
    pub format: char,
    pub unit: char,
}

/// Python's `_X_FORMAT = ^/(\d*)([xduotcs]?)([bhwg]?)$`.
pub fn x_format(spec: &str) -> Option<XFormat> {
    let body = spec.strip_prefix('/')?;
    let chars: Vec<char> = body.chars().collect();
    let mut index = 0;
    let mut digits = String::new();
    while index < chars.len() && chars[index].is_ascii_digit() {
        digits.push(chars[index]);
        index += 1;
    }
    let format = if index < chars.len() && "xduotcs".contains(chars[index]) {
        let value = chars[index];
        index += 1;
        value
    } else {
        'x'
    };
    let unit = if index < chars.len() && "bhwg".contains(chars[index]) {
        let value = chars[index];
        index += 1;
        value
    } else {
        'g'
    };
    if index != chars.len() {
        return None;
    }
    let count = if digits.is_empty() { None } else { digits.parse::<u64>().ok() };
    if !digits.is_empty() && count.is_none() {
        return None;
    }
    Some(XFormat { count, format, unit })
}

/// `_UNIT_SIZES`: bytes per `b`/`h`/`w`/`g` unit, with `g` the default.
pub fn unit_size(unit: char) -> usize {
    match unit {
        'b' => 1,
        'h' => 2,
        'w' => 4,
        _ => 8,
    }
}

/// `_known_opcodes()`: every mnemonic in the disassembler's 256-entry table.
pub fn known_opcode(name: &str) -> bool {
    (0u8..=255).any(|opcode| crate::disasm::opcode_name(opcode) == Some(name))
}

// ======================================================================
// shlex and the verb split
// ======================================================================

/// Python's `shlex.split(text)` in its default POSIX mode.
///
/// `Err` mirrors the `ValueError` the processor catches before falling back to
/// `str.split()`. Quotes start an (empty) token, single quotes are literal, and inside
/// double quotes a backslash only escapes `"` and `\`; everywhere else it escapes the
/// next character.
pub fn shlex_split(text: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            '\'' => {
                let token = current.get_or_insert_with(String::new);
                index += 1;
                let mut closed = false;
                while index < chars.len() {
                    if chars[index] == '\'' {
                        closed = true;
                        index += 1;
                        break;
                    }
                    token.push(chars[index]);
                    index += 1;
                }
                if !closed {
                    return Err("No closing quotation".to_string());
                }
            }
            '"' => {
                let token = current.get_or_insert_with(String::new);
                index += 1;
                let mut closed = false;
                while index < chars.len() {
                    let inner = chars[index];
                    if inner == '"' {
                        closed = true;
                        index += 1;
                        break;
                    }
                    if inner == '\\' {
                        match chars.get(index + 1) {
                            Some(next) if *next == '"' || *next == '\\' => {
                                token.push(*next);
                                index += 2;
                                continue;
                            }
                            Some(next) => {
                                token.push('\\');
                                token.push(*next);
                                index += 2;
                                continue;
                            }
                            None => return Err("No escaped character".to_string()),
                        }
                    }
                    token.push(inner);
                    index += 1;
                }
                if !closed {
                    return Err("No closing quotation".to_string());
                }
            }
            '\\' => match chars.get(index + 1) {
                Some(next) => {
                    current.get_or_insert_with(String::new).push(*next);
                    index += 2;
                }
                None => return Err("No escaped character".to_string()),
            },
            ch if is_python_space(ch) => {
                if let Some(token) = current.take() {
                    tokens.push(token);
                }
                index += 1;
            }
            _ => {
                current.get_or_insert_with(String::new).push(ch);
                index += 1;
            }
        }
    }
    if let Some(token) = current.take() {
        tokens.push(token);
    }
    Ok(tokens)
}

/// `line.split(None, 1)`: the verb, then the rest with its leading whitespace removed.
pub fn split_verb(line: &str) -> (&str, &str) {
    let mut end = line.len();
    for (index, ch) in line.char_indices() {
        if is_python_space(ch) {
            end = index;
            break;
        }
    }
    if end == line.len() {
        return (line, "");
    }
    let mut rest_start = end;
    for (index, ch) in line.char_indices() {
        if index < end {
            continue;
        }
        if is_python_space(ch) {
            rest_start = index + ch.len_utf8();
        } else {
            break;
        }
    }
    (&line[..end], &line[rest_start.min(line.len())..])
}

/// Python's bare `int(text, 0)`, with the `ValueError` text the catch-all prints.
pub fn python_int(text: &str) -> Result<i64, crate::commands::result::CmdError> {
    let trimmed = python_strip(text);
    parse_python_int(trimmed)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| {
            crate::commands::result::CmdError::ValueError(format!("invalid literal for int() with base 0: {}", python_repr(text)))
        })
}
