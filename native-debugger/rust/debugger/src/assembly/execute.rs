//! Running parsed Yul against the live frame.
//!
//! Ported from `src/chasm_debugger/assembly/execute.py`. Arguments are evaluated
//! depth-first and passed to the engine's opcode implementation in EVM order. Nothing is
//! reimplemented, so arithmetic, memory, storage and environment operations behave
//! exactly as they do mid-execution.
//!
//! Two departures from real execution, inherited from the engine's opcode command: gas
//! is metered on a throwaway interpreter instead of charged to the frame, and memory
//! expansion is kept, since the op genuinely wrote there.

use revm::primitives::U256;

use crate::commands::processor::AsmRow;

use super::builtins::{builtin, AsmError};
use super::parser::{parse, Node};

/// One opcode result, as the engine's `execute_opcode` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpcodeResult {
    pub value: Option<U256>,
    pub gas_used: u64,
}

/// Execute `source` against the paused frame and describe what each statement did.
///
/// Returns one row per statement, `value` being None for a statement that produces
/// nothing (`mstore`, `sstore`, `log1`). Statements before a failing one have already run
/// and are not undone; the EVM has no undo either.
pub fn run<F>(source: &str, mut execute: F) -> Result<Vec<AsmRow>, AsmError>
where
    F: FnMut(u8, Vec<U256>, usize) -> Result<OpcodeResult, String>,
{
    let statements = parse(source)?;
    let mut rows = Vec::with_capacity(statements.len());
    for node in &statements {
        let (value, gas) = evaluate(&mut execute, node)?;
        rows.push(AsmRow { text: node.text().to_string(), value, gas });
    }
    Ok(rows)
}

fn evaluate<F>(execute: &mut F, node: &Node) -> Result<(Option<U256>, u64), AsmError>
where
    F: FnMut(u8, Vec<U256>, usize) -> Result<OpcodeResult, String>,
{
    if let Node::Literal { value, .. } = node {
        return Ok((Some(*value), 0));
    }
    let Node::Call { name, args, .. } = node else { unreachable!() };
    let mut values = Vec::with_capacity(args.len());
    let mut gas = 0u64;
    for argument in args {
        let (value, spent) = evaluate(execute, argument)?;
        gas += spent;
        let Some(value) = value else {
            return Err(AsmError::new(format!("`{}` returns nothing, so it cannot be an argument", argument.value_name())));
        };
        values.push(value);
    }
    let builtin = builtin(name).expect("the parser only builds known builtins");
    let result = execute(builtin.opcode, values, builtin.outputs)
        .map_err(|error| AsmError::new(format!("`{}` failed: {error}", builtin.name)))?;
    Ok((result.value, gas + result.gas_used))
}
