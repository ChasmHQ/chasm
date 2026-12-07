//! The seam between the cheat handlers and the chain.
//!
//! Python wires cheats to REVM through `_RevmState` + `_RevmExecutionContext`, and to
//! `os.environ` directly. Rust handlers talk to a small `CheatHost` trait instead, so
//! the same registry can run over a live `DebugEngine` (`EngineCheats`) and over the
//! in-memory fake the parity corpus is recorded against (`MemoryHost`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use chasm_revm_core::{CommandValue, DebugEngine, PrankConfig, StateCommand};
use revm::primitives::{Address, B256, Bytes, U256};

use crate::session::evm::{CheatHandler, HostReply, error_payload};

use super::registry::{CheatError, CheatState, apply_cheat, cheat_name};

/// Chain state and process environment, as the cheat handlers see them.
pub trait CheatHost {
    fn get_balance(&mut self, address: Address) -> Result<U256, CheatError>;
    fn set_balance(&mut self, address: Address, value: U256) -> Result<(), CheatError>;
    fn get_code(&mut self, address: Address) -> Result<Vec<u8>, CheatError>;
    fn set_code(&mut self, address: Address, code: Vec<u8>) -> Result<(), CheatError>;
    fn get_storage(&mut self, address: Address, slot: U256) -> Result<U256, CheatError>;
    fn set_storage(&mut self, address: Address, slot: U256, value: U256) -> Result<(), CheatError>;
    fn get_nonce(&mut self, address: Address) -> Result<u64, CheatError>;
    fn set_nonce(&mut self, address: Address, value: u64) -> Result<(), CheatError>;
    fn mark_storage_warm(&mut self, address: Address, slot: U256) -> Result<(), CheatError>;

    fn block_number(&mut self) -> Result<U256, CheatError>;
    fn set_block_number(&mut self, value: U256) -> Result<(), CheatError>;
    fn timestamp(&mut self) -> Result<U256, CheatError>;
    fn set_timestamp(&mut self, value: U256) -> Result<(), CheatError>;
    fn base_fee(&mut self) -> Result<U256, CheatError>;
    fn set_base_fee(&mut self, value: U256) -> Result<(), CheatError>;
    fn chain_id(&mut self) -> Result<U256, CheatError>;
    fn set_chain_id(&mut self, value: U256) -> Result<(), CheatError>;
    fn coinbase(&mut self) -> Result<Address, CheatError>;
    fn set_coinbase(&mut self, value: Address) -> Result<(), CheatError>;
    fn prevrandao(&mut self) -> Result<[u8; 32], CheatError>;
    fn set_prevrandao(&mut self, value: [u8; 32]) -> Result<(), CheatError>;
    fn difficulty(&mut self) -> Result<U256, CheatError>;
    fn set_difficulty(&mut self, value: U256) -> Result<(), CheatError>;

    fn env_get(&self, name: &str) -> Option<String>;
    fn env_set(&mut self, name: &str, value: &str);
    fn env_exists(&self, name: &str) -> bool;
}

/// An in-memory chain + environment used by the parity test and any offline caller.
///
/// Defaults match the fake state the Python generator records against: block 1,
/// timestamp 1000, base fee 7, chain id 31337, no coinbase/prevrandao/difficulty, no
/// accounts and no environment variables.
#[derive(Clone, Debug)]
pub struct MemoryHost {
    pub balances: BTreeMap<Address, U256>,
    pub code: BTreeMap<Address, Vec<u8>>,
    pub storage: BTreeMap<(Address, U256), U256>,
    pub nonces: BTreeMap<Address, u64>,
    pub warm: BTreeSet<(Address, U256)>,
    pub block_number: U256,
    pub timestamp: U256,
    pub base_fee: U256,
    pub chain_id: U256,
    pub coinbase: Address,
    pub prevrandao: [u8; 32],
    pub difficulty: U256,
    pub env: BTreeMap<String, String>,
}

impl Default for MemoryHost {
    fn default() -> Self {
        Self {
            balances: BTreeMap::new(),
            code: BTreeMap::new(),
            storage: BTreeMap::new(),
            nonces: BTreeMap::new(),
            warm: BTreeSet::new(),
            block_number: U256::from(1u8),
            timestamp: U256::from(1000u16),
            base_fee: U256::from(7u8),
            chain_id: U256::from(31337u32),
            coinbase: Address::ZERO,
            prevrandao: [0u8; 32],
            difficulty: U256::ZERO,
            env: BTreeMap::new(),
        }
    }
}

