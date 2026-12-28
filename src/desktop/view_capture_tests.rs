//! Renders every main view at the supported window sizes and zoom levels.
//! Set `CHASM_VIEW_CAPTURES` to an existing absolute directory to write PPM
//! captures for visual review; without it the test only checks that every
//! view renders at the expected size. `CHASM_VIEW_ONLY` narrows the views.
use super::*;
use serde_json::json;

slint::slint! {
    import { InvestigationData, InvestigationPanel } from "../../ui-slint/investigation.slint";
    export { InvestigationData } from "../../ui-slint/investigation.slint";
    export component InvestigationReviewWindow inherits Window {
        InvestigationPanel { width: parent.width; height: parent.height; }
    }
}

#[test]
fn remote_rpc_panel_renders_headlessly() {
    use std::io::Write;

    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            ..Default::default()
        },
    ))).unwrap();
    let ui = InvestigationReviewWindow::new().unwrap();
    let data = ui.global::<InvestigationData>();
    data.set_workspace_label("Synthetic workspace".into());
    data.set_query_input("0x0000000000000000000000000000000000000001".into());
    data.set_remote_alias("CHASM_REMOTE_RPC_EVENT".into());
    data.set_remote_chain_id("1337".into());
    data.set_remote_output("{\n  \"host\": \"fixture.invalid\",\n  \"chain_id\": \"1337\",\n  \"block\": { \"number\": \"0x10\" }\n}".into());
    ui.show().unwrap();
    let directory = std::env::var_os("CHASM_VIEW_CAPTURES").map(std::path::PathBuf::from);
    for (width, height) in [(760, 580), (940, 700)] {
        ui.window().set_size(slint::LogicalSize::new(width as f32, height as f32));
        let pixels = ui.window().take_snapshot().unwrap();
        assert_eq!((pixels.width(), pixels.height()), (width, height));
        if let Some(directory) = &directory {
            assert!(directory.is_absolute() && directory.is_dir());
            let target = directory.join(format!("remote-rpc-{width}x{height}.ppm"));
            let mut output = std::io::BufWriter::new(std::fs::File::create_new(target).unwrap());
            write!(output, "P6\n{width} {height}\n255\n").unwrap();
            for pixel in pixels.as_slice() {
                output.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
            }
            output.flush().unwrap();
        }
    }
    ui.hide().unwrap();
}

#[test]
fn live_wallet_review_renders_headlessly() {
    use std::io::Write;

    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            ..Default::default()
        },
    ))).unwrap();
    let ui = MainWindow::new().unwrap();
    let data = ui.global::<LiveWalletData>();
    data.set_review_host("fixture.invalid".into());
    data.set_review_chain("11155111".into());
    data.set_review_genesis(format!("0x{}", "a1".repeat(32)).into());
    data.set_review_from("0x0000000000000000000000000000000000000011".into());
    data.set_review_to("0x0000000000000000000000000000000000000022".into());
    data.set_review_nonce("2".into());
    data.set_review_amount("0.001 native units".into());
    data.set_review_max_fee("0.000063 native units (max total 0.001063)".into());
    data.set_review_pending(true);
    ui.window().set_size(slint::LogicalSize::new(1180.0, 720.0));
    ui.show().unwrap();
    let pixels = ui.window().take_snapshot().unwrap();
    assert_eq!((pixels.width(), pixels.height()), (1180, 720));
    if let Some(directory) = std::env::var_os("CHASM_VIEW_CAPTURES").map(std::path::PathBuf::from) {
        assert!(directory.is_absolute() && directory.is_dir());
        let target = directory.join("live-wallet-review-1180x720.ppm");
        let mut output = std::io::BufWriter::new(std::fs::File::create_new(target).unwrap());
        write!(output, "P6\n1180 720\n255\n").unwrap();
        for pixel in pixels.as_slice() {
            output.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
        }
        output.flush().unwrap();
    }
    ui.hide().unwrap();
}

#[test]
fn live_wallet_review_has_no_control_action_and_blocks_competing_transitions() {
    let root = tempfile::tempdir().unwrap();
    let mut state = DesktopState::new(root.path().into(), 1.0);
    assert!(state.live_wallet_signer_address().is_none());
    assert!(!state.transition_pending());
    state.live_wallet_review = true;
    assert!(state.transition_pending());
    assert!(!state.can_start_wallet_operation());
    assert!(!state.can_change_workspace());
    assert!(serde_json::from_value::<application::Command>(json!({
        "actionId": "wallet.live_send", "params": {}
    })).is_err());
    state.live_wallet_review = false;
    assert!(!state.transition_pending());
}

fn bank_state(root: &std::path::Path) -> DesktopState {
    let raw = json!({"type":"compile_success","contracts":[{"name":"Bank","artifact":{
        "bytecode":{"object":"6000"},
        "abi":[
            {"type":"constructor","inputs":[{"name":"limit","type":"uint256"}],"stateMutability":"nonpayable"},
            {"type":"function","name":"balanceOf","inputs":[{"name":"owner","type":"address"}],"outputs":[{"name":"","type":"uint256"}],"stateMutability":"view"},
            {"type":"function","name":"transfer","inputs":[{"name":"to","type":"address"},{"name":"amount","type":"uint256"}],"outputs":[{"name":"","type":"bool"}],"stateMutability":"nonpayable"},
            {"type":"event","name":"Transfer","inputs":[{"name":"from","type":"address","indexed":true},{"name":"to","type":"address","indexed":true},{"name":"value","type":"uint256","indexed":false}],"anonymous":false}
        ]
    }}]});
    let mut state = DesktopState::new(root.into(), 1.0);
    state.contracts = session::contracts_from_compile(&raw.to_string()).unwrap();
    state.build_state = session::BuildState::Ready;
    state.compile_label = "1 contract".into();
    // A paused session so the debugger views show the execution card and code.
    let start = state.debug.begin_start().unwrap();
    let envelope = json!({"id":"capture-fixture","generation":1,"revision":1,"sequence":1,"state":"paused","busy":false,"snapshot":{
        "status":{"stopped":true,"pc":50,"mnemonic":"SSTORE","depth":1,"step":812,"gas":{"remaining":29000000},"location":{"file":"WorkshopVault.sol","line":20}},
        "capabilities":{"source":true,"locals":true,"solidity":true,"restart":true},
        "panes":{"source":{"file":"WorkshopVault.sol","items":[{"line":19,"text":"    function withdraw(uint256 amount) external {","current":false},{"line":20,"text":"        balances[msg.sender] -= amount;","current":true}]},
                 "frames":{"items":[{"name":"WorkshopVault.withdraw(uint256)","depth":0}]},"locals":{"items":[{"name":"amount","value":"25"}]},"stack":{"items":["0x19"]}}},
        "error":null,"result":null});
    state.debug.accept(&start, &envelope).unwrap();
    state
}

