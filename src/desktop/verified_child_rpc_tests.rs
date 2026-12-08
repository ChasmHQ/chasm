use super::*;

fn address(port: u16) -> SocketAddrV4 { SocketAddrV4::new(Ipv4Addr::LOCALHOST, port) }

#[test]
fn submission_timeout_or_revocation_before_write_is_not_submitted() {
    for _ in ["timeout", "revocation"] {
        let mut state = SubmissionState::new();
        assert_eq!(state.interrupt(), SubmissionStatus::NotSubmitted);
        assert!(!state.begin_write());
        assert!(!state.accept_verified_response());
        assert_eq!(state.interrupt(), SubmissionStatus::NotSubmitted);
    }
}

#[test]
fn submission_timeout_or_revocation_after_write_has_unknown_outcome() {
    for _ in ["timeout", "revocation"] {
        let mut state = SubmissionState::new();
        assert!(state.begin_write());
        assert!(!state.begin_write());
        assert_eq!(state.interrupt(), SubmissionStatus::OutcomeUnknown);
        assert!(!state.accept_verified_response());
        assert!(!state.begin_write());
        assert_eq!(state.interrupt(), SubmissionStatus::OutcomeUnknown);
    }
}

#[tokio::test]
async fn deadline_drops_a_pending_synthetic_future() {
    struct DropFlag<'a>(&'a std::cell::Cell<bool>);
    impl Drop for DropFlag<'_> {
        fn drop(&mut self) { self.0.set(true); }
    }
    let started = std::cell::Cell::new(false);
    let dropped = std::cell::Cell::new(false);
    let guard = DropFlag(&dropped);
    let started_ref = &started;
    let call = async move {
        let _guard = guard;
        std::future::pending::<()>().await;
        started_ref.set(true);
        Ok::<(), &'static str>(())
    };
    assert_eq!(within_deadline(Duration::ZERO, call).await, Err("Child RPC deadline exceeded."));
    assert!(dropped.get());
    assert!(!started.get());
}

#[test]
fn submission_accepts_only_a_verified_response_after_write() {
    let mut state = SubmissionState::new();
    assert!(!state.accept_verified_response());
    assert!(state.begin_write());
    assert!(state.accept_verified_response());
    assert!(!state.accept_verified_response());
    assert!(!state.begin_write());
    assert_eq!(state.interrupt(), SubmissionStatus::ResponseVerified);
}

#[test]
fn replay_rpc_allows_only_explicit_read_only_methods() {
    for method in ["eth_chainId", "eth_getCode", "eth_getStorageAt", "eth_call", "debug_traceCall", "debug_traceTransaction"] {
        assert!(is_read_only_method(method), "expected read-only method: {method}");
    }
    for method in ["eth_sendTransaction", "eth_sendRawTransaction", "anvil_setBalance", "evm_mine", "debug_setHead", "ETH_CALL", ""] {
        assert!(!is_read_only_method(method), "must reject mutation or unknown method: {method}");
    }
}

#[test]
fn revocation_serializes_with_verified_write_attempts() {
    use std::{sync::mpsc, thread};
    let node = OwnedNode::from_child_handle(0, 0);
    let (events, observed) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let writing_node = node.clone();
    let writing_events = events.clone();
    let writer = thread::spawn(move || {
        with_active_write(&writing_node, || {
            writing_events.send("started").unwrap();
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            writing_events.send("write complete").unwrap();
        }).unwrap();
    });
    assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), "started");
    let revoking_node = node.clone();
    let revoking_events = events.clone();
    let revoker = thread::spawn(move || {
        revoking_events.send("revoke requested").unwrap();
        revoking_node.revoke();
        revoking_events.send("revoked").unwrap();
    });
    assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), "revoke requested");
    release.send(()).unwrap();
    assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), "write complete");
    assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), "revoked");
    writer.join().unwrap();
    revoker.join().unwrap();
    assert_eq!(with_active_write::<()>(&node, || panic!("revoked write must not run")), Err("Child RPC capability unavailable."));
}

