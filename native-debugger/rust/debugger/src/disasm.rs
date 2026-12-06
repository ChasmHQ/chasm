//! EVM disassembly using the opcode table exported by the REVM core.
//!
//! Ported from `src/chasm_debugger/disasm.py`; names come from the same
//! `OpCode::name_by_op` table the Python binding exposes, so both frontends agree on
//! every mnemonic and on `UNKNOWN_0x..` fallbacks.

use revm::bytecode::OpCode;
use revm::primitives::U256;

use crate::mapping::{PUSH0, PUSH1, PUSH32};

pub const JUMPDEST: u8 = 0x5b;

/// The REVM name for an opcode, or `None` where REVM reports "Unknown".
pub fn opcode_name(opcode: u8) -> Option<&'static str> {
    let name = OpCode::name_by_op(opcode);
    (name != "Unknown").then_some(name)
}

pub fn mnemonic(opcode: u8) -> String {
    match opcode_name(opcode) {
        Some(name) => name.to_string(),
        None => format!("UNKNOWN_0x{opcode:02x}"),
    }
}

/// Opcodes that hand control to another frame: `nexti` steps over, `stepi` enters.
pub fn is_call_opcode(opcode: u8) -> bool {
    matches!(opcode_name(opcode), Some("CALL" | "CALLCODE" | "DELEGATECALL" | "STATICCALL" | "CREATE" | "CREATE2"))
}

/// Opcodes that end a frame.
pub fn is_halt_opcode(opcode: u8) -> bool {
    matches!(opcode_name(opcode), Some("STOP" | "RETURN" | "REVERT" | "SELFDESTRUCT" | "INVALID"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub pc: usize,
    pub opcode: u8,
    pub mnemonic: String,
    pub immediate: Option<Vec<u8>>,
}

impl Instruction {
    pub fn size(&self) -> usize {
        1 + self.immediate.as_ref().map(Vec::len).unwrap_or(0)
    }

    /// Immediate as a big-endian integer, as Python's `int.from_bytes`.
    pub fn operand(&self) -> Option<U256> {
        self.immediate.as_ref().map(|immediate| U256::from_be_slice(immediate))
    }

    pub fn render(&self) -> String {
        match &self.immediate {
            None => self.mnemonic.clone(),
            Some(immediate) => format!("{} 0x{}", self.mnemonic, hex_lower(immediate)),
        }
    }
}

impl std::fmt::Display for Instruction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:04x}  {}", self.pc, self.render())
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Linear sweep. Immediates are consumed, so every `pc` is a real instruction.
pub fn disassemble(code: &[u8]) -> Vec<Instruction> {
    let mut out = Vec::new();
    let mut pc = 0usize;
    while pc < code.len() {
        let op = code[pc];
        if (PUSH1..=PUSH32).contains(&op) {
            let width = usize::from(op - PUSH0);
            let mut immediate = code[pc + 1..(pc + 1 + width).min(code.len())].to_vec();
            // A truncated trailing PUSH (common in the metadata tail) is padded, not dropped.
            immediate.resize(width, 0);
            out.push(Instruction { pc, opcode: op, mnemonic: mnemonic(op), immediate: Some(immediate) });
            pc += 1 + width;
        } else {
            out.push(Instruction { pc, opcode: op, mnemonic: mnemonic(op), immediate: None });
            pc += 1;
        }
    }
    out
}

/// Indexed disassembly of one code object.
pub struct Disassembly {
    code: Vec<u8>,
    instructions: Vec<Instruction>,
    by_pc: std::collections::HashMap<usize, usize>,
    jumpdests: std::collections::BTreeSet<usize>,
}

impl Disassembly {
    pub fn new(code: &[u8]) -> Self {
        let instructions = disassemble(code);
        let by_pc = instructions.iter().enumerate().map(|(index, instruction)| (instruction.pc, index)).collect();
        let jumpdests = instructions.iter().filter(|instruction| instruction.opcode == JUMPDEST).map(|instruction| instruction.pc).collect();
        Self { code: code.to_vec(), instructions, by_pc, jumpdests }
    }

    pub fn code(&self) -> &[u8] {
        &self.code
    }

    pub fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }

    pub fn at(&self, pc: usize) -> Option<&Instruction> {
        self.by_pc.get(&pc).map(|index| &self.instructions[*index])
    }

    pub fn index_of(&self, pc: usize) -> Option<usize> {
        self.by_pc.get(&pc).copied()
    }

    /// Instructions around `pc`, for the disassembly pane.
    pub fn window(&self, pc: usize, before: usize, after: usize) -> &[Instruction] {
        let Some(index) = self.index_of(pc) else {
            return &self.instructions[..(before + after).min(self.instructions.len())];
        };
        let start = index.saturating_sub(before);
        let end = (index + after).min(self.instructions.len());
        &self.instructions[start..end]
    }

    pub fn is_valid_jumpdest(&self, pc: usize) -> bool {
        self.jumpdests.contains(&pc)
    }

    pub fn jumpdests(&self) -> &std::collections::BTreeSet<usize> {
        &self.jumpdests
    }

    pub fn len(&self) -> usize {
        self.instructions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.instructions.is_empty()
    }
}

impl std::ops::Index<usize> for Disassembly {
    type Output = Instruction;

    fn index(&self, index: usize) -> &Self::Output {
        &self.instructions[index]
    }
}
