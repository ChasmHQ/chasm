//! Exercises the actual Foundry transaction driver with an in-memory EVM artifact.
//! No compiler, files, subprocesses, or meaningful process environment keys are used.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chasm_debugger::{
    abi::{self, AbiType, AbiValue},
    artifact::{Artifact, Project},
    cheatcodes::{selector, EngineCheats},
    foundry::TestTarget,
    runner::tests_driver::{chain_accounts, TestsDriver},
    session::{evm::{LiveSession, SessionEvent, TransactionDriver, VM_ADDRESS}, policy::StepMode},
};
use chasm_revm_core::Finished;
use revm::primitives::{Address, U256};

// A NUL makes this an invalid process environment name on all supported platforms.
// It remains a valid key in the session-local overlay.
const ENV_KEY: &str = "CHASM_SYNTHETIC\0ISOLATION";
const SLOT_SIZE: usize = 128;
const RESULT_BASE: u16 = 0x1000;

fn calldata(signature: &str, types: &[AbiType], values: &[AbiValue]) -> Vec<u8> {
    let mut data = selector(signature).to_vec();
    data.extend(abi::encode(types, values).unwrap());
    data
}

fn text(value: &str) -> AbiValue { AbiValue::Text(value.to_string()) }
fn word(value: u8) -> AbiValue { AbiValue::FixedBytes(U256::from(value).to_be_bytes::<32>().to_vec()) }
fn address(value: u8) -> AbiValue { AbiValue::Address(Address::with_last_byte(value).as_slice().try_into().unwrap()) }

// A tiny assembler for a contract whose functions call the real VM host and return
// each host reply in a fixed-size slot. Branches, call failures and appended data are
// patched after code generation; no generated code is loaded from disk.
struct Program {
    code: Vec<u8>,
    data: Vec<(usize, Vec<u8>)>,
    failures: Vec<usize>,
}

impl Program {
    fn new() -> Self { Self { code: Vec::new(), data: Vec::new(), failures: Vec::new() } }
    fn push2(&mut self, value: u16) {
        self.code.push(0x61);
        self.code.extend(value.to_be_bytes());
    }
    fn patch(&mut self, at: usize, value: usize) {
        self.code[at..at + 2].copy_from_slice(&u16::try_from(value).unwrap().to_be_bytes());
    }
    fn branch(&mut self, signature: &str) -> usize {
        self.code.extend([0x60, 0x00, 0x35, 0x60, 0xe0, 0x1c, 0x63]); // selector
        self.code.extend(selector(signature));
        self.code.extend([0x14, 0x61]);
        let patch = self.code.len();
        self.code.extend([0, 0, 0x57]);
        patch
    }
    fn mark(&mut self, branch: usize) {
        self.patch(branch, self.code.len());
        self.code.push(0x5b);
    }
    fn call(&mut self, data: Vec<u8>, slot: usize, to_self: bool) {
        self.push2(u16::try_from(data.len()).unwrap());
        self.code.push(0x61);
        let patch = self.code.len();
        self.code.extend([0, 0, 0x60, 0, 0x39]); // CODECOPY into memory 0
        self.data.push((patch, data.clone()));
        self.push2(SLOT_SIZE as u16);
        self.push2(RESULT_BASE + u16::try_from(slot * SLOT_SIZE).unwrap());
        self.push2(u16::try_from(data.len()).unwrap());
        self.code.extend([0x60, 0, 0x60, 0]); // input offset, value
        if to_self {
            self.code.push(0x30); // ADDRESS
        } else {
            self.code.push(0x73);
            self.code.extend_from_slice(VM_ADDRESS.as_slice());
        }
        self.code.extend([0x5a, 0xf1, 0x15, 0x61]); // GAS CALL ISZERO PUSH2
        self.failures.push(self.code.len());
        self.code.extend([0, 0, 0x57]);
    }
    fn return_slots(&mut self, slots: usize) {
        self.push2(u16::try_from(slots * SLOT_SIZE).unwrap());
        self.push2(RESULT_BASE);
        self.code.push(0xf3);
    }
    fn finish(mut self) -> Vec<u8> {
        let failure = self.code.len();
        self.code.extend([0x5b, 0x60, 0, 0x60, 0, 0xfd]);
        for patch in std::mem::take(&mut self.failures) { self.patch(patch, failure); }
        for (patch, data) in std::mem::take(&mut self.data) {
            self.patch(patch, self.code.len());
            self.code.extend(data);
        }
        self.code
    }
}

