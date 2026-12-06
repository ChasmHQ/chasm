//! The Yul builtin table.
//!
//! Ported from `src/chasm_debugger/assembly/builtins.py`. Blocked builtins are Yul's own
//! restrictions (`jump`, `jumpi`, `pc`, `push*`, `dup*`, `swap*`) plus the frame
//! terminators, which have their own debugger verb instead. A blocked name still counts
//! as known, so `revert(0, 0)` gets the Yul reason rather than `Undeclared identifier`.

use std::fmt;

/// Python's `AsmError`: a parse or execution failure whose text is shown at the prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsmError(pub String);

impl AsmError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AsmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AsmError {}

/// One Yul builtin: its opcode, its arity, and a line of help.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Builtin {
    pub name: &'static str,
    pub opcode: u8,
    pub inputs: usize,
    pub outputs: usize,
    pub summary: &'static str,
}

impl Builtin {
    /// `name(x, y)`: the form `help assembly` prints and the parser quotes in errors.
    pub fn signature(&self) -> String {
        format!("{}({})", self.name, arg_names(self.name).join(", "))
    }
}

/// Argument names, so `help assembly` reads as documentation rather than as arity counts.
fn arg_names(name: &str) -> &'static [&'static str] {
    match name {
        "add" | "sub" | "mul" | "div" | "sdiv" | "mod" | "smod" | "exp" => &["x", "y"],
        "addmod" | "mulmod" => &["x", "y", "m"],
        "signextend" => &["i", "x"],
        "not" | "iszero" | "pop" => &["x"],
        "lt" | "gt" | "slt" | "sgt" | "eq" | "and" | "or" | "xor" => &["x", "y"],
        "byte" => &["n", "x"],
        "shl" | "shr" | "sar" => &["bits", "x"],
        "keccak256" | "sha3" => &["offset", "length"],
        "mload" => &["offset"],
        "mstore" => &["offset", "value"],
        "mstore8" => &["offset", "byte"],
        "mcopy" => &["to", "from", "length"],
        "msize" => &[],
        "sload" | "tload" => &["slot"],
        "sstore" | "tstore" => &["slot", "value"],
        "balance" | "extcodesize" | "extcodehash" => &["account"],
        "calldataload" => &["offset"],
        "extcodecopy" => &["account", "to", "from", "length"],
        "calldatacopy" | "codecopy" | "returndatacopy" => &["to", "from", "length"],
        "blockhash" => &["number"],
        "blobhash" => &["index"],
        "log0" => &["offset", "length"],
        "log1" => &["offset", "length", "topic0"],
        "log2" => &["offset", "length", "topic0", "topic1"],
        "log3" => &["offset", "length", "topic0", "topic1", "topic2"],
        "log4" => &["offset", "length", "topic0", "topic1", "topic2", "topic3"],
        "create" => &["value", "offset", "length"],
        "create2" => &["value", "offset", "length", "salt"],
        "call" | "callcode" => &["gas", "to", "value", "in", "insize", "out", "outsize"],
        "delegatecall" | "staticcall" => &["gas", "to", "in", "insize", "out", "outsize"],
        _ => &[],
    }
}

