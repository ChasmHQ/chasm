use super::*;
use crate::debugger::{self, Config};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    cell::{Cell, RefCell},
    io::{Read, Write},
    os::windows::io::AsRawHandle,
    process::{Child, Command, ExitStatus, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::{
    Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::GetCurrentProcess,
    },
};

struct TestJob(windows_sys::Win32::Foundation::HANDLE);

impl TestJob {
    fn new() -> Result<Self, &'static str> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err("Could not create test process job.");
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                std::mem::size_of_val(&limits) as u32,
            ) == 0 {
                CloseHandle(job);
                return Err("Could not configure test process job.");
            }
            Ok(Self(job))
        }
    }
}

impl Drop for TestJob {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0); }
    }
}

fn wait_until(child: &mut Child, deadline: Instant) -> Result<Option<ExitStatus>, std::io::Error> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn job_empty_until(job: &TestJob, deadline: Instant) -> bool {
    loop {
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let queried = unsafe {
            QueryInformationJobObject(
                job.0, JobObjectBasicAccountingInformation, &mut info as *mut _ as *mut _,
                std::mem::size_of_val(&info) as u32, std::ptr::null_mut(),
            ) != 0
        };
        if !queried {
            return false;
        }
        if info.ActiveProcesses == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn terminate_job_and_wait(job: &TestJob, child: &mut Child) -> (bool, bool, bool) {
    let terminated = unsafe { TerminateJobObject(job.0, 1) != 0 };
    let deadline = Instant::now() + Duration::from_secs(5);
    let reaped = matches!(wait_until(child, deadline), Ok(Some(_)));
    let empty = job_empty_until(job, deadline);
    (terminated, reaped, empty)
}

#[test]
#[ignore = "requires the locally built native worker; runs an isolated GUI subprocess"]
fn native_offline_gui_in_owned_subprocess() {
    let temporary = tempfile::tempdir().unwrap();
    let home = std::env::var_os("USERPROFILE").expect("USERPROFILE is required to locate the installed test compiler");
    let compiler = std::path::PathBuf::from(home).join(".solcx/solc-v0.8.28/solc.exe");
    assert!(compiler.is_file(), "The installed solc 0.8.28 fixture is required; no download is attempted.");
    let isolated_compiler = temporary.path().join(".solcx/solc-v0.8.28/solc.exe");
    std::fs::create_dir_all(isolated_compiler.parent().unwrap()).unwrap();
    std::fs::copy(compiler, isolated_compiler).expect("Could not stage the installed compiler in the test workspace.");
    let job = TestJob::new().unwrap();
    let system_root = std::env::var_os("SystemRoot").expect("SystemRoot is required on Windows");
    let current = std::env::current_exe().unwrap();
    let test_worker = std::env::var_os("CHASM_GUI_TEST_WORKER").map(|path| {
        let profile = current.parent().and_then(|path| path.parent()).unwrap().canonicalize().unwrap();
        let worker = std::path::PathBuf::from(path).canonicalize().expect("test worker missing");
        assert_eq!(worker.parent(), Some(profile.as_path()), "test worker must be in this test target profile");
        assert!(worker.file_name().is_some_and(|name| name.eq_ignore_ascii_case("chasm-native-worker.exe")));
        assert!(worker.is_file());
        worker
    });
    let mut command = Command::new(current);
    command.args(["--ignored", "--exact", "desktop::native_debugger::gui_e2e::gui_child", "--nocapture"])
        .env_clear()
        .env("SystemRoot", &system_root)
        .env("WINDIR", &system_root)
        .env("PATH", std::path::PathBuf::from(&system_root).join("System32"))
        .env("TEMP", temporary.path())
        .env("TMP", temporary.path())
        .env("USERPROFILE", temporary.path())
        .env("HOME", temporary.path())
        .env("APPDATA", temporary.path())
        .env("LOCALAPPDATA", temporary.path())
        .env("CHASM_GUI_TEST_MARKER", temporary.path().join("completed"))
        .env("CHASM_GUI_TEST_ERROR", temporary.path().join("failure"));
    if let Some(worker) = test_worker { command.env("CHASM_GUI_TEST_WORKER", worker); }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().expect("Could not start isolated GUI test.");
    let process = child.as_raw_handle() as _;
    let assigned = unsafe { AssignProcessToJobObject(job.0, process) != 0 };
    if !assigned {
        let killed = child.kill().is_ok();
        let reaped = matches!(wait_until(&mut child, Instant::now() + Duration::from_secs(5)), Ok(Some(_)));
        panic!("Could not contain GUI test process; kill requested={killed}, exit observed={reaped}.");
    }
    let mut child_job = std::ptr::null_mut();
    let duplicated = unsafe {
        DuplicateHandle(GetCurrentProcess(), job.0, process, &mut child_job, 0, 0, DUPLICATE_SAME_ACCESS) != 0
    };
    if !duplicated {
        let (terminated, reaped, empty) = terminate_job_and_wait(&job, &mut child);
        panic!("Could not provide test Job handle; termination requested={terminated}, exit observed={reaped}, job empty={empty}.");
    }
    let released = child.stdin.take().is_some_and(|mut input| input.write_all(&(child_job as usize).to_ne_bytes()).is_ok());
    if !released {
        let (terminated, reaped, empty) = terminate_job_and_wait(&job, &mut child);
        panic!("Could not release contained child; termination requested={terminated}, exit observed={reaped}, job empty={empty}.");
    }
    let status = match wait_until(&mut child, Instant::now() + Duration::from_secs(120)) {
        Ok(Some(status)) => status,
        _ => {
            let (terminated, reaped, empty) = terminate_job_and_wait(&job, &mut child);
            panic!("Isolated GUI test did not exit; termination requested={terminated}, exit observed={reaped}, job empty={empty}.");
        }
    };
    let terminated = unsafe { TerminateJobObject(job.0, 1) != 0 };
    let empty = job_empty_until(&job, Instant::now() + Duration::from_secs(5));
    assert!(terminated && empty, "Test job cleanup unconfirmed: termination requested={terminated}, job empty={empty}.");
    if !status.success() {
        let mut diagnostic = String::new();
        if let Ok(file) = std::fs::File::open(temporary.path().join("failure")) {
            let _ = file.take(512).read_to_string(&mut diagnostic);
        }
        if let Some(phase) = diagnostic.strip_prefix("GUI offline flow failed at phase ").and_then(|n| n.parse::<u8>().ok()) {
            panic!("Isolated GUI test failed at phase {phase}.");
        }
        let message = match diagnostic.as_str() {
            "Could not create test workspace." => "Could not create test workspace.",
            "Native worker path unavailable." => "Native worker path unavailable.",
            "Native worker must be built before this ignored test." => "Native worker must be built before this ignored test.",
            "Offline fixture is unavailable." => "Offline fixture is unavailable.",
            "Could not create test runtime." => "Could not create test runtime.",
            "Could not bind an isolated test listener." => "Could not bind an isolated test listener.",
            "Listener address unavailable." => "Listener address unavailable.",
            "Listener is not loopback." => "Listener is not loopback.",
            "Could not create test window." => "Could not create test window.",
            "Host or Origin validation failed." => "Host or Origin validation failed.",
            "GUI event loop failed." => "GUI event loop failed.",
            "GUI offline flow did not complete." => "GUI offline flow did not complete.",
            "Gateway shutdown was not confirmed." => "Gateway shutdown was not confirmed.",
            _ => "Child exited before reporting a fixture diagnostic.",
        };
        panic!("Isolated GUI test failed: {message}");
    }
    assert!(temporary.path().join("completed").is_file(), "GUI child test did not complete.");
}

#[test]
#[ignore = "invoked only by the isolated GUI subprocess test"]
fn gui_child() {
    let mut encoded_job = [0u8; std::mem::size_of::<usize>()];
    std::io::stdin().read_exact(&mut encoded_job).expect("GUI test requires parent containment.");
    let job = usize::from_ne_bytes(encoded_job) as windows_sys::Win32::Foundation::HANDLE;
    let mut member = 0;
    let contained = !job.is_null() && unsafe { IsProcessInJob(GetCurrentProcess(), job, &mut member) != 0 && member != 0 };
    if !job.is_null() {
        unsafe { CloseHandle(job); }
    }
    assert!(contained, "GUI child is not in the supplied test Job.");
    if let Err(error) = run_gui_child() {
        if let Some(path) = std::env::var_os("CHASM_GUI_TEST_ERROR") {
            let _ = std::fs::OpenOptions::new().write(true).create_new(true).open(path)
                .and_then(|mut file| file.write_all(error.as_bytes()));
        }
        panic!("Offline GUI gateway flow failed.");
    }
    let marker = std::env::var_os("CHASM_GUI_TEST_MARKER").expect("Completion marker missing.");
    std::fs::OpenOptions::new().write(true).create_new(true).open(marker).expect("Could not mark GUI test completion.");
}

fn run_gui_child() -> Result<(), &'static str> {
    let temporary = tempfile::tempdir().map_err(|_| "Could not create test workspace.")?;
    let negotiated_outcome = std::env::var_os("CHASM_GUI_TEST_WORKER").is_some();
    let worker = match std::env::var_os("CHASM_GUI_TEST_WORKER") {
        Some(path) => std::path::PathBuf::from(path),
        None => crate::native_payload::worker().map_err(|_| "Native worker path unavailable.")?,
    };
    if !worker.is_file() {
        return Err("Native worker must be built before this ignored test.");
    }
    let fixture_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("debugger");
    if !fixture_dir.join("examples/web-debugger/source-replay.json").is_file()
        || !fixture_dir.join("examples/web-debugger/build-info.json").is_file()
    {
        return Err("Offline fixture is unavailable.");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|_| "Could not create test runtime.")?;
    let listener = runtime.block_on(async {
        for _ in 0..16 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
            if ![3000, 8545].contains(&listener.local_addr().ok()?.port()) {
                return Some(listener);
            }
        }
        None
    }).ok_or("Could not bind an isolated test listener.")?;
    let address = listener.local_addr().map_err(|_| "Listener address unavailable.")?;
    let authority = super::super::debug_transport::DebuggerAuthority::from_listener(address)
        .ok_or("Listener is not loopback.")?;
    let config = Config {
        workspace: temporary.path().to_path_buf(),
        python: temporary.path().join("no-python"),
        native_worker: Some(worker),
        service_dir: fixture_dir.clone(),
        example: fixture_dir.join("examples/web-debugger/source-replay.json"),
        port: address.port(),
        dev_origin: None,
        providers: Default::default(),
        timeout: Duration::from_secs(30),
        build_info: None,
        reason: None,
        worker_script: None,
        worker_path: Some(temporary.path().to_path_buf()),
    };
    let manager = runtime.block_on(debugger::Manager::new(config));
    let app = axum::Router::new().nest("/api/debugger", debugger::router(manager.clone()));
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let mut server = runtime.spawn(async move {
        axum::serve(listener, app).with_graceful_shutdown(stopped.cancelled_owned()).await
    });
    let security = runtime.block_on(async {
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().ok()?;
        let url = format!("{}/api/debugger/capabilities", authority.base());
        let bad_host = client.get(&url).header("host", "invalid.test").send().await.ok()?.status();
        let bad_origin = client.get(&url).header("host", authority.host()).header("origin", "http://invalid.test").send().await.ok()?.status();
        Some(bad_host == reqwest::StatusCode::FORBIDDEN && bad_origin == reqwest::StatusCode::FORBIDDEN)
    }) == Some(true);

    i_slint_backend_testing::init_integration_test_with_system_time();
    let ui = MainWindow::new().map_err(|_| "Could not create test window.")?;
    let mut desktop = DesktopState::new(temporary.path().to_path_buf(), 1.0);
    desktop.debug_authority = authority;
    desktop.debug_launch_mode = 2;
    desktop.debug_capture_id = "source-demo".into();
    desktop.debug_build_info_id = "source-demo-build".into();
    desktop.rpc.clear();
    let state = Arc::new(Mutex::new(desktop));
    wire(&ui, &state, runtime.handle().clone());
    let stage = Rc::new(Cell::new(0u8));
    let revision = Rc::new(Cell::new(0u64));
    let breakpoint_count = Rc::new(Cell::new(0usize));
    let attempts = Rc::new(Cell::new(0u8));
    let first_session = Rc::new(RefCell::new(None::<(String, u64)>));
    let outcome = Rc::new(RefCell::new(None));
    let deadline = Instant::now() + Duration::from_secs(80);
    let timer = Timer::default();
    let weak = ui.as_weak();
    let tracked = state.clone();
    let phase = stage.clone();
    let observed_revision = revision.clone();
    let original_breakpoints = breakpoint_count.clone();
    let navigation_attempts = attempts.clone();
    let original_session = first_session.clone();
    let finished = outcome.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(25), move || {
        let Some(ui) = weak.upgrade() else {
            *finished.borrow_mut() = Some(false);
            let _ = slint::quit_event_loop();
            return;
        };
        let (current, pending, current_revision, session, has_snapshot, has_location, breaks, has_memory, has_evaluation, has_error, terminal_success) = {
            let state = tracked.lock().unwrap();
            let envelope = state.debug.envelope.as_ref();
            let snapshot = state.debug.snapshot.as_ref();
            (
                state.debug.phase,
                state.debug.pending(),
                envelope.map_or(0, |e| e.revision),
                envelope.map(|e| (e.id.clone(), e.generation)),
                snapshot.is_some(),
                snapshot.is_some_and(|s| breakpoint_location(&s.status).is_some()),
                snapshot.and_then(|s| s.breakpoints.get("breakpoints")).and_then(Value::as_array).map_or(0, Vec::len),
                snapshot.is_some_and(|s| s.panes.memory.is_object()),
                state.debug.result.as_ref().and_then(|r| r.get("evaluation")).is_some_and(Value::is_object),
                envelope.is_some_and(|e| e.error.is_some()),
                snapshot.is_some_and(|s| s.status.pointer("/terminal_outcome/schema").and_then(Value::as_str) == Some("chasm-execution/1")
                    && s.status.pointer("/terminal_outcome/kind").and_then(Value::as_str) == Some("success")),
            )
        };
        if Instant::now() >= deadline || current == Phase::Failed || (!pending && has_error) {
            *finished.borrow_mut() = Some(false);
            let _ = slint::quit_event_loop();
            return;
        }
        let mut submitted = false;
        if phase.get() == 0 && current == Phase::Paused && !pending && has_snapshot {
            *original_session.borrow_mut() = session;
            observed_revision.set(current_revision);
            phase.set(1);
            submitted = true;
            ui.global::<DebugLogic>().invoke_navigate("step_opcode".into());
        } else if phase.get() == 1 && current == Phase::Paused && !pending && current_revision > observed_revision.get() {
            observed_revision.set(current_revision);
            if has_location {
                original_breakpoints.set(breaks);
                phase.set(2);
                submitted = true;
                ui.global::<DebugLogic>().invoke_breakpoint_here();
            } else if navigation_attempts.get() < 8 {
                navigation_attempts.set(navigation_attempts.get() + 1);
                submitted = true;
                ui.global::<DebugLogic>().invoke_navigate("step_line".into());
            } else {
                *finished.borrow_mut() = Some(false);
                let _ = slint::quit_event_loop();
            }
        } else if phase.get() == 2 && current == Phase::Paused && !pending && current_revision > observed_revision.get() {
            if breaks <= original_breakpoints.get() {
                *finished.borrow_mut() = Some(false);
                let _ = slint::quit_event_loop();
                return;
            }
            observed_revision.set(current_revision);
            phase.set(3);
            ui.global::<DebugData>().set_memory_offset("0".into());
            submitted = true;
            ui.global::<DebugLogic>().invoke_read_window();
        } else if phase.get() == 3 && current == Phase::Paused && !pending && current_revision > observed_revision.get() {
            if !has_memory {
                *finished.borrow_mut() = Some(false);
                let _ = slint::quit_event_loop();
                return;
            }
            phase.set(4);
            submitted = true;
            ui.global::<DebugLogic>().invoke_refresh();
        } else if phase.get() == 4 && current == Phase::Paused && !pending && has_snapshot {
            observed_revision.set(current_revision);
            phase.set(5);
            ui.global::<DebugData>().set_evaluate_input("feeBps".into());
            submitted = true;
            ui.global::<DebugLogic>().invoke_evaluate();
        } else if phase.get() == 5 && current == Phase::Paused && !pending && current_revision > observed_revision.get() {
            if !has_evaluation {
                *finished.borrow_mut() = Some(false);
                let _ = slint::quit_event_loop();
                return;
            }
            observed_revision.set(current_revision);
            navigation_attempts.set(0);
            phase.set(6);
            submitted = true;
            ui.global::<DebugLogic>().invoke_navigate("finish".into());
        } else if phase.get() == 6 && !pending && current_revision > observed_revision.get() {
            if current == Phase::Finished {
                if negotiated_outcome && !terminal_success {
                    *finished.borrow_mut() = Some(false);
                    let _ = slint::quit_event_loop();
                    return;
                }
                phase.set(7);
                submitted = true;
                ui.global::<DebugLogic>().invoke_cancel();
            } else if current == Phase::Paused && navigation_attempts.get() < 16 {
                observed_revision.set(current_revision);
                navigation_attempts.set(navigation_attempts.get() + 1);
                submitted = true;
                ui.global::<DebugLogic>().invoke_navigate("continue".into());
            } else {
                *finished.borrow_mut() = Some(false);
                let _ = slint::quit_event_loop();
            }
        } else if phase.get() == 7 && current == Phase::Cancelled && !pending {
            phase.set(8);
            submitted = true;
            ui.global::<DebugLogic>().invoke_start();
        } else if phase.get() == 8 && current == Phase::Paused && !pending && has_snapshot {
            let different_session = session.as_ref().zip(original_session.borrow().as_ref())
                .is_some_and(|(new, old)| new.0 != old.0 && new.1 > old.1);
            if !different_session {
                *finished.borrow_mut() = Some(false);
                let _ = slint::quit_event_loop();
                return;
            }
            phase.set(9);
            submitted = true;
            ui.global::<DebugLogic>().invoke_cancel();
        } else if phase.get() == 9 && current == Phase::Cancelled && !pending {
            *finished.borrow_mut() = Some(true);
            let _ = slint::quit_event_loop();
        }
        if submitted && !tracked.lock().unwrap().debug.pending() {
            *finished.borrow_mut() = Some(false);
            let _ = slint::quit_event_loop();
        }
    });
    ui.global::<DebugLogic>().invoke_start();
    let event_loop_ok = slint::run_event_loop_until_quit().is_ok();
    timer.stop();
    let gui_ok = outcome.borrow().unwrap_or(false);
    let shutdown_ok = runtime.block_on(async {
        let manager_stopped = tokio::time::timeout(Duration::from_secs(7), manager.shutdown()).await.is_ok();
        stop.cancel();
        let server_stopped = match tokio::time::timeout(Duration::from_secs(3), &mut server).await {
            Ok(Ok(Ok(()))) => true,
            _ => { server.abort(); false }
        };
        manager_stopped && server_stopped
    });
    drop(ui);
    runtime.shutdown_timeout(Duration::from_secs(1));
    if !security {
        return Err("Host or Origin validation failed.");
    }
    if !event_loop_ok {
        return Err("GUI event loop failed.");
    }
    if !gui_ok {
        return Err(match stage.get() {
            0 => "GUI offline flow failed at phase 0",
            1 => "GUI offline flow failed at phase 1",
            2 => "GUI offline flow failed at phase 2",
            3 => "GUI offline flow failed at phase 3",
            4 => "GUI offline flow failed at phase 4",
            5 => "GUI offline flow failed at phase 5",
            6 => "GUI offline flow failed at phase 6",
            7 => "GUI offline flow failed at phase 7",
            8 => "GUI offline flow failed at phase 8",
            9 => "GUI offline flow failed at phase 9",
            _ => "GUI offline flow did not complete.",
        });
    }
    if !shutdown_ok {
        return Err("Gateway shutdown was not confirmed.");
    }
    Ok(())
}

