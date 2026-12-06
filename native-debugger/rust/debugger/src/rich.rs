//! Printing the way Rich's `Console.print` does to a pipe.
//!
//! The runners print through Rich in Python. With no terminal attached Rich drops the
//! colours, keeps the text and wraps it to the console width (`COLUMNS`, else 80). The
//! wrap is Rich's word wrap: a line breaks before the word that would overflow, keeps the
//! whitespace that ends the line, and splits a word longer than the width outright.

use crate::commands::values::plain as strip_markup;

/// The width Rich picks without a terminal: `COLUMNS` when set, else 80.
///
/// On Windows, when stdout is not a VT console (a pipe or file), Rich runs in
/// `legacy_windows` mode and gives up one column to avoid the cursor wrapping.
pub fn console_width() -> usize {
    let columns = std::env::var("COLUMNS").ok().filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())).and_then(|value| value.parse().ok());
    let width: usize = columns.filter(|width: &usize| *width > 0).unwrap_or(80);
    if legacy_windows() { width.saturating_sub(1) } else { width }
}

/// Rich's `detect_legacy_windows`: Windows without a virtual-terminal console on stdout.
fn legacy_windows() -> bool {
    cfg!(windows) && !std::io::IsTerminal::is_terminal(&std::io::stdout())
}

/// Python's text-mode stdout on Windows turns every newline into CRLF.
pub fn line_ending() -> &'static str {
    if cfg!(windows) { "\r\n" } else { "\n" }
}

/// Write already-rendered text with the platform's text-mode line endings.
pub fn write_text(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = std::io::Write::write_all(&mut out, text.replace('\n', line_ending()).as_bytes());
}

/// Rich's markup rendered as plain text and wrapped to `width`, one string per line.
pub fn render(markup: &str, width: usize) -> String {
    render_plain(&strip_markup(markup), width)
}

/// Rich drops these control characters before it lays text out (BEL, BS, VT, FF, CR).
/// It matters for sources with CRLF line endings: the `\r` never reaches the output.
fn strip_control(text: &str) -> String {
    text.chars().filter(|character| !matches!(character, '\u{07}' | '\u{08}' | '\u{0b}' | '\u{0c}' | '\r')).collect()
}

/// Already-plain text (markup stripped elsewhere) wrapped as Rich wraps it.
pub fn render_plain(text: &str, width: usize) -> String {
    let text = strip_control(text);
    let mut out = String::new();
    for line in text.split('\n') {
        for wrapped in wrap_line(&expand_tabs(line), width) {
            out.push_str(&wrapped);
            out.push('\n');
        }
    }
    out
}

/// Print `markup` as Rich does to a pipe.
pub fn print(markup: &str) {
    write_text(&render(markup, console_width()));
}

/// Tabs to the next multiple of 8, as Rich expands them.
fn expand_tabs(line: &str) -> String {
    let mut out = String::new();
    let mut column = 0;
    for character in line.chars() {
        if character == '\t' {
            let spaces = 8 - column % 8;
            out.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            out.push(character);
            column += 1;
        }
    }
    out
}

