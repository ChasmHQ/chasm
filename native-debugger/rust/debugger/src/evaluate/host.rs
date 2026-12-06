//! Running the evaluator against a live session: the engine host, the local bindings,
//! and the breakpoint-condition hook Python installs with `make_eval_hook`.
//!
//! Python's hook signature is `hook(session, frame, computation, expression, ...)`. The
//! session hands the hook its engine, frame and readable locals through `ConditionHook`
//! instead, so nothing here needs a second borrow of the session.

use std::sync::{Arc, Mutex};

use chasm_revm_core::DebugEngine;
use revm::primitives::{Bytes, U256};

use crate::artifact::Project;
use crate::evaluate::EvalValue;
use crate::evaluate::bindings::AvailableLocal;
use crate::evaluate::evaluator::{EvalError, EvalFrame, EvalHost, EvalResult, Evaluator};
use crate::locals::values::LocalValue;
use crate::session::evm::{ConditionHook, LiveSession, SnapshotView};
use crate::session::frames::EvmFrameState;

/// The paused engine as Python's `computation`/`session.evaluate_code` pair.
pub struct EngineHost<'a> {
    pub engine: &'a DebugEngine,
    pub sender: revm::primitives::Address,
    pub value: U256,
    pub gas_remaining: u64,
}

impl EvalHost for EngineHost<'_> {
    fn evaluate_call(&mut self, code: Vec<u8>, data: Vec<u8>, keep: bool) -> Result<chasm_revm_core::Evaluation, String> {
        // Python: `gas_limit=max(computation.get_gas_remaining(), 1_000_000)`.
        self.engine
            .evaluate_call(Bytes::from(code), Bytes::from(data), self.sender, self.value, self.gas_remaining.max(1_000_000), keep)
            .map_err(|error| error.to_string())
    }

    fn gas_remaining(&self) -> u64 {
        self.gas_remaining
    }
}

/// The locals a frame offers the evaluator, in the shape `bindings_for` reads.
pub fn available_locals(locals: &[LocalValue]) -> Vec<AvailableLocal> {
    locals
        .iter()
        .map(|local| AvailableLocal {
            name: local.name.clone(),
            bindable: local.bindable(),
            abi_type: local.abi_type.clone(),
            abi_value: local.abi_value.as_ref().map(|value| local_abi_value(value, &local.abi_type)).unwrap_or(EvalValue::Int(0)),
            reason: local.reason.clone(),
        })
        .collect()
}

/// `LocalValue.abi_value` is JSON so it can cross the parity boundary: a uint is its
/// decimal string, a bytesN/address its hex, a list its members. Python carries real
/// ints and bytes here, so this is the one place the shapes are reconciled.
fn local_abi_value(value: &serde_json::Value, abi_type: &str) -> EvalValue {
    use serde_json::Value;
    match value {
        Value::Bool(flag) => EvalValue::Bool(*flag),
        Value::Array(items) => EvalValue::List(items.iter().map(|item| local_abi_value(item, element_type(abi_type))).collect()),
        Value::String(text) => {
            if abi_type == "string" || abi_type == "address" || abi_type == "address payable" || abi_type.starts_with("contract ") {
                EvalValue::Text(text.clone())
            } else if abi_type.starts_with("bytes") {
                let digits = text.strip_prefix("0x").unwrap_or(text);
                crate::artifact::hex_decode(digits).map(EvalValue::Bytes).unwrap_or_else(|_| EvalValue::Text(text.clone()))
            } else if abi_type.starts_with("int") {
                signed_value(text)
            } else {
                U256::from_str_radix(text, 10).map(unsigned_value).unwrap_or_else(|_| EvalValue::Text(text.clone()))
            }
        }
        other => EvalValue::from_json(other).unwrap_or(EvalValue::Int(0)),
    }
}

fn element_type(abi_type: &str) -> &str {
    abi_type.split('[').next().unwrap_or(abi_type).trim()
}

fn unsigned_value(word: U256) -> EvalValue {
    match i128::try_from(word) {
        Ok(number) => EvalValue::Int(number),
        Err(_) => EvalValue::Word(word),
    }
}

fn signed_value(text: &str) -> EvalValue {
    match text.parse::<i128>() {
        Ok(number) => EvalValue::Int(number),
        Err(_) => match text.strip_prefix('-') {
            Some(magnitude) => U256::from_str_radix(magnitude, 10).map(EvalValue::Negative).unwrap_or_else(|_| EvalValue::Text(text.to_string())),
            None => U256::from_str_radix(text, 10).map(unsigned_value).unwrap_or_else(|_| EvalValue::Text(text.to_string())),
        },
    }
}

/// Evaluate `expression` in the session's current frame, as the `print` verb does.
pub fn evaluate_in_session(session: &mut LiveSession, evaluator: &mut Evaluator, expression: &str, keep: bool, frame_index: Option<usize>, internal_index: Option<usize>) -> Result<EvalResult, String> {
    let locals = session.local_values(internal_index, frame_index).map_err(|error| error)?;
    let index = frame_index.unwrap_or(session.frames().len().saturating_sub(1));
    if session.frames().is_empty() {
        return Err("not stopped; nothing to inspect".to_string());
    }
    let frame = &session.frames()[index];
    let artifact = frame.artifact_name.as_ref().and_then(|name| session.project().artifacts.values().find(|artifact| &artifact.name == name));
    let calldata = frame.calldata.clone();
    let sender = frame.sender;
    let value = frame.value;
    let gas_remaining = session.engine().snapshot().map(|raw| raw.gas_remaining).unwrap_or(0);
    let mut host = EngineHost { engine: session.engine(), sender, value, gas_remaining };
    let frame = EvalFrame { artifact, calldata: &calldata, sender, value };
    let bindings = available_locals(&locals);
    match evaluator.evaluate(&mut host, &frame, expression, keep, false, &bindings).map_err(|EvalError(error)| error)? {
        crate::evaluate::evaluator::EvalOutcome::Result(result) => Ok(result),
        crate::evaluate::evaluator::EvalOutcome::Bool(_) => Err("want_bool is only for conditions".to_string()),
    }
}

/// The breakpoint-condition hook: Python's `make_eval_hook(evaluator)` with
/// `want_bool=True` and the frame's locals as bindings.
pub fn condition_hook(evaluator: Arc<Mutex<Evaluator>>, project: Project) -> Box<ConditionHook> {
    Box::new(move |engine: &DebugEngine, frame: &EvmFrameState, locals: &[LocalValue], expression: &str| {
        let artifact = frame.artifact_name.as_ref().and_then(|name| project.artifacts.values().find(|artifact| &artifact.name == name));
        let gas_remaining = engine.snapshot().map(|raw| raw.gas_remaining).unwrap_or(0);
        let mut host = EngineHost { engine, sender: frame.sender, value: frame.value, gas_remaining };
        let eval_frame = EvalFrame { artifact, calldata: &frame.calldata, sender: frame.sender, value: frame.value };
        let bindings = available_locals(locals);
        let mut evaluator = evaluator.lock().expect("the evaluator lock is never poisoned");
        match evaluator.evaluate(&mut host, &eval_frame, expression, false, true, &bindings) {
            Ok(crate::evaluate::evaluator::EvalOutcome::Bool(holds)) => Ok(holds),
            Ok(_) => Ok(true),
            Err(EvalError(error)) => Err(error),
        }
    })
}

/// The gas left in a snapshot, for callers that build their own host.
pub fn remaining_gas(view: &SnapshotView) -> u64 {
    view.gas_remaining
}