impl MemoryHost {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CheatHost for MemoryHost {
    fn get_balance(&mut self, address: Address) -> Result<U256, CheatError> {
        Ok(self.balances.get(&address).copied().unwrap_or(U256::ZERO))
    }

    fn set_balance(&mut self, address: Address, value: U256) -> Result<(), CheatError> {
        self.balances.insert(address, value);
        Ok(())
    }

    fn get_code(&mut self, address: Address) -> Result<Vec<u8>, CheatError> {
        Ok(self.code.get(&address).cloned().unwrap_or_default())
    }

    fn set_code(&mut self, address: Address, code: Vec<u8>) -> Result<(), CheatError> {
        self.code.insert(address, code);
        Ok(())
    }

    fn get_storage(&mut self, address: Address, slot: U256) -> Result<U256, CheatError> {
        Ok(self.storage.get(&(address, slot)).copied().unwrap_or(U256::ZERO))
    }

    fn set_storage(&mut self, address: Address, slot: U256, value: U256) -> Result<(), CheatError> {
        self.storage.insert((address, slot), value);
        Ok(())
    }

    fn get_nonce(&mut self, address: Address) -> Result<u64, CheatError> {
        Ok(self.nonces.get(&address).copied().unwrap_or(0))
    }

    fn set_nonce(&mut self, address: Address, value: u64) -> Result<(), CheatError> {
        self.nonces.insert(address, value);
        Ok(())
    }

    fn mark_storage_warm(&mut self, address: Address, slot: U256) -> Result<(), CheatError> {
        self.warm.insert((address, slot));
        Ok(())
    }

    fn block_number(&mut self) -> Result<U256, CheatError> {
        Ok(self.block_number)
    }

    fn set_block_number(&mut self, value: U256) -> Result<(), CheatError> {
        self.block_number = value;
        Ok(())
    }

    fn timestamp(&mut self) -> Result<U256, CheatError> {
        Ok(self.timestamp)
    }

    fn set_timestamp(&mut self, value: U256) -> Result<(), CheatError> {
        self.timestamp = value;
        Ok(())
    }

    fn base_fee(&mut self) -> Result<U256, CheatError> {
        Ok(self.base_fee)
    }

    fn set_base_fee(&mut self, value: U256) -> Result<(), CheatError> {
        self.base_fee = value;
        Ok(())
    }

    fn chain_id(&mut self) -> Result<U256, CheatError> {
        Ok(self.chain_id)
    }

    fn set_chain_id(&mut self, value: U256) -> Result<(), CheatError> {
        self.chain_id = value;
        Ok(())
    }

    fn coinbase(&mut self) -> Result<Address, CheatError> {
        Ok(self.coinbase)
    }

    fn set_coinbase(&mut self, value: Address) -> Result<(), CheatError> {
        self.coinbase = value;
        Ok(())
    }

    fn prevrandao(&mut self) -> Result<[u8; 32], CheatError> {
        Ok(self.prevrandao)
    }

    fn set_prevrandao(&mut self, value: [u8; 32]) -> Result<(), CheatError> {
        self.prevrandao = value;
        Ok(())
    }

    fn difficulty(&mut self) -> Result<U256, CheatError> {
        Ok(self.difficulty)
    }

    fn set_difficulty(&mut self, value: U256) -> Result<(), CheatError> {
        self.difficulty = value;
        Ok(())
    }

    fn env_get(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }

    fn env_set(&mut self, name: &str, value: &str) {
        self.env.insert(name.to_string(), value.to_string());
    }

    fn env_exists(&self, name: &str) -> bool {
        self.env.contains_key(name)
    }
}

/// Session-local writes, with dynamic fallback to the caller's process environment.
/// External environment changes remain visible for keys not written by this session.
#[derive(Clone, Default)]
pub struct SessionEnvironment {
    values: Arc<Mutex<BTreeMap<String, String>>>,
}

impl SessionEnvironment {
    fn key(name: &str) -> String {
        if cfg!(windows) { name.to_ascii_uppercase() } else { name.to_string() }
    }

