//! Source maps: turn a program counter into a Solidity line.
//!
//! Ported from `src/chasm_debugger/srcmap.py`. Three pieces stacked:
//!   1. [`parse_source_map`] decodes solc's ";"-separated, field-eliding format into
//!      one entry per *instruction* (not per byte).
//!   2. [`instruction_pcs`] walks the bytecode PUSH-aware, so a PUSH's immediate
//!      bytes are never mistaken for instructions.
//!   3. [`PcMap`] joins the two and adds line lookups over the source text.
//!
//! The `jump` field ('i' into, 'o' out of, '-' neither) is what source stepping uses
//! to tell a Solidity internal call from ordinary control flow: solc compiles those
//! to JUMP, so the EVM depth never changes across them.

use std::collections::HashMap;

pub const PUSH0: u8 = 0x5f;
pub const PUSH1: u8 = 0x60;
pub const PUSH32: u8 = 0x7f;

/// solc "start:length:file" -> ints. A malformed field falls back to zero rather than
/// aborting a whole index; a zero-length range never matches a lookup.
pub fn parse_src(src: Option<&str>) -> (i64, i64, i64) {
    let text = src.filter(|text| !text.is_empty()).unwrap_or("0:0:-1");
    let mut parts = text.split(':');
    let start = parts.next().unwrap_or("0").trim().parse().unwrap_or(0);
    let length = parts.next().unwrap_or("0").trim().parse().unwrap_or(0);
    let file_id = parts.next().unwrap_or("-1").trim().parse().unwrap_or(-1);
    (start, length, file_id)
}

/// One instruction's source attribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SrcMapEntry {
    /// Byte offset into the source file.
    pub start: i64,
    /// Byte length of the range.
    pub length: i64,
    /// solc source index; -1 means compiler-generated.
    pub file_id: i64,
    /// Raw jump marker from the map, normally "i", "o" or "-".
    pub jump: String,
    pub modifier_depth: i64,
}

impl SrcMapEntry {
    /// True when solc attributed this instruction to no real source file.
    pub fn is_generated(&self) -> bool {
        self.file_id < 0
    }
}

/// Decode solc's compressed source map into one entry per instruction.
///
/// Empty fields repeat the previous entry and a truncated entry repeats every
/// remaining field. A field that cannot be parsed keeps its inherited value: one bad
/// entry must not blind the debugger.
pub fn parse_source_map(source_map: &str) -> Vec<SrcMapEntry> {
    if source_map.is_empty() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let mut prev = SrcMapEntry { start: 0, length: 0, file_id: -1, jump: "-".to_string(), modifier_depth: 0 };
    for chunk in source_map.split(';') {
        let mut cur = prev.clone();
        if !chunk.is_empty() {
            for (index, part) in chunk.split(':').take(5).enumerate() {
                if part.is_empty() {
                    continue;
                }
                if index == 3 {
                    cur.jump = part.to_string();
                    continue;
                }
                let Ok(value) = part.trim().parse::<i64>() else {
                    continue;
                };
                match index {
                    0 => cur.start = value,
                    1 => cur.length = value,
                    2 => cur.file_id = value,
                    4 => cur.modifier_depth = value,
                    _ => {}
                }
            }
        }
        entries.push(cur.clone());
        prev = cur;
    }
    entries
}

/// Program counters of real instructions, in order, skipping PUSH immediates.
pub fn instruction_pcs(code: &[u8]) -> Vec<usize> {
    let mut pcs = Vec::new();
    let mut pc = 0usize;
    while pc < code.len() {
        pcs.push(pc);
        let op = code[pc];
        // PUSH0 has no immediate; PUSH1..PUSH32 carry op-0x5f bytes.
        pc += 1 + if (PUSH1..=PUSH32).contains(&op) { usize::from(op - PUSH0) } else { 0 };
    }
    pcs
}

/// Byte offset <-> (line, column) over one source file. Lines are 1-based.
///
/// Offsets are counted in characters, not bytes, because that is what the Python
/// reference does (`len(line)`); mirroring it keeps both frontends in step until the
/// non-ASCII case is decided separately.
#[derive(Clone, Debug)]
pub struct LineIndex {
    text: String,
    lines: Vec<String>,
    offsets: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        let mut offsets = Vec::with_capacity(lines.len() + 1);
        offsets.push(0);
        let mut cursor = 0usize;
        for line in &lines {
            cursor += line.chars().count() + 1;
            offsets.push(cursor);
        }
        Self { text: text.to_string(), lines, offsets }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn line_col(&self, offset: i64) -> (usize, i64) {
        let count = self.offsets.partition_point(|start| *start as i64 <= offset);
        let index = count.saturating_sub(1).min(self.lines.len().saturating_sub(1));
        (index + 1, offset - self.offsets[index] as i64 + 1)
    }

