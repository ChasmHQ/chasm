//! Key-derivation and wallet cheats: BIP-44 `deriveKey`, EIP-2098 `signCompact`,
//! `rememberKey`, and `createWallet`.
//!
//! Ported from `src/chasm_debugger/cheatcodes/wallet.py`. Signing is deterministic
//! RFC-6979 over secp256k1 with low-s normalisation, which is what `eth_keys` does;
//! `deriveKey` is BIP-39 seed + BIP-32 `m/...` derivation, matching `eth_account`.
//! BIP-39 covers every wordlist eth-account ships; detection, expansion and the checksum
//! live in `bip39`, so `deriveKey` takes a phrase in any of the nine languages.

use hmac::{Hmac, Mac};
use num_bigint::BigUint;
use revm::primitives::{Address, U256, keccak256};
use sha2::Sha512;

use crate::abi::AbiValue;

use super::cheats::{arg_bytes, arg_text, arg_uint, uint_value};
use super::registry::{CheatError, CheatSpec, handler, push};


const DEFAULT_PATH: &str = "m/44'/60'/0'/0/";

/// The order of secp256k1, as the decimal eth_keys prints in a validation error.
const CURVE_ORDER_DECIMAL: &str = "115792089237316195423570985008687907852837564279074904382605163141518161494337";

fn curve_order() -> BigUint {
    CURVE_ORDER_DECIMAL.parse().expect("curve order is decimal")
}



/// `eth_keys.PrivateKey`'s range check, with eth_utils' messages.
fn key_bytes(value: &BigUint) -> Result<[u8; 32], CheatError> {
    let order = curve_order();
    if value < &BigUint::from(1u32) {
        return Err(CheatError::classed("ValidationError", format!("Value {value} is not greater than or equal to 1")));
    }
    let bound = &order - BigUint::from(1u32);
    if value > &bound {
        return Err(CheatError::classed("ValidationError", format!("Value {value} is not less than or equal to {bound}")));
    }
    let bytes = value.to_bytes_be();
    let mut out = [0u8; 32];
    out[32 - bytes.len()..].copy_from_slice(&bytes);
    Ok(out)
}

fn key_from_u256(value: U256) -> BigUint {
    BigUint::from_bytes_be(&value.to_be_bytes::<32>())
}

/// Address plus both public-key coordinates and the private key.
struct Wallet {
    address: Address,
    x: U256,
    y: U256,
    key: U256,
}

fn wallet_from_key(value: U256) -> Result<Wallet, CheatError> {
    let bytes = key_bytes(&key_from_u256(value))?;
    let signing = k256::ecdsa::SigningKey::from_slice(&bytes).map_err(|error| CheatError::new(error.to_string()))?;
    let point = signing.verifying_key().to_encoded_point(false);
    let raw = point.as_bytes();
    let address = Address::from_slice(&keccak256(&raw[1..])[12..]);
    let x = U256::from_be_slice(&raw[1..33]);
    let y = U256::from_be_slice(&raw[33..]);
    Ok(Wallet { address, x, y, key: value })
}

fn wallet_values(wallet: &Wallet) -> Vec<AbiValue> {
    vec![
        AbiValue::Address(super::util::address_array(wallet.address)),
        uint_value(wallet.x),
        uint_value(wallet.y),
        uint_value(wallet.key),
    ]
}

/// `vm.addr`: the address of a private key.
pub fn address_of_key(bytes: [u8; 32]) -> Result<Address, CheatError> {
    let value = BigUint::from_bytes_be(&bytes);
    key_bytes(&value)?;
    let signing = k256::ecdsa::SigningKey::from_slice(&bytes).map_err(|error| CheatError::new(error.to_string()))?;
    let point = signing.verifying_key().to_encoded_point(false);
    Ok(Address::from_slice(&keccak256(&point.as_bytes()[1..])[12..]))
}