const BANK: &str = "0x5fbdb2315678afecb367f032d93f642f64180aa3";

/// The step debugger where a recorded deposit() leaves the function.
fn open_deposit(state: &mut DesktopState) {
    let mut session = trace_debug::deposit_fixture();
    session.go(119);
    session.workspace_artifacts = native_trace::workspace_artifact_stamp(state);
    session.program_snapshot_verified = true;
    state.trace = Some(session);
    state.open_debugger(0);
}

#[test]
fn every_view_renders_at_supported_sizes_and_zooms() {
    slint::platform::set_platform(Box::new(i_slint_backend_testing::TestingBackend::new(
        i_slint_backend_testing::TestingBackendOptions {
            renderer_name: Some("software".into()),
            ..Default::default()
        },
    )))
    .unwrap();
    let ui = MainWindow::new().unwrap();
    ui.show().unwrap();
    let root = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let state = Arc::new(Mutex::new(bank_state(root.path())));
    wire(&ui, &state, runtime.handle().clone());
    let investigation = Arc::new(investigation::Investigation::new(root.path().join("cases")));
    native_investigation::wire(&ui, &state, &investigation, runtime.handle().clone());
    panels::bind(&ui, &state, runtime.handle().clone(), investigation);
    let directory = std::env::var_os("CHASM_VIEW_CAPTURES").map(std::path::PathBuf::from);
    if let Some(directory) = &directory {
        assert!(directory.is_absolute() && directory.is_dir(), "Capture directory must already exist and be absolute");
    }
    native_macro::tests::show_finished_macro(&state, BANK);
    // `CHASM_VIEW_ONLY=debugger,wallet` limits a capture run to those views.
    let only = std::env::var("CHASM_VIEW_ONLY").ok();
    // (name, preparation) applied to a fresh layout for each capture.
    let views: [(&str, fn(&mut DesktopState)); 10] = [
        ("contract", |state| state.select_contract(0)),
        ("deploy", |state| { state.select_contract(0); state.open_deploy_doc(); }),
        ("wallet", |state| state.open_wallet_doc()),
        ("explorer", |state| state.open_activity(1)),
        ("converter", |state| state.open_activity(2)),
        ("macros", |state| {
            if state.deployments.is_empty() {
                state.deployments.push(session::Deployment { name: "Bank".into(), address: BANK.into() });
            }
            state.open_activity(3);
        }),
        ("foundry", |state| state.open_foundry_build()),
        ("debugger", |state| state.open_debugger(1)),
        ("trace", open_deposit),
        ("investigation", |state| state.open_activity(0)),
    ];
    for (width, height) in [(1180.0, 720.0), (1360.0, 820.0), (1600.0, 960.0)] {
        ui.window().set_size(slint::LogicalSize::new(width, height));
        for (index, zoom) in session::ZOOM_LEVELS.iter().enumerate() {
            for (name, prepare) in views {
                if only.as_ref().is_some_and(|only| !only.split(',').any(|view| view == name)) {
                    continue;
                }
                {
                    let mut state = state.lock().unwrap();
                    state.zoom = *zoom;
                    state.zoom_index = index as i32;
                    state.window_width = width;
                    state.layout = layout::Layout::preset(if name == "debugger" {
                        layout::Preset::Debugging
                    } else if name == "investigation" {
                        layout::Preset::Investigation
                    } else {
                        layout::Preset::Contracts
                    });
                    prepare(&mut state);
                }
                if name == "wallet" && std::env::var_os("CHASM_VIEW_WALLET_CUSTOM_RPC").is_some() {
                    let data = ui.global::<LiveWalletData>();
                    data.set_use_custom_rpc(true);
                    data.set_custom_rpc_url("https://fixture.invalid/endpoint".into());
                    render(&ui, &state.lock().unwrap());
                }
                panels::focus_current();
                panels::refresh_all();
                if name == "macros" {
                    ui.global::<MacroLogic>().invoke_select_step(3);
                }
                let pixels = ui.window().take_snapshot().unwrap();
                assert_eq!((pixels.width(), pixels.height()), (width as u32, height as u32));
                if let Some(directory) = &directory {
                    use std::io::Write;
                    let target = directory.join(format!("{name}-{width:.0}x{height:.0}-{}.ppm", (zoom * 100.0).round() as u32));
                    let mut file = std::fs::File::create(target).unwrap();
                    write!(file, "P6\n{} {}\n255\n", pixels.width(), pixels.height()).unwrap();
                    for pixel in pixels.as_slice() {
                        file.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
                    }
                }
            }
        }
    }
    panels::shutdown();
    ui.hide().unwrap();
}