#[test]
#[ignore = "requires generated offline P4 capture fixtures"]
fn p4_capture_fixture_preflight() {
    let directory = std::path::PathBuf::from(
        std::env::var_os("CHASM_P4_FIXTURE_DIR").expect("CHASM_P4_FIXTURE_DIR is required"),
    );
    assert!(directory.is_absolute(), "fixture directory must be absolute");
    let directory = directory.canonicalize().expect("fixture directory must exist");
    assert!(directory.is_dir(), "fixture path must be a directory");

    let workspace = tempfile::tempdir().expect("Could not create test workspace.");
    stage_p4_captures(&directory, workspace.path());
}

fn stage_p4_captures(directory: &std::path::Path, workspace: &std::path::Path) {
    let captures = super::super::captures::dir(workspace);
    std::fs::create_dir_all(&captures).expect("Could not create capture directory.");
    for (name, status) in [
        ("revert.json", 0),
        ("invalid.json", 0),
        ("out-of-gas.json", 0),
        ("caught.json", 1),
    ] {
        let path = directory.join(name).canonicalize().expect("P4 capture is missing");
        assert_eq!(path.parent(), Some(directory), "capture must remain in the fixture directory");
        let file = std::fs::File::open(&path).expect("Could not open P4 capture");
        assert!(file.metadata().expect("Could not inspect P4 capture").is_file(), "capture must be a regular file");
        let mut bytes = Vec::new();
        file.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes).expect("Could not read P4 capture");
        assert!(bytes.len() <= 8 * 1024 * 1024, "capture exceeds gateway resource limit");
        std::fs::OpenOptions::new().write(true).create_new(true).open(captures.join(name))
            .and_then(|mut file| file.write_all(&bytes)).expect("Could not stage P4 capture");
        let capture = super::super::captures::read(workspace, name).expect("Invalid P4 capture");
        assert_eq!(capture.pointer("/plan/target_record/receipt/status").and_then(Value::as_u64), Some(status), "unexpected receipt status for {name}");
        assert!(capture["baseline"].is_object() && capture["witness"].is_object(), "missing replay data in {name}");
    }
}

