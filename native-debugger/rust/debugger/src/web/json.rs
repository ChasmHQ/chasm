//! JSON the way the Python worker writes it: objects keep insertion order, integers are
//! unbounded, and `json.dumps(..., ensure_ascii=True)` escapes everything past ASCII.
//!
//! The workspace's `serde_json` sorts object keys (no `preserve_order`), and turning the
//! feature on would change every other crate's output with it, so responses are built
//! from this small value type instead. Requests are still parsed with `serde_json`.

use revm::primitives::U256;
use serde_json::Value;

use super::protocol::{MAX_ITEMS, MAX_SAFE_INTEGER, MAX_TEXT, WebError};

/// Equality is Python's `==`: two objects are equal when they hold the same keys with
/// equal values, whatever the order the keys were inserted in.
#[derive(Clone, Debug, Eq)]
pub enum Json {
    Null,
    Bool(bool),
    /// An integer literal: `-` and decimal digits.
    Int(String),
    Str(String),
    Arr(Vec<Json>),
    /// Insertion order, as a Python dict.
    Obj(Vec<(String, Json)>),
}

impl PartialEq for Json {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Json::Null, Json::Null) => true,
            (Json::Bool(left), Json::Bool(right)) => left == right,
            (Json::Int(left), Json::Int(right)) => left == right,
            (Json::Str(left), Json::Str(right)) => left == right,
            (Json::Arr(left), Json::Arr(right)) => left == right,
            (Json::Obj(left), Json::Obj(right)) => {
                left.len() == right.len() && left.iter().all(|(key, value)| right.iter().any(|(other_key, other_value)| other_key == key && other_value == value))
            }
            _ => false,
        }
    }
}

impl Json {
    pub fn obj<const N: usize>(entries: [(&str, Json); N]) -> Json {
        Json::Obj(entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
    }

    /// `dict[key] = value`: an existing key keeps its position.
    pub fn set(&mut self, key: &str, value: Json) {
        if let Json::Obj(entries) = self {
            match entries.iter_mut().find(|(existing, _)| existing == key) {
                Some(entry) => entry.1 = value,
                None => entries.push((key.to_string(), value)),
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(existing, _)| existing == key).map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn word(value: U256) -> Json {
        Json::Int(value.to_string())
    }

    /// `json.dumps(value, separators=(",", ":"), ensure_ascii=True)`.
    pub fn dumps(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, &Style { item: ",", key: ":", indent: None, ascii: true }, 0);
        out
    }

    /// `json.dumps(value)`: Python's default `", "` and `": "` separators.
    pub fn dumps_spaced(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, &Style { item: ", ", key: ": ", indent: None, ascii: true }, 0);
        out
    }

    /// pydantic's compact `to_json`: UTF-8 kept, only C0 controls escaped.
    pub fn pydantic(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, &Style { item: ",", key: ":", indent: None, ascii: false }, 0);
        out
    }

    /// pydantic's `to_json(..., indent=2)`: serde's pretty printer, UTF-8 kept.
    pub fn pydantic_pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, &Style { item: ",", key: ": ", indent: Some(2), ascii: false }, 0);
        out
    }

    fn write(&self, out: &mut String, style: &Style, depth: usize) {
        let newline = |out: &mut String, depth: usize| {
            if let Some(width) = style.indent {
                out.push('\n');
                out.extend(std::iter::repeat_n(' ', width * depth));
            }
        };
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(digits) => out.push_str(digits),
            Json::Str(text) => write_string(out, text, style.ascii),
            Json::Arr(items) => {
                out.push('[');
                for (index, child) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(style.item);
                    }
                    newline(out, depth + 1);
                    child.write(out, style, depth + 1);
                }
                if !items.is_empty() {
                    newline(out, depth);
                }
                out.push(']');
            }
            Json::Obj(entries) => {
                out.push('{');
                for (index, (name, child)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push_str(style.item);
                    }
                    newline(out, depth + 1);
                    write_string(out, name, style.ascii);
                    out.push_str(style.key);
                    child.write(out, style, depth + 1);
                }
                if !entries.is_empty() {
                    newline(out, depth);
                }
                out.push('}');
            }
        }
    }
}

struct Style {
    item: &'static str,
    key: &'static str,
    indent: Option<usize>,
    /// `ensure_ascii`: escape everything past ASCII (Python's `json`); off, only the C0
    /// controls are escaped and UTF-8 passes through (serde, which pydantic uses).
    ascii: bool,
}

