//! Running a Foundry test file under the debugger: `chasm-native run <test>.sol`.
//!
//! Ported from `RevmTestsDriver` in `src/chasm_debugger/foundry.py` and `_run_foundry` /
//! `_debug` in `src/chasm_debugger/cli.py`. Each selected test gets a fresh chain
//! (`reset_chain`), its contract deployed, `setUp()` called when it has one, then the
//! test call — all inside one session run, so `continue` from one test lands on the
//! next test's breakpoint.

use chasm_revm_core::{AccountSpec, CHEATCODE_ADDRESS, CONSOLE_ADDRESS, DEFAULT_CALLER, Finished, TransactionRequest};
use revm::primitives::{Address, Bytes, U256};

use crate::artifact::Project;
use crate::foundry::TestTarget;
use crate::session::evm::{LiveSession, TransactionDriver};

/// The accounts Python's `RevmChain()` starts with.
pub fn chain_accounts() -> Vec<AccountSpec> {
    let mut caller = AccountSpec::new(DEFAULT_CALLER, Bytes::new());
    caller.balance = U256::MAX;
    vec![caller, AccountSpec::new(CHEATCODE_ADDRESS, Bytes::from_static(&[0x00])), AccountSpec::new(CONSOLE_ADDRESS, Bytes::from_static(&[0x00]))]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Deploy,
    SetUp,
    Test,
}

/// `RevmTestsDriver.run_revm`, as a sequence of transactions.
pub struct TestsDriver {
    project: Project,
    targets: Vec<TestTarget>,
    index: usize,
    step: Step,
    address: Option<Address>,
}

fn selector(project: &Project, contract: &str, name: &str) -> Result<Vec<u8>, String> {
    let artifact = project.artifact(contract).ok_or_else(|| format!("no artifact for test contract '{contract}'"))?;
    let signature = format!("{name}()");
    let encoded = artifact.method_identifiers.get(&signature).ok_or_else(|| format!("{} has no {signature} function", artifact.name))?;
    crate::artifact::hex_decode(encoded).map_err(|_| format!("{} has a malformed selector for {signature}", artifact.name))
}

fn call(target: Address, data: Vec<u8>) -> TransactionRequest {
    let mut transaction = TransactionRequest::call(DEFAULT_CALLER, target, data);
    transaction.gas_limit = 30_000_000;
    transaction
}

impl TestsDriver {
    pub fn new(project: Project, targets: Vec<TestTarget>) -> Self {
        Self { project, targets, index: 0, step: Step::Deploy, address: None }
    }

    /// Start the first test: fresh chain, deploy. Python's driver begins the same way.
    pub fn start(&mut self, session: &mut LiveSession) -> Result<(), String> {
        self.begin_test(session)
    }

    fn begin_test(&mut self, session: &mut LiveSession) -> Result<(), String> {
        let target = self.targets[self.index].clone();
        let artifact = self.project.artifact(&target.contract).ok_or_else(|| format!("ValueError: no artifact for test contract '{}'", target.contract))?;
        let bytecode = artifact.bytecode.clone();
        session.reset_test_chain(chain_accounts())?;
        self.step = Step::Deploy;
        self.address = None;
        let mut transaction = TransactionRequest::create(DEFAULT_CALLER, bytecode);
        transaction.gas_limit = 30_000_000;
        // `deploy` does not sync breakpoints; `call` does.
        session.transact_as_is(transaction)
    }

    fn describe(&self) -> String {
        let target = &self.targets[self.index];
        match self.step {
            Step::Deploy => format!("{} deployment", target.contract),
            Step::SetUp => format!("{}.setUp()", target.contract),
            Step::Test => format!("{}.{}", target.contract, target.function),
        }
    }
}

impl TransactionDriver for TestsDriver {
    fn on_finished(&mut self, session: &mut LiveSession, finished: &Finished) -> Result<bool, String> {
        if !finished.success {
            // Keep the runner failure text compatible; terminal outcome is reported separately.
            let detail = if finished.output.is_empty() {
                String::new()
            } else {
                let abi = self.project.artifact(&self.targets[self.index].contract).map(|artifact| artifact.abi.clone());
                format!(": {}", crate::decode::decode_revert(&finished.output, abi.as_deref()))
            };
            return Err(format!("TestFailed: {} execution failed{detail}", self.describe()));
        }
        let target = self.targets[self.index].clone();
        match self.step {
            Step::Deploy => {
                let created = finished.created_address.ok_or_else(|| format!("SessionError: {} returned no contract address", self.describe()))?;
                let bytecode = self.project.artifact(&target.contract).map(|artifact| artifact.bytecode.clone()).unwrap_or_default();
                session.record_deployment(&bytecode, created);
                self.address = Some(created);
                if target.has_setup {
                    self.step = Step::SetUp;
                    session.transact(call(created, selector(&self.project, &target.contract, "setUp")?))?;
                } else {
                    self.step = Step::Test;
                    session.transact(call(created, selector(&self.project, &target.contract, &target.function)?))?;
                }
                Ok(true)
            }
            Step::SetUp => {
                self.step = Step::Test;
                let address = self.address.expect("deployed before setUp");
                session.transact(call(address, selector(&self.project, &target.contract, &target.function)?))?;
                Ok(true)
            }
            Step::Test => {
                if self.index + 1 >= self.targets.len() {
                    return Ok(false);
                }
                self.index += 1;
                self.begin_test(session)?;
                Ok(true)
            }
        }
    }
}
