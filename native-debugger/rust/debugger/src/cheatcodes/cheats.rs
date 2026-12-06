//! The implemented cheatcodes: environment, account state, identity, keys, labelling.
//!
//! Ported from `src/chasm_debugger/cheatcodes/cheats.py`. Everything else declared in
//! forge-std's `Vm.sol` reverts with a clear "unimplemented" message rather than
//! silently doing nothing.

use num_bigint::{BigInt, BigUint, Sign};
use revm::primitives::{Address, U256};

use crate::abi::AbiValue;

use super::registry::{CheatContext, CheatError, CheatSpec, Handler, Prank, handler, push};
use super::util::{address_array, bigint_from_word, checksum_address, hex_lower, word_from_bigint};
use super::wallet;

// ---- argument accessors ---------------------------------------------------

pub fn arg_address(context: &CheatContext<'_>, index: usize) -> Result<Address, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::Address(bytes)) => Ok(Address::from(*bytes)),
        other => Err(type_error(other, "address")),
    }
}

pub fn arg_uint(context: &CheatContext<'_>, index: usize) -> Result<U256, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::Uint(value)) => Ok(*value),
        other => Err(type_error(other, "uint")),
    }
}

pub fn arg_int(context: &CheatContext<'_>, index: usize) -> Result<BigInt, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::Int(word, bits)) => Ok(bigint_from_word(*word, *bits)),
        other => Err(type_error(other, "int")),
    }
}

pub fn arg_bool(context: &CheatContext<'_>, index: usize) -> Result<bool, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::Bool(value)) => Ok(*value),
        other => Err(type_error(other, "bool")),
    }
}

pub fn arg_text(context: &CheatContext<'_>, index: usize) -> Result<String, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::Text(text)) => Ok(text.clone()),
        other => Err(type_error(other, "string")),
    }
}

pub fn arg_bytes(context: &CheatContext<'_>, index: usize) -> Result<Vec<u8>, CheatError> {
    match context.args.get(index) {
        Some(AbiValue::FixedBytes(bytes)) | Some(AbiValue::Bytes(bytes)) => Ok(bytes.clone()),
        other => Err(type_error(other, "bytes")),
    }
}

fn type_error(value: Option<&AbiValue>, expected: &str) -> CheatError {
    CheatError::classed("TypeError", format!("expected {expected} argument, got {value:?}"))
}

pub fn uint_value(value: U256) -> AbiValue {
    AbiValue::Uint(value)
}

pub fn int_value(value: &BigInt) -> AbiValue {
    AbiValue::Int(word_from_bigint(value), 256)
}

pub fn bytes32_value(value: U256) -> AbiValue {
    AbiValue::FixedBytes(value.to_be_bytes::<32>().to_vec())
}

// ---- environment ----------------------------------------------------------

