//! Lexing and parsing Yul at the prompt.
//!
//! Ported from `src/chasm_debugger/assembly/parser.py`. `has_builtin_head` plus `lexes`
//! are the two halves of the assembly-vs-Solidity decision: the head must name a known
//! builtin, and every character must be one Yul can read (Yul has no `.`, so
//! `keccak256(abi.encode(owner))` stays on the Solidity path).

use revm::primitives::U256;

use super::builtins::{blocked_reason, builtin, is_known, AsmError};

/// One parsed statement: a literal or a builtin call. Python's `Literal` / `Call`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Literal {
        value: U256,
        text: String,
    },
    Call {
        name: String,
        args: Vec<Node>,
        text: String,
    },
}

impl Node {
    /// The statement's source text, as the row shows it.
    pub fn text(&self) -> &str {
        match self {
            Node::Literal { text, .. } | Node::Call { text, .. } => text,
        }
    }

    /// The name to quote when this node is used where a value is needed.
    pub fn value_name(&self) -> &str {
        match self {
            Node::Call { name, .. } => name,
            Node::Literal { .. } => "?",
        }
    }
}

/// `1 ether` is not Yul, but the unit suffix is what makes `set var` pleasant to use.
fn ether_unit(name: &str) -> Option<u64> {
    match name {
        "wei" => Some(1),
        "gwei" => Some(1_000_000_000),
        "szabo" => Some(1_000_000_000_000),
        "finney" => Some(1_000_000_000_000_000),
        "ether" => Some(1_000_000_000_000_000_000),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Hex,
    Number,
    Str,
    Name,
    Punct,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    text: String,
    pos: usize,
}

/// Python's `str.isspace()`: White_Space plus the four C0 separators re's `\s` accepts.
fn is_python_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

/// Python's `str.strip()`, so trailing whitespace slicing matches.
fn python_strip(text: &str) -> &str {
    text.trim_matches(is_python_space)
}

/// Python's `repr` of a str, for the error messages that quote one.
fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for character in text.chars() {
        if character == '\\' {
            out.push_str("\\\\");
        } else if character == quote {
            out.push('\\');
            out.push(character);
        } else if character == '\t' {
            out.push_str("\\t");
        } else if character == '\n' {
            out.push_str("\\n");
        } else if character == '\r' {
            out.push_str("\\r");
        } else if is_printable(character) {
            out.push(character);
        } else if (character as u32) <= 0xff {
            out.push_str(&format!("\\x{:02x}", character as u32));
        } else if (character as u32) <= 0xffff {
            out.push_str(&format!("\\u{:04x}", character as u32));
        } else {
            out.push_str(&format!("\\U{:08x}", character as u32));
        }
    }
    out.push(quote);
    out
}

/// `str.isprintable`: everything but Cc, Cf, Cs, Co, Cn and the separators, space aside.
fn is_printable(character: char) -> bool {
    character == ' ' || (!character.is_control() && !character.is_whitespace())
}

/// Start of a string token at `start`, or None when the literal never closes.
///
/// Python's pattern is `"(?:[^"\\]|\\.)*"`: a raw newline is allowed inside, but a
/// backslash-newline is not, because `.` stops at the newline.
fn scan_string(characters: &[char], start: usize) -> Option<usize> {
    let quote = characters[start];
    let mut index = start + 1;
    while index < characters.len() {
        let character = characters[index];
        if character == quote {
            return Some(index + 1);
        }
        if character == '\\' {
            if index + 1 >= characters.len() || characters[index + 1] == '\n' {
                return None;
            }
            index += 2;
            continue;
        }
        index += 1;
    }
    None
}

