//! `AssemblyRunner` over the live session.
//!
//! Python's `RevmDebugSession.inspect("assembly")` calls
//! `assembly.run(session, frame.computation, source)`, whose `_evaluate_native` sends
//! every builtin to `session.execute_opcode`. `YulRunner` is that wiring: the parser and
//! evaluator stay session-free, and this file supplies the opcode call and the `AsmRow`
//! shape `CommandProcessor::assemble` renders.

use crate::commands::processor::{AsmRow, AssemblyRunner};
use crate::session::evm::LiveSession;

use super::execute::{run, OpcodeResult};

/// The default `AssemblyRunner`: Yul executed against the paused REVM engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct YulRunner;

impl YulRunner {
    pub fn new() -> Self {
        Self
    }
}

impl AssemblyRunner for YulRunner {
    fn has_builtin_head(&self, line: &str) -> bool {
        super::has_builtin_head(line)
    }

    fn lexes(&self, source: &str) -> bool {
        super::lexes(source)
    }

    fn run(&mut self, session: &mut LiveSession, source: &str) -> Result<Vec<AsmRow>, String> {
        let engine = session.engine();
        run(source, |opcode, arguments, outputs| {
            engine
                .execute_opcode(opcode, arguments, outputs)
                .map(|result| OpcodeResult { value: result.value, gas_used: result.gas_used })
                .map_err(|error| error.to_string())
        })
        .map_err(|error| error.to_string())
    }
}