#[test]
#[ignore = "requires generated P4 captures and a locally built native worker; runs an isolated GUI subprocess"]
fn p4_failure_gui_in_owned_subprocess() {
    let directory = std::path::PathBuf::from(
        std::env::var_os("CHASM_P4_FIXTURE_DIR").expect("CHASM_P4_FIXTURE_DIR is required"),
    );
    assert!(directory.is_absolute(), "fixture directory must be absolute");
    let directory = directory.canonicalize().expect("fixture directory must exist");
    assert!(directory.is_dir(), "fixture path must be a directory");
    let temporary = tempfile::tempdir().unwrap();
    stage_p4_captures(&directory, temporary.path());
    let job = TestJob::new().unwrap();
    let system_root = std::env::var_os("SystemRoot").expect("SystemRoot is required on Windows");
    let current = std::env::current_exe().unwrap();
    let test_worker = std::env::var_os("CHASM_GUI_TEST_WORKER").map(|path| {
        let profile = current.parent().and_then(|path| path.parent()).unwrap().canonicalize().unwrap();
        let worker = std::path::PathBuf::from(path).canonicalize().expect("test worker missing");
        assert_eq!(worker.parent(), Some(profile.as_path()), "test worker must be in this test target profile");
        assert!(worker.file_name().is_some_and(|name| name.eq_ignore_ascii_case("chasm-native-worker.exe")));
        assert!(worker.is_file());
        worker
    });
    let mut command = Command::new(current);
    command.args(["--ignored", "--exact", "desktop::native_debugger::gui_e2e::p4_gui_child", "--nocapture"])
        .env_clear()
        .env("SystemRoot", &system_root)
        .env("WINDIR", &system_root)
        .env("PATH", std::path::PathBuf::from(&system_root).join("System32"))
        .env("TEMP", temporary.path())
        .env("TMP", temporary.path())
        .env("USERPROFILE", temporary.path())
        .env("HOME", temporary.path())
        .env("APPDATA", temporary.path())
        .env("LOCALAPPDATA", temporary.path())
        .env("CHASM_P4_FIXTURE_DIR", super::super::captures::dir(temporary.path()))
        .env("CHASM_GUI_TEST_MARKER", temporary.path().join("completed"))
        .env("CHASM_GUI_TEST_ERROR", temporary.path().join("failure"));
    if let Some(worker) = test_worker { command.env("CHASM_GUI_TEST_WORKER", worker); }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().expect("Could not start isolated P4 GUI test.");
    let process = child.as_raw_handle() as _;
    if unsafe { AssignProcessToJobObject(job.0, process) == 0 } {
        let killed = child.kill().is_ok();
        let reaped = matches!(wait_until(&mut child, Instant::now() + Duration::from_secs(5)), Ok(Some(_)));
        panic!("Could not contain P4 GUI test process; kill requested={killed}, exit observed={reaped}.");
    }
    let mut child_job = std::ptr::null_mut();
    if unsafe { DuplicateHandle(GetCurrentProcess(), job.0, process, &mut child_job, 0, 0, DUPLICATE_SAME_ACCESS) == 0 } {
        let (terminated, reaped, empty) = terminate_job_and_wait(&job, &mut child);
        panic!("Could not provide test Job handle; termination requested={terminated}, exit observed={reaped}, job empty={empty}.");
    }
    let released = child.stdin.take().is_some_and(|mut input| input.write_all(&(child_job as usize).to_ne_bytes()).is_ok());
    if !released {
        let (terminated, reaped, empty) = terminate_job_and_wait(&job, &mut child);
        panic!("Could not release contained child; termination requested={terminated}, exit observed={reaped}, job empty={empty}.");
    }
    let status = match wait_until(&mut child, Instant::now() + Duration::from_secs(240)) {
        Ok(Some(status)) => status,
        _ => {
            let (terminated, reaped, empty) = terminate_job_and_wait(&job, &mut child);
            panic!("P4 GUI test did not exit; termination requested={terminated}, exit observed={reaped}, job empty={empty}.");
        }
    };
    let terminated = unsafe { TerminateJobObject(job.0, 1) != 0 };
    let empty = job_empty_until(&job, Instant::now() + Duration::from_secs(5));
    assert!(terminated && empty, "Test job cleanup unconfirmed: termination requested={terminated}, job empty={empty}.");
    if !status.success() {
        let mut diagnostic = String::new();
        if let Ok(file) = std::fs::File::open(temporary.path().join("failure")) {
            let _ = file.take(512).read_to_string(&mut diagnostic);
        }
        // Child emits only test-owned phase numbers, not worker or fixture contents.
        if diagnostic.bytes().all(|b| b.is_ascii_digit() || b == b':') && !diagnostic.is_empty() {
            panic!("P4 GUI child failed at case:phase {diagnostic}.");
        }
        panic!("P4 GUI child failed before reporting a phase.");
    }
    assert!(temporary.path().join("completed").is_file(), "P4 GUI child did not complete.");
}