fn tokenize(source: &str) -> Result<Vec<Token>, AsmError> {
    let characters: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < characters.len() {
        let character = characters[pos];
        if is_python_space(character) {
            while pos < characters.len() && is_python_space(characters[pos]) {
                pos += 1;
            }
            continue;
        }
        if character == '0' && pos + 1 < characters.len() && (characters[pos + 1] == 'x' || characters[pos + 1] == 'X') {
            let mut end = pos + 2;
            while end < characters.len() && (characters[end].is_ascii_hexdigit() || characters[end] == '_') {
                end += 1;
            }
            if end > pos + 2 {
                tokens.push(Token { kind: Kind::Hex, text: characters[pos..end].iter().collect(), pos });
                pos = end;
                continue;
            }
        }
        if character.is_ascii_digit() {
            let mut end = pos + 1;
            while end < characters.len() && (characters[end].is_ascii_digit() || characters[end] == '_') {
                end += 1;
            }
            tokens.push(Token { kind: Kind::Number, text: characters[pos..end].iter().collect(), pos });
            pos = end;
            continue;
        }
        if character == '"' || character == '\'' {
            let Some(end) = scan_string(&characters, pos) else {
                return Err(AsmError::new(format!("cannot read {} at position {pos}", python_repr(&character.to_string()))));
            };
            tokens.push(Token { kind: Kind::Str, text: characters[pos..end].iter().collect(), pos });
            pos = end;
            continue;
        }
        if character == '_' || character.is_ascii_alphabetic() {
            let mut end = pos + 1;
            while end < characters.len() && (characters[end] == '_' || characters[end].is_ascii_alphanumeric()) {
                end += 1;
            }
            tokens.push(Token { kind: Kind::Name, text: characters[pos..end].iter().collect(), pos });
            pos = end;
            continue;
        }
        if matches!(character, '(' | ')' | ',' | ';') {
            tokens.push(Token { kind: Kind::Punct, text: character.to_string(), pos });
            pos += 1;
            continue;
        }
        return Err(AsmError::new(format!("cannot read {} at position {pos}", python_repr(&character.to_string()))));
    }
    Ok(tokens)
}