/// `(yul name, opcode, inputs, outputs, summary)`, in the table's own order.
///
/// Names and arities follow the Yul dialect for the EVM, so anything valid inside
/// `assembly { }` is valid at the prompt.
const TABLE: &[Builtin] = &[
    // arithmetic and comparison
    Builtin { name: "add", opcode: 0x01, inputs: 2, outputs: 1, summary: "x + y" },
    Builtin { name: "sub", opcode: 0x03, inputs: 2, outputs: 1, summary: "x - y" },
    Builtin { name: "mul", opcode: 0x02, inputs: 2, outputs: 1, summary: "x * y" },
    Builtin { name: "div", opcode: 0x04, inputs: 2, outputs: 1, summary: "x / y, unsigned (0 if y is 0)" },
    Builtin { name: "sdiv", opcode: 0x05, inputs: 2, outputs: 1, summary: "x / y, two's-complement signed" },
    Builtin { name: "mod", opcode: 0x06, inputs: 2, outputs: 1, summary: "x % y, unsigned" },
    Builtin { name: "smod", opcode: 0x07, inputs: 2, outputs: 1, summary: "x % y, signed" },
    Builtin { name: "exp", opcode: 0x0A, inputs: 2, outputs: 1, summary: "x to the power y" },
    Builtin { name: "addmod", opcode: 0x08, inputs: 3, outputs: 1, summary: "(x + y) % m, at arbitrary precision" },
    Builtin { name: "mulmod", opcode: 0x09, inputs: 3, outputs: 1, summary: "(x * y) % m, at arbitrary precision" },
    Builtin { name: "signextend", opcode: 0x0B, inputs: 2, outputs: 1, summary: "sign-extend x from byte i" },
    Builtin { name: "not", opcode: 0x19, inputs: 1, outputs: 1, summary: "bitwise negation" },
    Builtin { name: "lt", opcode: 0x10, inputs: 2, outputs: 1, summary: "1 if x < y, unsigned" },
    Builtin { name: "gt", opcode: 0x11, inputs: 2, outputs: 1, summary: "1 if x > y, unsigned" },
    Builtin { name: "slt", opcode: 0x12, inputs: 2, outputs: 1, summary: "1 if x < y, signed" },
    Builtin { name: "sgt", opcode: 0x13, inputs: 2, outputs: 1, summary: "1 if x > y, signed" },
    Builtin { name: "eq", opcode: 0x14, inputs: 2, outputs: 1, summary: "1 if x == y" },
    Builtin { name: "iszero", opcode: 0x15, inputs: 1, outputs: 1, summary: "1 if x is 0" },
    Builtin { name: "and", opcode: 0x16, inputs: 2, outputs: 1, summary: "bitwise and" },
    Builtin { name: "or", opcode: 0x17, inputs: 2, outputs: 1, summary: "bitwise or" },
    Builtin { name: "xor", opcode: 0x18, inputs: 2, outputs: 1, summary: "bitwise xor" },
    Builtin { name: "byte", opcode: 0x1A, inputs: 2, outputs: 1, summary: "the nth byte of x, counting from the left" },
    Builtin { name: "shl", opcode: 0x1B, inputs: 2, outputs: 1, summary: "x shifted left" },
    Builtin { name: "shr", opcode: 0x1C, inputs: 2, outputs: 1, summary: "x shifted right, filling with zeros" },
    Builtin { name: "sar", opcode: 0x1D, inputs: 2, outputs: 1, summary: "x shifted right, sign-preserving" },
    Builtin { name: "keccak256", opcode: 0x20, inputs: 2, outputs: 1, summary: "hash a memory range" },
    Builtin { name: "sha3", opcode: 0x20, inputs: 2, outputs: 1, summary: "hash a memory range (keccak256 under its opcode name)" },
    // stack, memory, storage
    Builtin { name: "pop", opcode: 0x50, inputs: 1, outputs: 0, summary: "discard a value" },
    Builtin { name: "mload", opcode: 0x51, inputs: 1, outputs: 1, summary: "read 32 bytes of memory" },
    Builtin { name: "mstore", opcode: 0x52, inputs: 2, outputs: 0, summary: "write 32 bytes of memory" },
    Builtin { name: "mstore8", opcode: 0x53, inputs: 2, outputs: 0, summary: "write one byte of memory" },
    Builtin { name: "mcopy", opcode: 0x5E, inputs: 3, outputs: 0, summary: "copy a memory range" },
    Builtin { name: "msize", opcode: 0x59, inputs: 0, outputs: 1, summary: "size of the touched memory" },
    Builtin { name: "sload", opcode: 0x54, inputs: 1, outputs: 1, summary: "read a storage slot" },
    Builtin { name: "sstore", opcode: 0x55, inputs: 2, outputs: 0, summary: "write a storage slot" },
    Builtin { name: "tload", opcode: 0x5C, inputs: 1, outputs: 1, summary: "read a transient storage slot" },
    Builtin { name: "tstore", opcode: 0x5D, inputs: 2, outputs: 0, summary: "write a transient storage slot" },
    // accounts and code
    Builtin { name: "address", opcode: 0x30, inputs: 0, outputs: 1, summary: "the address this frame's storage belongs to" },
    Builtin { name: "balance", opcode: 0x31, inputs: 1, outputs: 1, summary: "an account's balance" },
    Builtin { name: "selfbalance", opcode: 0x47, inputs: 0, outputs: 1, summary: "this contract's balance" },
    Builtin { name: "caller", opcode: 0x33, inputs: 0, outputs: 1, summary: "msg.sender" },
    Builtin { name: "callvalue", opcode: 0x34, inputs: 0, outputs: 1, summary: "msg.value" },
    Builtin { name: "calldataload", opcode: 0x35, inputs: 1, outputs: 1, summary: "read 32 bytes of calldata" },
    Builtin { name: "calldatasize", opcode: 0x36, inputs: 0, outputs: 1, summary: "size of the calldata" },
    Builtin { name: "calldatacopy", opcode: 0x37, inputs: 3, outputs: 0, summary: "copy calldata into memory" },
    Builtin { name: "codesize", opcode: 0x38, inputs: 0, outputs: 1, summary: "size of this frame's code" },
    Builtin { name: "codecopy", opcode: 0x39, inputs: 3, outputs: 0, summary: "copy this frame's code into memory" },
    Builtin { name: "extcodesize", opcode: 0x3B, inputs: 1, outputs: 1, summary: "size of another account's code" },
    Builtin { name: "extcodecopy", opcode: 0x3C, inputs: 4, outputs: 0, summary: "copy another account's code into memory" },
    Builtin { name: "extcodehash", opcode: 0x3F, inputs: 1, outputs: 1, summary: "hash of another account's code" },
    Builtin { name: "returndatasize", opcode: 0x3D, inputs: 0, outputs: 1, summary: "size of the last call's return data" },
    Builtin { name: "returndatacopy", opcode: 0x3E, inputs: 3, outputs: 0, summary: "copy return data into memory" },
    // environment
    Builtin { name: "origin", opcode: 0x32, inputs: 0, outputs: 1, summary: "tx.origin" },
    Builtin { name: "gasprice", opcode: 0x3A, inputs: 0, outputs: 1, summary: "tx.gasprice" },
    Builtin { name: "blockhash", opcode: 0x40, inputs: 1, outputs: 1, summary: "hash of a recent block" },
    Builtin { name: "blobhash", opcode: 0x49, inputs: 1, outputs: 1, summary: "a blob versioned hash" },
    Builtin { name: "coinbase", opcode: 0x41, inputs: 0, outputs: 1, summary: "block.coinbase" },
    Builtin { name: "timestamp", opcode: 0x42, inputs: 0, outputs: 1, summary: "block.timestamp" },
    Builtin { name: "number", opcode: 0x43, inputs: 0, outputs: 1, summary: "block.number" },
    Builtin { name: "prevrandao", opcode: 0x44, inputs: 0, outputs: 1, summary: "block.prevrandao" },
    Builtin { name: "difficulty", opcode: 0x44, inputs: 0, outputs: 1, summary: "block.prevrandao under its pre-merge name" },
    Builtin { name: "gaslimit", opcode: 0x45, inputs: 0, outputs: 1, summary: "block.gaslimit" },
    Builtin { name: "chainid", opcode: 0x46, inputs: 0, outputs: 1, summary: "the chain id" },
    Builtin { name: "basefee", opcode: 0x48, inputs: 0, outputs: 1, summary: "block.basefee" },
    Builtin { name: "blobbasefee", opcode: 0x4A, inputs: 0, outputs: 1, summary: "block.blobbasefee" },
    Builtin { name: "gas", opcode: 0x5A, inputs: 0, outputs: 1, summary: "gas remaining in this frame" },
    // logs
    Builtin { name: "log0", opcode: 0xA0, inputs: 2, outputs: 0, summary: "emit an anonymous event" },
    Builtin { name: "log1", opcode: 0xA1, inputs: 3, outputs: 0, summary: "emit an event with one topic" },
    Builtin { name: "log2", opcode: 0xA2, inputs: 4, outputs: 0, summary: "emit an event with two topics" },
    Builtin { name: "log3", opcode: 0xA3, inputs: 5, outputs: 0, summary: "emit an event with three topics" },
    Builtin { name: "log4", opcode: 0xA4, inputs: 6, outputs: 0, summary: "emit an event with four topics" },
    // calls and creation
    Builtin { name: "create", opcode: 0xF0, inputs: 3, outputs: 1, summary: "deploy a contract" },
    Builtin { name: "create2", opcode: 0xF5, inputs: 4, outputs: 1, summary: "deploy at a deterministic address" },
    Builtin { name: "call", opcode: 0xF1, inputs: 7, outputs: 1, summary: "call another contract" },
    Builtin { name: "callcode", opcode: 0xF2, inputs: 7, outputs: 1, summary: "call with our storage (legacy)" },
    Builtin { name: "delegatecall", opcode: 0xF4, inputs: 6, outputs: 1, summary: "call with our storage and sender" },
    Builtin { name: "staticcall", opcode: 0xFA, inputs: 6, outputs: 1, summary: "call, read-only" },
];