#[test]
fn revoked_generation_stays_revoked_when_a_new_capability_is_created() {
    // The gate is tested without opening a listener or issuing RPC requests.
    let old = OwnedNode::from_child_handle(0, 0);
    let old_clone = old.clone();
    assert_eq!(with_active_write(&old, || 1), Ok(1));
    old.revoke();

    let new = OwnedNode::from_child_handle(0, 0);
    assert_eq!(with_active_write(&new, || 2), Ok(2));
    assert_eq!(with_active_write::<()>(&old_clone, || panic!("old generation must remain revoked")), Err("Child RPC capability unavailable."));
    old_clone.revoke();
    assert_eq!(with_active_write(&new, || 3), Ok(3));
    new.revoke();
    assert_eq!(with_active_write::<()>(&new, || panic!("new generation must be revoked")), Err("Child RPC capability unavailable."));
}

#[test]
fn late_response_requires_a_live_child_and_unrevoked_capability() {
    let node = OwnedNode::from_child_handle(0, 0);
    assert_eq!(with_live_child_response(&node, || false, json!(1)), Err("Child RPC receiver could not be verified."));
    assert_eq!(with_live_child_response(&node, || true, json!(1)), Err("Child RPC receiver could not be verified."));
    node.revoke();
    assert_eq!(with_live_child_response(&node, || panic!("revoked response must not be inspected"), json!(1)),
        Err("Child RPC capability unavailable."));
}

#[test]
fn receiver_requires_unique_established_reverse_tuple_and_owner() {
    let client = address(40000);
    let server = address(8545);
    let row = ReceiverRow { local: server, remote: client, pid: 42, established: true };
    assert!(receiver_matches(&[row], 42, client, server));
    assert!(!receiver_matches(&[row], 43, client, server));
    assert!(!receiver_matches(&[row], 42, address(40001), server));
    assert!(!receiver_matches(&[row], 42, client, address(8546)));
    assert!(!receiver_matches(&[ReceiverRow { established: false, ..row }], 42, client, server));
    assert!(!receiver_matches(&[row, row], 42, client, server));
    assert!(!receiver_matches(&[row, ReceiverRow { established: false, ..row }], 42, client, server));
    assert!(!receiver_matches(&[row, ReceiverRow { pid: 43, ..row }], 42, client, server));
    assert!(!receiver_matches(&[row], 0, client, server));
    assert!(!receiver_matches(&[row], 42, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 40000), server));
    assert!(!receiver_matches(&[row], 42, client, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 8545)));
    assert!(!receiver_matches(&[row], 42, address(0), server));
    assert!(!receiver_matches(&[row], 42, client, address(0)));
}