    fn get(&self, name: &str) -> Option<String> {
        self.values.lock().unwrap_or_else(|error| error.into_inner()).get(&Self::key(name)).cloned().or_else(|| std::env::var(name).ok())
    }

    fn set(&self, name: &str, value: &str) {
        self.values.lock().unwrap_or_else(|error| error.into_inner()).insert(Self::key(name), value.to_string());
    }
}

/// A `CheatHost` over a paused `DebugEngine`, matching Python's `_RevmState`.
pub struct EngineHost<'a> {
    pub engine: &'a DebugEngine,
    pub environment: &'a SessionEnvironment,
}

impl EngineHost<'_> {
    fn state(&self, command: StateCommand) -> Result<CommandValue, CheatError> {
        self.engine.state(command).map_err(|error| CheatError::new(error.to_string()))
    }

    fn word(&self, command: StateCommand) -> Result<U256, CheatError> {
        match self.state(command)? {
            CommandValue::Word(value) => Ok(value),
            other => Err(CheatError::new(format!("unexpected state reply: {other:?}"))),
        }
    }

    fn number(&self, command: StateCommand) -> Result<u64, CheatError> {
        match self.state(command)? {
            CommandValue::Number(value) => Ok(value),
            other => Err(CheatError::new(format!("unexpected state reply: {other:?}"))),
        }
    }

    fn bytes(&self, command: StateCommand) -> Result<Vec<u8>, CheatError> {
        match self.state(command)? {
            CommandValue::Bytes(value) => Ok(value.to_vec()),
            other => Err(CheatError::new(format!("unexpected state reply: {other:?}"))),
        }
    }

    fn write(&self, command: StateCommand) -> Result<(), CheatError> {
        self.state(command).map(|_| ())
    }
}

impl CheatHost for EngineHost<'_> {
    fn get_balance(&mut self, address: Address) -> Result<U256, CheatError> {
        self.word(StateCommand::ReadBalance(address))
    }

    fn set_balance(&mut self, address: Address, value: U256) -> Result<(), CheatError> {
        self.write(StateCommand::WriteBalance { address, value })
    }

    fn get_code(&mut self, address: Address) -> Result<Vec<u8>, CheatError> {
        self.bytes(StateCommand::ReadCode(address))
    }

    fn set_code(&mut self, address: Address, code: Vec<u8>) -> Result<(), CheatError> {
        self.write(StateCommand::WriteCode { address, code: Bytes::from(code) })
    }

    fn get_storage(&mut self, address: Address, slot: U256) -> Result<U256, CheatError> {
        self.word(StateCommand::ReadStorage { address, key: slot })
    }

    fn set_storage(&mut self, address: Address, slot: U256, value: U256) -> Result<(), CheatError> {
        self.write(StateCommand::WriteStorage { address, key: slot, value })
    }

    fn get_nonce(&mut self, address: Address) -> Result<u64, CheatError> {
        self.number(StateCommand::ReadNonce(address))
    }

    fn set_nonce(&mut self, address: Address, value: u64) -> Result<(), CheatError> {
        self.write(StateCommand::WriteNonce { address, value })
    }

    fn mark_storage_warm(&mut self, address: Address, slot: U256) -> Result<(), CheatError> {
        self.write(StateCommand::WarmStorage { address, key: slot })
    }

    fn block_number(&mut self) -> Result<U256, CheatError> {
        self.word(StateCommand::ReadBlockNumber)
    }

    fn set_block_number(&mut self, value: U256) -> Result<(), CheatError> {
        self.write(StateCommand::WriteBlockNumber(value))
    }

    fn timestamp(&mut self) -> Result<U256, CheatError> {
        self.word(StateCommand::ReadTimestamp)
    }

    fn set_timestamp(&mut self, value: U256) -> Result<(), CheatError> {
        self.write(StateCommand::WriteTimestamp(value))
    }

    fn base_fee(&mut self) -> Result<U256, CheatError> {
        Ok(U256::from(self.number(StateCommand::ReadBaseFee)?))
    }

    fn set_base_fee(&mut self, value: U256) -> Result<(), CheatError> {
        let value = u64::try_from(value).map_err(|_| CheatError::classed("OverflowError", "int too big to convert"))?;
        self.write(StateCommand::WriteBaseFee(value))
    }

    fn chain_id(&mut self) -> Result<U256, CheatError> {
        Ok(U256::from(self.number(StateCommand::ReadChainId)?))
    }

    fn set_chain_id(&mut self, value: U256) -> Result<(), CheatError> {
        let value = u64::try_from(value).map_err(|_| CheatError::classed("OverflowError", "int too big to convert"))?;
        self.write(StateCommand::WriteChainId(value))
    }

    fn coinbase(&mut self) -> Result<Address, CheatError> {
        let bytes = self.bytes(StateCommand::ReadCoinbase)?;
        Ok(Address::from_slice(&bytes))
    }

    fn set_coinbase(&mut self, value: Address) -> Result<(), CheatError> {
        self.write(StateCommand::WriteCoinbase(value))
    }

    fn prevrandao(&mut self) -> Result<[u8; 32], CheatError> {
        let bytes = self.bytes(StateCommand::ReadPrevrandao)?;
        let mut value = [0u8; 32];
        value.copy_from_slice(&bytes);
        Ok(value)
    }

    fn set_prevrandao(&mut self, value: [u8; 32]) -> Result<(), CheatError> {
        self.write(StateCommand::WritePrevrandao(B256::from(value)))
    }

    fn difficulty(&mut self) -> Result<U256, CheatError> {
        self.word(StateCommand::ReadDifficulty)
    }

    fn set_difficulty(&mut self, value: U256) -> Result<(), CheatError> {
        self.write(StateCommand::WriteDifficulty(value))
    }

    fn env_get(&self, name: &str) -> Option<String> {
        self.environment.get(name)
    }

    fn env_set(&mut self, name: &str, value: &str) {
        self.environment.set(name, value);
    }

    fn env_exists(&self, name: &str) -> bool {
        self.environment.get(name).is_some()
    }
}