pub fn register(specs: &mut Vec<CheatSpec>) {
    push(specs, "warp(uint256)", &[], "set block.timestamp", "", handler(|context| {
        let value = arg_uint(context, 0)?;
        context.state.set_timestamp(value)?;
        Ok(None)
    }));
    push(specs, "roll(uint256)", &[], "set block.number", "", handler(|context| {
        let value = arg_uint(context, 0)?;
        context.state.set_block_number(value)?;
        Ok(None)
    }));
    push(specs, "fee(uint256)", &[], "set block.basefee", "", handler(|context| {
        let value = arg_uint(context, 0)?;
        context.state.set_base_fee(value)?;
        Ok(None)
    }));
    push(specs, "chainId(uint256)", &[], "set the chain id", "", handler(|context| {
        let value = arg_uint(context, 0)?;
        context.state.set_chain_id(value)?;
        Ok(None)
    }));
    push(specs, "coinbase(address)", &[], "set block.coinbase", "", handler(|context| {
        let value = arg_address(context, 0)?;
        context.state.set_coinbase(value)?;
        Ok(None)
    }));

    // ---- account state ----------------------------------------------------

    push(specs, "deal(address,uint256)", &[], "set an account's balance", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let value = arg_uint(context, 1)?;
        context.state.set_balance(address, value)?;
        Ok(None)
    }));
    push(specs, "etch(address,bytes)", &[], "replace an account's code", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let code = arg_bytes(context, 1)?;
        context.state.set_code(address, code)?;
        Ok(None)
    }));
    push(specs, "store(address,bytes32,bytes32)", &[], "write a raw storage slot of any account", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let slot = U256::from_be_slice(&arg_bytes(context, 1)?);
        let value = U256::from_be_slice(&arg_bytes(context, 2)?);
        context.state.set_storage(address, slot, value)?;
        Ok(None)
    }));
    push(specs, "load(address,bytes32)", &["bytes32"], "read a raw storage slot of any account", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let slot = U256::from_be_slice(&arg_bytes(context, 1)?);
        let value = context.state.get_storage(address, slot)?;
        Ok(Some(vec![bytes32_value(value)]))
    }));

    // ---- identity / prank -------------------------------------------------

    push(specs, "prank(address)", &[], "rewrite msg.sender for the next call only", "", handler(|context| {
        let new_sender = arg_address(context, 0)?;
        context.cheats.prank = Some(Prank { caller: context.caller, new_sender, persistent: false, new_origin: None, delegate: false });
        Ok(None)
    }));
    push(specs, "startPrank(address)", &[], "rewrite msg.sender until stopPrank", "", handler(|context| {
        let new_sender = arg_address(context, 0)?;
        context.cheats.prank = Some(Prank { caller: context.caller, new_sender, persistent: true, new_origin: None, delegate: false });
        Ok(None)
    }));
    push(specs, "stopPrank()", &[], "end an active startPrank", "", handler(|context| {
        context.cheats.prank = None;
        Ok(None)
    }));

    // ---- keys / signing ---------------------------------------------------

    push(specs, "addr(uint256)", &["address"], "the address of a private key", "", handler(|context| {
        let key = arg_uint(context, 0)?;
        let address = wallet::address_of_key(key.to_be_bytes::<32>())?;
        Ok(Some(vec![AbiValue::Address(address_array(address))]))
    }));
    push(specs, "sign(uint256,bytes32)", &["uint8", "bytes32", "bytes32"], "sign a hash with a private key, returning (v, r, s)", "", handler(|context| {
        let key = arg_uint(context, 0)?.to_be_bytes::<32>();
        let hash = arg_bytes(context, 1)?;
        let signature = wallet::sign_hash(&key, &hash)?;
        Ok(Some(vec![AbiValue::Uint(U256::from(signature.0 + 27)), AbiValue::FixedBytes(signature.1.to_vec()), AbiValue::FixedBytes(signature.2.to_vec())]))
    }));

    // ---- fuzzing / labelling ----------------------------------------------

    push(specs, "assume(bool)", &[], "reject a fuzz input that fails the condition", "", handler(|context| {
        if !arg_bool(context, 0)? {
            return Err(CheatError::new("vm.assume rejected the input"));
        }
        Ok(None)
    }));
    push(specs, "label(address,string)", &[], "give an address a readable name", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let label = arg_text(context, 1)?;
        context.cheats.labels.insert(address, label);
        Ok(None)
    }));

    // ---- prank: sender + origin, and the delegatecall/origin overloads ----

    for (persistent, base) in [(false, "prank"), (true, "startPrank")] {
        prank_spec(specs, &format!("{base}(address,bool)"), persistent, false, true);
        prank_spec(specs, &format!("{base}(address,address)"), persistent, true, false);
        prank_spec(specs, &format!("{base}(address,address,bool)"), persistent, true, true);
    }

    push(specs, "getLabel(address)", &["string"], "the label set for an address, if any", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let label = match context.cheats.labels.get(&address) {
            Some(label) => label.clone(),
            // forge's fallback prints the EIP-55 form.
            None => format!("unlabeled:{}", checksum_address(address)),
        };
        Ok(Some(vec![AbiValue::Text(label)]))
    }));

    // ---- nonce ------------------------------------------------------------

    push(specs, "getNonce(address)", &["uint64"], "an account's nonce", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let nonce = context.state.get_nonce(address)?;
        Ok(Some(vec![AbiValue::Uint(U256::from(nonce))]))
    }));
    push(specs, "setNonce(address,uint64)", &[], "set an account's nonce (must not lower it)", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let new = u64::try_from(arg_uint(context, 1)?).map_err(|_| CheatError::new("setNonce: value does not fit uint64"))?;
        if new < context.state.get_nonce(address)? {
            return Err(CheatError::new("setNonce: new nonce must be >= current nonce; use setNonceUnsafe"));
        }
        context.state.set_nonce(address, new)?;
        Ok(None)
    }));
    push(specs, "setNonceUnsafe(address,uint64)", &[], "set an account's nonce with no check", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let value = u64::try_from(arg_uint(context, 1)?).map_err(|_| CheatError::new("setNonceUnsafe: value does not fit uint64"))?;
        context.state.set_nonce(address, value)?;
        Ok(None)
    }));
    push(specs, "resetNonce(address)", &[], "reset an account's nonce to zero", "", handler(|context| {
        let address = arg_address(context, 0)?;
        context.state.set_nonce(address, 0)?;
        Ok(None)
    }));

    // ---- more block environment -------------------------------------------

    push(specs, "prevrandao(bytes32)", &[], "set block.prevrandao", "", handler(|context| {
        let value = arg_bytes(context, 0)?;
        context.state.set_prevrandao(value.try_into().map_err(|_| CheatError::new("prevrandao must be 32 bytes"))?)?;
        Ok(None)
    }));
    push(specs, "prevrandao(uint256)", &[], "set block.prevrandao", "", handler(|context| {
        let value = arg_uint(context, 0)?;
        context.state.set_prevrandao(value.to_be_bytes::<32>())?;
        Ok(None)
    }));
    push(specs, "difficulty(uint256)", &[], "set block.difficulty (pre-merge)", "", handler(|context| {
        let value = arg_uint(context, 0)?;
        context.state.set_difficulty(value)?;
        Ok(None)
    }));
    push(specs, "getBlockNumber()", &["uint256"], "current block.number", "", handler(|context| {
        let value = context.state.block_number()?;
        Ok(Some(vec![uint_value(value)]))
    }));
    push(specs, "getBlockTimestamp()", &["uint256"], "current block.timestamp", "", handler(|context| {
        let value = context.state.timestamp()?;
        Ok(Some(vec![uint_value(value)]))
    }));
    push(specs, "getChainId()", &["uint256"], "current chain id", "", handler(|context| {
        let value = context.state.chain_id()?;
        Ok(Some(vec![uint_value(value)]))
    }));

    // ---- access list ------------------------------------------------------

    push(specs, "warmSlot(address,bytes32)", &[], "mark a storage slot warm (EIP-2929)", "", handler(|context| {
        let address = arg_address(context, 0)?;
        let slot = U256::from_be_slice(&arg_bytes(context, 1)?);
        context.state.mark_storage_warm(address, slot)?;
        Ok(None)
    }));

    // ---- gas metering / control: no-ops that keep a test running ----------

    push(specs, "pauseGasMetering()", &[], "no-op (chasm does not take gas snapshots)", "", handler(|_| Ok(None)));
    push(specs, "resumeGasMetering()", &[], "no-op (chasm does not take gas snapshots)", "", handler(|_| Ok(None)));
    push(specs, "resetGasMetering()", &[], "no-op (chasm does not take gas snapshots)", "", handler(|_| Ok(None)));
    push(specs, "skip(bool)", &[], "mark a fuzz/test as skipped (accepted, no-op)", "", handler(|_| Ok(None)));
    push(specs, "skip(bool,string)", &[], "mark a fuzz/test as skipped (accepted, no-op)", "", handler(|_| Ok(None)));

    // ---- randomness (seeded, reproducible; change it with setSeed) --------

    push(specs, "setSeed(uint256)", &[], "reseed vm.random*", "", handler(|context| {
        let seed = arg_uint(context, 0)?;
        context.cheats.reseed(BigUint::from_bytes_be(&seed.to_be_bytes::<32>()));
        Ok(None)
    }));
    push(specs, "randomUint()", &["uint256"], "a random value", "random", handler(|context| {
        let value = context.cheats.rng().getrandbits(256);
        Ok(Some(vec![AbiValue::Uint(u256_from_biguint(&value))]))
    }));
    push(specs, "randomUint(uint256)", &["uint256"], "a random value", "random", handler(|context| {
        let bits = bits_arg(context, "randomUint", 0)?;
        let value = if bits == 0 { BigUint::from(0u32) } else { context.cheats.rng().getrandbits(bits) };
        Ok(Some(vec![AbiValue::Uint(u256_from_biguint(&value))]))
    }));
    push(specs, "randomUint(uint256,uint256)", &["uint256"], "a random value", "random", handler(|context| {
        let low = arg_uint(context, 0)?;
        let high = arg_uint(context, 1)?;
        if low > high {
            return Err(CheatError::new("vm.randomUint: min must be less than or equal to max"));
        }
        let low = BigUint::from_bytes_be(&low.to_be_bytes::<32>());
        let high = BigUint::from_bytes_be(&high.to_be_bytes::<32>());
        let value = context.cheats.rng().randint(&low, &high);
        Ok(Some(vec![AbiValue::Uint(u256_from_biguint(&value))]))
    }));
    push(specs, "randomInt()", &["int256"], "a random value", "random", handler(|context| {
        let bits = context.cheats.rng().getrandbits(256);
        let value = BigInt::from_biguint(Sign::Plus, bits) - (BigInt::from(1u32) << 255);
        Ok(Some(vec![int_value(&value)]))
    }));
    push(specs, "randomInt(uint256)", &["int256"], "a random value", "random", handler(|context| {
        let bits = bits_arg(context, "randomInt", 0)?;
        let raw = if bits == 0 { BigUint::from(0u32) } else { context.cheats.rng().getrandbits(bits) };
        let half = BigUint::from(1u32) << (bits.saturating_sub(1) as u32);
        let value = if bits > 0 && raw >= half {
            BigInt::from_biguint(Sign::Plus, raw) - (BigInt::from(1u32) << (bits as u32))
        } else {
            BigInt::from_biguint(Sign::Plus, raw)
        };
        Ok(Some(vec![int_value(&value)]))
    }));
    push(specs, "randomAddress()", &["address"], "a random value", "random", handler(|context| {
        let value = context.cheats.rng().getrandbits(160);
        let bytes = value.to_bytes_be();
        let mut raw = [0u8; 20];
        raw[20 - bytes.len()..].copy_from_slice(&bytes);
        Ok(Some(vec![AbiValue::Address(raw)]))
    }));
    push(specs, "randomBool()", &["bool"], "a random value", "random", handler(|context| {
        Ok(Some(vec![AbiValue::Bool(context.cheats.rng().getrandbits(1) != BigUint::from(0u32))]))
    }));
    push(specs, "randomBytes(uint256)", &["bytes"], "a random value", "random", handler(|context| {
        let count: usize = usize::try_from(arg_uint(context, 0)?).map_err(|_| CheatError::classed("OverflowError", "int too big to convert"))?;
        let mut bytes = Vec::with_capacity(count);
        for _ in 0..count {
            let value = context.cheats.rng().getrandbits(8);
            bytes.push(value.to_bytes_be().last().copied().unwrap_or(0));
        }
        Ok(Some(vec![AbiValue::Bytes(bytes)]))
    }));
    push(specs, "randomBytes4()", &["bytes4"], "a random value", "random", handler(|context| {
        let value = context.cheats.rng().getrandbits(32);
        Ok(Some(vec![AbiValue::FixedBytes(big_endian_bytes(&value, 4))]))
    }));
    push(specs, "randomBytes8()", &["bytes8"], "a random value", "random", handler(|context| {
        let value = context.cheats.rng().getrandbits(64);
        Ok(Some(vec![AbiValue::FixedBytes(big_endian_bytes(&value, 8))]))
    }));
}