fn runtime() -> Vec<u8> {
    let mut p = Program::new();
    let first = p.branch("testFirst()");
    let second = p.branch("testSecond()");
    let probe = p.branch("probe()");
    p.code.extend([0x60, 0, 0x60, 0, 0xfd]);

    p.mark(first);
    p.call(calldata("randomUint()", &[], &[]), 0, false);
    p.call(calldata("label(address,string)", &[AbiType::Address, AbiType::String], &[address(0x44), text("first-label")]), 1, false);
    p.call(calldata("getLabel(address)", &[AbiType::Address], &[address(0x44)]), 2, false);
    p.call(calldata("setSeed(uint256)", &[AbiType::Uint(256)], &[AbiValue::Uint(U256::from(42u8))]), 3, false);
    p.call(calldata("randomUint()", &[], &[]), 4, false);
    p.call(calldata("setEnv(string,string)", &[AbiType::String, AbiType::String], &[text(ENV_KEY), text("first")]), 5, false);
    p.call(calldata("envExists(string)", &[AbiType::String], &[text(ENV_KEY)]), 6, false);
    p.call(calldata("store(address,bytes32,bytes32)", &[AbiType::Address, AbiType::FixedBytes(32), AbiType::FixedBytes(32)], &[address(0x55), word(1), word(99)]), 7, false);
    p.call(calldata("load(address,bytes32)", &[AbiType::Address, AbiType::FixedBytes(32)], &[address(0x55), word(1)]), 8, false);
    p.call(calldata("startPrank(address)", &[AbiType::Address], &[address(0x77)]), 9, false);
    p.call(calldata("probe()", &[], &[]), 10, true);
    p.return_slots(11);

    p.mark(second);
    p.call(calldata("randomUint()", &[], &[]), 0, false);
    p.call(calldata("getLabel(address)", &[AbiType::Address], &[address(0x44)]), 1, false);
    p.call(calldata("envExists(string)", &[AbiType::String], &[text(ENV_KEY)]), 2, false);
    p.call(calldata("load(address,bytes32)", &[AbiType::Address, AbiType::FixedBytes(32)], &[address(0x55), word(1)]), 3, false);
    p.call(calldata("probe()", &[], &[]), 4, true);
    p.return_slots(5);

    p.mark(probe);
    p.code.extend([0x33, 0x60, 0, 0x52, 0x60, 0x20, 0x60, 0, 0xf3]); // return CALLER
    p.finish()
}

fn project() -> Project {
    project_with_runtime(runtime(), &["testFirst()", "testSecond()"])
}

fn project_with_runtime(runtime: Vec<u8>, signatures: &[&str]) -> Project {
    let size = u16::try_from(runtime.len()).unwrap().to_be_bytes();
    // Return the following runtime from the constructor.
    let mut init = vec![0x61, size[0], size[1], 0x61, 0, 15, 0x60, 0, 0x39, 0x61, size[0], size[1], 0x60, 0, 0xf3];
    init.extend_from_slice(&runtime);
    let methods = signatures.iter().map(|name| {
        let encoded = selector(name).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        (name.to_string(), encoded)
    }).collect();
    let artifact = Artifact {
        name: "SyntheticTest".into(), source_key: "Synthetic.t.sol".into(), abi: Vec::new(),
        bytecode: init, deployed_bytecode: runtime, source_map: String::new(), deployed_source_map: String::new(),
        storage_layout: serde_json::Value::Null, method_identifiers: methods,
        immutable_references: BTreeMap::new(), source_range: (0, 0),
    };
    Project::new(BTreeMap::new(), [(artifact.qualified_name(), artifact)].into_iter().collect(), BTreeMap::new(), String::new())
}

