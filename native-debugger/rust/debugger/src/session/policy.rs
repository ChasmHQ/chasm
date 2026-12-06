//! The stop policy: which raw VM pause surfaces to the user.
//!
//! Ported from `RevmDebugSession._should_surface` and `_consume_count` in
//! `src/chasm_debugger/session/revm.py`. This is the decision that makes `step` land on
//! the next Solidity line, `next` step over internal calls, and `finish` leave the frame;
//! it owns no VM state, so it can be replayed against recorded decisions.

/// How the next resume should stop. Matches the Python `StepMode` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepMode {
    /// Breakpoints only.
    Run,
    /// One opcode, into calls.
    Stepi,
    /// One opcode, over calls.
    Nexti,
    /// One source line, into calls.
    Step,
    /// One source line, over calls.
    Next,
    /// To the end of the current frame.
    Finish,
    /// To a specific pc.
    Until,
}

impl StepMode {
    pub fn as_str(self) -> &'static str {
        match self {
            StepMode::Run => "run",
            StepMode::Stepi => "stepi",
            StepMode::Nexti => "nexti",
            StepMode::Step => "step",
            StepMode::Next => "next",
            StepMode::Finish => "finish",
            StepMode::Until => "until",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "run" => StepMode::Run,
            "stepi" => StepMode::Stepi,
            "nexti" => StepMode::Nexti,
            "step" => StepMode::Step,
            "next" => StepMode::Next,
            "finish" => StepMode::Finish,
            "until" => StepMode::Until,
            _ => return None,
        })
    }
}

/// The parts of a pause the policy reads, mirroring the Python `FrameSnapshot` fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicySnapshot {
    pub stop_reason: String,
    pub has_source: bool,
    pub file_id: i64,
    pub line: usize,
    pub depth: usize,
    pub pc: usize,
    pub mnemonic: String,
}

#[derive(Clone, Debug)]
pub struct StopPolicy {
    pub mode: StepMode,
    pub mode_depth: usize,
    pub mode_internal: usize,
    pub mode_key: Option<(i64, usize)>,
    pub mode_target_pc: Option<usize>,
    pub pending_count: i64,
    pub opening_stop_pending: bool,
    pub restart_opening: bool,
    pub armed: bool,
    pub stop_on_revert: bool,
    pub raw_entry_pending: bool,
}

impl StopPolicy {
    pub fn new(stop_at_start: bool) -> Self {
        Self {
            mode: StepMode::Run,
            mode_depth: 0,
            mode_internal: 0,
            mode_key: None,
            mode_target_pc: None,
            pending_count: 1,
            opening_stop_pending: stop_at_start,
            restart_opening: false,
            armed: false,
            stop_on_revert: true,
            raw_entry_pending: false,
        }
    }

    /// Adopt the mode a resume command asked for at the pause it was issued from.
    #[allow(clippy::too_many_arguments)]
    pub fn set_mode(
        &mut self,
        mode: StepMode,
        depth: usize,
        internal: usize,
        has_source: bool,
        file_id: i64,
        line: usize,
        target_pc: Option<usize>,
        count: i64,
    ) {
        self.mode = mode;
        self.mode_depth = depth;
        self.mode_internal = internal;
        self.mode_key = has_source.then_some((file_id, line));
        self.mode_target_pc = target_pc;
        self.pending_count = count;
    }

    /// Whether this raw pause should be shown. `hits` are the matching, condition-passed
    /// breakpoints; `breakpoints_present` is whether any breakpoint exists at all;
    /// `is_dispatcher` is whether the location sits in a contract declaration;
    /// `internal_len` is the current frame's Solidity frame depth.
    pub fn should_surface(
        &mut self,
        raw_reason: &str,
        snapshot: &PolicySnapshot,
        hits: &[u64],
        breakpoints_present: bool,
        is_dispatcher: bool,
        internal_len: usize,
    ) -> bool {
        if self.raw_entry_pending {
            self.raw_entry_pending = false;
            return true;
        }
        if snapshot.stop_reason == "watchpoint" || !hits.is_empty() {
            return true;
        }
        if self.opening_stop_pending && (!breakpoints_present || self.restart_opening) && snapshot.has_source && !is_dispatcher {
            self.opening_stop_pending = false;
            return true;
        }
        match raw_reason {
            "out_of_gas" => return self.armed,
            "revert" => return self.armed && self.stop_on_revert,
            "breakpoint" if hits.is_empty() => {
                if !self.armed || self.mode == StepMode::Run {
                    return false;
                }
            }
            _ => {}
        }
        match self.mode {
            StepMode::Stepi => return self.consume_count(snapshot),
            StepMode::Nexti => return snapshot.depth <= self.mode_depth && self.consume_count(snapshot),
            StepMode::Until => return snapshot.pc == self.mode_target_pc.unwrap_or(usize::MAX) && snapshot.depth <= self.mode_depth,
            StepMode::Finish => {
                return snapshot.depth < self.mode_depth || (snapshot.depth == self.mode_depth && internal_len < self.mode_internal);
            }
            _ => {}
        }
        if !snapshot.has_source || is_dispatcher {
            return false;
        }
        if self.mode == StepMode::Next && (snapshot.depth > self.mode_depth || (snapshot.depth == self.mode_depth && internal_len > self.mode_internal)) {
            return false;
        }
        if snapshot.depth != self.mode_depth || self.mode_key != Some((snapshot.file_id, snapshot.line)) {
            return self.consume_count(snapshot);
        }
        false
    }

    fn consume_count(&mut self, snapshot: &PolicySnapshot) -> bool {
        self.pending_count -= 1;
        if self.pending_count > 0 {
            self.mode_depth = snapshot.depth;
            self.mode_key = snapshot.has_source.then_some((snapshot.file_id, snapshot.line));
            return false;
        }
        true
    }
}
