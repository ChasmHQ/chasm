use std::collections::BTreeMap;

use chasm_debugger::{
    abi::{self, AbiType, AbiValue},
    artifact::Project,
    cheatcodes::{EngineCheats, selector},
    commands::{live_seams::{LiveCheats, SessionCheats}, processor::CheatExecutor},
    session::{evm::{LiveSession, SessionEvent, VM_ADDRESS}, policy::StepMode},
};
use chasm_revm_core::{AccountSpec, TransactionRequest};
use revm::primitives::{Address, Bytes};

const KEY: &str = "CHASM_SYNTHETIC_ENV_78667C16";
const CHILD: &str = "CHASM_SYNTHETIC_CHILD_78667C16";

fn call(signature: &str, types: &[AbiType], values: &[AbiValue]) -> Vec<u8> {
    let mut data = selector(signature).to_vec();
    data.extend(abi::encode(types, values).unwrap());
    data
}

fn text(value: &str) -> AbiValue {
    AbiValue::Text(value.to_string())
}

fn set(value: &str) -> Vec<u8> {
    call("setEnv(string,string)", &[AbiType::String, AbiType::String], &[text(KEY), text(value)])
}

fn get() -> Vec<u8> {
    call("envString(string)", &[AbiType::String], &[text(KEY)])
}

fn get_or() -> Vec<u8> {
    call("envOr(string,string)", &[AbiType::String, AbiType::String], &[text(KEY), text("missing")])
}

fn exists() -> Vec<u8> {
    call("envExists(string)", &[AbiType::String], &[text(KEY)])
}

fn decode_text(data: &[u8]) -> String {
    match abi::decode(&[AbiType::String], data).unwrap().remove(0) {
        AbiValue::Text(value) => value,
        _ => panic!("expected string"),
    }
}

fn contract(data: &[u8]) -> Vec<u8> {
    let length = u16::try_from(data.len()).unwrap().to_be_bytes();
    let mut code = vec![0x61, length[0], length[1], 0x61, 0, 0, 0x60, 0, 0x39];
    code.extend_from_slice(&[0x60, 0, 0x60, 0, 0x61, length[0], length[1], 0x60, 0, 0x60, 0, 0x73]);
    code.extend_from_slice(VM_ADDRESS.as_slice());
    code.extend_from_slice(&[0x5a, 0xf1, 0x15, 0x61, 0, 0, 0x57, 0x3d, 0x60, 0, 0x60, 0, 0x3e, 0x3d, 0x60, 0, 0xf3]);
    let failure = u16::try_from(code.len()).unwrap().to_be_bytes();
    let failure_operand = 9 + 12 + 20 + 4;
    code[failure_operand..failure_operand + 2].copy_from_slice(&failure);
    code.extend_from_slice(&[0x5b, 0x60, 0, 0x60, 0, 0xfd]);
    let data_offset = u16::try_from(code.len()).unwrap().to_be_bytes();
    code[4..6].copy_from_slice(&data_offset);
    code.extend_from_slice(data);
    code
}

fn session() -> LiveSession {
    let project = Project::new(BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), String::new());
    let accounts = [set("from-vm"), get(), get_or()].into_iter().enumerate().map(|(index, data)| {
        AccountSpec::new(Address::with_last_byte(0x70 + index as u8), contract(&data))
    }).collect();
    LiveSession::new(project, accounts, false)
}

fn invoke(session: &mut LiveSession, index: u8) -> Vec<u8> {
    let caller = Address::with_last_byte(0x60);
    let target = Address::with_last_byte(0x70 + index);
    session.transact(TransactionRequest::call(caller, target, Bytes::new())).unwrap();
    for _ in 0..256 {
        match session.run(StepMode::Run, 1, None).unwrap() {
            SessionEvent::Paused(_) => continue,
            SessionEvent::Finished(finished) => {
                assert!(finished.success);
                return finished.output.to_vec();
            }
        }
    }
    panic!("synthetic environment transaction did not finish")
}

#[test]
fn vm_and_commands_share_only_their_session_overlay() {
    assert!(std::env::var_os(KEY).is_none());
    let mut first = session();
    first.set_cheats(Box::new(SessionCheats::default()));
    let mut second = session();
    second.set_cheats(Box::new(EngineCheats::new()));
    let mut commands = LiveCheats::default();

    invoke(&mut first, 0);
    assert_eq!(decode_text(&commands.apply(&mut first, &get()).unwrap()), "from-vm");
    assert_eq!(decode_text(&invoke(&mut second, 2)), "missing");
    commands.apply(&mut first, &set("from-command")).unwrap();
    assert_eq!(decode_text(&invoke(&mut first, 1)), "from-command");
    invoke(&mut second, 0);
    assert_eq!(decode_text(&invoke(&mut second, 1)), "from-vm");
    assert_eq!(decode_text(&invoke(&mut first, 1)), "from-command");
    commands.apply(&mut first, &set("")).unwrap();
    assert_eq!(decode_text(&commands.apply(&mut first, &get_or()).unwrap()), "");
    assert_eq!(abi::decode(&[AbiType::Bool], &commands.apply(&mut first, &exists()).unwrap()).unwrap(), vec![AbiValue::Bool(true)]);
    assert!(std::env::var_os(KEY).is_none());

    drop(first);
    drop(second);
    let mut fresh = session();
    fresh.set_cheats(Box::new(SessionCheats::default()));
    assert_eq!(decode_text(&invoke(&mut fresh, 2)), "missing");
    assert!(std::env::var_os(KEY).is_none());
}

#[test]
fn caller_environment_is_fallback_without_global_writes() {
    if std::env::var_os(CHILD).is_some() {
        let mut session = session();
        session.set_cheats(Box::new(SessionCheats::default()));
        let mut commands = LiveCheats::default();
        assert_eq!(decode_text(&invoke(&mut session, 1)), "caller-value");
        commands.apply(&mut session, &set("overlay-value")).unwrap();
        assert_eq!(decode_text(&invoke(&mut session, 1)), "overlay-value");
        assert!(std::env::var(KEY).is_ok_and(|value| value == "caller-value"));
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "caller_environment_is_fallback_without_global_writes"])
        .env(CHILD, "1")
        .env(KEY, "caller-value")
        .status().unwrap();
    assert!(status.success());
}