/// Decode a string literal's body the way Python's `unicode_escape` + `latin-1` does.
///
/// The literal's text is first UTF-8 encoded, so a raw non-ASCII character keeps its
/// byte sequence; escapes then produce latin-1 bytes.
fn decode_string(body: &str) -> Result<Vec<u8>, AsmError> {
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != b'\\' {
            out.push(byte);
            index += 1;
            continue;
        }
        index += 1;
        let Some(&escape) = bytes.get(index) else {
            return Err(AsmError::new("a string literal ends in a backslash"));
        };
        match escape {
            b'\n' => {
                index += 1;
            }
            b'\\' | b'\'' | b'"' => {
                out.push(escape);
                index += 1;
            }
            b'a' => {
                out.push(0x07);
                index += 1;
            }
            b'b' => {
                out.push(0x08);
                index += 1;
            }
            b'f' => {
                out.push(0x0c);
                index += 1;
            }
            b'n' => {
                out.push(b'\n');
                index += 1;
            }
            b'r' => {
                out.push(b'\r');
                index += 1;
            }
            b't' => {
                out.push(b'\t');
                index += 1;
            }
            b'v' => {
                out.push(0x0b);
                index += 1;
            }
            b'0'..=b'7' => {
                let mut value = 0u32;
                let mut digits = 0;
                while digits < 3 {
                    match bytes.get(index) {
                        Some(digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            index += 1;
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                out.push(latin_1(value)?);
            }
            b'x' => {
                index += 1;
                let Some(value) = hex_digits(bytes, index, 2) else {
                    return Err(AsmError::new("a string literal has a truncated \\x escape"));
                };
                index += 2;
                out.push(latin_1(value)?);
            }
            b'u' => {
                index += 1;
                let Some(value) = hex_digits(bytes, index, 4) else {
                    return Err(AsmError::new("a string literal has a truncated \\u escape"));
                };
                index += 4;
                out.push(latin_1(value)?);
            }
            b'U' => {
                index += 1;
                let Some(value) = hex_digits(bytes, index, 8) else {
                    return Err(AsmError::new("a string literal has a truncated \\U escape"));
                };
                index += 8;
                out.push(latin_1(value)?);
            }
            b'N' => return Err(AsmError::new("a string literal does not support \\N names")),
            other => {
                // Python leaves an unknown escape as the backslash and the character.
                out.push(b'\\');
                out.push(other);
                index += 1;
            }
        }
    }
    Ok(out)
}

fn hex_digits(bytes: &[u8], start: usize, count: usize) -> Option<u32> {
    let digits = bytes.get(start..start + count)?;
    let mut value = 0u32;
    for digit in digits {
        value = value * 16 + char::from(*digit).to_digit(16)?;
    }
    Some(value)
}

/// `latin-1`'s encode: an escaped codepoint above 0xFF cannot become a byte.
fn latin_1(value: u32) -> Result<u8, AsmError> {
    u8::try_from(value).map_err(|_| AsmError::new(format!("a string literal escapes U+{value:04X}, outside latin-1")))
}

struct Parser {
    characters: Vec<char>,
    tokens: Vec<Token>,
    index: usize,
}

impl Parser {
    fn new(source: &str) -> Result<Self, AsmError> {
        Ok(Self {
            characters: source.chars().collect(),
            tokens: tokenize(source)?,
            index: 0,
        })
    }

    fn current(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn take(&mut self) -> Result<Token, AsmError> {
        let Some(token) = self.current() else {
            return Err(AsmError::new("unexpected end of input"));
        };
        let token = token.clone();
        self.index += 1;
        Ok(token)
    }

    fn accept(&mut self, text: &str) -> bool {
        if self.current().is_some_and(|token| token.text == text) {
            self.index += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, text: &str) -> Result<Token, AsmError> {
        let Some(token) = self.current() else {
            return Err(AsmError::new(format!("expected {} but the input ended", python_repr(text))));
        };
        if token.text != text {
            return Err(AsmError::new(format!("expected {} but found {}", python_repr(text), python_repr(&token.text))));
        }
        let token = token.clone();
        self.index += 1;
        Ok(token)
    }

    fn parse_program(&mut self) -> Result<Vec<Node>, AsmError> {
        let mut statements = Vec::new();
        while self.current().is_some() {
            if self.accept(";") {
                continue;
            }
            statements.push(self.parse_expression()?);
            if self.current().is_some() && !self.accept(";") {
                let token = self.take()?;
                return Err(AsmError::new(format!("expected ';' between statements but found {}", python_repr(&token.text))));
            }
        }
        if statements.is_empty() {
            return Err(AsmError::new("nothing to run"));
        }
        Ok(statements)
    }

    fn parse_expression(&mut self) -> Result<Node, AsmError> {
        let token = self.take()?;
        match token.kind {
            Kind::Hex | Kind::Number => self.number(token),
            Kind::Str => self.string_literal(&token),
            Kind::Name => {
                if token.text == "true" || token.text == "false" {
                    return Ok(Node::Literal { value: U256::from(u8::from(token.text == "true")), text: token.text });
                }
                self.call(&token)
            }
            Kind::Punct => Err(AsmError::new(format!("expected a value or a builtin but found {}", python_repr(&token.text)))),
        }
    }

    fn number(&mut self, token: Token) -> Result<Node, AsmError> {
        let digits: String = token.text.chars().filter(|character| *character != '_').collect();
        let (body, radix) = if digits.len() > 2 && (digits.starts_with("0x") || digits.starts_with("0X")) {
            (&digits[2..], 16)
        } else {
            (digits.as_str(), 10)
        };
        let value = U256::from_str_radix(body, radix)
            .map_err(|_| AsmError::new(format!("{} does not fit in an EVM word", python_repr(&token.text))))?;
        if let Some(unit) = self.current() {
            if unit.kind == Kind::Name {
                if let Some(multiplier) = ether_unit(&unit.text) {
                    let unit_text = unit.text.clone();
                    self.index += 1;
                    let value = value
                        .checked_mul(U256::from(multiplier))
                        .ok_or_else(|| AsmError::new(format!("{} does not fit in an EVM word", python_repr(&format!("{} {}", token.text, unit_text)))))?;
                    return Ok(Node::Literal { value, text: format!("{} {}", token.text, unit_text) });
                }
            }
        }
        Ok(Node::Literal { value, text: token.text })
    }

    fn string_literal(&self, token: &Token) -> Result<Node, AsmError> {
        let body: String = token.text.chars().skip(1).take(token.text.chars().count().saturating_sub(2)).collect();
        let decoded = decode_string(&body)?;
        if decoded.len() > 32 {
            return Err(AsmError::new("a string literal is at most 32 bytes"));
        }
        // Yul pads a string literal on the right, which is what makes
        // `mstore(0x80, "hi")` land the characters at the start of the word.
        let mut word = [0u8; 32];
        word[..decoded.len()].copy_from_slice(&decoded);
        Ok(Node::Literal { value: U256::from_be_bytes(word), text: token.text.clone() })
    }

    fn call(&mut self, token: &Token) -> Result<Node, AsmError> {
        let name = token.text.clone();
        let lowered = name.to_ascii_lowercase();
        if let Some(reason) = blocked_reason(&lowered) {
            return Err(AsmError::new(format!("`{lowered}`: {reason}")));
        }
        let Some(builtin) = builtin(&lowered) else {
            return Err(AsmError::new(format!("unknown Yul builtin `{name}`; `help assembly` lists them all")));
        };
        if self.current().is_none_or(|current| current.text != "(") {
            return Err(AsmError::new(format!(
                "`{name}` is not a value; Yul builtins are always called, as in `{}`",
                builtin.signature()
            )));
        }
        self.expect("(")?;
        let mut args = Vec::new();
        if !self.accept(")") {
            loop {
                args.push(self.parse_expression()?);
                if self.accept(")") {
                    break;
                }
                self.expect(",")?;
            }
        }
        if args.len() != builtin.inputs {
            return Err(AsmError::new(format!("`{}` takes {} argument(s), got {}", builtin.signature(), builtin.inputs, args.len())));
        }
        let end = self.current().map_or(self.characters.len(), |current| current.pos);
        let text = python_strip(&self.characters[token.pos..end].iter().collect::<String>()).to_string();
        Ok(Node::Call { name: lowered, args, text })
    }
}

/// Parse `;`-separated Yul expression statements.
///
/// Raises [`AsmError`] on any syntax error, unknown builtin, blocked builtin or wrong
/// arity, with Python's own message.
pub fn parse(source: &str) -> Result<Vec<Node>, AsmError> {
    if python_strip(source).is_empty() {
        return Err(AsmError::new("nothing to run"));
    }
    Parser::new(source)?.parse_program()
}

/// True when a bare prompt line opens with a call to a Yul builtin.
///
/// First half of the assembly-vs-Solidity decision: requiring a known builtin leaves a
/// contract's own `foo(1)` on the Solidity path. A blocked name counts as known, so
/// `revert(0, 0)` gets the Yul reason instead of `Undeclared identifier`. Second half is
/// [`lexes`], below.
pub fn has_builtin_head(line: &str) -> bool {
    let characters: Vec<char> = python_strip(line).chars().collect();
    let Some(&first) = characters.first() else {
        return false;
    };
    if first != '_' && !first.is_ascii_alphabetic() {
        return false;
    }
    let mut end = 1;
    while end < characters.len() && (characters[end] == '_' || characters[end].is_ascii_alphanumeric()) {
        end += 1;
    }
    let name: String = characters[..end].iter().collect::<String>().to_ascii_lowercase();
    let mut cursor = end;
    while cursor < characters.len() && is_python_space(characters[cursor]) {
        cursor += 1;
    }
    cursor < characters.len() && characters[cursor] == '(' && is_known(&name)
}

/// True when every character of `source` is one Yul can read.
///
/// Keeps `keccak256(abi.encode(owner))` (a Solidity expression whose head shares a
/// builtin's name) on the Solidity path, since Yul has no `.`. Runs after
/// convenience-variable substitution, or `mstore(0x80, $storage[1])` would be rejected
/// for the `$` about to become a number.
pub fn lexes(source: &str) -> bool {
    tokenize(python_strip(source)).is_ok()
}