#[test]
#[ignore = "invoked only by the isolated P4 GUI subprocess test"]
fn p4_gui_child() {
    let mut encoded_job = [0u8; std::mem::size_of::<usize>()];
    std::io::stdin().read_exact(&mut encoded_job).expect("P4 GUI test requires parent containment.");
    let job = usize::from_ne_bytes(encoded_job) as windows_sys::Win32::Foundation::HANDLE;
    let mut member = 0;
    let contained = !job.is_null() && unsafe { IsProcessInJob(GetCurrentProcess(), job, &mut member) != 0 && member != 0 };
    if !job.is_null() { unsafe { CloseHandle(job); } }
    assert!(contained, "P4 GUI child is not in the supplied test Job.");
    if let Err(error) = run_p4_gui_child() {
        if let Some(path) = std::env::var_os("CHASM_GUI_TEST_ERROR") {
            let _ = std::fs::OpenOptions::new().write(true).create_new(true).open(path)
                .and_then(|mut file| file.write_all(error.as_bytes()));
        }
        panic!("P4 GUI flow failed.");
    }
    let marker = std::env::var_os("CHASM_GUI_TEST_MARKER").expect("Completion marker missing.");
    std::fs::OpenOptions::new().write(true).create_new(true).open(marker).expect("Could not mark P4 GUI completion.");
}

