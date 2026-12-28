//! Tab completion for the two debugger consoles: what can end a command line,
//! and the list that shows it. Each console supplies its own choices.

/// Longer lists are cut; typing more narrows them.
const MAX_CHOICES: usize = 200;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    /// Replaces the part being typed. Ends in a space, `[` or `.` when more follows.
    pub text: String,
    pub detail: String,
    /// A name that finds this choice too, such as an account's label.
    pub also: String,
}

impl Choice {
    pub fn new(text: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { text: text.into(), detail: detail.into(), also: String::new() }
    }

    pub fn or(mut self, also: impl Into<String>) -> Self {
        self.also = also.into();
        self
    }
}

/// Choices for the end of a line: each replaces `line[start..]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choices {
    pub start: usize,
    pub items: Vec<Choice>,
    /// Why there are none. Empty when the word is already complete.
    pub note: String,
}

fn starts_with(text: &str, typed: &str) -> bool {
    text.get(..typed.len()).is_some_and(|head| head.eq_ignore_ascii_case(typed))
}

impl Choices {
    /// The items that `line[start..]` begins, in the given order.
    pub fn matching(line: &str, start: usize, items: impl IntoIterator<Item = Choice>) -> Self {
        let typed = &line[start..];
        let mut found: Vec<Choice> = Vec::new();
        for item in items {
            let named = !item.also.is_empty() && !typed.is_empty() && starts_with(&item.also, typed);
            if (named || starts_with(&item.text, typed)) && !found.iter().any(|other| other.text == item.text) {
                found.push(item);
                if found.len() == MAX_CHOICES {
                    break;
                }
            }
        }
        let note = match found.is_empty() {
            true if typed.trim().is_empty() => "Nothing to complete here.".into(),
            true => format!("Nothing starts with {}.", short(typed)),
            false => String::new(),
        };
        // Nothing is left to complete.
        if found.len() == 1 && found[0].text == typed {
            found.clear();
        }
        Self { start, items: found, note }
    }

    /// No choices, and why.
    pub fn none(note: &str) -> Self {
        Self { note: note.into(), ..Self::default() }
    }

    /// What every item starts with, when that extends the typed text.
    fn common(&self, typed: &str) -> Option<String> {
        let first = &self.items.first()?.text;
        let length = first
            .char_indices()
            .find(|(at, c)| !self.items.iter().all(|item| item.text.get(*at..).is_some_and(|rest| rest.starts_with(*c))))
            .map_or(first.len(), |(at, _)| at);
        let common = &first[..length];
        (length >= typed.len() && starts_with(common, typed)).then(|| common.to_string())
    }
}

/// The open list of a console.
#[derive(Clone, Debug, Default)]
pub struct List {
    line: String,
    choices: Choices,
    pub selected: usize,
    /// An arrow key chose the selected item, so Enter takes it instead of running the line.
    moved: bool,
    /// Where the debugger stood when the list was made; the values shown belong there.
    at: u64,
    /// Shown after a Tab that found nothing, until the next key.
    note: String,
}