    pub fn line_text(&self, line: usize) -> &str {
        if (1..=self.lines.len()).contains(&line) { &self.lines[line - 1] } else { "" }
    }

    /// First and last line touched by a source range.
    pub fn line_range(&self, start: i64, length: i64) -> (usize, usize) {
        let (first, _) = self.line_col(start);
        let end = start + length.saturating_sub(1).max(0);
        let (last, _) = self.line_col(end.max(start));
        (first, last)
    }

    pub fn offset_of_line(&self, line: usize) -> usize {
        let index = line.saturating_sub(1).min(self.offsets.len().saturating_sub(1));
        self.offsets[index]
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }
}

/// Where a program counter sits in Solidity source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub pc: usize,
    pub entry: SrcMapEntry,
    pub file_id: i64,
    pub line: usize,
    pub col: i64,
    pub end_line: usize,
}

impl Location {
    pub fn jump(&self) -> &str {
        &self.entry.jump
    }

    pub fn modifier_depth(&self) -> i64 {
        self.entry.modifier_depth
    }

    pub fn is_generated(&self) -> bool {
        self.entry.is_generated()
    }

    /// Identity used by source-line stepping: which file, which line.
    pub fn key(&self) -> (i64, usize) {
        (self.file_id, self.line)
    }
}

/// pc -> [`Location`] for a single code object (creation or runtime).
#[derive(Debug)]
pub struct PcMap {
    code: Vec<u8>,
    entries: Vec<SrcMapEntry>,
    pcs: Vec<usize>,
    pc_to_index: HashMap<usize, usize>,
    locations: HashMap<usize, Location>,
    line_to_pcs: HashMap<(i64, usize), Vec<usize>>,
}

impl PcMap {
    pub fn new(code: &[u8], source_map: &str, line_indexes: &HashMap<i64, LineIndex>) -> Self {
        let entries = parse_source_map(source_map);
        let pcs = instruction_pcs(code);
        let pc_to_index: HashMap<usize, usize> = pcs.iter().enumerate().map(|(index, pc)| (*pc, index)).collect();
        let mut locations = HashMap::new();
        for pc in &pcs {
            let Some(index) = pc_to_index.get(pc) else { continue };
            let Some(entry) = entries.get(*index) else { continue };
            let mut location = Location {
                pc: *pc,
                entry: entry.clone(),
                file_id: entry.file_id,
                line: 0,
                col: 0,
                end_line: 0,
            };
            if let Some(index) = line_indexes.get(&entry.file_id) {
                let (line, col) = index.line_col(entry.start);
                let (_, end_line) = index.line_range(entry.start, entry.length);
                location.line = line;
                location.col = col;
                location.end_line = end_line;
            }
            locations.insert(*pc, location);
        }
        let mut line_to_pcs: HashMap<(i64, usize), Vec<usize>> = HashMap::new();
        for pc in &pcs {
            let Some(location) = locations.get(pc) else { continue };
            if location.is_generated() || location.line == 0 {
                continue;
            }
            line_to_pcs.entry(location.key()).or_default().push(*pc);
        }
        Self { code: code.to_vec(), entries, pcs, pc_to_index, locations, line_to_pcs }
    }

    pub fn code(&self) -> &[u8] {
        &self.code
    }

    pub fn pcs(&self) -> &[usize] {
        &self.pcs
    }

    pub fn entry_at(&self, pc: usize) -> Option<&SrcMapEntry> {
        let index = *self.pc_to_index.get(&pc)?;
        self.entries.get(index)
    }

    /// Resolve a pc to a source location, or `None` if unmapped.
    pub fn at(&self, pc: usize) -> Option<&Location> {
        self.locations.get(&pc)
    }

    pub fn pcs_for_line(&self, file_id: i64, line: usize) -> &[usize] {
        self.line_to_pcs.get(&(file_id, line)).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The pc a `break FILE:LINE` should attach to: the lowest one, because a
    /// statement's instructions can be scattered across the code.
    pub fn first_pc_for_line(&self, file_id: i64, line: usize) -> Option<usize> {
        self.pcs_for_line(file_id, line).iter().copied().min()
    }

    /// Lines that have at least one instruction, for the breakpoint gutter.
    pub fn executable_lines(&self, file_id: i64) -> Vec<usize> {
        let mut lines: Vec<usize> = self.line_to_pcs.keys().filter(|(id, _)| *id == file_id).map(|(_, line)| *line).collect();
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// Snap a requested breakpoint line forward to the next line that has code.
    pub fn nearest_executable_line(&self, file_id: i64, line: usize) -> Option<usize> {
        let lines = self.executable_lines(file_id);
        let index = lines.partition_point(|candidate| *candidate < line);
        lines.get(index).copied()
    }
}