/// `vm.sign`: `(v, r, s)` for a 32-byte hash, v in {0, 1}.
pub fn sign_hash(bytes: &[u8; 32], hash: &[u8]) -> Result<(u8, [u8; 32], [u8; 32]), CheatError> {
    let value = BigUint::from_bytes_be(bytes);
    key_bytes(&value)?;
    let signing = k256::ecdsa::SigningKey::from_slice(bytes).map_err(|error| CheatError::new(error.to_string()))?;
    let (signature, recovery) = signing.sign_prehash_recoverable(hash).map_err(|error| CheatError::new(error.to_string()))?;
    let raw = signature.to_bytes();
    let mut r = [0u8; 32];
    let mut s = [0u8; 32];
    r.copy_from_slice(&raw[..32]);
    s.copy_from_slice(&raw[32..]);
    Ok((recovery.to_byte(), r, s))
}

// ---- BIP-39 / BIP-32 ------------------------------------------------------

fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
    let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub fn pbkdf2_sha512(password: &[u8], salt: &[u8]) -> [u8; 64] {
    // dkLen is 64, exactly one block, and the iteration count is BIP-39's 2048.
    let mut first = salt.to_vec();
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut previous = hmac_sha512(password, &first);
    let mut output = previous;
    for _ in 1..2048 {
        previous = hmac_sha512(password, &previous);
        for (slot, byte) in output.iter_mut().zip(previous) {
            *slot ^= byte;
        }
    }
    output
}




#[derive(Clone, Copy, Debug)]
struct Node {
    index: u32,
    hardened: bool,
}

fn parse_path(path: &str) -> Result<Vec<Node>, CheatError> {
    if path.is_empty() {
        return Err(CheatError::classed("ValidationError", "Cannot parse path from empty string."));
    }
    let nodes: Vec<&str> = path.split('/').collect();
    if !matches!(nodes[0], "m" | "M") {
        return Err(CheatError::classed("ValidationError", format!("Path is not valid: \"{path}\". Must start with \"m\"")));
    }
    let mut decoded = Vec::new();
    for node in &nodes[1..] {
        match decode_node(node) {
            Ok(value) => decoded.push(value),
            Err(inner) => {
                return Err(CheatError::classed("ValidationError", format!("Path \"{path}\" is not valid. Issue with node \"{node}\": {inner}")));
            }
        }
    }
    Ok(decoded)
}

fn decode_node(node: &str) -> Result<Node, String> {
    if node.is_empty() {
        return Err("Cannot use empty string".to_string());
    }
    let (numeric, hardened) = match node.as_bytes().last() {
        Some(b'\'') | Some(b'H') => (&node[..node.len() - 1], true),
        _ => (node, false),
    };
    let index = super::util::int_base(numeric, 10).map_err(|_| format!("'{numeric}' is not a valid node index."))?;
    if index.sign() == num_bigint::Sign::Minus || index > num_bigint::BigInt::from(2u32.pow(31)) {
        let class = if hardened {
            "<class 'eth_account.hdaccount.deterministic.HardNode'>"
        } else {
            "<class 'eth_account.hdaccount.deterministic.SoftNode'>"
        };
        return Err(format!("{class} cannot be initialized with value {index}"));
    }
    Ok(Node { index: u32::try_from(index).expect("validated node range"), hardened })
}

fn child_key(parent: &[u8; 32], chain: &[u8; 32], node: Node) -> Result<([u8; 32], [u8; 32]), CheatError> {
    // BIP-32's "proceed with the next value for i" retry has probability < 2^-127.
    let mut node = node;
    loop {
        let mut data = Vec::with_capacity(37);
        if node.hardened {
            data.push(0u8);
            data.extend_from_slice(parent);
        } else {
            let signing = k256::ecdsa::SigningKey::from_slice(parent).map_err(|error| CheatError::new(error.to_string()))?;
            data.extend_from_slice(signing.verifying_key().to_encoded_point(true).as_bytes());
        }
        let index = if node.hardened {
            node.index.checked_add(0x8000_0000).ok_or_else(|| CheatError::classed("OverflowError", "int too big to convert"))?
        } else {
            node.index
        };
        data.extend_from_slice(&index.to_be_bytes());
        let digest = hmac_sha512(chain, &data);
        let left = BigUint::from_bytes_be(&digest[..32]);
        let parent_value = BigUint::from_bytes_be(parent);
        let order = curve_order();
        let child = (&left + &parent_value) % &order;
        if left >= order || child == BigUint::from(0u32) {
            node.index = node.index.wrapping_add(1);
            continue;
        }
        let mut key = [0u8; 32];
        let bytes = child.to_bytes_be();
        key[32 - bytes.len()..].copy_from_slice(&bytes);
        let mut child_chain = [0u8; 32];
        child_chain.copy_from_slice(&digest[32..]);
        return Ok((key, child_chain));
    }
}