fn write_string(out: &mut String, text: &str, ascii: bool) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            character if (character as u32) < 0x20 || (ascii && (character as u32) > 0x7e) => {
                let mut buffer = [0u16; 2];
                for unit in character.encode_utf16(&mut buffer) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Json::Bool(value)
    }
}

macro_rules! int_from {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Json {
            fn from(value: $kind) -> Self {
                Json::Int(value.to_string())
            }
        }
    )*};
}
int_from!(u8, u32, u64, usize, i32, i64, i128);

impl From<U256> for Json {
    fn from(value: U256) -> Self {
        Json::word(value)
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Json::Str(value.to_string())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Self {
        Json::Str(value)
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Self {
        value.map_or(Json::Null, Into::into)
    }
}

impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(value: Vec<T>) -> Self {
        Json::Arr(value.into_iter().map(Into::into).collect())
    }
}

/// A parsed `serde_json` value, keys in the order `serde_json` keeps them (sorted).
impl From<&Value> for Json {
    fn from(value: &Value) -> Self {
        match value {
            Value::Null => Json::Null,
            Value::Bool(flag) => Json::Bool(*flag),
            Value::Number(number) => Json::Int(number.to_string()),
            Value::String(text) => Json::Str(text.clone()),
            Value::Array(items) => Json::Arr(items.iter().map(Json::from).collect()),
            Value::Object(object) => Json::Obj(object.iter().map(|(key, child)| (key.clone(), Json::from(child))).collect()),
        }
    }
}

/// `json_value`: bound depth, node count, collection and string sizes, and turn
/// integers past 2**53 into decimal strings, recording every truncated path.
pub fn json_value(value: &Json) -> Result<Json, WebError> {
    let mut paths = Vec::new();
    let mut nodes = 0usize;
    let mut converted = convert(value, "$".to_string(), 0, &mut nodes, &mut paths)?;
    if !paths.is_empty() && matches!(converted, Json::Obj(_)) {
        converted.set("truncated", Json::Bool(true));
        converted.set(
            "truncation",
            Json::obj([
                ("paths", Json::Arr(paths.iter().take(MAX_ITEMS).cloned().map(Json::Str).collect())),
                ("limit", Json::from(MAX_ITEMS)),
                ("string_limit", Json::from(MAX_TEXT)),
            ]),
        );
    }
    Ok(converted)
}

fn convert(item: &Json, path: String, depth: usize, nodes: &mut usize, paths: &mut Vec<String>) -> Result<Json, WebError> {
    *nodes += 1;
    if depth > 20 || *nodes > 32_768 {
        paths.push(path);
        return Ok(Json::Null);
    }
    match item {
        Json::Null | Json::Bool(_) => Ok(item.clone()),
        Json::Int(digits) => {
            let magnitude = digits.trim_start_matches('-');
            let large = magnitude.len() > 16 || magnitude.parse::<i64>().map_or(true, |value| value > MAX_SAFE_INTEGER);
            Ok(if large { Json::Str(digits.clone()) } else { item.clone() })
        }
        Json::Str(text) => {
            if text.chars().count() > MAX_TEXT {
                paths.push(path);
                let kept: String = text.chars().take(MAX_TEXT).collect();
                return Ok(Json::Str(format!("{kept} [truncated]")));
            }
            Ok(item.clone())
        }
        Json::Arr(items) => {
            let mut items: &[Json] = items;
            if items.len() > MAX_ITEMS {
                paths.push(path.clone());
                items = &items[..MAX_ITEMS];
            }
            let mut out = Vec::with_capacity(items.len());
            for (index, child) in items.iter().enumerate() {
                out.push(convert(child, format!("{path}[{index}]"), depth + 1, nodes, paths)?);
            }
            Ok(Json::Arr(out))
        }
        Json::Obj(entries) => {
            let mut entries: &[(String, Json)] = entries;
            if entries.len() > MAX_ITEMS {
                paths.push(path.clone());
                entries = &entries[..MAX_ITEMS];
            }
            let mut out = Json::Obj(Vec::with_capacity(entries.len()));
            for (key, child) in entries {
                let converted = convert(child, format!("{path}.{key}"), depth + 1, nodes, paths)?;
                out.set(key, converted);
            }
            // `converted.get("decimal", False) is None`: only a present null gains it.
            if out.get("decimal") == Some(&Json::Null) {
                if let Some(Json::Str(encoded)) = out.get("hex") {
                    if encoded.len() == 66 && encoded.starts_with("0x") && encoded[2..].bytes().all(|byte| byte.is_ascii_hexdigit()) {
                        let value = U256::from_str_radix(&encoded[2..], 16).expect("64 hex digits fit a word");
                        out.set("decimal", Json::Str(value.to_string()));
                    }
                }
            }
            Ok(out)
        }
    }
}

/// Why `Json::parse` refused its input, in the terms Python's `json.loads` would.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Not JSON at all (`JSONDecodeError`).
    Invalid,
    /// `object_pairs_hook` saw a repeated key.
    Duplicate,
    /// A number with a fraction or exponent: the documents read here carry none.
    Float,
}

