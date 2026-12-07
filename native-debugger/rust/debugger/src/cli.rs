//! The command line: the same subcommands, flags, help screens and exit codes as
//! `src/chasm_debugger/cli.py`.
//!
//! Python uses argparse, and its help layout *is* the user-visible contract, so the
//! formatter here reproduces argparse's rules rather than a lookalike: column 24 for
//! help text (capped), width 100, wrapping that keeps `[--opt VALUE]` whole, and the
//! exact error lines for an unknown command, an unknown flag and a missing value.

use std::collections::BTreeMap;

/// argparse sizes itself to the terminal minus two (`COLUMNS=100` in the reference).
pub const WIDTH: usize = 98;
/// argparse's `max_help_position`.
pub const MAX_HELP_POSITION: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// `store_true`: no value.
    Flag,
    /// One value.
    Store,
    /// One value, repeatable (`-x`).
    Append,
    Help,
}

#[derive(Clone, Copy)]
pub struct OptionSpec {
    pub short: Option<&'static str>,
    pub long: &'static str,
    pub metavar: Option<&'static str>,
    pub help: &'static str,
    pub action: Action,
    pub required: bool,
    /// The dict key Python stores it under.
    pub dest: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Nargs {
    One,
    Optional,
    Remainder,
}

#[derive(Clone, Copy)]
pub struct PositionalSpec {
    pub name: &'static str,
    pub metavar: &'static str,
    pub help: &'static str,
    pub nargs: Nargs,
}

pub struct CommandSpec {
    pub name: &'static str,
    pub help: &'static str,
    pub description: &'static str,
    pub epilog: &'static str,
    pub usage: Option<&'static str>,
    pub options: &'static [OptionSpec],
    pub positionals: &'static [PositionalSpec],
}

const HELP_FLAG: OptionSpec = OptionSpec { short: Some("-h"), long: "--help", metavar: None, help: "show this help message and exit", action: Action::Help, required: false, dest: "help" };

const CONTRACTS: OptionSpec = OptionSpec { short: Some("-c"), long: "--contracts", metavar: None, help: "directory of .sol sources (default: ./contracts)", action: Action::Store, required: false, dest: "contracts" };
const CONTRACTS_EXACT: OptionSpec = OptionSpec { short: Some("-c"), long: "--contracts", metavar: None, help: "exact compiler build-info file or directory", action: Action::Store, required: false, dest: "contracts" };
const CONSOLE: OptionSpec = OptionSpec { short: None, long: "--console", metavar: None, help: "use the standard plain text frontend", action: Action::Flag, required: false, dest: "console" };
const NO_MOUSE: OptionSpec = OptionSpec { short: None, long: "--no-mouse", metavar: None, help: "disable TUI mouse reporting", action: Action::Flag, required: false, dest: "no_mouse" };
const RUN_EXEC: OptionSpec = OptionSpec { short: Some("-x"), long: "--exec", metavar: Some("CMD"), help: "run a debugger command at startup; repeatable", action: Action::Append, required: false, dest: "exec" };
const EXEC: OptionSpec = OptionSpec { short: Some("-x"), long: "--exec", metavar: Some("CMD"), help: "startup debugger command; repeatable", action: Action::Append, required: false, dest: "exec" };
const TIMEOUT: OptionSpec = OptionSpec { short: None, long: "--timeout", metavar: None, help: "seconds to wait for the first stop", action: Action::Store, required: false, dest: "timeout" };
const RPC_ENV: OptionSpec = OptionSpec { short: None, long: "--rpc-env", metavar: None, help: "environment variable containing the read-only RPC URL", action: Action::Store, required: false, dest: "rpc_env" };
const YES: OptionSpec = OptionSpec { short: Some("-y"), long: "--yes", metavar: None, help: "assume yes: write foundry.toml and install missing libraries without prompting", action: Action::Flag, required: false, dest: "yes" };
const NO_INSTALL: OptionSpec = OptionSpec { short: None, long: "--no-install", metavar: None, help: "never fetch a library; fail if an import is not already on disk", action: Action::Flag, required: false, dest: "no_install" };
const NO_CACHE: OptionSpec = OptionSpec { short: None, long: "--no-cache", metavar: None, help: "write nothing: no build cache, no out/ artifacts", action: Action::Flag, required: false, dest: "no_cache" };
const FORCE: OptionSpec = OptionSpec { short: None, long: "--force", metavar: None, help: "recompile even if the cache has this build", action: Action::Flag, required: false, dest: "force" };

const RUN_OPTIONS: &[OptionSpec] = &[
    HELP_FLAG,
    CONTRACTS,
    OptionSpec { short: None, long: "--solc", metavar: None, help: "solc version to compile with", action: Action::Store, required: false, dest: "solc" },
    OptionSpec { short: None, long: "--solc-binary", metavar: Some("PATH"), help: "use this solc executable instead of downloading one (env: CHASM_SOLC)", action: Action::Store, required: false, dest: "solc_binary" },
    OptionSpec { short: None, long: "--console", metavar: None, help: "plain text frontend instead of the TUI", action: Action::Flag, required: false, dest: "console" },
    OptionSpec { short: None, long: "--optimize", metavar: None, help: "compile with the optimizer on (degrades source maps; not recommended)", action: Action::Flag, required: false, dest: "optimize" },
    OptionSpec { short: None, long: "--no-mouse", metavar: None, help: "disable mouse reporting, handing text selection back to the terminal", action: Action::Flag, required: false, dest: "no_mouse" },
    RUN_EXEC,
    TIMEOUT,
    OptionSpec { short: Some("-m"), long: "--match", metavar: None, help: "(.sol tests) substring of the test function to debug", action: Action::Store, required: false, dest: "match" },
    OptionSpec { short: None, long: "--match-contract", metavar: None, help: "(.sol tests) substring of the test contract to debug", action: Action::Store, required: false, dest: "match_contract" },
    YES,
    NO_INSTALL,
    NO_CACHE,
    FORCE,
];

const COMPILE_OPTIONS: &[OptionSpec] = &[
    HELP_FLAG,
    OptionSpec { short: None, long: "--solc", metavar: None, help: "", action: Action::Store, required: false, dest: "solc" },
    OptionSpec { short: None, long: "--solc-binary", metavar: Some("PATH"), help: "", action: Action::Store, required: false, dest: "solc_binary" },
    YES,
    NO_INSTALL,
    NO_CACHE,
    FORCE,
];

const DOCTOR_OPTIONS: &[OptionSpec] = &[HELP_FLAG];

const MCP_OPTIONS: &[OptionSpec] = &[HELP_FLAG, OptionSpec { short: None, long: "--timeout", metavar: None, help: "seconds to wait for the target to reach contract code (default: 120)", action: Action::Store, required: false, dest: "timeout" }];

const REPLAY_OPTIONS: &[OptionSpec] = &[
    HELP_FLAG,
    OptionSpec { short: None, long: "--offline", metavar: Some("BUNDLE"), help: "replay a saved capture without RPC", action: Action::Store, required: false, dest: "offline" },
    OptionSpec { short: None, long: "--capture", metavar: Some("PATH"), help: "save the validated baseline and witness", action: Action::Store, required: false, dest: "capture" },
    RPC_ENV,
    CONTRACTS_EXACT,
    CONSOLE,
    NO_MOUSE,
    EXEC,
    TIMEOUT,
];

const FORK_OPTIONS: &[OptionSpec] = &[
    HELP_FLAG,
    OptionSpec { short: None, long: "--block", metavar: None, help: "fork block number", action: Action::Store, required: true, dest: "block" },
    OptionSpec { short: None, long: "--to", metavar: None, help: "driver transaction recipient", action: Action::Store, required: false, dest: "to" },
    OptionSpec { short: None, long: "--from", metavar: None, help: "driver transaction sender", action: Action::Store, required: false, dest: "caller" },
    OptionSpec { short: None, long: "--data", metavar: None, help: "driver calldata hex", action: Action::Store, required: false, dest: "data" },
    OptionSpec { short: None, long: "--value", metavar: None, help: "driver value in wei", action: Action::Store, required: false, dest: "value" },
    OptionSpec { short: None, long: "--gas", metavar: None, help: "driver gas limit", action: Action::Store, required: false, dest: "gas" },
    OptionSpec { short: None, long: "--gas-price", metavar: None, help: "driver gas price in wei; required", action: Action::Store, required: false, dest: "gas_price" },
    OptionSpec { short: None, long: "--nonce", metavar: None, help: "driver sender nonce", action: Action::Store, required: false, dest: "nonce" },
    RPC_ENV,
    CONTRACTS_EXACT,
    CONSOLE,
    NO_MOUSE,
    EXEC,
    TIMEOUT,
];

const RUN_POSITIONALS: &[PositionalSpec] = &[
    PositionalSpec { name: "script", metavar: "script", help: "a web3 .py driver script, or a Foundry .sol test to debug", nargs: Nargs::One },
    PositionalSpec { name: "args", metavar: "args", help: "arguments passed to the script", nargs: Nargs::Remainder },
];
const COMPILE_POSITIONALS: &[PositionalSpec] = &[PositionalSpec { name: "contracts", metavar: "contracts", help: "directory or file of .sol sources", nargs: Nargs::One }];
const REPLAY_POSITIONALS: &[PositionalSpec] = &[PositionalSpec { name: "tx_hash", metavar: "tx_hash", help: "mined transaction hash", nargs: Nargs::Optional }];

const MCP_DESCRIPTION: &str = "Run chasm as a Model Context Protocol server over stdio. An MCP client starts/steps debug sessions and reads structured, windowed state — see docs/mcp.md for the tool list and client configuration.";

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "run",
        help: "debug a Python script that drives web3",
        description: "",
        epilog: "Options must come BEFORE the script; everything after it is passed to the script.",
        usage: Some("chasm run [options] SCRIPT [script args...]"),
        options: RUN_OPTIONS,
        positionals: RUN_POSITIONALS,
    },
    CommandSpec { name: "compile", help: "compile contracts and report what chasm sees", description: "", epilog: "", usage: None, options: COMPILE_OPTIONS, positionals: COMPILE_POSITIONALS },
    CommandSpec { name: "doctor", help: "report the compiler, runtimes and caches chasm found here", description: "", epilog: "", usage: None, options: DOCTOR_OPTIONS, positionals: &[] },
    CommandSpec { name: "mcp", help: "run the MCP server for AI clients (stdio transport)", description: MCP_DESCRIPTION, epilog: "", usage: None, options: MCP_OPTIONS, positionals: &[] },
    CommandSpec { name: "replay", help: "debug a local mainnet replay", description: "", epilog: "", usage: None, options: REPLAY_OPTIONS, positionals: REPLAY_POSITIONALS },
    CommandSpec { name: "fork", help: "debug a local mainnet fork", description: "", epilog: "", usage: None, options: FORK_OPTIONS, positionals: &[] },
];

