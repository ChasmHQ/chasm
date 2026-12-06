//! The cheat registry and the dispatch that runs one.
//!
//! Ported from `src/chasm_debugger/cheatcodes/registry.py`. A cheatcode is a call to
//! the magic `vm` address; `apply_cheat` decodes its selector and ABI arguments, runs
//! the handler against the cheat state and the live chain, and ABI-encodes the result.
//! Handlers are registered by `cheats`, `assertions`, `convert`, `env` and `wallet`
//! when the table is first built.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::OnceLock;

use num_bigint::{BigInt, BigUint};
use revm::primitives::{Address, keccak256};

use crate::abi::{AbiType, AbiValue};

use super::abi as strict_abi;
use super::host::CheatHost;
use super::util::{bigint_from_word, fixed_decimal, hex_lower};

/// A private key seeded from a fixed constant, so `vm.random*` is reproducible across
/// runs until the caller changes it with `vm.setSeed`.
const DEFAULT_SEED: u64 = 0x5EED;

/// A cheatcode failed; the calling contract should revert with this reason.
///
/// `class` is set when the failure came from anything other than a deliberate
/// `CheatError`, mirroring Python's `f"{type(exc).__name__}: {exc}"` wrapping in
/// `_handle_host_call`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheatError {
    pub class: Option<&'static str>,
    pub message: String,
}

impl CheatError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { class: None, message: message.into() }
    }

    pub fn classed(class: &'static str, message: impl Into<String>) -> Self {
        Self { class: Some(class), message: message.into() }
    }
}

impl fmt::Display for CheatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.class {
            Some(class) => write!(formatter, "{class}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for CheatError {}

impl From<strict_abi::AbiError> for CheatError {
    fn from(error: strict_abi::AbiError) -> Self {
        CheatError::classed(error.class, error.message)
    }
}

/// An active prank: while set, the next call (or every call, if persistent) whose
/// sender is `caller` has its `msg.sender` rewritten to `new_sender`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prank {
    pub caller: Option<Address>,
    pub new_sender: Address,
    pub persistent: bool,
    pub new_origin: Option<Address>,
    pub delegate: bool,
}

/// CPython's `random.Random` (MT19937 with `init_by_array` seeding).
///
/// `vm.random*` is recorded in the parity corpus, so the generator has to be the exact
/// Python algorithm, including `getrandbits`' word truncation and `randint`'s
/// rejection sampling.
pub struct PythonRandom {
    state: [u32; 624],
    index: usize,
}

impl PythonRandom {
    pub fn seed(value: &BigUint) -> Self {
        let mut random = Self { state: [0; 624], index: 624 };
        random.init_genrand(19650218);
        let bytes = value.to_bytes_le();
        let bits = value.bits();
        let key_used = if bits == 0 { 1 } else { ((bits - 1) / 8 + 1) as usize };
        let mut key = Vec::with_capacity(key_used.div_ceil(4));
        let mut index = 0;
        while index < key_used {
            let mut word = [0u8; 4];
            for (offset, slot) in word.iter_mut().enumerate() {
                if let Some(byte) = bytes.get(index + offset) {
                    *slot = *byte;
                }
            }
            key.push(u32::from_le_bytes(word));
            index += 4;
        }
        random.init_by_array(&key);
        random
    }

