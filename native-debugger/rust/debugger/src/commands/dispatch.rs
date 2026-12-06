//! The external dispatcher, read back out of runtime bytecode.
//!
//! Ported from `src/chasm_debugger/dispatch.py`. A call arrives at the selector's
//! external wrapper, not at the implementation: solc emits the wrapper as
//! `push return tag; decode calldata; push the implementation tag; JUMP`. Walking that
//! shape recovers the tag, which is the pc every caller of the function converges on.
//! Static and bytecode-only, so it holds for code with no artifact.

use revm::primitives::U256;

use crate::disasm::Disassembly;

const PUSH1: u8 = 0x60;
const PUSH4: u8 = PUSH1 + 3;
const PUSH32: u8 = 0x7f;

/// A selector fits in four bytes; a wider push is holding a constant. Narrower ones are
/// accepted because a selector with leading zero bytes can be pushed short.
fn is_selector_push(opcode: u8) -> bool {
    (PUSH1..=PUSH4).contains(&opcode)
}

fn is_push(opcode: u8) -> bool {
    (PUSH1..=PUSH32).contains(&opcode)
}

fn terminators(mnemonic: &str) -> bool {
    matches!(mnemonic, "STOP" | "RETURN" | "REVERT" | "INVALID" | "SELFDESTRUCT")
}

/// One selector's route into the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub selector: u32,
    /// Where the selector is compared.
    pub dispatch_pc: usize,
    /// The JUMPDEST the comparison jumps to.
    pub wrapper_pc: usize,
    /// The implementation tag the wrapper calls.
    pub internal_pc: Option<usize>,
    /// Where the wrapper resumes once it returns.
    pub return_pc: Option<usize>,
    /// Why `internal_pc` is None, when it is.
    pub reason: String,
}

impl Entry {
    pub fn selector_hex(&self) -> String {
        format!("0x{:08x}", self.selector)
    }

    /// The best address to break on: the implementation if we found one.
    pub fn entry_pc(&self) -> usize {
        self.internal_pc.unwrap_or(self.wrapper_pc)
    }
}

fn operand_u32(instruction: &crate::disasm::Instruction) -> Option<u32> {
    instruction.operand().and_then(|operand| u32::try_from(operand).ok())
}

/// Locate `selector` in the dispatcher and follow its wrapper to the implementation.
pub fn find_selector(dis: &Disassembly, selector: u32) -> Option<Entry> {
    let ins = dis.instructions();
    for (index, cmp_push) in ins.iter().enumerate() {
        if !is_selector_push(cmp_push.opcode) || operand_u32(cmp_push) != Some(selector) {
            continue;
        }
        let mut rest = ins.get(index + 1..index + 5).unwrap_or(&[]);
        if rest.first().is_some_and(|instruction| instruction.mnemonic.starts_with("DUP")) {
            rest = &rest[1..];
        }
        if rest.len() < 3 || rest[0].mnemonic != "EQ" {
            continue;
        }
        let (tag, jumpi) = (&rest[1], &rest[2]);
        if !is_push(tag.opcode) || jumpi.mnemonic != "JUMPI" {
            continue;
        }
        let Some(wrapper) = operand_u32(tag).map(|value| value as usize) else { continue };
        if !dis.jumpdests().contains(&wrapper) {
            continue;
        }
        let (internal, ret, reason) = follow_wrapper(dis, wrapper);
        return Some(Entry { selector, dispatch_pc: cmp_push.pc, wrapper_pc: wrapper, internal_pc: internal, return_pc: ret, reason });
    }
    None
}

/// Every selector the dispatcher tests, in bytecode order. For code with no ABI.
pub fn entries(dis: &Disassembly) -> Vec<Entry> {
    let ins = dis.instructions();
    let mut found: Vec<Entry> = Vec::new();
    for (index, instruction) in ins.iter().enumerate() {
        if instruction.opcode != PUSH4 {
            continue;
        }
        let Some(selector) = operand_u32(instruction) else { continue };
        let mut after = ins.get(index + 1..index + 3).unwrap_or(&[]);
        if after.first().is_some_and(|instruction| instruction.mnemonic.starts_with("DUP")) {
            after = &after[1..];
        }
        if after.first().map(|instruction| instruction.mnemonic.as_str()) != Some("EQ") {
            continue;
        }
        if found.iter().any(|entry| entry.selector == selector) {
            continue;
        }
        if let Some(entry) = find_selector(dis, selector) {
            found.push(entry);
        }
    }
    found
}

/// Walk the wrapper from its JUMPDEST to the tag it calls.
fn follow_wrapper(dis: &Disassembly, wrapper: usize) -> (Option<usize>, Option<usize>, String) {
    let (ret, index) = return_tag(dis, wrapper);
    let Some(ret_pc) = ret else {
        return (None, None, "no return tag; the body may be inlined into the wrapper".to_string());
    };
    let ins = dis.instructions();
    let mut index = index;
    while index + 2 < ins.len() && ins[index].pc < ret_pc {
        let (target, jump, after) = (&ins[index], &ins[index + 1], &ins[index + 2]);
        if is_push(target.opcode)
            && jump.mnemonic == "JUMP"
            && after.pc == ret_pc
            && target.operand().is_some_and(|operand| dis.jumpdests().contains(&(u32::try_from(operand).unwrap_or(u32::MAX) as usize)))
        {
            return (Some(u32::try_from(target.operand().unwrap_or(U256::ZERO)).unwrap_or(0) as usize), Some(ret_pc), String::new());
        }
        index += 1;
    }
    (None, Some(ret_pc), "the wrapper makes no call; the body may be inlined".to_string())
}

/// The first tag the wrapper pushes as a plain value, and where it sits.
fn return_tag(dis: &Disassembly, wrapper: usize) -> (Option<usize>, usize) {
    let Some(mut index) = dis.index_of(wrapper) else { return (None, 0) };
    let ins = dis.instructions();
    index += 1;
    let mut seen: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    while index < ins.len() {
        let here = &ins[index];
        if !seen.insert(here.pc) {
            break;
        }
        let next = ins.get(index + 1);
        let operand = here.operand().and_then(|operand| u32::try_from(operand).ok()).map(|value| value as usize);
        if is_push(here.opcode) && operand.is_some_and(|pc| dis.jumpdests().contains(&pc)) {
            if next.is_some_and(|next| next.mnemonic == "JUMPI") {
                match dis.index_of(operand.unwrap_or(0)) {
                    Some(target) => index = target,
                    None => index += 2,
                }
                continue;
            }
            return (operand, index);
        }
        if terminators(&here.mnemonic) || here.mnemonic == "JUMP" {
            break;
        }
        index += 1;
    }
    (None, 0)
}
