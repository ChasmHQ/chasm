//! The TUI's executor over a live session: what `ChasmApp` reads from `DebugSession`
//! and `CommandProcessor` in `tui/app.py`.
//!
//! The parity test drives the app through a replay executor; this one answers the same
//! questions from the real processor, so `chasm-native run <test>.sol` opens the
//! fullscreen debugger.

use std::collections::BTreeMap;

use crate::commands::processor::{CommandEventRecord, CommandProcessor};
use crate::session::evm::SnapshotView;
use crate::ui::app::{BreakpointView, CommandExecutor, CommandResult, GatheredPaneData};
use crate::ui::layout::{BacktraceRow, DisassemblyRow, FrameView, FunctionView, LocalView, StackEntry, StorageRow};

pub struct LiveExecutor {
    pub processor: CommandProcessor,
    frame: Option<FrameView>,
}

/// `FrameSnapshot`'s fields the panes read, from the session's snapshot.
fn frame_view(snap: &SnapshotView) -> FrameView {
    FrameView {
        mnemonic: snap.mnemonic.clone(),
        stack: snap.stack.iter().enumerate().map(|(index, value)| StackEntry { index, value: *value }).collect(),
        memory: snap.memory.clone(),
        memory_size: snap.memory_size,
        source_key: snap.source_key.clone(),
        line: snap.line,
        contract_name: snap.contract_name.clone(),
        function: snap.function.as_ref().map(|function| FunctionView {
            contract: function.contract.clone(),
            name: function.name.clone(),
            kind: function.kind.clone(),
            parameters: function.parameters.iter().map(|(kind, _)| kind.clone()).collect(),
        }),
        backtrace: snap
            .backtrace
            .iter()
            .map(|row| BacktraceRow {
                index: row.index as i64,
                name: row.name.clone(),
                line: row.line,
                pc: row.pc.max(0) as u64,
                kind: row.kind.clone(),
                detail: row.detail.clone(),
                source_key: row.source_key.clone(),
            })
            .collect(),
        locals: snap
            .locals
            .iter()
            .map(|local| LocalView {
                name: local.name.clone(),
                kind: local.kind.clone(),
                available: local.available,
                position: local.position.and_then(|position| usize::try_from(position).ok()),
                words: local.words.len(),
            })
            .collect(),
        // Python's snapshot never sets it.
        static_gas: None,
        gas_remaining: snap.gas_remaining,
        gas_limit: snap.gas_limit,
        depth: snap.depth as u64,
        pc: snap.pc as u64,
        is_static: snap.is_static,
        stop_reason: snap.stop_reason.clone(),
        annotation: snap.annotation.clone(),
    }
}

impl LiveExecutor {
    pub fn new(processor: CommandProcessor) -> Self {
        let mut executor = Self { processor, frame: None };
        executor.refresh();
        executor
    }

    fn refresh(&mut self) {
        self.frame = self.processor.session.last_snapshot.as_ref().map(frame_view);
    }

    /// `_decode_args`: the outermost call's calldata, decoded against the artifact's ABI.
    fn decode_args(&self, snap: &SnapshotView) -> Vec<(String, String, String)> {
        let Some(artifact) = snap.contract_name.as_deref().and_then(|name| self.processor.session.project().artifact(name)) else {
            return Vec::new();
        };
        let Some((_, params)) = crate::decode::decode_calldata(&artifact.abi, &snap.calldata) else {
            return Vec::new();
        };
        params
            .into_iter()
            .map(|(kind, name, value)| {
                let shown = match &value {
                    crate::decode::ArgValue::Bytes(bytes) => crate::artifact::hex_lower(bytes),
                    other => other.shown(),
                };
                (if name.is_empty() { "_".to_string() } else { name }, kind, shown)
            })
            .collect()
    }
}

impl CommandExecutor for LiveExecutor {
    fn execute(&mut self, line: &str) -> CommandResult {
        let result = self.processor.execute(line);
        let detail = if result.event.as_ref().and_then(|event| event.downcast_ref::<CommandEventRecord>())
            .is_some_and(|event| matches!(event, CommandEventRecord::Finished { .. }))
        {
            self.processor.session.finished.as_ref().and_then(|finished| crate::driver::terminal_outcome_text(finished.outcome))
        } else {
            None
        };
        self.refresh();
        let mut lines = result.lines;
        if let Some(detail) = detail { lines.push(detail); }
        CommandResult { lines, notice: result.notice, error: result.error, quit: result.quit }
    }

