//! Clipboard, help, and quitting.
//!
//! Ported from `src/chasm_debugger/commands/misc.py` and `clipboard.py`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::commands::help;
use crate::commands::processor::CommandProcessor;
use crate::commands::result::{CmdResult, CommandResult};
use crate::commands::values::{describe_amount, plain};

/// `copy [command]`: put a command's output on the system clipboard.
pub fn cmd_copy(proc: &mut CommandProcessor, _args: &[String], rest: &str) -> CmdResult {
    let target = rest.trim();
    let lines: Vec<String> = if !target.is_empty() {
        let result = proc.execute(target);
        if let Some(error) = result.error {
            return Ok(CommandResult { error: Some(error), ..CommandResult::new() });
        }
        result.lines
    } else if !proc.last_output.is_empty() {
        proc.last_output.clone()
    } else {
        return Ok(CommandResult { error: Some("nothing to copy yet; try `copy p owner`".to_string()), ..CommandResult::new() });
    };

    // Strip trailing space per line but keep leading indentation, so a table pasted
    // into a report still lines up.
    let mut plain_lines: Vec<String> = lines.iter().map(|line| plain(line).trim_end().to_string()).collect();
    while plain_lines.first().is_some_and(|line| line.trim().is_empty()) {
        plain_lines.remove(0);
    }
    while plain_lines.last().is_some_and(|line| line.trim().is_empty()) {
        plain_lines.pop();
    }
    let text = plain_lines.join("\n");
    if text.is_empty() {
        return Ok(CommandResult { error: Some("that produced no text to copy".to_string()), ..CommandResult::new() });
    }
    let copied = match proc.clipboard.as_mut() {
        Some(clipboard) => clipboard.copy(&text),
        None => system_copy(&text),
    };
    match copied {
        Ok(tool) => Ok(CommandResult {
            notice: Some(format!("copied {} to the clipboard ({tool})", describe_amount(&text))),
            ..CommandResult::new()
        }),
        Err(error) => Ok(CommandResult { error: Some(error), ..CommandResult::new() }),
    }
}

pub fn cmd_quit(_proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    Ok(CommandResult { quit: true, ..CommandResult::new() })
}

pub fn cmd_help(_proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    if let Some(topic) = args.first() {
        if let Some(body) = help::topic(topic) {
            let lines = body.trim().split('\n').map(str::to_string).collect();
            return Ok(CommandResult { lines, ..CommandResult::new() });
        }
        return Ok(CommandResult {
            error: Some(format!("no help for {}", crate::commands::parsing::python_repr(topic))),
            ..CommandResult::new()
        });
    }
    let lines = help::HELP_SUMMARY.trim().split('\n').map(str::to_string).collect();
    Ok(CommandResult { lines, ..CommandResult::new() })
}

// ======================================================================
// clipboard.py: the platform's own tool, in preference order
// ======================================================================

const CANDIDATES: &[(&str, &[&str])] = &[
    ("pbcopy", &["pbcopy"]),
    ("wl-copy", &["wl-copy"]),
    ("xclip", &["xclip", "-selection", "clipboard"]),
    ("xsel", &["xsel", "--clipboard", "--input"]),
    ("clip.exe", &["clip.exe"]),
];

/// `shutil.which`, including PATHEXT on Windows.
fn which(command: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(|extension| extension.to_lowercase())
            .collect()
    } else {
        Vec::new()
    };
    let has_extension = Path::new(command).extension().is_some();
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(command);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) && !has_extension {
            for extension in &extensions {
                let candidate = directory.join(format!("{command}{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Name of the clipboard tool that would be used, or None if there is none.
pub fn available_tool() -> Option<String> {
    CANDIDATES.iter().find(|(_, command)| which(command[0]).is_some()).map(|(name, _)| (*name).to_string())
}

/// Put `text` on the system clipboard. Returns the tool used, or the failure text.
pub fn system_copy(text: &str) -> Result<String, String> {
    for (name, command) in CANDIDATES {
        if which(command[0]).is_none() {
            continue;
        }
        let mut process = Command::new(command[0]);
        process.args(&command[1..]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => return Err(format!("{name} failed: {error}")),
        };
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(text.as_bytes());
        }
        match child.wait_with_output() {
            Ok(output) if output.status.success() => return Ok((*name).to_string()),
            Ok(output) => {
                let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let code = output.status.code().unwrap_or(-1);
                return Err(format!("{name} exited {code}: {detail}"));
            }
            Err(error) => return Err(format!("{name} failed: {error}")),
        }
    }
    let hint = if cfg!(unix) { "install xclip or wl-clipboard" } else { "no clipboard tool" };
    Err(format!("no system clipboard command found ({hint})"))
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[
    ("copy", cmd_copy),
    ("y", cmd_copy),
    ("help", cmd_help),
    ("h", cmd_help),
    ("?", cmd_help),
    ("quit", cmd_quit),
    ("q", cmd_quit),
    ("exit", cmd_quit),
];