/// Every builtin, in table order.
pub fn builtin_table() -> &'static [Builtin] {
    TABLE
}

/// Look a lowered Yul name up.
pub fn builtin(name: &str) -> Option<&'static Builtin> {
    TABLE.iter().find(|builtin| builtin.name == name)
}

/// Every builtin, deduplicated by opcode alias, for `help assembly`.
pub fn listing() -> Vec<&'static Builtin> {
    TABLE.iter().filter(|builtin| builtin.name != "sha3" && builtin.name != "difficulty").collect()
}

// Refused, with reason. First group: Yul's own exclusion list, compiler-only control-flow
// opcodes a Yul author never writes. Second group would end the frame under the debugger's
// feet; each has a verb instead.
const BLOCKED_LITERAL: &[(&str, &str)] = &[
    ("jump", "Yul has no `jump`; use the debugger's `jump 0xPC` or `set $pc = 0xPC`"),
    ("jumpi", "Yul has no `jumpi`; set a conditional breakpoint instead"),
    ("jumpdest", "Yul has no `jumpdest`"),
    ("pc", "Yul has no `pc`; read `$pc`"),
    ("stop", "that would end the frame; use `finish` to run it to its end"),
    ("return", "that would end the frame; use `finish` to run it to its end"),
    ("revert", "that would end the frame; use `finish` to run it to its end"),
    ("selfdestruct", "refused: it would destroy the contract you are debugging"),
    ("invalid", "that would end the frame; use `finish` to run it to its end"),
];