impl List {
    pub fn items(&self, at: u64) -> &[Choice] {
        if self.at == at { &self.choices.items } else { &[] }
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    pub fn close(&mut self) {
        *self = Self { at: self.at, ..Self::default() };
    }

    fn open(&mut self, line: &str, choices: Choices) {
        *self = Self { line: line.into(), choices, at: self.at, ..Self::default() };
    }

    /// Handles a key of the console's prompt. Returns whether it was used, and
    /// the new line when it changed. `edited` reports typed text.
    pub fn key(&mut self, key: &str, line: &str, at: u64, source: &dyn Fn(&str) -> Choices) -> (bool, Option<String>) {
        let noted = !std::mem::take(&mut self.note).is_empty();
        if self.at != at || (key != "edited" && self.line != line) {
            self.close();
            self.at = at;
        }
        let open = !self.choices.items.is_empty();
        match key {
            "edited" if open => {
                if line.trim().is_empty() { self.close() } else { self.open(line, source(line)) }
                (true, None)
            }
            "tab" if open => (true, self.pick(self.selected, source)),
            "tab" => {
                let choices = source(line);
                if choices.items.len() == 1 {
                    self.open(line, choices);
                    return (true, self.pick(0, source));
                }
                if choices.items.is_empty() {
                    self.note = choices.note;
                    return (true, None);
                }
                let (typed, head) = (&line[choices.start..], &line[..choices.start]);
                let line = format!("{head}{}", choices.common(typed).unwrap_or_else(|| typed.into()));
                self.open(&line, choices);
                (true, Some(line))
            }
            "up" | "down" if open => {
                let last = self.choices.items.len() - 1;
                self.selected = match key {
                    "down" => if self.selected == last { 0 } else { self.selected + 1 },
                    _ => if self.selected == 0 { last } else { self.selected - 1 },
                };
                self.moved = true;
                (true, None)
            }
            "enter" if open && self.moved => (true, self.pick(self.selected, source)),
            "escape" if open => {
                self.close();
                (true, None)
            }
            "edited" | "escape" if noted => (true, None),
            _ => (false, None),
        }
    }

    /// Completes the line with one item, then lists what can follow it.
    pub fn pick(&mut self, index: usize, source: &dyn Fn(&str) -> Choices) -> Option<String> {
        let item = self.choices.items.get(index)?;
        let line = format!("{}{}", &self.line[..self.choices.start], item.text);
        if line.ends_with([' ', '[', '.']) { self.open(&line, source(&line)) } else { self.close() }
        Some(line)
    }
}

/// `Contract.function`, found by the function's own name too.
pub fn function(name: &str) -> Choice {
    Choice::new(name, "function").or(name.rsplit('.').next().unwrap_or_default())
}

/// Where the word at the end of `line` starts.
pub fn word_start(line: &str) -> usize {
    line.rfind(char::is_whitespace).map_or(0, |at| at + 1)
}

/// The command, and where its arguments start. None while the command itself is typed.
pub fn command(line: &str) -> Option<(&str, usize)> {
    let lead = line.len() - line.trim_start().len();
    let end = lead + line[lead..].find(char::is_whitespace)?;
    Some((&line[lead..end], line.len() - line[end..].trim_start().len()))
}

/// Shortens a detail to one line of the list.
pub fn short(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 90 { format!("{}…", text.chars().take(89).collect::<String>()) } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(line: &str) -> Choices {
        match command(line) {
            None => Choices::matching(line, 0, [("step", ""), ("stepi", ""), ("print ", "a variable"), ("args", "")].map(|(text, detail)| Choice::new(text, detail))),
            Some(("print", at)) => Choices::matching(line, at, [Choice::new("owner", "address"), Choice::new("Total[", "uint256[]").or("sum")]),
            Some(_) => Choices::default(),
        }
    }

    fn press(list: &mut List, key: &str, line: &str) -> (bool, Option<String>) {
        list.key(key, line, 7, &source)
    }

    #[test]
    fn tab_fills_a_single_match_and_lists_what_follows() {
        let mut list = List::default();
        assert_eq!(press(&mut list, "tab", "p"), (true, Some("print ".into())));
        assert_eq!(list.items(7).len(), 2, "the variables are offered at once");
        assert!(list.items(8).is_empty(), "values from another step are not shown");
        assert_eq!(press(&mut list, "tab", "print "), (true, Some("print owner".into())));
        assert!(list.items(7).is_empty());
        assert_eq!(press(&mut list, "tab", "print owner"), (true, None));
        assert!(list.items(7).is_empty() && list.note().is_empty(), "a finished word offers nothing");
    }

    #[test]
    fn a_tab_that_finds_nothing_says_so_until_the_next_key() {
        let mut list = List::default();
        assert_eq!(press(&mut list, "tab", "print zz"), (true, None), "the line stays");
        assert_eq!(list.note(), "Nothing starts with zz.");
        assert_eq!(press(&mut list, "edited", "print z"), (true, None));
        assert!(list.note().is_empty());
        press(&mut list, "tab", "print zz");
        assert_eq!(press(&mut list, "escape", "print zz"), (true, None));
        assert!(list.note().is_empty());
        list.key("tab", "print ", 7, &|_| Choices::none("Start a test first."));
        assert_eq!(list.note(), "Start a test first.");
    }

    #[test]
    fn several_matches_share_their_start_and_arrows_choose() {
        let mut list = List::default();
        assert_eq!(press(&mut list, "tab", "s"), (true, Some("step".into())));
        assert_eq!(press(&mut list, "enter", "step"), (false, None), "Enter runs the line unless an arrow chose");
        assert_eq!(press(&mut list, "down", "step"), (true, None));
        assert_eq!(press(&mut list, "enter", "step"), (true, Some("stepi".into())));
        assert_eq!(press(&mut list, "up", "stepi"), (false, None), "a closed list leaves the arrows to the history");
        press(&mut list, "tab", "s");
        assert_eq!(press(&mut list, "up", "step"), (true, None));
        assert_eq!(list.selected, 1, "up from the first goes to the last");
        assert_eq!(press(&mut list, "escape", "step"), (true, None));
        assert!(list.items(7).is_empty());
    }

    #[test]
    fn typing_narrows_an_open_list_and_names_match_too() {
        let mut list = List::default();
        press(&mut list, "edited", "s");
        assert!(list.items(7).is_empty(), "only Tab opens the list");
        press(&mut list, "tab", "");
        assert_eq!(list.items(7).len(), 4);
        press(&mut list, "edited", "a");
        assert_eq!(list.items(7), [Choice::new("args", "")]);
        press(&mut list, "edited", "");
        assert!(list.items(7).is_empty());
        assert_eq!(press(&mut list, "tab", "print to"), (true, Some("print Total[".into())), "case does not matter");
        assert_eq!(press(&mut list, "tab", "print su"), (true, Some("print Total[".into())));
        assert_eq!(press(&mut list, "tab", "print é"), (true, None));
    }

    #[test]
    fn commands_split_from_their_arguments() {
        assert_eq!(command("p"), None);
        assert_eq!(command("p "), Some(("p", 2)));
        assert_eq!(command("  p  ow"), Some(("p", 5)));
        assert_eq!((word_start("b op SS"), word_start("b")), (5, 0));
    }
}
