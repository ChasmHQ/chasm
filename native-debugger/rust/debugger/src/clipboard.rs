//! The system clipboard, through the platform's own tool.
//!
//! Ported from `src/chasm_debugger/clipboard.py`. Deliberately a subprocess
//! (`pbcopy`, `wl-copy`, `xclip`) rather than the OSC 52 escape sequence a TUI would
//! normally use: the platform tool either works or fails loudly, and puts the text where
//! Cmd+V finds it.
//!
//! On Windows the Python list only knows `clip.exe` (it is aimed at WSL), so a native
//! PowerShell `Set-Clipboard` is tried first here: the tool is chosen by the same rule —
//! first candidate whose binary exists — and the failure text names the tool that ran.

use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardError(pub String);

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ClipboardError {}

/// In preference order: the first whose binary exists is used.
pub fn candidates() -> &'static [(&'static str, &'static [&'static str])] {
    if cfg!(windows) {
        &[("powershell Set-Clipboard", &["powershell", "-NoProfile", "-Command", "Set-Clipboard"]), ("clip.exe", &["clip.exe"])]
    } else {
        &[("pbcopy", &["pbcopy"]), ("wl-copy", &["wl-copy"]), ("xclip", &["xclip", "-selection", "clipboard"]), ("xsel", &["xsel", "--clipboard", "--input"]), ("clip.exe", &["clip.exe"])]
    }
}

fn which(program: &str) -> bool {
    if program.contains(std::path::MAIN_SEPARATOR) {
        return std::path::Path::new(program).is_file();
    }
    let Some(path) = std::env::var_os("PATH") else { return false };
    let suffixes: Vec<String> = if cfg!(windows) { vec![String::new(), ".exe".to_string()] } else { vec![String::new()] };
    std::env::split_paths(&path).any(|directory| suffixes.iter().any(|suffix| directory.join(format!("{program}{suffix}")).is_file()))
}

/// Name of the clipboard tool that would be used, or None if there is none.
pub fn available_tool() -> Option<&'static str> {
    candidates().iter().find(|(_, command)| which(command[0])).map(|(name, _)| *name)
}

/// Put `text` on the system clipboard. Returns the tool used.
pub fn copy(text: &str) -> Result<&'static str, ClipboardError> {
    for (name, command) in candidates() {
        if !which(command[0]) {
            continue;
        }
        let mut child = Command::new(command[0])
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| ClipboardError(format!("{name} failed: {error}")))?;
        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(text.as_bytes()).map_err(|error| ClipboardError(format!("{name} failed: {error}")))?;
        }
        let output = child.wait_with_output().map_err(|error| ClipboardError(format!("{name} failed: {error}")))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let code = output.status.code().map(|code| code.to_string()).unwrap_or_else(|| "signal".to_string());
            return Err(ClipboardError(format!("{name} exited {code}: {detail}")));
        }
        return Ok(name);
    }
    let hint = if cfg!(unix) { "install xclip or wl-clipboard" } else { "no clipboard tool" };
    Err(ClipboardError(format!("no system clipboard command found ({hint})")))
}