    fn init_genrand(&mut self, seed: u32) {
        self.state[0] = seed;
        for index in 1..624 {
            let previous = self.state[index - 1];
            self.state[index] = 1812433253u32
                .wrapping_mul(previous ^ (previous >> 30))
                .wrapping_add(index as u32);
        }
        self.index = 624;
    }

    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19650218);
        let mut i = 1usize;
        let mut j = 0usize;
        let key_length = key.len().max(1);
        let mut k = 624.max(key_length);
        while k > 0 {
            let previous = self.state[i - 1];
            self.state[i] = (self.state[i] ^ (previous ^ (previous >> 30)).wrapping_mul(1664525))
                .wrapping_add(*key.get(j).unwrap_or(&0))
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                self.state[0] = self.state[623];
                i = 1;
            }
            if j >= key_length {
                j = 0;
            }
            k -= 1;
        }
        let mut k = 623;
        while k > 0 {
            let previous = self.state[i - 1];
            self.state[i] = (self.state[i] ^ (previous ^ (previous >> 30)).wrapping_mul(1566083941))
                .wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                self.state[0] = self.state[623];
                i = 1;
            }
            k -= 1;
        }
        self.state[0] = 0x8000_0000;
    }

    fn genrand_uint32(&mut self) -> u32 {
        const MATRIX_A: u32 = 0x9908_b0df;
        const UPPER_MASK: u32 = 0x8000_0000;
        const LOWER_MASK: u32 = 0x7fff_ffff;
        if self.index >= 624 {
            for kk in 0..624 - 397 {
                let y = (self.state[kk] & UPPER_MASK) | (self.state[kk + 1] & LOWER_MASK);
                self.state[kk] = self.state[kk + 397] ^ (y >> 1) ^ if y & 1 == 0 { 0 } else { MATRIX_A };
            }
            for kk in 624 - 397..623 {
                let y = (self.state[kk] & UPPER_MASK) | (self.state[kk + 1] & LOWER_MASK);
                self.state[kk] = self.state[kk + 397 - 624] ^ (y >> 1) ^ if y & 1 == 0 { 0 } else { MATRIX_A };
            }
            let y = (self.state[623] & UPPER_MASK) | (self.state[0] & LOWER_MASK);
            self.state[623] = self.state[396] ^ (y >> 1) ^ if y & 1 == 0 { 0 } else { MATRIX_A };
            self.index = 0;
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// Python's `getrandbits(k)` for `k > 0`.
    pub fn getrandbits(&mut self, bits: u64) -> BigUint {
        if bits <= 32 {
            return BigUint::from(self.genrand_uint32() >> (32 - bits as u32));
        }
        let words = ((bits - 1) / 32 + 1) as usize;
        let mut value = BigUint::from(0u32);
        for index in 0..words {
            let remaining = bits - 32 * index as u64;
            let mut word = self.genrand_uint32();
            if remaining < 32 {
                word >>= 32 - remaining as u32;
            }
            value += BigUint::from(word) << (32 * index as u64);
        }
        value
    }

    /// Python's `randbelow(n)` (`_randbelow_with_getrandbits`).
    pub fn randbelow(&mut self, n: &BigUint) -> BigUint {
        let bits = n.bits();
        loop {
            let value = self.getrandbits(bits);
            if &value < n {
                return value;
            }
        }
    }

    /// Python's `randint(low, high)`, for `low <= high`.
    pub fn randint(&mut self, low: &BigUint, high: &BigUint) -> BigUint {
        let width = high - low + BigUint::from(1u32);
        low + self.randbelow(&width)
    }
}

/// Mutable cheat bookkeeping owned by a session.
pub struct CheatState {
    pub prank: Option<Prank>,
    pub labels: BTreeMap<Address, String>,
    pub console_lines: Vec<String>,
    pub seed: BigUint,
    rng: Option<PythonRandom>,
}

impl Default for CheatState {
    fn default() -> Self {
        Self {
            prank: None,
            labels: BTreeMap::new(),
            console_lines: Vec::new(),
            seed: BigUint::from(DEFAULT_SEED),
            rng: None,
        }
    }
}

impl CheatState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The lazily-built PRNG behind `vm.random*`, reseeded by `vm.setSeed`.
    pub fn rng(&mut self) -> &mut PythonRandom {
        if self.rng.is_none() {
            self.rng = Some(PythonRandom::seed(&self.seed));
        }
        self.rng.as_mut().expect("just seeded")
    }

    pub fn reseed(&mut self, seed: BigUint) {
        self.seed = seed;
        self.rng = None;
    }

    pub fn reset(&mut self) {
        self.prank = None;
        self.labels.clear();
        self.console_lines.clear();
        self.reseed(BigUint::from(DEFAULT_SEED));
    }
}

/// Everything a handler needs: the session's cheat state, the live VM state, decoded
/// args, and the address that invoked the cheat (for prank targeting).
pub struct CheatContext<'a> {
    pub cheats: &'a mut CheatState,
    pub state: &'a mut dyn CheatHost,
    pub args: Vec<AbiValue>,
    pub caller: Option<Address>,
}