impl Json {
    /// `json.loads` with key order kept and duplicate keys refused, for the documents
    /// the debugger reads itself (captures). Integers stay exact text.
    pub fn parse(text: &str) -> Result<Json, ParseError> {
        let mut parser = Parser { bytes: text.as_bytes(), at: 0 };
        parser.space();
        let value = parser.value(0)?;
        parser.space();
        if parser.at != parser.bytes.len() {
            return Err(ParseError::Invalid);
        }
        Ok(value)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }

    /// The value as a `u64`, for a JSON integer that fits.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Int(digits) => digits.parse().ok(),
            _ => None,
        }
    }

    pub fn entries(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn items(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }

    /// Python's `set(dict) == {...}`.
    pub fn has_exactly(&self, keys: &[&str]) -> bool {
        match self {
            Json::Obj(entries) => entries.len() == keys.len() && keys.iter().all(|key| entries.iter().any(|(name, _)| name == key)),
            _ => false,
        }
    }

    /// `json.dumps(value, sort_keys=True, separators=(",", ":"))`.
    pub fn dumps_sorted(&self) -> String {
        self.sorted().dumps()
    }

    /// Every object's keys sorted, recursively, as `sort_keys=True` writes them.
    pub fn sorted(&self) -> Json {
        match self {
            Json::Arr(items) => Json::Arr(items.iter().map(Json::sorted).collect()),
            Json::Obj(entries) => {
                let mut entries: Vec<(String, Json)> = entries.iter().map(|(key, value)| (key.clone(), value.sorted())).collect();
                entries.sort_by(|left, right| left.0.cmp(&right.0));
                Json::Obj(entries)
            }
            other => other.clone(),
        }
    }

    /// `serde_json::Value` with sorted keys, for the engine's own deserialisers.
    pub fn to_value(&self) -> Value {
        match self {
            Json::Null => Value::Null,
            Json::Bool(flag) => Value::Bool(*flag),
            Json::Int(digits) => serde_json::from_str(digits).unwrap_or(Value::Null),
            Json::Str(text) => Value::String(text.clone()),
            Json::Arr(items) => Value::Array(items.iter().map(Json::to_value).collect()),
            Json::Obj(entries) => Value::Object(entries.iter().map(|(key, value)| (key.clone(), value.to_value())).collect()),
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.bytes.get(self.at).is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn eat(&mut self, literal: &str) -> bool {
        if self.bytes[self.at..].starts_with(literal.as_bytes()) {
            self.at += literal.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, ParseError> {
        if depth > 1000 {
            return Err(ParseError::Invalid);
        }
        match self.bytes.get(self.at) {
            Some(b'{') => {
                self.at += 1;
                let mut entries: Vec<(String, Json)> = Vec::new();
                self.space();
                if self.eat("}") {
                    return Ok(Json::Obj(entries));
                }
                loop {
                    self.space();
                    let key = self.string()?;
                    self.space();
                    if !self.eat(":") {
                        return Err(ParseError::Invalid);
                    }
                    self.space();
                    let value = self.value(depth + 1)?;
                    if entries.iter().any(|(existing, _)| *existing == key) {
                        return Err(ParseError::Duplicate);
                    }
                    entries.push((key, value));
                    self.space();
                    if self.eat(",") {
                        continue;
                    }
                    if self.eat("}") {
                        return Ok(Json::Obj(entries));
                    }
                    return Err(ParseError::Invalid);
                }
            }
            Some(b'[') => {
                self.at += 1;
                let mut items = Vec::new();
                self.space();
                if self.eat("]") {
                    return Ok(Json::Arr(items));
                }
                loop {
                    self.space();
                    items.push(self.value(depth + 1)?);
                    self.space();
                    if self.eat(",") {
                        continue;
                    }
                    if self.eat("]") {
                        return Ok(Json::Arr(items));
                    }
                    return Err(ParseError::Invalid);
                }
            }
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') if self.eat("true") => Ok(Json::Bool(true)),
            Some(b'f') if self.eat("false") => Ok(Json::Bool(false)),
            Some(b'n') if self.eat("null") => Ok(Json::Null),
            Some(b'-' | b'0'..=b'9') => {
                let start = self.at;
                if self.bytes[self.at] == b'-' {
                    self.at += 1;
                }
                let digits = self.at;
                while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                    self.at += 1;
                }
                let run = &self.bytes[digits..self.at];
                if run.is_empty() || (run.len() > 1 && run[0] == b'0') {
                    return Err(ParseError::Invalid);
                }
                if self.bytes.get(self.at).is_some_and(|byte| matches!(byte, b'.' | b'e' | b'E')) {
                    return Err(ParseError::Float);
                }
                let text = std::str::from_utf8(&self.bytes[start..self.at]).map_err(|_| ParseError::Invalid)?;
                Ok(Json::Int(if text == "-0" { "0".to_string() } else { text.to_string() }))
            }
            _ => Err(ParseError::Invalid),
        }
    }

    fn string(&mut self) -> Result<String, ParseError> {
        if !self.eat("\"") {
            return Err(ParseError::Invalid);
        }
        let mut out = String::new();
        let mut pending_high: Option<u16> = None;
        loop {
            let Some(&byte) = self.bytes.get(self.at) else { return Err(ParseError::Invalid) };
            match byte {
                b'"' => {
                    self.at += 1;
                    if pending_high.is_some() {
                        out.push('\u{fffd}');
                    }
                    return Ok(out);
                }
                b'\\' => {
                    self.at += 1;
                    let escape = *self.bytes.get(self.at).ok_or(ParseError::Invalid)?;
                    self.at += 1;
                    let simple = match escape {
                        b'"' => Some('"'),
                        b'\\' => Some('\\'),
                        b'/' => Some('/'),
                        b'b' => Some('\u{08}'),
                        b'f' => Some('\u{0c}'),
                        b'n' => Some('\n'),
                        b'r' => Some('\r'),
                        b't' => Some('\t'),
                        b'u' => None,
                        _ => return Err(ParseError::Invalid),
                    };
                    if let Some(character) = simple {
                        if pending_high.take().is_some() {
                            out.push('\u{fffd}');
                        }
                        out.push(character);
                        continue;
                    }
                    let hex = self.bytes.get(self.at..self.at + 4).ok_or(ParseError::Invalid)?;
                    let unit = u16::from_str_radix(std::str::from_utf8(hex).map_err(|_| ParseError::Invalid)?, 16).map_err(|_| ParseError::Invalid)?;
                    self.at += 4;
                    match (pending_high.take(), unit) {
                        (Some(high), 0xdc00..=0xdfff) => {
                            let code = 0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(unit) - 0xdc00);
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        (previous, 0xd800..=0xdbff) => {
                            if previous.is_some() {
                                out.push('\u{fffd}');
                            }
                            pending_high = Some(unit);
                        }
                        (previous, _) => {
                            if previous.is_some() {
                                out.push('\u{fffd}');
                            }
                            out.push(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'));
                        }
                    }
                }
                0x00..=0x1f => return Err(ParseError::Invalid),
                _ => {
                    if pending_high.take().is_some() {
                        out.push('\u{fffd}');
                    }
                    let rest = std::str::from_utf8(&self.bytes[self.at..]).map_err(|_| ParseError::Invalid)?;
                    let character = rest.chars().next().ok_or(ParseError::Invalid)?;
                    out.push(character);
                    self.at += character.len_utf8();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_in_order_and_refuses_duplicates() {
        let value = Json::parse(r#"{"b": 1, "a": [true, null, "x\u00e9\ud83d\ude00"], "c": {}}"#).unwrap();
        assert_eq!(value.dumps(), r#"{"b":1,"a":[true,null,"x\u00e9\ud83d\ude00"],"c":{}}"#);
        assert_eq!(Json::parse(r#"{"a": 1, "a": 2}"#), Err(ParseError::Duplicate));
        assert_eq!(Json::parse("[1.5]"), Err(ParseError::Float));
        assert_eq!(Json::parse("[01]"), Err(ParseError::Invalid));
        assert_eq!(Json::parse("[1] x"), Err(ParseError::Invalid));
        assert_eq!(value.dumps_sorted(), r#"{"a":[true,null,"x\u00e9\ud83d\ude00"],"b":1,"c":{}}"#);
    }

    /// Pinned against Python's `json.dumps(..., separators=(",", ":"), ensure_ascii=True)`
    /// over every control character, the quote, backslash, slash, DEL and past-ASCII.
    #[test]
    fn dumps_like_python() {
        let mut text: String = (0u32..0x22).map(|code| char::from_u32(code).unwrap()).collect();
        text.push_str("\\/\u{7f}\u{80}\u{2028}\u{1f600}");
        let value = Json::obj([("k", Json::from(text)), ("n", Json::Arr(vec![Json::from(1u64), Json::Null, Json::Bool(true)]))]);
        let expected = r#"{"k":"\u0000\u0001\u0002\u0003\u0004\u0005\u0006\u0007\b\t\n\u000b\f\r\u000e\u000f\u0010\u0011\u0012\u0013\u0014\u0015\u0016\u0017\u0018\u0019\u001a\u001b\u001c\u001d\u001e\u001f !\\/\u007f\u0080\u2028\ud83d\ude00","n":[1,null,true]}"#;
        assert_eq!(value.dumps(), expected);
        assert_eq!(Json::obj([("a", Json::from(1u64)), ("b", Json::Arr(vec![Json::Null, Json::Null]))]).dumps_spaced(), r#"{"a": 1, "b": [null, null]}"#);
        // pydantic_core.to_json: only C0 controls escaped, the rest passes through.
        let expected = "{\"k\":\"\\u0000\\u0001\\u0002\\u0003\\u0004\\u0005\\u0006\\u0007\\b\\t\\n\\u000b\\f\\r\\u000e\\u000f\\u0010\\u0011\\u0012\\u0013\\u0014\\u0015\\u0016\\u0017\\u0018\\u0019\\u001a\\u001b\\u001c\\u001d\\u001e\\u001f !\\\\/\u{7f}\u{80}\u{2028}\u{1f600}\",\"n\":[1,null,true]}";
        assert_eq!(value.pydantic(), expected);
    }

    /// pydantic_core.to_json(..., indent=2), pinned from Python.
    #[test]
    fn pretty_prints_like_pydantic() {
        let value = Json::obj([
            ("a", Json::Arr(vec![])),
            ("b", Json::Obj(vec![])),
            ("c", Json::Arr(vec![Json::from(1u64), Json::obj([("d", Json::Null)])])),
            ("e", Json::from("é—\n\u{7f}\u{1f600}")),
            ("g", Json::Int("1000000000000000000000000000000".to_string())),
            ("h", Json::Bool(true)),
            ("i", Json::from(-3i64)),
            ("k", Json::obj([("x", Json::Arr(vec![]))])),
        ]);
        let expected = "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    {\n      \"d\": null\n    }\n  ],\n  \"e\": \"é—\\n\u{7f}\u{1f600}\",\n  \"g\": 1000000000000000000000000000000,\n  \"h\": true,\n  \"i\": -3,\n  \"k\": {\n    \"x\": []\n  }\n}";
        assert_eq!(value.pydantic_pretty(), expected);
        assert_eq!(Json::Obj(vec![]).pydantic_pretty(), "{}");
    }

    #[test]
    fn large_integers_become_strings_and_truncation_keeps_the_key_position() {
        let value = Json::obj([("truncated", Json::Bool(false)), ("big", Json::from(1u64 << 60)), ("items", Json::Arr((0..130u64).map(Json::from).collect()))]);
        let out = json_value(&value).unwrap();
        let Json::Obj(entries) = &out else { panic!() };
        assert_eq!(entries[0], ("truncated".to_string(), Json::Bool(true)));
        assert_eq!(entries[1].1, Json::Str((1u64 << 60).to_string()));
        assert_eq!(entries.last().unwrap().0, "truncation");
    }
}