pub const MAIN_DESCRIPTION: &str = "A gdb-style interactive Solidity/EVM debugger.";

/// The text argparse prints for one option or positional in its section.
fn header(option: &OptionSpec) -> String {
    let valued = matches!(option.action, Action::Store | Action::Append);
    let metavar = option.metavar.map(str::to_string).unwrap_or_else(|| option.dest.to_uppercase());
    let mut parts = Vec::new();
    if let Some(short) = option.short {
        parts.push(if valued { format!("{short} {metavar}") } else { short.to_string() });
    }
    parts.push(if valued { format!("{} {metavar}", option.long) } else { option.long.to_string() });
    parts.join(", ")
}

fn positional_header(positional: &PositionalSpec) -> String {
    positional.metavar.to_string()
}

/// Greedy wrap at `WIDTH`, continuation lines indented by `indent` spaces.
pub fn wrap(text: &str, indent: usize) -> Vec<String> {
    let width = WIDTH.saturating_sub(indent).max(11);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.chars().count() + 1 + word.chars().count() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn action_lines(option_header: &str, help: &str, help_position: usize) -> Vec<String> {
    let indent = 2;
    if help.is_empty() {
        return vec![format!("{}{}", " ".repeat(indent), option_header)];
    }
    let width_here = help_position - indent;
    if option_header.chars().count() + 2 <= width_here {
        let mut first = format!("{}{}", " ".repeat(indent), option_header);
        let padding = help_position - first.chars().count();
        first.push_str(&" ".repeat(padding));
        let mut lines = Vec::new();
        let wrapped = wrap(help, help_position);
        if let Some((head, rest)) = wrapped.split_first() {
            first.push_str(head);
            lines.push(first);
            for line in rest {
                lines.push(format!("{}{line}", " ".repeat(help_position)));
            }
        } else {
            lines.push(first);
        }
        return lines;
    }
    let mut lines = vec![format!("{}{}", " ".repeat(indent), option_header)];
    for line in wrap(help, help_position) {
        lines.push(format!("{}{line}", " ".repeat(help_position)));
    }
    lines
}

fn help_position(headers: &[String]) -> usize {
    let max_length = headers.iter().map(|header| header.chars().count() + 2).max().unwrap_or(0);
    (max_length + 2).min(MAX_HELP_POSITION)
}

fn option_usage_parts(spec: &CommandSpec) -> Vec<String> {
    let mut parts = Vec::new();
    for option in spec.options {
        let valued = matches!(option.action, Action::Store | Action::Append);
        let metavar = option.metavar.map(str::to_string).unwrap_or_else(|| option.dest.to_uppercase());
        // argparse prints the short spelling when there is one.
        let name = option.short.unwrap_or(option.long);
        let body = if valued { format!("{name} {metavar}") } else { name.to_string() };
        parts.push(if option.required { body } else { format!("[{body}]") });
    }
    parts
}

fn positional_usage_parts(spec: &CommandSpec) -> Vec<String> {
    spec.positionals
        .iter()
        .map(|positional| match positional.nargs {
            Nargs::One => positional.metavar.to_string(),
            Nargs::Optional => format!("[{}]", positional.metavar),
            Nargs::Remainder => format!("[{} ...]", positional.metavar),
        })
        .collect()
}

/// One group of usage parts, wrapped with the continuation indent argparse uses.
fn wrap_usage(prefix: &str, parts: &[String], first_line: bool) -> Vec<String> {
    let indent = " ".repeat(prefix.chars().count());
    let mut lines = Vec::new();
    let mut current = if first_line { prefix.to_string() } else { indent.clone() };
    // The prefix ends in a space, and a fresh line is pure indent, so the first part
    // never needs a separator.
    let mut empty = true;
    for part in parts {
        if empty {
            current.push_str(part);
            empty = false;
            continue;
        }
        if current.chars().count() + 1 + part.chars().count() <= WIDTH {
            current.push(' ');
            current.push_str(part);
        } else {
            lines.push(current);
            current = format!("{indent}{part}");
        }
    }
    lines.push(current);
    lines
}

fn usage_text(spec: &CommandSpec) -> Vec<String> {
    if let Some(usage) = spec.usage {
        return vec![format!("usage: {usage}")];
    }
    let prefix = format!("usage: chasm {} ", spec.name);
    let options = option_usage_parts(spec);
    let positionals = positional_usage_parts(spec);
    let mut flat_parts = options.clone();
    flat_parts.extend(positionals.iter().cloned());
    let flat = format!("{prefix}{}", flat_parts.join(" "));
    if flat.chars().count() <= WIDTH {
        return vec![flat];
    }
    // argparse wraps the groups separately: options first, then positionals on their
    // own (indented) line, so a positional never shares a line with the last option.
    let mut lines = wrap_usage(&prefix, &options, true);
    if !positionals.is_empty() {
        lines.extend(wrap_usage(&prefix, &positionals, false));
    }
    lines
}

/// The `--help` screen of one command, exactly as argparse prints it.
pub fn help_text(name: Option<&str>) -> String {
    let mut out = Vec::new();
    match name {
        None => {
            // Main: usage, description, the subcommand list, then options.
            let usage = "usage: chasm [-h] {run,compile,doctor,mcp,replay,fork} ...";
            out.push(usage.to_string());
            out.push(String::new());
            out.extend(wrap(MAIN_DESCRIPTION, 0));
            out.push(String::new());
            out.push("positional arguments:".to_string());
            let choices = "{run,compile,doctor,mcp,replay,fork}";
            out.push(format!("  {choices}"));
            let headers: Vec<String> = COMMANDS.iter().map(|command| command.name.to_string()).collect();
            // The choices line is an action too, so it sets the help column.
            let position = help_position(&[choices.to_string(), "-h, --help".to_string()]);
            for command in COMMANDS {
                let mut line = format!("    {}", command.name);
                let padding = position.saturating_sub(line.chars().count()).max(2);
                line.push_str(&" ".repeat(padding));
                line.push_str(command.help);
                out.push(line);
            }
            let _ = headers;
            out.push(String::new());
            out.push("options:".to_string());
            out.extend(action_lines("-h, --help", "show this help message and exit", position));
        }
        Some(name) => {
            let spec = COMMANDS.iter().find(|command| command.name == name).expect("known command");
            out.extend(usage_text(spec));
            if !spec.description.is_empty() {
                out.push(String::new());
                out.extend(wrap(spec.description, 0));
            }
            if !spec.positionals.is_empty() {
                out.push(String::new());
                out.push("positional arguments:".to_string());
                let headers: Vec<String> = spec.positionals.iter().map(positional_header).collect();
                let mut all: Vec<String> = spec.options.iter().map(header).collect();
                all.extend(headers.iter().cloned());
                let position = help_position(&all);
                for positional in spec.positionals {
                    out.extend(action_lines(&positional_header(positional), positional.help, position));
                }
            }
            out.push(String::new());
            out.push("options:".to_string());
            let headers: Vec<String> = spec.options.iter().map(header).collect();
            let mut all = headers.clone();
            all.extend(spec.positionals.iter().map(positional_header));
            let position = help_position(&all);
            for option in spec.options {
                out.extend(action_lines(&header(option), option.help, position));
            }
            if !spec.epilog.is_empty() {
                out.push(String::new());
                out.extend(wrap(spec.epilog, 0));
            }
        }
    }
    out.join("\n") + "\n"
}

/// A parsed command line, in the shape the runners read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub command: String,
    pub values: BTreeMap<String, Vec<String>>,
    pub flags: BTreeMap<String, bool>,
    pub positionals: Vec<String>,
}

