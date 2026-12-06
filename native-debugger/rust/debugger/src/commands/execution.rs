//! Verbs that let the program run: continue, step, next, finish, until.
//!
//! Ported from `src/chasm_debugger/commands/execution.py`.

use crate::commands::parsing::{self, expand_file_args};
use crate::commands::processor::CommandProcessor;
use crate::commands::result::{CmdError, CmdResult, CommandResult};
use crate::session::policy::StepMode;

pub fn cmd_continue(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    proc.resume(StepMode::Run, 1, None)
}

pub fn cmd_next(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    proc.resume(StepMode::Next, parsing::count(args), None)
}

pub fn cmd_step(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    proc.resume(StepMode::Step, parsing::count(args), None)
}

pub fn cmd_stepi(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    proc.resume(StepMode::Stepi, parsing::count(args), None)
}

pub fn cmd_nexti(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    proc.resume(StepMode::Nexti, parsing::count(args), None)
}

pub fn cmd_finish(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    proc.resume(StepMode::Finish, 1, None)
}

pub fn cmd_until(proc: &mut CommandProcessor, args: &[String], _rest: &str) -> CmdResult {
    if args.is_empty() {
        return proc.resume(StepMode::Next, 1, None);
    }
    let target = &args[0];
    let snap = proc.require_stop()?;
    let pc = if let Some(text) = target.strip_prefix('*') {
        parsing::python_int(text)? as usize
    } else {
        let (source_key, line) = proc.parse_location(target, Some(&snap))?;
        let Some(file_id) = proc.session.file_id_for(&source_key) else {
            return Ok(CommandResult { error: Some(format!("no source file matching {}", parsing::python_repr(&source_key))), ..CommandResult::new() });
        };
        let (_snapped, pcs) = proc.session.resolve_line(file_id, line);
        let Some(first) = pcs.iter().copied().min() else {
            return Ok(CommandResult { error: Some(format!("no code at {source_key}:{line}")), ..CommandResult::new() });
        };
        first
    };
    proc.resume(StepMode::Until, 1, Some(pc))
}

/// `reset` — re-run the target script unchanged: fresh chain, same breakpoints.
pub fn cmd_reset(proc: &mut CommandProcessor, _args: &[String], _rest: &str) -> CmdResult {
    proc.prev_snap = None;
    let event = match proc.restart.as_mut() {
        Some(factory) => factory.restart(&mut proc.session, None).map_err(CmdError::Session)?,
        None => return Err(CmdError::Session("no restart target; the session was not started by `chasm run`".to_string())),
    };
    Ok(proc.render_event(event))
}

/// `run [args...]` — re-run, replacing the script's arguments.
///
/// An argument of the form `@path` is replaced by that file's contents
/// (whitespace-stripped): the Windows console refuses input lines far shorter than a
/// full payload's hex.
pub fn cmd_run(proc: &mut CommandProcessor, args: &[String], rest: &str) -> CmdResult {
    let expanded = match expand_file_args(args, rest, parsing::read_text_file) {
        Ok(expanded) => expanded,
        Err(error) => return Ok(CommandResult { error: Some(error), ..CommandResult::new() }),
    };
    proc.prev_snap = None;
    let argv = if expanded.is_empty() { None } else { Some(expanded) };
    let event = match proc.restart.as_mut() {
        Some(factory) => factory.restart(&mut proc.session, argv).map_err(CmdError::Session)?,
        None => return Err(CmdError::Session("no restart target; the session was not started by `chasm run`".to_string())),
    };
    Ok(proc.render_event(event))
}

pub type Verb = (&'static str, fn(&mut CommandProcessor, &[String], &str) -> CmdResult);

pub const VERBS: &[Verb] = &[
    ("continue", cmd_continue),
    ("c", cmd_continue),
    ("cont", cmd_continue),
    ("reset", cmd_reset),
    ("run", cmd_run),
    ("r", cmd_run),
    ("next", cmd_next),
    ("n", cmd_next),
    ("step", cmd_step),
    ("s", cmd_step),
    ("stepi", cmd_stepi),
    ("si", cmd_stepi),
    ("nexti", cmd_nexti),
    ("ni", cmd_nexti),
    ("finish", cmd_finish),
    ("fin", cmd_finish),
    ("until", cmd_until),
    ("u", cmd_until),
    ("advance", cmd_until),
];
