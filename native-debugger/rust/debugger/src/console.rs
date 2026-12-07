//! The plain-text frontend.
//!
//! Ported from `src/chasm_debugger/console.py`. Exists so the engine can be proved
//! correct without a UI in the way, and so `chasm run --console` works over ssh, in CI,
//! and anywhere the TUI cannot draw. It drives the same `CommandProcessor` the TUI does.
//!
//! Output is the Rich markup the command layer builds, rendered through [`plain`]: a
//! piped console in Python has styles stripped by Rich, which is exactly this. A
//! terminal backend that draws ANSI is the TUI's renderer, not this one.
//!
//! `-x` ordering is part of parity: console mode runs the `-x` commands **before** the
//! banner (fullscreen runs them after the first stop), so [`ConsoleFrontend::run`] takes
//! them and emits their output first.

use std::io::{BufRead, Write};

use crate::commands::processor::{CommandEventRecord, CommandProcessor};
use crate::commands::result::CommandResult;
use crate::commands::values::{escape_markup, plain};
use crate::session::evm::SessionEvent;
use crate::session::policy::StepMode;

pub const BANNER: &str = "[bold]Chasm[/bold] - Solidity/EVM debugger. [dim]gdb commands; `help` for the list.[/dim]";

pub struct ConsoleFrontend {
    pub commands: CommandProcessor,
    pub last_line: String,
}

impl ConsoleFrontend {
    pub fn new(commands: CommandProcessor) -> Self {
        Self { commands, last_line: String::new() }
    }

    /// `_emit`: markup lines as built, then the notice or error, escaped as quoted input.
    pub fn emit(&self, result: &CommandResult, out: &mut dyn Write) -> std::io::Result<()> {
        for line in &result.lines {
            writeln!(out, "{}", plain(line))?;
        }
        if result.event.as_ref().and_then(|event| event.downcast_ref::<CommandEventRecord>())
            .is_some_and(|event| matches!(event, CommandEventRecord::Finished { .. }))
        {
            if let Some(detail) = self.commands.session.finished.as_ref().and_then(|finished| crate::driver::terminal_outcome_text(finished.outcome)) {
                writeln!(out, "{detail}")?;
            }
        }
        if let Some(notice) = &result.notice {
            writeln!(out, "{}", plain(&format!("[dim]{}[/dim]", escape_markup(notice))))?;
        }
        if let Some(error) = &result.error {
            writeln!(out, "{}", plain(&format!("[bold red]error:[/bold red] {}", escape_markup(error))))?;
        }
        Ok(())
    }

    /// `on_first_stop`: the banner, then the stop (or the finished notice).
    pub fn on_first_stop(&self, event: Option<&SessionEvent>, out: &mut dyn Write) -> std::io::Result<()> {
        writeln!(out, "{}", plain(BANNER))?;
        match event {
            Some(SessionEvent::Paused(view)) => {
                for line in self.commands.describe_stop(view) {
                    writeln!(out, "{}", plain(&line))?;
                }
            }
            Some(SessionEvent::Finished(finished)) => {
                if finished.success {
                    writeln!(out, "{}", plain("[yellow]the program finished without hitting the debugger[/yellow]"))?;
                } else {
                    // Python's `event.error`/`event.traceback` belong to the script
                    // target, which the native session does not own; the EVM outcome is
                    // on the finished record instead.
                    writeln!(out, "{}", plain("[bold red]the program finished with a failed transaction[/bold red]"))?;
                    if let Some(detail) = crate::driver::terminal_outcome_text(finished.outcome) {
                        writeln!(out, "{detail}")?;
                    }
                }
            }
            None => {}
        }
        Ok(())
    }

    /// Read-eval-print until the user quits.
    ///
    /// The prompt stays up after the program finishes: `reset` / `run` can restart it,
    /// so finishing is not a reason to abandon the session.
    pub fn run<R: BufRead, W: Write>(
        &mut self,
        input: &mut R,
        out: &mut W,
        first_event: Option<SessionEvent>,
        initial_commands: &[String],
    ) -> std::io::Result<()> {
        for line in initial_commands {
            let result = self.commands.execute(line);
            self.emit(&result, out)?;
            if result.quit {
                return Ok(());
            }
        }
        self.on_first_stop(first_event.as_ref(), out)?;
        loop {
            out.write_all(plain("[bold green](chasm)[/bold green] ").as_bytes())?;
            out.flush()?;
            let mut raw = String::new();
            match input.read_line(&mut raw) {
                Ok(0) => {
                    writeln!(out)?;
                    break;
                }
                Ok(_) => {}
                Err(error) => {
                    writeln!(
                        out,
                        "{}",
                        plain(&format!(
                            "[bold red]could not read the input line:[/bold red] {error}\n[yellow]tip:[/yellow] put it in a file and use `run @path/to/payload.hex`"
                        ))
                    )?;
                    continue;
                }
            }
            // Bare Enter repeats the last command, as gdb does.
            let raw_line = raw.trim().to_string();
            let line = if raw_line.is_empty() { self.last_line.clone() } else { raw_line };
            if line.is_empty() {
                continue;
            }
            self.last_line = line.clone();
            let result = self.commands.execute(&line);
            self.emit(&result, out)?;
            if result.quit {
                break;
            }
        }
        self.detach();
        Ok(())
    }

    /// Python's `session.detach()`: let a paused program run to completion.
    fn detach(&mut self) {
        while self.commands.session.is_paused() {
            if self.commands.session.run(StepMode::Run, 1, None).is_err() {
                break;
            }
        }
    }
}