struct RecordingDriver {
    inner: TestsDriver,
    finished: Arc<Mutex<Vec<Finished>>>,
}
impl TransactionDriver for RecordingDriver {
    fn on_finished(&mut self, session: &mut LiveSession, finished: &Finished) -> Result<bool, String> {
        self.finished.lock().unwrap().push(finished.clone());
        self.inner.on_finished(session, finished)
    }
}

fn slot(bytes: &[u8], index: usize) -> &[u8] {
    &bytes[index * SLOT_SIZE..(index + 1) * SLOT_SIZE]
}
fn decoded(bytes: &[u8], index: usize, kind: AbiType) -> AbiValue {
    abi::decode(&[kind], slot(bytes, index)).unwrap().remove(0)
}

#[test]
fn foundry_tests_execute_in_order_with_isolated_vm_and_chain_state() {
    let project = project();
    let targets = ["testFirst", "testSecond"].into_iter().map(|function| TestTarget {
        contract: "SyntheticTest".into(), function: function.into(), has_setup: false,
    }).collect();
    let mut session = LiveSession::new(project.clone(), chain_accounts(), false);
    session.set_cheats(Box::new(EngineCheats::new()));
    let mut driver = TestsDriver::new(project, targets);
    driver.start(&mut session).unwrap();
    assert_eq!(session.test_generation(), 1);
    let finished = Arc::new(Mutex::new(Vec::new()));
    session.set_driver(Box::new(RecordingDriver { inner: driver, finished: finished.clone() }));
    let mut completed = false;
    for _ in 0..256 {
        match session.run(StepMode::Run, 1, None).unwrap() {
            SessionEvent::Paused(_) => continue,
            SessionEvent::Finished(result) => { assert!(result.success); completed = true; break; }
        }
    }
    assert!(completed, "synthetic Foundry run did not finish");
    assert!(session.exit_error.is_none(), "{:?}", session.exit_error);
    assert_eq!(session.test_generation(), 2);
    let transactions = finished.lock().unwrap();
    assert_eq!(transactions.len(), 4, "deploy, first test, deploy, second test");
    assert!(transactions.iter().all(|result| result.success));
    let deployed = transactions[0].created_address.unwrap();
    assert_eq!(transactions[2].created_address, Some(deployed));
    let first = transactions[1].output.as_ref();
    let second = transactions[3].output.as_ref();
    assert_eq!(first.len(), 11 * SLOT_SIZE);
    assert_eq!(second.len(), 5 * SLOT_SIZE);
    assert_eq!(decoded(first, 2, AbiType::String), text("first-label"));
    assert_ne!(decoded(second, 1, AbiType::String), text("first-label"));
    assert_eq!(decoded(first, 6, AbiType::Bool), AbiValue::Bool(true));
    assert_eq!(decoded(second, 2, AbiType::Bool), AbiValue::Bool(false));
    assert_eq!(decoded(first, 8, AbiType::FixedBytes(32)), word(99));
    assert_eq!(decoded(second, 3, AbiType::FixedBytes(32)), word(0));
    assert_eq!(slot(first, 0)[..32], slot(second, 0)[..32]);
    assert_ne!(slot(first, 4)[..32], slot(second, 0)[..32]);
    assert_eq!(decoded(first, 10, AbiType::Address), address(0x77));
    assert_eq!(decoded(second, 4, AbiType::Address), AbiValue::Address(deployed.as_slice().try_into().unwrap()));
}