const PUSH_REASON: &str = "Yul has no `push`; write the value as a literal";
const DUP_REASON: &str = "Yul has no `dup`; read `$stack[N]`";
const SWAP_REASON: &str = "Yul has no `swap`; write `set $stack[N] = V`";

/// Why `name` is refused, if it is. Python's `BLOCKED[name]`.
pub fn blocked_reason(name: &str) -> Option<&'static str> {
    if let Some((_, reason)) = BLOCKED_LITERAL.iter().find(|(blocked, _)| *blocked == name) {
        return Some(reason);
    }
    for (prefix, reason, low, high) in [("push", PUSH_REASON, 0u32, 32u32), ("dup", DUP_REASON, 1, 16), ("swap", SWAP_REASON, 1, 16)] {
        let Some(digits) = name.strip_prefix(prefix) else { continue };
        if digits.is_empty() || (digits.len() > 1 && digits.starts_with('0')) {
            continue;
        }
        if let Ok(index) = digits.parse::<u32>() {
            if (low..=high).contains(&index) {
                return Some(reason);
            }
        }
    }
    None
}

/// Every refused name, in Python's table order (`help` and the parity gate read it).
pub fn blocked_names() -> Vec<String> {
    let mut names: Vec<String> = BLOCKED_LITERAL.iter().map(|(name, _)| (*name).to_string()).collect();
    names.extend((0..=32).map(|index| format!("push{index}")));
    for index in 1..=16 {
        names.push(format!("dup{index}"));
        names.push(format!("swap{index}"));
    }
    names
}

/// True when `name` (already lowered) names a builtin or a refused name.
pub fn is_known(name: &str) -> bool {
    builtin(name).is_some() || blocked_reason(name).is_some()
}