#[test]
fn response_parser_requires_exact_bounded_framing_and_envelope() {
    let body = br#"{"jsonrpc":"2.0","id":1,"result":true}"#;
    let mut response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    response.extend_from_slice(body);
    assert_eq!(parse_response(&response).unwrap(), json!(true));
    response.push(b' ');
    assert!(parse_response(&response).is_err());
    assert!(parse_response(b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n").is_err());
    assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n").is_err());
    assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n").is_err());
    assert!(parse_response(&vec![b'x'; MAX_HEADER + 4]).is_err());
}

#[test]
fn content_length_response_rejects_duplicate_json_keys_recursively() {
    for body in [
        &br#"{"jsonrpc":"2.0","id":1,"id":1,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":2,"id":1,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"id":2,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":2,"\u0069d":1,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"result":{"items":[{"key":1,"key":2}]}}"#[..],
    ] {
        let mut wire = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        wire.extend_from_slice(body);
        assert_eq!(parse_response(&wire), Err("Invalid child RPC JSON."), "accepted {body:?}");
    }
    let body = br#"{"jsonrpc":"2.0","id":1,"result":{"items":[{"key":1},{"key":2}]}}"#;
    let mut wire = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    wire.extend_from_slice(body);
    assert_eq!(parse_response(&wire), Ok(json!({"items":[{"key":1},{"key":2}]})));
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        os::windows::io::AsRawHandle,
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        sync::atomic::AtomicBool,
        time::Instant,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS},
        System::{
            JobObjects::{AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicAccountingInformation,
                JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE},
            Threading::GetCurrentProcess,
        },
    };

    const LIMIT: Duration = Duration::from_secs(8);
    const CHILD_TEST: &str = "desktop::owned_node::verified_child_rpc::tests::windows::rpc_child";

    struct Server {
        child: Child,
        job: windows_sys::Win32::Foundation::HANDLE,
        dir: tempfile::TempDir,
        port: u16,
    }

    fn wait_file(path: &Path) -> Vec<u8> {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Ok(bytes) = fs::read(path) {
                if !bytes.is_empty() { return bytes; }
            }
            assert!(Instant::now() < deadline, "timed out waiting for child observation");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_child(child: &mut Child) -> bool {
        let deadline = Instant::now() + LIMIT;
        loop {
            if child.try_wait().ok().flatten().is_some() { return true; }
            if Instant::now() >= deadline { return false; }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    impl Server {
        fn start(response: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            assert!(!job.is_null());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if unsafe { SetInformationJobObject(job, JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32) } == 0 {
                unsafe { CloseHandle(job); }
                panic!("could not configure test job");
            }
            let system_root = std::env::var_os("SystemRoot").expect("SystemRoot required");
            let spawned = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", CHILD_TEST, "--nocapture"])
                .env_clear()
                .env("SystemRoot", &system_root)
                .env("WINDIR", &system_root)
                .env("PATH", PathBuf::from(&system_root).join("System32"))
                .env("TEMP", dir.path()).env("TMP", dir.path())
                .env("HOME", dir.path()).env("USERPROFILE", dir.path())
                .env("APPDATA", dir.path()).env("LOCALAPPDATA", dir.path())
                .env("RPC_TEST_DIR", dir.path()).env("RPC_TEST_RESPONSE", response)
                .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            let mut child = match spawned {
                Ok(child) => child,
                Err(error) => { unsafe { CloseHandle(job); } panic!("child spawn failed: {error}"); }
            };
            if unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } == 0 {
                let _ = child.kill();
                let exited = wait_child(&mut child);
                unsafe { CloseHandle(job); }
                assert!(exited, "unassigned child did not exit");
                panic!("could not assign child to test job");
            }
            let mut server = Self { child, job, dir, port: 0 };
            server.child.stdin.take().unwrap().write_all(b"start").unwrap();
            let bytes = wait_file(&server.dir.path().join("port"));
            server.port = std::str::from_utf8(&bytes).unwrap().parse().unwrap();
            assert_ne!(server.port, 0);
            server
        }

        fn duplicate(&self) -> usize {
            let process = unsafe { GetCurrentProcess() };
            let mut duplicate = std::ptr::null_mut();
            assert_ne!(unsafe { DuplicateHandle(process, self.child.as_raw_handle(), process,
                &mut duplicate, 0, 0, DUPLICATE_SAME_ACCESS) }, 0);
            duplicate as usize
        }

        fn node(&self) -> Arc<OwnedNode> {
            OwnedNode::from_ephemeral_child_handle(self.duplicate(), self.port).unwrap()
        }

        fn observation(&self, index: usize) -> usize {
            let bytes = wait_file(&self.dir.path().join(format!("observation-{index}")));
            std::str::from_utf8(&bytes).unwrap().parse().unwrap()
        }

        fn metadata(&self, index: usize) -> String {
            String::from_utf8_lossy(&wait_file(&self.dir.path().join(format!("metadata-{index}")))).into_owned()
        }

        fn stop(&mut self) {
            assert_ne!(unsafe { TerminateJobObject(self.job, 1) }, 0);
            assert!(wait_child(&mut self.child), "test child did not exit");
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let terminated = unsafe { TerminateJobObject(self.job, 1) != 0 };
            let exited = wait_child(&mut self.child);
            let closed = unsafe { CloseHandle(self.job) != 0 };
            if !std::thread::panicking() {
                assert!(terminated && exited && closed, "test job cleanup failed");
            }
        }
    }

    fn call(node: Arc<OwnedNode>) -> Result<Value, &'static str> {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            tokio::time::timeout(LIMIT, VerifiedChildRpc::new(node).call("eth_chainId", json!([])))
                .await.expect("transport exceeded test deadline")
        })
    }

    #[test]
    fn owned_receiver_accepts_and_wrong_receiver_gets_no_http_bytes() {
        let server = Server::start("valid");
        let other = Server::start("valid");
        assert_eq!(call(server.node()).unwrap(), json!("0x1"));
        assert!(server.observation(0) > 0);
        let wrong = Arc::new(OwnedNode { active: AtomicBool::new(true), handle: other.duplicate(),
            port: server.port, ephemeral: true, write_gate: std::sync::Mutex::new(()) });
        assert_eq!(call(wrong), Err("Child RPC receiver could not be verified."));
        assert_eq!(server.observation(1), 0);
    }

    #[test]
    fn revocation_and_exited_child_prevent_reconnection() {
        let mut server = Server::start("valid");
        let node = server.node();
        let response = call(node.clone());
        let received = server.observation(0);
        assert_eq!(response, Ok(json!("0x1")), "test server received {received} request bytes");
        assert!(received > 0);
        node.revoke();
        assert_eq!(call(node.clone()), Err("Child RPC capability unavailable."));
        assert!(!server.dir.path().join("observation-1").exists());
        let other = Server::start("valid");
        let exited = Arc::new(OwnedNode { active: AtomicBool::new(true), handle: server.duplicate(),
            port: other.port, ephemeral: true, write_gate: std::sync::Mutex::new(()) });
        server.stop();
        assert_eq!(call(exited.clone()), Err("Child RPC receiver could not be verified."));
        assert_eq!(other.observation(0), 0);
        assert_eq!(call(exited), Err("Child RPC receiver could not be verified."));
        assert_eq!(other.observation(1), 0);
    }

    #[test]
    fn revoked_capability_rejects_a_late_response() {
        let server = Server::start("held");
        let node = server.node();
        let calling = node.clone();
        let worker = std::thread::spawn(move || call(calling));
        assert!(server.observation(0) > 0, "unexpected first connection: {}", server.metadata(0));
        node.revoke();
        fs::write(server.dir.path().join("release-response"), b"release").unwrap();
        assert_eq!(worker.join().unwrap(), Err("Child RPC capability unavailable."));
    }

    #[test]
    fn live_child_without_its_port_zero_listener_cannot_supply_a_late_response() {
        let mut server = Server::start("listener-lost");
        let node = server.node();
        assert!(node.valid());
        let calling = node.clone();
        let worker = std::thread::spawn(move || call(calling));
        assert!(server.observation(0) > 0, "request was not received: {}", server.metadata(0));
        wait_file(&server.dir.path().join("listener-closed"));
        assert!(!node.valid(), "closed listener must revoke endpoint ownership");
        fs::write(server.dir.path().join("release-response"), b"release").unwrap();
        wait_file(&server.dir.path().join("response-sent"));
        let result = worker.join().unwrap();
        assert!(server.child.try_wait().unwrap().is_none(), "child exited before response acceptance");
        assert_eq!(result, Err("Child RPC receiver could not be verified."));
        fs::write(server.dir.path().join("release-child"), b"release").unwrap();
    }

    #[test]
    fn invalid_http_framing_is_rejected_over_verified_socket() {
        for response in ["duplicate-length", "trailing", "chunked"] {
            let server = Server::start(response);
            let result = call(server.node());
            assert!(result.is_err(), "malformed fixture {response} was accepted");
            let received = server.observation(0);
            assert!(received > 0, "malformed fixture {response} received {received} request bytes: {result:?}; {}", server.metadata(0));
        }
    }

    const ANVIL_CHILD_TEST: &str = "desktop::owned_node::verified_child_rpc::tests::windows::anvil_rpc_child";
    const ANVIL_TEST_LIMIT: Duration = Duration::from_secs(50);

    // Closing the outer job also kills an Anvil that is still in its nested job.
    struct AnvilTestJob {
        handle: windows_sys::Win32::Foundation::HANDLE,
        child: Option<Child>,
        assigned: bool,
    }

    impl Drop for AnvilTestJob {
        fn drop(&mut self) {
            let terminated = if self.assigned {
                unsafe { TerminateJobObject(self.handle, 1) != 0 }
            } else if let Some(child) = self.child.as_mut() {
                child.try_wait().ok().flatten().is_some() || child.kill().is_ok()
            } else {
                true
            };
            let exited = self.child.as_mut().is_none_or(wait_child);
            let deadline = Instant::now() + LIMIT;
            let empty = loop {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
                let queried = unsafe { QueryInformationJobObject(self.handle, JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32, std::ptr::null_mut()) != 0 };
                if !queried { break false; }
                if info.ActiveProcesses == 0 { break true; }
                if Instant::now() >= deadline { break false; }
                std::thread::sleep(Duration::from_millis(10));
            };
            let closed = unsafe { CloseHandle(self.handle) != 0 };
            if !(terminated && exited && empty && closed) {
                eprintln!("test Anvil cleanup unconfirmed");
                if !std::thread::panicking() { panic!("test Anvil cleanup unconfirmed"); }
            }
        }
    }

    #[test]
    #[ignore = "explicit opt-in: starts the trusted TEST_ANVIL_EXE in a contained local fixture"]
    fn installed_anvil_supports_verified_eth_chain_id() {
        let executable = PathBuf::from(std::env::var_os("TEST_ANVIL_EXE").expect("set TEST_ANVIL_EXE to a trusted local anvil.exe"));
        crate::anvil::AnvilNode::validate_test_executable(&executable).expect("invalid test Anvil path");
        let dir = tempfile::tempdir().unwrap();
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        assert!(!handle.is_null(), "could not create test job");
        let mut job = AnvilTestJob { handle, child: None, assigned: false };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        assert_ne!(unsafe { SetInformationJobObject(handle, JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32) }, 0, "could not configure test job");
        let system_root = std::env::var_os("SystemRoot").expect("SystemRoot required");
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", ANVIL_CHILD_TEST])
            .current_dir(dir.path())
            .env_clear()
            .env("SystemRoot", &system_root).env("WINDIR", &system_root)
            .env("PATH", PathBuf::from(&system_root).join("System32"))
            .env("TEMP", dir.path()).env("TMP", dir.path())
            .env("HOME", dir.path()).env("USERPROFILE", dir.path())
            .env("APPDATA", dir.path()).env("LOCALAPPDATA", dir.path())
            .env("TEST_ANVIL_EXE", &executable).env("ANVIL_RPC_TEST_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().expect("could not spawn test child");
        job.child = Some(child);
        let child = job.child.as_mut().unwrap();
        assert_ne!(unsafe { AssignProcessToJobObject(handle, child.as_raw_handle()) }, 0,
            "could not assign test child to outer job");
        job.assigned = true;
        // The child cannot start Anvil until this byte arrives after assignment.
        child.stdin.take().unwrap().write_all(b"start").expect("could not release test child");
        let deadline = Instant::now() + ANVIL_TEST_LIMIT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("could not inspect test child") { break status; }
            assert!(Instant::now() < deadline, "Anvil test child timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        let result = fs::read_to_string(dir.path().join("anvil-result")).unwrap_or_default();
        assert!(status.success() && result == "ok", "Anvil verified RPC test failed: {result}");
    }

    #[test]
    #[ignore = "child entry point, released only after parent job assignment"]
    fn anvil_rpc_child() {
        let dir = PathBuf::from(std::env::var_os("ANVIL_RPC_TEST_DIR").expect("child marker required"));
        let executable = PathBuf::from(std::env::var_os("TEST_ANVIL_EXE").expect("test executable required"));
        let mut release = [0u8; 5];
        std::io::stdin().read_exact(&mut release).unwrap();
        assert_eq!(&release, b"start");
        let mut in_job = 0;
        assert_ne!(unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_job) }, 0);
        assert_ne!(in_job, 0, "test child must be in a job before spawning Anvil");
        let mut anvil = crate::anvil::AnvilNode::new_silent(0);
        anvil.use_test_executable(&executable).expect("invalid test Anvil path");
        anvil.start().expect("could not start isolated Anvil fixture");
        let capability = OwnedNode::from_ephemeral_child_handle(
            anvil.duplicate_process_handle().expect("could not duplicate Anvil handle"), anvil.port(),
        ).expect("Anvil listener ownership check failed");
        let result = call(capability);
        let valid = result.as_ref().ok().and_then(Value::as_str).is_some_and(|value| {
            value.strip_prefix("0x").is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        });
        let report = match result {
            Ok(_) if valid => "ok",
            Ok(_) => "invalid chain ID",
            Err(error) => error,
        };
        anvil.stop().expect("Anvil child and job cleanup not confirmed");
        publish(&dir, "anvil-result", report.to_string());
        assert!(valid, "verified Anvil RPC failed");
    }

    fn publish(dir: &Path, name: &str, value: String) {
        let pending = dir.join(format!("{name}.pending"));
        fs::write(&pending, value).unwrap();
        fs::rename(pending, dir.join(name)).unwrap();
    }

    #[test]
    #[ignore = "child entry point, started only inside the test-owned job"]
    fn rpc_child() {
        let dir = PathBuf::from(std::env::var_os("RPC_TEST_DIR").expect("child marker"));
        let response = std::env::var("RPC_TEST_RESPONSE").unwrap();
        let mut release = [0u8; 5];
        std::io::stdin().read_exact(&mut release).unwrap();
        assert_eq!(&release, b"start");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        publish(&dir, "port", listener.local_addr().unwrap().port().to_string());
        let mut listener = Some(listener);
        let deadline = Instant::now() + Duration::from_secs(25);
        let mut index = 0;
        while Instant::now() < deadline {
            let (mut stream, peer) = match listener.as_ref().unwrap().accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => panic!("accept failed: {error}"),
            };
            // The nonblocking listener can yield a nonblocking accepted socket on Windows.
            // Use the read deadline rather than treating the first WouldBlock as EOF.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            let reason = loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break "eof".to_string(),
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                    Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::ConnectionReset) => break format!("{:?} ({:?})", error.kind(), error.raw_os_error()),
                    Err(error) => panic!("read failed: {error}"),
                }
                if request.len() > MAX_REQUEST + MAX_HEADER { break "request too large".to_string(); }
                if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length = headers.lines().find_map(|line| line.strip_prefix("Content-Length: "))
                        .and_then(|value| value.trim().parse::<usize>().ok());
                    if length.is_some_and(|length| request.len() >= end + 4 + length) { break "complete".to_string(); }
                }
            };
            publish(&dir, &format!("metadata-{index}"), format!("peer port {}; {reason}; request bytes {}", peer.port(), request.len()));
            publish(&dir, &format!("observation-{index}"), request.len().to_string());
            index += 1;
            if request.is_empty() { continue; }
            if response == "listener-lost" {
                drop(listener.take());
                publish(&dir, "listener-closed", "yes".into());
            }
            if response == "held" || response == "listener-lost" {
                wait_file(&dir.join("release-response"));
            }
            let body = br#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#;
            let headers = match response.as_str() {
                "duplicate-length" => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Length: {}\r\n\r\n", body.len(), body.len()),
                "chunked" => format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n", body.len()),
                _ => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()),
            };
            let _ = stream.write_all(headers.as_bytes());
            let _ = stream.write_all(body);
            if response == "trailing" { let _ = stream.write_all(b" "); }
            if response == "listener-lost" {
                drop(stream);
                publish(&dir, "response-sent", "yes".into());
                wait_file(&dir.join("release-child"));
                return;
            }
        }
    }
}