fn setup_runtime() -> (Vec<u8>, usize) {
    let mut p = Program::new();
    let setup = p.branch("setUp()");
    let first = p.branch("testFirst()");
    let second = p.branch("testSecond()");
    p.code.extend([0x60, 0, 0x60, 0, 0xfd]);

    p.mark(setup);
    // Return slot 1 before setUp writes slot 0, so a leaked mutation cannot be masked.
    p.code.extend([0x60, 1, 0x54, 0x60, 0, 0x52]);
    p.code.extend([0x60, 42, 0x60, 0, 0x55]);
    p.code.extend([0x60, 32, 0x60, 0, 0xf3]);

    p.mark(first);
    p.code.extend([0x60, 0, 0x54, 0x60, 0, 0x52]);
    p.code.extend([0x60, 1, 0x54, 0x60, 32, 0x52]);
    p.code.extend([0x60, 99, 0x60, 0, 0x55, 0x60, 77, 0x60, 1, 0x55]);
    p.code.extend([0x60, 64, 0x60, 0, 0xf3]);

    let second_pc = p.code.len();
    p.mark(second);
    p.code.extend([0x60, 0, 0x54, 0x60, 0, 0x52]);
    p.code.extend([0x60, 1, 0x54, 0x60, 32, 0x52]);
    p.code.extend([0x60, 64, 0x60, 0, 0xf3]);
    (p.finish(), second_pc)
}

#[test]
fn foundry_setup_runs_for_each_isolated_test_and_preserves_breakpoints() {
    let (runtime, second_pc) = setup_runtime();
    let project = project_with_runtime(runtime, &["setUp()", "testFirst()", "testSecond()"]);
    let targets = ["testFirst", "testSecond"].into_iter().map(|function| TestTarget {
        contract: "SyntheticTest".into(), function: function.into(), has_setup: true,
    }).collect();
    let mut session = LiveSession::new(project.clone(), chain_accounts(), false);
    session.set_cheats(Box::new(EngineCheats::new()));
    let breakpoint = session.breakpoints.add_pc(second_pc, false, None);
    let mut driver = TestsDriver::new(project, targets);
    driver.start(&mut session).unwrap();
    assert_eq!(session.test_generation(), 1);
    let finished = Arc::new(Mutex::new(Vec::new()));
    session.set_driver(Box::new(RecordingDriver { inner: driver, finished: finished.clone() }));
    let mut hits = 0;
    let mut completed = false;
    for _ in 0..256 {
        match session.run(StepMode::Run, 1, None).unwrap() {
            SessionEvent::Paused(snapshot) => {
                if snapshot.hit_breakpoints.contains(&breakpoint) {
                    assert_eq!(snapshot.pc, second_pc);
                    assert_eq!(snapshot.calldata, selector("testSecond()").to_vec());
                    assert_eq!(session.reset_test_chain(chain_accounts()).unwrap_err(), "cannot reset the chain while a transaction is paused");
                    assert_eq!(session.test_generation(), 2);
                    assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
                    hits += 1;
                }
            }
            SessionEvent::Finished(result) => { assert!(result.success); completed = true; break; }
        }
    }
    assert!(completed, "synthetic Foundry run did not finish");
    assert_eq!(hits, 1, "second test breakpoint should survive the chain reset");
    assert!(session.exit_error.is_none(), "{:?}", session.exit_error);
    assert_eq!(session.test_generation(), 2);
    let transactions = finished.lock().unwrap();
    assert_eq!(transactions.len(), 6, "deploy, setUp, test for each target");
    assert!(transactions.iter().all(|result| result.success));
    let deployed = transactions[0].created_address.unwrap();
    assert_eq!(transactions[3].created_address, Some(deployed));
    for index in [1, 4] {
        let output = transactions[index].output.as_ref();
        assert_eq!(output.len(), 32);
        assert_eq!(U256::from_be_slice(output), U256::ZERO, "setUp observed leaked slot 1");
    }
    for index in [2, 5] {
        let output = transactions[index].output.as_ref();
        assert_eq!(output.len(), 64);
        assert_eq!(U256::from_be_slice(&output[..32]), U256::from(42u8));
        assert_eq!(U256::from_be_slice(&output[32..]), U256::ZERO);
    }
}