fn derive(mnemonic: &str, path: &str, index: u64) -> Result<U256, CheatError> {
    let seed = super::bip39::seed_from_mnemonic(mnemonic)?;
    let nodes = parse_path(&format!("{path}{index}"))?;
    let master = hmac_sha512(b"Bitcoin seed", &seed);
    let mut key = [0u8; 32];
    key.copy_from_slice(&master[..32]);
    let mut chain = [0u8; 32];
    chain.copy_from_slice(&master[32..]);
    for node in nodes {
        (key, chain) = child_key(&key, &chain, node)?;
    }
    Ok(U256::from_be_slice(&key))
}

// ---- handlers -------------------------------------------------------------

pub fn register(specs: &mut Vec<CheatSpec>) {
    push(specs, "deriveKey(string,uint32)", &["uint256"], "BIP-44 derive a key from a mnemonic", "deriveKey", handler(|context| {
        let mnemonic = arg_text(context, 0)?;
        let index = arg_uint(context, 1)?.to::<u64>();
        Ok(Some(vec![uint_value(derive(&mnemonic, DEFAULT_PATH, index)?)]))
    }));
    push(specs, "deriveKey(string,string,uint32)", &["uint256"], "BIP-44 derive a key from a mnemonic", "deriveKey", handler(|context| {
        let mnemonic = arg_text(context, 0)?;
        let path = arg_text(context, 1)?;
        let index = arg_uint(context, 2)?.to::<u64>();
        Ok(Some(vec![uint_value(derive(&mnemonic, &path, index)?)]))
    }));
    push(specs, "signCompact(uint256,bytes32)", &["bytes32", "bytes32"], "EIP-2098 compact sign a hash, returning (r, vs)", "", handler(|context| {
        let key = arg_uint(context, 0)?.to_be_bytes::<32>();
        let hash = arg_bytes(context, 1)?;
        let (parity, r, s) = sign_hash(&key, &hash)?;
        let s_value = BigUint::from_bytes_be(&s);
        let vs: BigUint = s_value | (BigUint::from(parity & 1) << 255);
        let mut vs_bytes = [0u8; 32];
        let bytes = vs.to_bytes_be();
        vs_bytes[32 - bytes.len()..].copy_from_slice(&bytes);
        Ok(Some(vec![AbiValue::FixedBytes(r.to_vec()), AbiValue::FixedBytes(vs_bytes.to_vec())]))
    }));
    push(specs, "rememberKey(uint256)", &["address"], "return the address of a private key", "", handler(|context| {
        let key = arg_uint(context, 0)?;
        let address = address_of_key(key.to_be_bytes::<32>())?;
        Ok(Some(vec![AbiValue::Address(super::util::address_array(address))]))
    }));
    push(specs, "createWallet(uint256)", &["address", "uint256", "uint256", "uint256"], "build a Wallet from a key/name", "createWallet", handler(|context| {
        let key = arg_uint(context, 0)?;
        Ok(Some(wallet_values(&wallet_from_key(key)?)))
    }));
    push(specs, "createWallet(string)", &["address", "uint256", "uint256", "uint256"], "build a Wallet from a key/name", "createWallet", handler(|context| {
        let name = arg_text(context, 0)?;
        let key = U256::from_be_slice(keccak256(name.as_bytes()).as_slice());
        let wallet = wallet_from_key(key)?;
        context.cheats.labels.insert(wallet.address, name);
        Ok(Some(wallet_values(&wallet)))
    }));
    push(specs, "createWallet(uint256,string)", &["address", "uint256", "uint256", "uint256"], "build a Wallet from a key/name", "createWallet", handler(|context| {
        let key = arg_uint(context, 0)?;
        let name = arg_text(context, 1)?;
        let wallet = wallet_from_key(key)?;
        context.cheats.labels.insert(wallet.address, name);
        Ok(Some(wallet_values(&wallet)))
    }));
}