fn run_p4_gui_child() -> Result<(), String> {
    let temporary = tempfile::tempdir().map_err(|_| "0:90".to_string())?;
    let fixture_dir = std::path::PathBuf::from(std::env::var_os("CHASM_P4_FIXTURE_DIR").ok_or("0:91")?);
    if !fixture_dir.is_absolute() { return Err("0:91".into()); }
    let fixture_dir = fixture_dir.canonicalize().map_err(|_| "0:91")?;
    stage_p4_captures(&fixture_dir, temporary.path());
    let worker = match std::env::var_os("CHASM_GUI_TEST_WORKER") {
        Some(path) => std::path::PathBuf::from(path),
        None => crate::native_payload::worker().map_err(|_| "0:92")?,
    };
    if !worker.is_file() { return Err("0:92".into()); }
    let service_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("debugger");
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()
        .map_err(|_| "0:93")?;
    let listener = runtime.block_on(async {
        for _ in 0..16 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
            if ![3000, 8545].contains(&listener.local_addr().ok()?.port()) { return Some(listener); }
        }
        None
    }).ok_or("0:94")?;
    let address = listener.local_addr().map_err(|_| "0:94")?;
    let authority = super::super::debug_transport::DebuggerAuthority::from_listener(address).ok_or("0:94")?;
    let config = Config {
        workspace: temporary.path().to_path_buf(),
        python: temporary.path().join("no-python"),
        native_worker: Some(worker),
        service_dir: service_dir.clone(),
        example: service_dir.join("examples/web-debugger/source-replay.json"),
        port: address.port(),
        dev_origin: None,
        providers: Default::default(),
        timeout: Duration::from_secs(30),
        build_info: None,
        reason: None,
        worker_script: None,
        worker_path: Some(temporary.path().to_path_buf()),
    };
    let manager = runtime.block_on(debugger::Manager::new(config));
    let app = axum::Router::new().nest("/api/debugger", debugger::router(manager.clone()));
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let mut server = runtime.spawn(async move {
        axum::serve(listener, app).with_graceful_shutdown(stopped.cancelled_owned()).await
    });
    let security = runtime.block_on(async {
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().ok()?;
        let url = format!("{}/api/debugger/capabilities", authority.base());
        let bad_host = client.get(&url).header("host", "invalid.test").send().await.ok()?.status();
        let bad_origin = client.get(&url).header("host", authority.host()).header("origin", "http://invalid.test").send().await.ok()?.status();
        Some(bad_host == reqwest::StatusCode::FORBIDDEN && bad_origin == reqwest::StatusCode::FORBIDDEN)
    }) == Some(true);

    i_slint_backend_testing::init_integration_test_with_system_time();
    let ui = MainWindow::new().map_err(|_| "0:95")?;
    let mut desktop = DesktopState::new(temporary.path().to_path_buf(), 1.0);
    desktop.debug_authority = authority;
    desktop.debug_launch_mode = 2;
    desktop.debug_build_info_id.clear();
    desktop.rpc.clear();
    let state = Arc::new(Mutex::new(desktop));
    wire(&ui, &state, runtime.handle().clone());
    let case = Rc::new(Cell::new(0usize));
    let stage = Rc::new(Cell::new(0u8));
    let revision = Rc::new(Cell::new(0u64));
    let attempts = Rc::new(Cell::new(0u8));
    let last_session = Rc::new(RefCell::new(None::<(String, u64)>));
    let outcome = Rc::new(RefCell::new(None::<bool>));
    let deadline = Instant::now() + Duration::from_secs(200);
    let timer = Timer::default();
    let weak = ui.as_weak();
    let tracked = state.clone();
    let current_case = case.clone();
    let phase = stage.clone();
    let last_revision = revision.clone();
    let navigation_attempts = attempts.clone();
    let previous_session = last_session.clone();
    let finished = outcome.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(25), move || {
        let Some(ui) = weak.upgrade() else {
            *finished.borrow_mut() = Some(false);
            let _ = slint::quit_event_loop();
            return;
        };
        let cases = [
            ("revert.json", "revert", None, None, "EVM outcome: reverted"),
            ("invalid.json", "halt", Some("invalid_opcode"), None, "EVM outcome: invalid opcode"),
            ("out-of-gas.json", "halt", Some("out_of_gas"), Some("basic"), "EVM outcome: out of gas"),
            ("caught.json", "success", None, None, "EVM outcome: success"),
        ];
        let (name, kind, halt, oog, label) = cases[current_case.get()];
        let (current, pending, current_revision, session, capture_status, terminal, has_error) = {
            let state = tracked.lock().unwrap();
            let envelope = state.debug.envelope.as_ref();
            (
                state.debug.phase,
                state.debug.pending(),
                envelope.map_or(0, |e| e.revision),
                envelope.map(|e| (e.id.clone(), e.generation)),
                state.debug_capture_status.clone(),
                envelope.and_then(|e| e.snapshot.as_ref()).map(|s| s.status.clone()),
                envelope.is_some_and(|e| e.error.is_some()),
            )
        };
        let fail = || {
            *finished.borrow_mut() = Some(false);
            let _ = slint::quit_event_loop();
        };
        if Instant::now() >= deadline || current == Phase::Failed || (!pending && has_error) {
            fail();
            return;
        }
        let mut submitted = false;
        match phase.get() {
            0 => {
                phase.set(1);
                ui.global::<DebugLogic>().invoke_open_capture(name.into());
            }
            1 if capture_status == format!("{name} is ready. Press Start offline capture.") => {
                phase.set(2);
                last_revision.set(0);
                navigation_attempts.set(0);
                submitted = true;
                ui.global::<DebugLogic>().invoke_start();
            }
            1 if capture_status.starts_with("Could not open ") => fail(),
            2 if !pending && current == Phase::Finished => {
                phase.set(3);
            }
            2 if !pending && current == Phase::Paused
                && (navigation_attempts.get() == 0 || current_revision > last_revision.get()) => {
                if navigation_attempts.get() >= 32 {
                    fail();
                    return;
                }
                last_revision.set(current_revision);
                navigation_attempts.set(navigation_attempts.get() + 1);
                submitted = true;
                ui.global::<DebugLogic>().invoke_navigate("continue".into());
            }
            3 => {
                let correct_session = session.as_ref().is_some_and(|new| previous_session.borrow().as_ref()
                    .is_none_or(|old| new.0 != old.0 && new.1 > old.1));
                let correct_terminal = terminal.as_ref().is_some_and(|status| {
                    let detail = &status["terminal_outcome"];
                    status["finished"] == true
                        && detail["schema"] == "chasm-execution/1"
                        && detail["kind"] == kind
                        && detail.get("halt_reason") == Some(&json!(halt))
                        && detail.get("out_of_gas") == Some(&json!(oog))
                });
                // The previous timer tick observed Finished; delivery has already painted DebugData.
                if !correct_session || !correct_terminal || ui.global::<DebugData>().get_outcome().as_str() != label {
                    fail();
                    return;
                }
                *previous_session.borrow_mut() = session;
                phase.set(4);
                submitted = true;
                ui.global::<DebugLogic>().invoke_cancel();
            }
            4 if current == Phase::Cancelled && !pending => {
                if current_case.get() + 1 == cases.len() {
                    *finished.borrow_mut() = Some(true);
                    let _ = slint::quit_event_loop();
                } else {
                    current_case.set(current_case.get() + 1);
                    phase.set(0);
                }
            }
            _ => {}
        }
        if submitted && !tracked.lock().unwrap().debug.pending() { fail(); }
    });
    let event_loop_ok = slint::run_event_loop_until_quit().is_ok();
    timer.stop();
    let gui_ok = outcome.borrow().unwrap_or(false);
    let shutdown_ok = runtime.block_on(async {
        let manager_stopped = tokio::time::timeout(Duration::from_secs(7), manager.shutdown()).await.is_ok();
        stop.cancel();
        let server_stopped = match tokio::time::timeout(Duration::from_secs(3), &mut server).await {
            Ok(Ok(Ok(()))) => true,
            _ => { server.abort(); false }
        };
        manager_stopped && server_stopped
    });
    drop(ui);
    runtime.shutdown_timeout(Duration::from_secs(1));
    if !security { return Err("0:96".into()); }
    if !event_loop_ok { return Err("0:97".into()); }
    if !gui_ok { return Err(format!("{}:{}", case.get(), stage.get())); }
    if !shutdown_ok { return Err("0:98".into()); }
    Ok(())
}