pub type Handler = Box<dyn for<'a> Fn(&mut CheatContext<'a>) -> Result<Option<Vec<AbiValue>>, CheatError> + Send + Sync>;

pub struct CheatSpec {
    pub name: String,
    pub signature: String,
    pub arg_types: Vec<AbiType>,
    pub ret_types: Vec<AbiType>,
    pub handler: Handler,
    pub doc: String,
    pub family: &'static str,
}

struct Registry {
    specs: Vec<CheatSpec>,
    selectors: HashMap<[u8; 4], usize>,
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(build_registry)
}

fn build_registry() -> Registry {
    let mut specs = Vec::new();
    super::cheats::register(&mut specs);
    super::assertions::register(&mut specs);
    super::convert::register(&mut specs);
    super::env::register(&mut specs);
    super::wallet::register(&mut specs);
    let mut selectors = HashMap::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        selectors.insert(selector(&spec.signature), index);
    }
    Registry { specs, selectors }
}

/// `function_signature_to_4byte_selector`.
pub fn selector(signature: &str) -> [u8; 4] {
    let hash = keccak256(signature.as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

/// `signature`'s declared argument types, parsed once.
pub fn arg_types(signature: &str) -> Vec<&str> {
    let inner = &signature[signature.find('(').map_or(0, |index| index + 1)..signature.rfind(')').unwrap_or(signature.len())];
    inner.split(',').map(str::trim).filter(|kind| !kind.is_empty()).collect()
}

/// Register one handler under `signature`'s 4-byte selector.
pub fn push(
    specs: &mut Vec<CheatSpec>,
    signature: &str,
    ret_types: &[&str],
    doc: impl Into<String>,
    family: &'static str,
    handler: Handler,
) {
    let args = arg_types(signature).into_iter().map(|kind| AbiType::parse(kind).expect("registered arg type parses")).collect();
    let rets = ret_types.iter().map(|kind| AbiType::parse(kind).expect("registered return type parses")).collect();
    specs.push(CheatSpec {
        name: signature.split('(').next().unwrap_or_default().to_string(),
        signature: signature.to_string(),
        arg_types: args,
        ret_types: rets,
        handler,
        doc: doc.into(),
        family,
    });
}

/// Build a handler that wraps a plain function.
pub fn handler<F>(function: F) -> Handler
where
    F: for<'a> Fn(&mut CheatContext<'a>) -> Result<Option<Vec<AbiValue>>, CheatError> + Send + Sync + 'static,
{
    Box::new(function)
}

/// Decode `calldata` (selector + ABI args), run the handler, return ABI-encoded output.
pub fn apply_cheat(cheats: &mut CheatState, state: &mut dyn CheatHost, calldata: &[u8], caller: Option<Address>) -> Result<Vec<u8>, CheatError> {
    if calldata.len() < 4 {
        return Err(CheatError::new("cheatcode call with no selector"));
    }
    let selector = [calldata[0], calldata[1], calldata[2], calldata[3]];
    let registry = registry();
    let Some(index) = registry.selectors.get(&selector) else {
        return Err(CheatError::new(format!("unimplemented cheatcode 0x{}", hex_lower(&selector))));
    };
    let spec = &registry.specs[*index];
    let args = if spec.arg_types.is_empty() {
        Vec::new()
    } else {
        strict_abi::decode(&spec.arg_types, &calldata[4..])?
    };
    let mut context = CheatContext { cheats, state, args, caller };
    let result = (spec.handler)(&mut context)?;
    if spec.ret_types.is_empty() {
        return Ok(Vec::new());
    }
    crate::abi::encode(&spec.ret_types, result.as_deref().unwrap_or(&[]))
        .map_err(|message| CheatError::classed("ValueOutOfBounds", message))
}

/// Every registered cheat spec, alphabetically by signature.
pub fn all_specs() -> Vec<&'static CheatSpec> {
    let mut specs: Vec<&CheatSpec> = registry().specs.iter().collect();
    specs.sort_by_key(|spec| spec.signature.to_lowercase());
    specs
}

pub fn registry_size() -> usize {
    registry().specs.len()
}

/// One row of `help cheatcodes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListingRow {
    pub name: String,
    pub signature: String,
    pub doc: String,
}