/// Python's `_sync_prank`: mirror `CheatState.prank` onto the engine.
pub fn sync_prank(cheats: &CheatState, engine: &DebugEngine) -> Result<(), CheatError> {
    let prank = cheats.prank.as_ref().map(|prank| PrankConfig {
        caller: prank.caller,
        new_sender: prank.new_sender,
        persistent: prank.persistent,
        new_origin: prank.new_origin,
        delegate: prank.delegate,
    });
    engine.set_prank(prank).map_err(|error| CheatError::new(error.to_string()))
}

/// The cheatcode table as the live session installs it behind `VM_ADDRESS`.
pub struct EngineCheats {
    pub state: CheatState,
    environment: SessionEnvironment,
}

impl EngineCheats {
    pub fn new() -> Self {
        Self { state: CheatState::new(), environment: SessionEnvironment::default() }
    }
}

impl Default for EngineCheats {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod environment_tests {
    use super::SessionEnvironment;

    #[test]
    fn clones_share_writes_but_new_test_overlays_are_separate() {
        let first = SessionEnvironment::default();
        let clone = first.clone();
        let second = SessionEnvironment::default();
        first.set("CHASM_SYNTHETIC_TEST_KEY", "first");
        second.set("CHASM_SYNTHETIC_TEST_KEY", "second");
        assert_eq!(clone.get("CHASM_SYNTHETIC_TEST_KEY").as_deref(), Some("first"));
        assert_eq!(second.get("CHASM_SYNTHETIC_TEST_KEY").as_deref(), Some("second"));
    }
}

impl CheatHandler for EngineCheats {
    fn fresh_for_test(&self) -> Result<Box<dyn CheatHandler>, String> {
        Ok(Box::new(Self::new()))
    }

    fn set_environment(&mut self, environment: SessionEnvironment) {
        self.environment = environment;
    }

    fn apply(&mut self, engine: &DebugEngine, caller: Address, data: &[u8]) -> HostReply {
        let mut host = EngineHost { engine, environment: &self.environment };
        let name = cheat_name(data);
        let outcome = apply_cheat(&mut self.state, &mut host, data, Some(caller)).and_then(|output| {
            if matches!(name, Some("prank" | "startPrank" | "stopPrank")) {
                sync_prank(&self.state, engine)?;
            }
            Ok(output)
        });
        match outcome {
            Ok(output) => HostReply::Return(output),
            Err(error) => HostReply::Revert(error_payload(&error.to_string())),
        }
    }
}