    fn snapshot(&self) -> Option<&FrameView> {
        self.frame.as_ref()
    }

    fn file_id(&self) -> i64 {
        self.processor.session.last_snapshot.as_ref().map_or(-1, |snapshot| snapshot.file_id)
    }

    fn finished(&self) -> bool {
        self.processor.run_finished()
    }

    fn describe_stop(&mut self, _frame: &FrameView) -> Vec<String> {
        match self.processor.session.last_snapshot.clone() {
            Some(snapshot) => self.processor.describe_stop(&snapshot),
            None => Vec::new(),
        }
    }

    fn gather(&mut self, _frame: &FrameView) -> GatheredPaneData {
        let Some(snap) = self.processor.session.last_snapshot.clone() else { return GatheredPaneData::default() };
        // A generous window, because the pane scrolls.
        let disassembly = self
            .processor
            .session
            .disassembly(40, 160, None, None)
            .map(|rows| rows.into_iter().map(|row| DisassemblyRow { pc: row.pc as u64, text: row.text, current: row.current, jumpdest: row.jumpdest }).collect())
            .unwrap_or_default();
        // `storage_rows`: (slot, offset, name, type, display), the pane's rows.
        let rows: Vec<(StorageRow, String)> = match self.processor.decoder(snap.contract_name.as_deref()) {
            Some(decoder) => {
                let session = &self.processor.session;
                decoder
                    .read_all(|slot| session.read_storage_at(slot, None, None))
                    .into_iter()
                    .map(|(variable, value)| (StorageRow { slot: variable.slot, offset: variable.offset as i128, name: variable.name, value: value.display }, variable.type_label))
                    .collect()
            }
            None => Vec::new(),
        };
        let state_vars = rows.iter().map(|(row, type_label)| (row.name.clone(), type_label.clone(), row.value.clone())).collect();
        let storage = rows.into_iter().map(|(row, _)| row).collect();
        let shown = |local: &crate::locals::values::LocalValue| (local.name.clone(), local.type_label.clone(), if local.available { local.display.clone() } else { "<unavailable>".to_string() });
        let mut args = self.decode_args(&snap);
        let locals = snap.locals.iter().filter(|local| local.kind != "param").map(shown).collect();
        let params: Vec<(String, String, String)> = snap.locals.iter().filter(|local| local.kind == "param").map(shown).collect();
        if !params.is_empty() {
            args = params;
        }
        let displays = self
            .processor
            .displays
            .clone()
            .into_iter()
            .map(|(_, expression)| {
                let shown = match self.processor.evaluate(&expression, false) {
                    Ok(result) => result.display,
                    Err(error) => format!("<{}>", error.text()),
                };
                (expression, shown)
            })
            .collect();
        GatheredPaneData { disassembly, storage, state_vars, args, locals, displays, selected: self.processor.selected_row as i64 }
    }

    fn source_text(&self, source_key: &str) -> Option<String> {
        self.processor.session.project().sources.get(source_key).map(|source| source.text.clone())
    }

    fn breakpoints(&self) -> Vec<BreakpointView> {
        self.processor.session.breakpoints.breakpoints().values().map(|breakpoint| BreakpointView { number: breakpoint.number, file_id: breakpoint.file_id, line: breakpoint.line }).collect()
    }

    fn gas_by_line(&self) -> BTreeMap<(i64, usize), u64> {
        self.processor.session.gas_by_line.clone()
    }

    fn detach(&mut self) {
        self.processor.session.detach();
    }

    fn exit_error(&self) -> Option<String> {
        self.processor.session.exit_error.clone()
    }
}

#[cfg(test)]
mod send_probe {
    fn assert_send<T: Send>() {}
    #[test]
    fn live_executor_is_send() {
        assert_send::<super::LiveExecutor>();
    }
}