/// Cheatcodes for `help cheatcodes`, with each overload family on one row.
pub fn listing() -> Vec<ListingRow> {
    let mut rows: Vec<ListingRow> = registry()
        .specs
        .iter()
        .filter(|spec| spec.family.is_empty())
        .map(|spec| ListingRow { name: spec.name.clone(), signature: spec.signature.clone(), doc: spec.doc.clone() })
        .collect();
    let mut families: Vec<&str> = registry().specs.iter().filter(|spec| !spec.family.is_empty()).map(|spec| spec.family).collect();
    families.sort_unstable();
    families.dedup();
    for family in families {
        let members = registry().specs.iter().filter(|spec| spec.family == family).count();
        rows.push(ListingRow {
            name: family.to_string(),
            signature: format!("{family}*(...)"),
            // Python uses this text for every family, not just assertions.
            doc: format!("forge-std assertions, {members} overloads (listed below)"),
        });
    }
    rows.sort_by_key(|row| row.name.to_lowercase());
    rows
}

/// Every overload registered under a bare name, e.g. `assertEq`.
pub fn specs_by_name(name: &str) -> Vec<&'static CheatSpec> {
    all_specs().into_iter().filter(|spec| spec.name == name).collect()
}

/// One overload for a bare name; `argc` picks between overloads.
pub fn spec_by_name(name: &str, argc: Option<usize>) -> Option<&'static CheatSpec> {
    specs_by_name(name).into_iter().find(|spec| argc.is_none_or(|argc| spec.arg_types.len() == argc))
}

/// The cheatcode name for a call payload, or `None` if the selector is unknown.
pub fn cheat_name(calldata: &[u8]) -> Option<&'static str> {
    if calldata.len() < 4 {
        return None;
    }
    let selector = [calldata[0], calldata[1], calldata[2], calldata[3]];
    registry().selectors.get(&selector).map(|index| registry().specs[*index].name.as_str())
}

/// Python's `_fmt`: one asserted value the way forge prints it in a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FmtValue {
    Int(BigInt),
    Bool(bool),
    Bytes(Vec<u8>),
    Text(String),
    List(Vec<FmtValue>),
}

impl FmtValue {
    /// Convert a decoded ABI value into the shape `_fmt` receives in Python.
    pub fn from_abi(value: &AbiValue) -> Self {
        match value {
            AbiValue::Uint(word) => FmtValue::Int(BigInt::from(BigUint::from_bytes_be(&word.to_be_bytes::<32>()))),
            AbiValue::Int(word, bits) => FmtValue::Int(bigint_from_word(*word, *bits)),
            AbiValue::Bool(flag) => FmtValue::Bool(*flag),
            AbiValue::Address(bytes) => FmtValue::Bytes(bytes.to_vec()),
            AbiValue::FixedBytes(bytes) | AbiValue::Bytes(bytes) => FmtValue::Bytes(bytes.clone()),
            AbiValue::Text(text) => FmtValue::Text(text.clone()),
            AbiValue::Array(items) | AbiValue::Tuple(items) => FmtValue::List(items.iter().map(FmtValue::from_abi).collect()),
        }
    }
}

/// Python's `_fmt`.
pub fn fmt_value(value: &FmtValue, decimals: Option<u64>) -> String {
    match value {
        FmtValue::List(items) => format!("[{}]", items.iter().map(|item| fmt_value(item, decimals)).collect::<Vec<_>>().join(", ")),
        FmtValue::Bool(flag) => if *flag { "true" } else { "false" }.to_string(),
        FmtValue::Bytes(bytes) => format!("0x{}", hex_lower(bytes)),
        FmtValue::Int(number) => match decimals {
            Some(decimals) if decimals > 0 => {
                let sign = if number.sign() == num_bigint::Sign::Minus { "-" } else { "" };
                let magnitude = number.magnitude();
                format!("{sign}{}", fixed_decimal(magnitude, decimals))
            }
            _ => number.to_string(),
        },
        FmtValue::Text(text) => text.clone(),
    }
}

/// `10**18`, the denominator of a relative delta in 18-decimal fixed point.
pub fn relative_scale() -> BigUint {
    BigUint::from(1_000_000_000_000_000_000u64)
}
