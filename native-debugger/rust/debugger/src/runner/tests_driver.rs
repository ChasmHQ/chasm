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
    let bytes = crate::artifact::hex_decode(encoded).map_err(|_| format!("{} has a malformed selector for {signature}", artifact.name))?;
    if bytes.len() != 4 {
        return Err(format!("{} has a malformed selector for {signature}", artifact.name));
    }
    Ok(bytes)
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

    /// Start on a new session: validate the selected tests before replacing its unused chain.
    pub fn start(&mut self, session: &mut LiveSession) -> Result<(), String> {
        if self.targets.is_empty() {
            return Err("no Foundry test target to start".to_string());
        }
        for target in &self.targets {
            self.project.artifact(&target.contract).ok_or_else(|| format!("ValueError: no artifact for test contract '{}'", target.contract))?;
            selector(&self.project, &target.contract, &target.function)?;
            if target.has_setup {
                selector(&self.project, &target.contract, "setUp")?;
            }
        }
        self.begin_test(session)
    }

    fn begin_test(&mut self, session: &mut LiveSession) -> Result<(), String> {
        let target = self.targets.get(self.index).cloned().ok_or_else(|| "no Foundry test target to start".to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn empty_targets_fail_without_resetting_the_session() {
        let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
        let mut session = LiveSession::new(project.clone(), Vec::new(), false);
        let breakpoint = session.break_at_pc(7, false, None);
        let mut driver = TestsDriver::new(project, Vec::new());

        assert_eq!(driver.start(&mut session).unwrap_err(), "no Foundry test target to start");
        assert_eq!(session.test_generation(), 0);
        assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
    }

    #[test]
    fn invalid_later_target_fails_before_deploy_or_reset() {
        use crate::artifact::Artifact;
        let artifact = Artifact {
            name: "SyntheticTest".into(), source_key: "Synthetic.t.sol".into(), abi: Vec::new(),
            bytecode: vec![0x00], deployed_bytecode: vec![0x00], source_map: String::new(), deployed_source_map: String::new(),
            storage_layout: serde_json::Value::Null,
            method_identifiers: [("testFirst()".to_string(), "01234567".to_string())].into_iter().collect(),
            immutable_references: BTreeMap::new(), source_range: (0, 0),
        };
        let project = Project::new(BTreeMap::new(), [(artifact.qualified_name(), artifact)].into_iter().collect(), BTreeMap::new(), String::new());
        let targets = ["testFirst", "testSecond"].into_iter().map(|function| TestTarget {
            contract: "SyntheticTest".into(), function: function.into(), has_setup: false,
        }).collect();
        let mut session = LiveSession::new(project.clone(), Vec::new(), false);
        let breakpoint = session.break_at_pc(7, false, None);
        let mut driver = TestsDriver::new(project, targets);

        assert_eq!(driver.start(&mut session).unwrap_err(), "SyntheticTest has no testSecond() function");
        assert_eq!(session.test_generation(), 0);
        assert!(!session.armed);
        assert!(session.breakpoints.breakpoints().contains_key(&breakpoint));
    }

    #[test]
    fn malformed_setup_selector_fails_before_reset() {
        use crate::artifact::Artifact;
        let artifact = Artifact {
            name: "SyntheticTest".into(), source_key: "Synthetic.t.sol".into(), abi: Vec::new(),
            bytecode: vec![0x00], deployed_bytecode: vec![0x00], source_map: String::new(), deployed_source_map: String::new(),
            storage_layout: serde_json::Value::Null,
            method_identifiers: [("testFirst()".to_string(), "01234567".to_string()), ("setUp()".to_string(), "abcd".to_string())].into_iter().collect(),
            immutable_references: BTreeMap::new(), source_range: (0, 0),
        };
        let project = Project::new(BTreeMap::new(), [(artifact.qualified_name(), artifact)].into_iter().collect(), BTreeMap::new(), String::new());
        let mut session = LiveSession::new(project.clone(), Vec::new(), false);
        let mut driver = TestsDriver::new(project, vec![TestTarget {
            contract: "SyntheticTest".into(), function: "testFirst".into(), has_setup: true,
        }]);

        assert_eq!(driver.start(&mut session).unwrap_err(), "SyntheticTest has a malformed selector for setUp()");
        assert_eq!(session.test_generation(), 0);
        assert!(!session.armed);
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