fn prank_spec(specs: &mut Vec<CheatSpec>, signature: &str, persistent: bool, has_origin: bool, has_bool: bool) {
    let handler: Handler = handler(move |context| {
        let new_sender = arg_address(context, 0)?;
        let new_origin = if has_origin { Some(arg_address(context, 1)?) } else { None };
        let delegate = if has_bool { arg_bool(context, context.args.len() - 1)? } else { false };
        context.cheats.prank = Some(Prank { caller: context.caller, new_sender, persistent, new_origin, delegate });
        Ok(None)
    });
    push(specs, signature, &[], "rewrite msg.sender (and optionally tx.origin)", "prank", handler);
}

/// A `random*(bits)` width. Anything over 256 would encode out of range, so it is
/// refused here rather than escaping the cheat engine as an eth_abi error.
fn bits_arg(context: &CheatContext<'_>, name: &str, index: usize) -> Result<u64, CheatError> {
    let bits = arg_uint(context, index)?;
    if bits > U256::from(256u16) {
        return Err(CheatError::new(format!("vm.{name}: number of bits cannot exceed 256")));
    }
    Ok(bits.to::<u64>())
}

/// `int(value).to_bytes(width, "big")` for a value that fits.
pub fn big_endian_bytes(value: &BigUint, width: usize) -> Vec<u8> {
    let bytes = value.to_bytes_be();
    let mut out = vec![0u8; width];
    let start = width.saturating_sub(bytes.len());
    out[start..].copy_from_slice(&bytes[bytes.len().saturating_sub(width)..]);
    out
}

/// `int.from_bytes(...)`/`U256` from a big unsigned value.
pub fn u256_from_biguint(value: &BigUint) -> U256 {
    U256::from_be_slice(&value.to_bytes_be())
}

/// The `0x`-prefixed hex form used by `toString(bytes*)`.
pub fn hex_prefixed(bytes: &[u8]) -> String {
    format!("0x{}", hex_lower(bytes))
}