/// Split a line into words, each carrying the whitespace that follows it.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_space = false;
    for character in line.chars() {
        if character == ' ' {
            in_space = true;
            current.push(character);
        } else {
            if in_space {
                words.push(std::mem::take(&mut current));
                in_space = false;
            }
            current.push(character);
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn wrap_line(line: &str, width: usize) -> Vec<String> {
    if line.chars().count() <= width {
        return vec![line.to_string()];
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in words(line) {
        let length = current.chars().count();
        let body = word.trim_end_matches(' ');
        if length + body.chars().count() <= width || current.is_empty() {
            if current.is_empty() && body.chars().count() > width {
                // A word longer than the width is cut into width-sized pieces.
                let characters: Vec<char> = word.chars().collect();
                let mut chunks = characters.chunks(width).map(|chunk| chunk.iter().collect::<String>()).collect::<Vec<_>>();
                let last = chunks.pop().unwrap_or_default();
                lines.extend(chunks);
                current = last;
                continue;
            }
            current.push_str(&word);
            // Trailing spaces past the width are dropped, as Rich crops them.
            if current.chars().count() > width {
                current = current.chars().take(width).collect();
            }
        } else {
            lines.push(std::mem::take(&mut current));
            current = word.clone();
            if body.chars().count() > width {
                let characters: Vec<char> = word.chars().collect();
                let mut chunks = characters.chunks(width).map(|chunk| chunk.iter().collect::<String>()).collect::<Vec<_>>();
                let last = chunks.pop().unwrap_or_default();
                lines.extend(chunks);
                current = last;
            } else if current.chars().count() > width {
                current = current.chars().take(width).collect();
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// One node of Rich's repr tree (`rich.pretty.Node`) for a JSON-shaped value.
struct Node {
    key_repr: String,
    value_repr: String,
    open_brace: &'static str,
    close_brace: &'static str,
    empty: &'static str,
    last: bool,
    children: Option<Vec<Node>>,
}

impl Node {
    fn tokens(&self, out: &mut String) {
        if !self.key_repr.is_empty() {
            out.push_str(&self.key_repr);
            out.push_str(": ");
        }
        if !self.value_repr.is_empty() {
            out.push_str(&self.value_repr);
        } else if let Some(children) = &self.children {
            if children.is_empty() {
                out.push_str(self.empty);
            } else {
                out.push_str(self.open_brace);
                for child in children {
                    child.tokens(out);
                    if !child.last {
                        out.push_str(", ");
                    }
                }
                out.push_str(self.close_brace);
            }
        }
    }

    fn text(&self) -> String {
        let mut out = String::new();
        self.tokens(&mut out);
        out
    }
}

/// Python's `repr()` of a JSON value, as `rich.pretty.traverse` sees it.
fn traverse(value: &crate::web::json::Json, key: Option<&str>, last: bool) -> Node {
    use crate::web::json::Json;
    let key_repr = key.map(crate::cheatcodes::util::str_repr).unwrap_or_default();
    let mut node = Node { key_repr, value_repr: String::new(), open_brace: "", close_brace: "", empty: "", last, children: None };
    match value {
        Json::Null => node.value_repr = "None".to_string(),
        Json::Bool(true) => node.value_repr = "True".to_string(),
        Json::Bool(false) => node.value_repr = "False".to_string(),
        Json::Int(digits) => node.value_repr = digits.clone(),
        Json::Str(text) => node.value_repr = crate::cheatcodes::util::str_repr(text),
        Json::Arr(items) => {
            node.open_brace = "[";
            node.close_brace = "]";
            node.empty = "[]";
            let count = items.len();
            node.children = Some(items.iter().enumerate().map(|(index, item)| traverse(item, None, index + 1 == count)).collect());
        }
        Json::Obj(entries) => {
            node.open_brace = "{";
            node.close_brace = "}";
            node.empty = "{}";
            let count = entries.len();
            node.children = Some(entries.iter().enumerate().map(|(index, (name, item))| traverse(item, Some(name), index + 1 == count)).collect());
        }
    }
    node
}

/// `rich.pretty.pretty_repr(value, max_width=width, indent_size=4)`.
pub fn pretty_repr(value: &crate::web::json::Json, max_width: usize) -> String {
    struct Line {
        node: Option<Node>,
        text: String,
        suffix: String,
        whitespace: String,
        last: bool,
    }
    let root = traverse(value, None, true);
    let mut lines = vec![Line { node: Some(root), text: String::new(), suffix: String::new(), whitespace: String::new(), last: false }];
    let mut index = 0;
    while index < lines.len() {
        let expandable = lines[index].node.as_ref().is_some_and(|node| node.children.as_ref().is_some_and(|children| !children.is_empty()));
        let fits = {
            let line = &lines[index];
            let start = line.whitespace.chars().count() + line.text.chars().count() + line.suffix.chars().count();
            line.node.as_ref().is_none_or(|node| start + node.text().chars().count() <= max_width)
        };
        if expandable && !fits {
            let line = lines.remove(index);
            let node = line.node.expect("expandable");
            let opener = if node.key_repr.is_empty() { node.open_brace.to_string() } else { format!("{}: {}", node.key_repr, node.open_brace) };
            let mut expanded = vec![Line { node: None, text: opener, suffix: String::new(), whitespace: line.whitespace.clone(), last: false }];
            let child_whitespace = format!("{}    ", line.whitespace);
            let children = node.children.expect("expandable");
            let count = children.len();
            for (position, child) in children.into_iter().enumerate() {
                expanded.push(Line { node: Some(child), text: String::new(), suffix: ", ".to_string(), whitespace: child_whitespace.clone(), last: position + 1 == count });
            }
            expanded.push(Line { node: None, text: node.close_brace.to_string(), suffix: line.suffix.clone(), whitespace: line.whitespace, last: line.last });
            lines.splice(index..index, expanded);
        }
        index += 1;
    }
    lines
        .iter()
        .map(|line| {
            let body = line.node.as_ref().map(Node::text).unwrap_or_default();
            if line.last { format!("{}{}{}", line.whitespace, line.text, body) } else { format!("{}{}{}{}", line.whitespace, line.text, body, line.suffix.trim_end()) }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `Console.print(value, markup=False)` for a dict or list: Rich pretty-prints it at the
/// console width, then wraps it like any other text.
pub fn print_pretty(value: &crate::web::json::Json) {
    let width = console_width();
    write_text(&render_plain(&pretty_repr(value, width), width));
}

/// `Console.print(text, markup=False)`: wrapped, markup left alone.
pub fn print_plain(text: &str) {
    write_text(&render_plain(text, console_width()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pinned from `rich.console.Console().print(value)` at COLUMNS=100 and 60 on a pipe
    /// (Windows legacy width, so 99 and 59).
    #[test]
    fn pretty_prints_like_rich() {
        let value = crate::web::json::Json::parse(r#"{"a": "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", "b": [1, 2, {"c": null, "d": true, "e": "yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"}], "f": {}, "g": []}"#).unwrap();
        assert_eq!(
            render_plain(&pretty_repr(&value, 99), 99),
            "{\n    'a': 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx',\n    'b': [\n        1,\n        2,\n        {'c': None, 'd': True, 'e': 'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy'}\n    ],\n    'f': {},\n    'g': []\n}\n"
        );
        assert_eq!(
            render_plain(&pretty_repr(&value, 59), 59),
            "{\n    'a': 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx',\n    'b': [\n        1,\n        2,\n        {\n            'c': None,\n            'd': True,\n            'e': \n'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy'\n        }\n    ],\n    'f': {},\n    'g': []\n}\n"
        );
    }

    #[test]
    fn wraps_like_rich_to_a_pipe() {
        let cases = [
            ("a  b   c d e f g h i j k l m n o p", "a  b   c d e f g h i\nj k l m n o p\n"),
            ("word    spaced      out    here    again   x", "word    spaced      \nout    here    again\nx\n"),
            ("  lead space words go here and here", "  lead space words \ngo here and here\n"),
            ("ab\tcd ef gh ij kl mn op qr", "ab      cd ef gh ij \nkl mn op qr\n"),
            ("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", "xxxxxxxxxxxxxxxxxxxx\nxxxxxxxxxxxxxxxxxxxx\nxxxxx\n"),
            ("short", "short\n"),
        ];
        for (input, expected) in cases {
            assert_eq!(render(input, 20), expected, "{input:?}");
        }
    }

    #[test]
    fn wraps_a_long_word_after_text_like_rich() {
        let text = "[bold red]compile failed:[/bold red] alpha beta gamma delta epsilon zeta eta theta iota supercalifragilisticexpialidocious end\n  second line here ok";
        assert_eq!(render(text, 20), "compile failed: \nalpha beta gamma \ndelta epsilon zeta \neta theta iota \nsupercalifragilistic\nexpialidocious end\n  second line here \nok\n");
        assert_eq!(render(text, 30), "compile failed: alpha beta \ngamma delta epsilon zeta eta \ntheta iota \nsupercalifragilisticexpialidoc\nious end\n  second line here ok\n");
    }
}
