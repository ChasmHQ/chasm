//! The tool table: names, descriptions and argument schemas, as the Python server
//! registers them (`src/chasm_debugger/mcp_server/tools.py`). Generated from that
//! table, so `tools/list` is the same bytes.

use super::{Kind, Param, Tool};

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "chasm_start_session",
        description: "Start debugging a target and stop at the first contract instruction.\n\n        `target` is either a web3.py driver script (.py — it deploys and calls\n        contracts against an in-process chain; extra `args` are forwarded to it,\n        `@path` args are read from that file) or a Foundry test (.t.sol — use\n        `match`/`match_contract` to select tests). Replaces any existing session.\n        Returns the uniform stop report. `optimize` on = gadget-accurate bytecode\n        but coarser source stepping.\n        ",
        params: &[
            Param { name: "target", kind: Kind::Str, default: None },
            Param { name: "args", kind: Kind::OptStrList, default: Some("null") },
            Param { name: "contracts", kind: Kind::OptStr, default: Some("null") },
            Param { name: "solc", kind: Kind::OptStr, default: Some("null") },
            Param { name: "optimize", kind: Kind::Bool, default: Some("false") },
            Param { name: "match", kind: Kind::OptStr, default: Some("null") },
            Param { name: "match_contract", kind: Kind::OptStr, default: Some("null") },
            Param { name: "timeout", kind: Kind::OptNumber, default: Some("null") },
            Param { name: "reference_runtime_hex", kind: Kind::OptStr, default: Some("null") },
            Param { name: "provenance", kind: Kind::Bool, default: Some("false") },
        ],
    },
    Tool {
        name: "chasm_start_replay",
        description: "Replay a mined transaction locally; RPC is read-only and named by env var.\n\n        `offline` loads a capture instead. `contracts` imports exact compiler build-info.\n        Replaces this server's session; simultaneous terminal attachment is unsupported.\n        ",
        params: &[
            Param { name: "tx_hash", kind: Kind::OptStr, default: Some("null") },
            Param { name: "rpc_env", kind: Kind::OptStr, default: Some("null") },
            Param { name: "contracts", kind: Kind::OptStr, default: Some("null") },
            Param { name: "offline", kind: Kind::OptStr, default: Some("null") },
            Param { name: "capture", kind: Kind::OptStr, default: Some("null") },
            Param { name: "timeout", kind: Kind::OptNumber, default: Some("null") },
        ],
    },
    Tool {
        name: "chasm_start_fork",
        description: "Run a driver transaction on a local mainnet fork; requires nonce and gas_price.\n\n        No funding or write RPC. Replaces this server's session, not a terminal session.\n        ",
        params: &[
            Param { name: "block_number", kind: Kind::Int, default: None },
            Param { name: "rpc_env", kind: Kind::Str, default: None },
            Param { name: "to", kind: Kind::Str, default: None },
            Param { name: "caller", kind: Kind::Str, default: None },
            Param { name: "data", kind: Kind::Str, default: Some("\"0x\"") },
            Param { name: "value", kind: Kind::Int, default: Some("0") },
            Param { name: "gas", kind: Kind::Int, default: Some("3000000") },
            Param { name: "gas_price", kind: Kind::OptInt, default: Some("null") },
            Param { name: "nonce", kind: Kind::OptInt, default: Some("null") },
            Param { name: "contracts", kind: Kind::OptStr, default: Some("null") },
            Param { name: "timeout", kind: Kind::OptNumber, default: Some("null") },
        ],
    },
    Tool {
        name: "chasm_fork_info",
        description: "Return the fork anchor, separate baseline report, and experiment divergence.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_stop_session",
        description: "Stop and dispose the active debug session (chain state is discarded).",
        params: &[
        ],
    },
    Tool {
        name: "chasm_restart_session",
        description: "Re-run the target from scratch: fresh chain, breakpoints kept.\n\n        Pass `args` to replace the script's arguments (e.g. new calldata for a\n        payload-driver script; `@path` args are read from file).\n        ",
        params: &[
            Param { name: "args", kind: Kind::OptStrList, default: Some("null") },
        ],
    },
    Tool {
        name: "chasm_continue",
        description: "Run until the next breakpoint, watchpoint, error/revert, or program end.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_step_opcodes",
        description: "Execute `count` opcodes (max 1000), stepping into calls.",
        params: &[
            Param { name: "count", kind: Kind::Int, default: Some("1") },
        ],
    },
    Tool {
        name: "chasm_step_lines",
        description: "Advance `count` Solidity source lines, stepping into internal calls.",
        params: &[
            Param { name: "count", kind: Kind::Int, default: Some("1") },
        ],
    },
    Tool {
        name: "chasm_next_lines",
        description: "Advance `count` Solidity lines, stepping over internal calls.",
        params: &[
            Param { name: "count", kind: Kind::Int, default: Some("1") },
        ],
    },
    Tool {
        name: "chasm_finish_frame",
        description: "Run to the end of the current frame (function call or internal call).",
        params: &[
        ],
    },
    Tool {
        name: "chasm_run_to",
        description: "Run to a location: `pc` (int), or `location` like 'Bank.sol:46' / '*0x108'.",
        params: &[
            Param { name: "location", kind: Kind::OptStr, default: Some("null") },
            Param { name: "pc", kind: Kind::OptInt, default: Some("null") },
        ],
    },
    Tool {
        name: "chasm_get_status",
        description: "Where am I? Full stop report: pc, opcode, gas, sp, location, stack top.",
        params: &[
            Param { name: "stack_top", kind: Kind::Int, default: Some("5") },
        ],
    },
    Tool {
        name: "chasm_diff_since_last_stop",
        description: "What did the last navigation change? Stack pushes/pops with values,\n        changed memory byte-ranges, gas spent, pc move. Your replacement for\n        watching panes scroll.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_read_memory",
        description: "Read a window of EVM memory as 32-byte words (0x + 64 hex chars each),\n        annotated with Solidity regions (scratch/free-memory-pointer/zero-slot);\n        words past the allocation carry `beyond: true`.",
        params: &[
            Param { name: "offset", kind: Kind::Int, default: Some("0") },
            Param { name: "words", kind: Kind::Int, default: Some("8") },
        ],
    },
    Tool {
        name: "chasm_read_stack",
        description: "Read the operand stack; index 0 is the top. Hex + decimal per slot.",
        params: &[
            Param { name: "offset", kind: Kind::Int, default: Some("0") },
            Param { name: "limit", kind: Kind::Int, default: Some("32") },
        ],
    },
    Tool {
        name: "chasm_read_storage",
        description: "Read storage. By default decodes the running contract's whole layout\n        (names, types, values — packed slots included); pass `slots` for raw\n        32-byte reads of specific slots.",
        params: &[
            Param { name: "slots", kind: Kind::OptIntList, default: Some("null") },
            Param { name: "decode", kind: Kind::Bool, default: Some("true") },
        ],
    },
    Tool {
        name: "chasm_read_calldata",
        description: "Read the transaction calldata (windowed; huge payloads stay bounded).\n        The first window includes the 4-byte selector and its signature.",
        params: &[
            Param { name: "offset", kind: Kind::Int, default: Some("0") },
            Param { name: "size", kind: Kind::Int, default: Some("256") },
        ],
    },
    Tool {
        name: "chasm_get_backtrace",
        description: "The call stack: Solidity frames interleaved with EVM frames.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_get_locals",
        description: "Local variables of the selected Solidity frame, decoded.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_get_arguments",
        description: "The current external frame's call arguments, ABI-decoded.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_disassemble",
        description: "Disassembly rows {pc, text, jumpdest, line} around a pc (default: current).",
        params: &[
            Param { name: "around_pc", kind: Kind::OptInt, default: Some("null") },
            Param { name: "before", kind: Kind::Int, default: Some("6") },
            Param { name: "after", kind: Kind::Int, default: Some("18") },
        ],
    },
    Tool {
        name: "chasm_read_source",
        description: "A window of Solidity source with line numbers; the current line is\n        flagged. `file` defaults to the file of the current stop.",
        params: &[
            Param { name: "file", kind: Kind::OptStr, default: Some("null") },
            Param { name: "around_line", kind: Kind::OptInt, default: Some("null") },
            Param { name: "context", kind: Kind::Int, default: Some("10") },
        ],
    },
    Tool {
        name: "chasm_get_gas_profile",
        description: "Gas spent so far, profiled by opcode and by source line.",
        params: &[
            Param { name: "limit", kind: Kind::Int, default: Some("20") },
        ],
    },
    Tool {
        name: "chasm_get_logs",
        description: "Event logs emitted so far this transaction, with decoded event names.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_list_contracts",
        description: "The compiled contracts in this session (name, runtime size).",
        params: &[
        ],
    },
    Tool {
        name: "chasm_list_functions",
        description: "External functions of a contract: signature + 4-byte selector.\n        Defaults to the running contract.",
        params: &[
            Param { name: "contract", kind: Kind::OptStr, default: Some("null") },
        ],
    },
    Tool {
        name: "chasm_find_bytes",
        description: "Find a hex byte pattern (e.g. '60515255' or '0x5b50505050').\n\n        scope=code searches the running contract's bytecode for gadget hunting:\n        each hit reports its pc, whether it starts on an instruction boundary,\n        and the nearest preceding JUMPDEST (the address an indirect jump can\n        reach). scope=memory/calldata search those buffers instead.",
        params: &[
            Param { name: "pattern", kind: Kind::Str, default: None },
            Param { name: "scope", kind: Kind::Str, default: Some("\"code\"") },
            Param { name: "limit", kind: Kind::Int, default: Some("50") },
        ],
    },
    Tool {
        name: "chasm_set_breakpoint",
        description: "Break at 'File.sol:LINE', '*0xPC', a function name ('deposit' or\n        'Bank.deposit'), or use chasm_set_opcode_breakpoint for opcodes.\n        `condition` is real Solidity evaluated at the location.",
        params: &[
            Param { name: "location", kind: Kind::Str, default: None },
            Param { name: "condition", kind: Kind::OptStr, default: Some("null") },
            Param { name: "temporary", kind: Kind::Bool, default: Some("false") },
        ],
    },
    Tool {
        name: "chasm_set_opcode_breakpoint",
        description: "Break on every occurrence of an opcode, e.g. SSTORE, DELEGATECALL, JUMP.",
        params: &[
            Param { name: "mnemonic", kind: Kind::Str, default: None },
            Param { name: "condition", kind: Kind::OptStr, default: Some("null") },
            Param { name: "temporary", kind: Kind::Bool, default: Some("false") },
        ],
    },
    Tool {
        name: "chasm_list_breakpoints",
        description: "All breakpoints and watchpoints with their hit counts.",
        params: &[
        ],
    },
    Tool {
        name: "chasm_delete_breakpoint",
        description: "Delete breakpoint or watchpoint number `id`.",
        params: &[
            Param { name: "id", kind: Kind::Int, default: None },
        ],
    },
    Tool {
        name: "chasm_set_watchpoint",
        description: "Break when a storage value is written ('write'), read ('read'), or\n        either ('access'). Expression: a state variable, mapping element like\n        'balances[0xabc...]', or '*0x40' for a memory word.",
        params: &[
            Param { name: "expression", kind: Kind::Str, default: None },
            Param { name: "mode", kind: Kind::Str, default: Some("\"write\"") },
        ],
    },
    Tool {
        name: "chasm_evaluate",
        description: "Evaluate real Solidity against the paused frame: state variables,\n        mappings, locals, internal functions, keccak256, abi.encode, units\n        ('1 ether'). Side effects are discarded unless keep=true (like gdb's\n        `call`). The most powerful inspection tool — prefer it over raw reads.",
        params: &[
            Param { name: "expression", kind: Kind::Str, default: None },
            Param { name: "keep", kind: Kind::Bool, default: Some("false") },
        ],
    },
    Tool {
        name: "chasm_set_gas",
        description: "Overwrite the gas meter. If stopped on an out-of-gas error, continuing\n        afterwards retries the failed instruction with this gas.",
        params: &[
            Param { name: "value", kind: Kind::Int, default: None },
        ],
    },
    Tool {
        name: "chasm_set_stack_slot",
        description: "Rewrite a stack operand (index 0 = top) before its opcode consumes it.",
        params: &[
            Param { name: "index", kind: Kind::Int, default: None },
            Param { name: "value", kind: Kind::Int, default: None },
        ],
    },
    Tool {
        name: "chasm_write_memory",
        description: "Write bytes (hex) into EVM memory at `offset`.",
        params: &[
            Param { name: "offset", kind: Kind::Int, default: None },
            Param { name: "hex_data", kind: Kind::Str, default: None },
        ],
    },
    Tool {
        name: "chasm_write_storage",
        description: "Write a raw 32-byte value to a storage slot of the running contract.",
        params: &[
            Param { name: "slot", kind: Kind::Int, default: None },
            Param { name: "value", kind: Kind::Int, default: None },
        ],
    },
    Tool {
        name: "chasm_set_pc",
        description: "Move the program counter; JUMPDEST targets only.",
        params: &[
            Param { name: "pc", kind: Kind::Int, default: None },
        ],
    },
    Tool {
        name: "chasm_command",
        description: "Raw gdb-verb passthrough for everything not first-class: `vm.deal(a, 1\n        ether)` cheatcodes, Yul like `mstore(0x80, 1)`, `jump 0x108`, `reseat`,\n        `watch`, `tbreak`, `x/32xb 0x40`... Returns plain-text lines.",
        params: &[
            Param { name: "line", kind: Kind::Str, default: None },
        ],
    },
    Tool {
        name: "chasm_set_provenance",
        description: "Turn per-opcode recording on/off (feeds why_stack and export_trace).",
        params: &[
            Param { name: "enabled", kind: Kind::Bool, default: None },
        ],
    },
    Tool {
        name: "chasm_why_stack",
        description: "Why does $stack[index] hold this value? Traces it backward through the\n        recording to constants, calldata windows, MSTORE/SSTORE chains, and the\n        frame-entry slots — the question behind \"which entry slot fed operand N\".",
        params: &[
            Param { name: "index", kind: Kind::Int, default: None },
        ],
    },
    Tool {
        name: "chasm_export_trace",
        description: "Export the recording as anvil/geth structLog JSON (the\n        debug_traceTransaction shape). `path` writes the whole trace to a file;\n        otherwise returns a windowed slice {items, total, truncated}.",
        params: &[
            Param { name: "path", kind: Kind::OptStr, default: Some("null") },
            Param { name: "offset", kind: Kind::Int, default: Some("0") },
            Param { name: "limit", kind: Kind::Int, default: Some("500") },
        ],
    },
    Tool {
        name: "chasm_check_parity",
        description: "Compare a compiled runtime against the deployed bytecode (explorer\n        hex). Ignores the metadata tail and immutable values; reports the first\n        divergence — past it, every pc and gadget offset describes a different\n        program.",
        params: &[
            Param { name: "reference_hex", kind: Kind::Str, default: None },
            Param { name: "contract", kind: Kind::OptStr, default: Some("null") },
        ],
    },
];