impl Parsed {
    pub fn value(&self, key: &str) -> Option<&String> {
        self.values.get(key).and_then(|values| values.last())
    }

    pub fn flag(&self, key: &str) -> bool {
        self.flags.get(key).copied().unwrap_or(false)
    }

    pub fn list(&self, key: &str) -> Vec<String> {
        self.values.get(key).cloned().unwrap_or_default()
    }
}

/// What the frontend should do with a command line.
#[derive(Debug)]
pub enum ParsedLine {
    Run(Parsed),
    Help(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub usage: String,
    pub message: String,
    pub exit: i32,
}

impl CliError {
    /// argparse prints the usage line to stderr, then `prog: error: ...`, and exits 2.
    pub fn stderr(&self) -> String {
        format!("{}\n{}\n", self.usage, self.message)
    }
}

fn main_usage() -> String {
    "usage: chasm [-h] {run,compile,doctor,mcp,replay,fork} ...".to_string()
}

fn command_usage(spec: &CommandSpec) -> String {
    usage_text(spec).join("\n")
}

/// Parse `argv` (without the program name) the way argparse does for this CLI.
pub fn parse(argv: &[String]) -> Result<ParsedLine, CliError> {
    if argv.is_empty() {
        return Err(CliError {
            usage: main_usage(),
            message: "chasm: error: the following arguments are required: command".to_string(),
            exit: 2,
        });
    }
    if matches!(argv[0].as_str(), "-h" | "--help") {
        return Ok(ParsedLine::Help(help_text(None)));
    }
    let Some(spec) = COMMANDS.iter().find(|command| command.name == argv[0]) else {
        return Err(CliError {
            usage: main_usage(),
            message: format!(
                "chasm: error: argument command: invalid choice: '{}' (choose from 'run', 'compile', 'doctor', 'mcp', 'replay', 'fork')",
                argv[0]
            ),
            exit: 2,
        });
    };
    let mut parsed = Parsed { command: spec.name.to_string(), ..Parsed::default() };
    let mut index = 1;
    let mut positional_index = 0;
    let mut extras: Vec<String> = Vec::new();
    while index < argv.len() {
        let argument = &argv[index];
        if argument == "-h" || argument == "--help" {
            return Ok(ParsedLine::Help(help_text(Some(spec.name))));
        }
        // Everything after the script is the script's, not the debugger's:  is
        // argparse REMAINDER, so it takes flags too.
        if spec.positionals.get(positional_index).is_some_and(|slot| slot.nargs == Nargs::Remainder) {
            parsed.positionals.push(argument.clone());
            index += 1;
            continue;
        }
        if let Some(option) = match_option(spec, argument) {
            if option.action == Action::Flag {
                parsed.flags.insert(option.dest.to_string(), true);
                index += 1;
                continue;
            }
            // `--opt=value` is argparse's other spelling.
            let inline = argument.split_once('=').map(|(_, value)| value.to_string());
            let (value, advance) = match inline {
                Some(value) => (value, 1),
                None => {
                    let Some(value) = argv.get(index + 1) else {
                        return Err(CliError {
                            usage: command_usage(spec),
                            message: format!("chasm {}: error: argument {}: expected one argument", spec.name, argument.split('=').next().unwrap_or(argument)),
                            exit: 2,
                        });
                    };
                    (value.clone(), 2)
                }
            };
            // argparse converts with the option's `type=` before storing it.
            if let Some(message) = typed_value_error(spec.name, option, &value) {
                return Err(CliError { usage: command_usage(spec), message, exit: 2 });
            }
            parsed.values.entry(option.dest.to_string()).or_default().push(value);
            index += advance;
            continue;
        }
        if argument.starts_with('-') && argument != "-" {
            extras.push(argument.clone());
            index += 1;
            continue;
        }
        // A positional slot.
        let slot = spec.positionals.get(positional_index);
        match slot {
            Some(positional) if positional.nargs != Nargs::Remainder => {
                parsed.positionals.push(argument.clone());
                positional_index += 1;
            }
            Some(_positional) => {
                parsed.positionals.push(argument.clone());
            }
            None => extras.push(argument.clone()),
        }
        index += 1;
    }
    // A missing required argument is reported before the leftovers, and in the order
    // the actions were declared: `run` with nothing positional left lists
    // `script, args`. Argparse's REMAINDER matches an empty tail once any positional
    // was consumed, so `run script.py` is complete and `run --console` is not.
    let mut missing = Vec::new();
    if parsed.positionals.is_empty() {
        for positional in spec.positionals.iter().filter(|positional| positional.nargs != Nargs::Optional) {
            missing.push(positional.metavar.to_string());
        }
    }
    for option in spec.options {
        if option.required && !parsed.values.contains_key(option.dest) {
            missing.push(format!("--{}", option.long.trim_start_matches('-')));
        }
    }
    if !missing.is_empty() {
        return Err(CliError {
            usage: command_usage(spec),
            message: format!("chasm {}: error: the following arguments are required: {}", spec.name, missing.join(", ")),
            exit: 2,
        });
    }
    if !extras.is_empty() {
        // argparse hands leftovers back to the top-level parser, so the message names
        // `chasm`, not the subcommand.
        return Err(CliError {
            usage: main_usage(),
            message: format!("chasm: error: unrecognized arguments: {}", extras.join(" ")),
            exit: 2,
        });
    }
    Ok(ParsedLine::Run(parsed))
}

/// The options declared with `type=float` or `type=_quantity` in Python.
const FLOAT_OPTIONS: [&str; 1] = ["timeout"];
const QUANTITY_OPTIONS: [&str; 5] = ["block", "value", "gas", "gas_price", "nonce"];

/// argparse's conversion failure for a typed option, or `None` when the value converts.
fn typed_value_error(command: &str, option: &OptionSpec, value: &str) -> Option<String> {
    let name = option.long;
    if FLOAT_OPTIONS.contains(&option.dest) {
        if python_float(value).is_none() {
            return Some(format!("chasm {command}: error: argument {name}: invalid float value: {}", crate::cheatcodes::util::str_repr(value)));
        }
    } else if QUANTITY_OPTIONS.contains(&option.dest) && command == "fork" {
        // `_quantity`: `int(text, 16 if text.lower().startswith("0x") else 10)`.
        let base = if value.to_lowercase().starts_with("0x") { 16 } else { 10 };
        match crate::cheatcodes::util::int_base(value, base) {
            Err(_) => return Some(format!("chasm {command}: error: argument {name}: expected a decimal or hex integer")),
            Ok(number) if number.sign() == num_bigint::Sign::Minus => return Some(format!("chasm {command}: error: argument {name}: expected a non-negative integer")),
            Ok(_) => {}
        }
    }
    None
}

/// Python's `float(text)`: surrounding whitespace, underscores between digits, `inf`,
/// `nan`, exponents; not hex.
pub fn python_float(text: &str) -> Option<f64> {
    let trimmed = crate::commands::parsing::python_strip(text);
    let digits: String = trimmed.chars().map(|character| character.to_digit(10).map_or(character, |digit| char::from_digit(digit, 10).unwrap_or(character))).collect();
    let lowered = digits.to_lowercase();
    let unsigned = lowered.trim_start_matches(['+', '-']);
    if matches!(unsigned, "inf" | "infinity" | "nan") {
        return Some(if unsigned == "nan" { f64::NAN } else { f64::INFINITY });
    }
    let bytes: Vec<char> = lowered.chars().collect();
    for (index, character) in bytes.iter().enumerate() {
        if *character == '_' {
            let around = |offset: isize| bytes.get((index as isize + offset) as usize).is_some_and(char::is_ascii_digit);
            if index == 0 || !around(-1) || !around(1) {
                return None;
            }
        }
    }
    let cleaned: String = lowered.chars().filter(|character| *character != '_').collect();
    if cleaned.is_empty() || !cleaned.chars().all(|character| character.is_ascii_digit() || matches!(character, '.' | 'e' | '+' | '-')) {
        return None;
    }
    cleaned.parse::<f64>().ok()
}

fn match_option<'a>(spec: &'a CommandSpec, argument: &str) -> Option<&'a OptionSpec> {
    for option in spec.options {
        if option.long == argument || option.short == Some(argument) {
            return Some(option);
        }
        // `--opt=value` is argparse's other spelling for a value.
        if let Some((name, _)) = argument.split_once('=') {
            if option.long == name {
                return Some(option);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_matches_the_frozen_screens() {
        let reference = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/parity/reference/help");
        let check = |name: Option<&str>, file: &str| {
            let path = reference.join(file);
            let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            // Git may check out these text fixtures with CRLF on Windows; help_text
            // itself always returns LF. CLI byte output is gated separately.
            assert_eq!(help_text(name), expected.replace("\r\n", "\n"), "help screen {file}");
        };
        check(None, "main.txt");
        for command in COMMANDS {
            check(Some(command.name), &format!("{}.txt", command.name));
        }
    }

    #[test]
    fn parsing_keeps_the_script_arguments() {
        match parse(&["run".into(), "script.py".into(), "--flag".into(), "-x".into()]).unwrap() {
            ParsedLine::Run(parsed) => {
                assert_eq!(parsed.positionals, vec!["script.py".to_string(), "--flag".to_string(), "-x".to_string()]);
            }
            _ => panic!("expected a run"),
        }
        match parse(&["fork".into(), "--block".into(), "7".into(), "--gas-price".into(), "1".into()]).unwrap() {
            ParsedLine::Run(parsed) => assert_eq!(parsed.value("block"), Some(&"7".to_string())),
            _ => panic!("expected a fork"),
        }
    }

    #[test]
    fn errors_read_like_argparse() {
        let error = parse(&[]).unwrap_err();
        assert_eq!(error.exit, 2);
        assert!(error.message.contains("the following arguments are required: command"));
        let error = parse(&["nope".into()]).unwrap_err();
        assert!(error.message.contains("invalid choice: 'nope'"));
        let error = parse(&["fork".into()]).unwrap_err();
        assert!(error.message.contains("--block"), "{}", error.message);
    }
}
