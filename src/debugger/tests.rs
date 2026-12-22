use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, Request},
};
use std::time::Duration;
use tower::ServiceExt;

struct Harness {
    manager: Arc<Manager>,
    app: Router,
    cookie: String,
    csrf: String,
    _dir: tempfile::TempDir,
    script: PathBuf,
}
impl Harness {
    async fn new(timeout: Duration) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock_worker.py");
        std::fs::write(&script, include_str!("mock_worker.py")).unwrap();
        let mut config = Config::new(dir.path().to_path_buf(), None, None, None);
        config.native_worker = None; // This fixture exercises the explicitly selected legacy worker.
        config.providers.clear(); // Never read provider credentials from the user's environment.
        config.timeout = timeout;
        config.worker_script = Some(script.clone());
        config.service_dir = dir.path().to_path_buf();
        config.example = dir.path().join("capture.json");
        std::fs::write(&config.example, "{}").unwrap();
        // Keep test execution deterministic without PATH lookup or public downloads.
        config.python = std::env::var_os("CHASM_DEBUGGER_TEST_PYTHON")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("debugger").join(config::WORKER_PYTHON));
        let manager = Manager::new(config).await;
        // Start retries a boot probe that only timed out; so does this harness.
        let _ = manager.ensure_available().await;
        assert!(
            manager.availability().is_none(),
            "mock Python unavailable: {:?}; set CHASM_DEBUGGER_TEST_PYTHON",
            manager.availability()
        );
        let app = Router::new().nest("/api/debugger", router(manager.clone()));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/debugger/capabilities")
                    .header(header::HOST, "localhost:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body = decode(response).await;
        let csrf = body["csrfToken"].as_str().unwrap().to_string();
        Self {
            manager,
            app,
            cookie,
            csrf,
            _dir: dir,
            script,
        }
    }
    async fn call(&self, method: &str, route: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/debugger{route}"))
            .header(header::HOST, "localhost:3000")
            .header(header::ORIGIN, "http://localhost:3000")
            .header(header::COOKIE, &self.cookie)
            .header("x-chasm-csrf", &self.csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        (status, decode(response).await)
    }
    async fn start(&self) -> Value {
        let (status, envelope) = self
            .call(
                "POST",
                "/sessions",
                json!({"requestId":"start", "mode":"offline", "captureId":"synthetic"}),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{envelope}");
        assert_eq!(envelope["busy"], true);
        self.idle(envelope["id"].as_str().unwrap()).await
    }
    async fn idle(&self, id: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let (_, envelope) = self
                    .call("GET", &format!("/sessions/{id}"), json!({}))
                    .await;
                if envelope["busy"] == false {
                    return envelope;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("session did not settle")
    }
    async fn cmd(
        &self,
        envelope: &Value,
        id: &str,
        method: &str,
        params: Value,
    ) -> (StatusCode, Value) {
        self.call("POST", &format!("/sessions/{}/commands", envelope["id"].as_str().unwrap()), json!({
            "requestId":id, "generation":envelope["generation"], "expectedRevision":envelope["revision"], "method":method, "params":params,
        })).await
    }
    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(self.script.with_extension("record"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}
async fn decode(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), MAX_BODY * 3).await.unwrap();
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw":String::from_utf8_lossy(&bytes)}))
}

#[tokio::test]
async fn foundry_restart_fixture_requires_confirmed_teardown_and_preserves_launch_plan() {
    let h = Harness::new(Duration::from_secs(5)).await;
    std::fs::write(h._dir.path().join("Mock.t.sol"), "pragma solidity ^0.8.20;").unwrap();
    std::fs::write(h._dir.path().join("foundry.toml"), "[profile.default]\n").unwrap();
    let (status, accepted) = h.call("POST", "/sessions", json!({
        "requestId":"fixture-foundry-start", "mode":"foundry", "target":"Mock.t.sol",
        "match":"testFixture", "pauseAtEntry":false, "breakpoints":["*0x1"]
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().unwrap();
    let mut first = h.idle(id).await;
    assert_eq!(first["snapshot"]["capabilities"]["restart"], false);
    let (status, _) = h.cmd(&first, "disabled-restart", "navigate", json!({"action":"restart"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    h.manager.foundry_restart_fixture.store(true, std::sync::atomic::Ordering::SeqCst);
    // The fixture opt-in is scoped to this manager; a new launch captures its own plan.
    let (_, _) = h.call("DELETE", &format!("/sessions/{id}"), json!({})).await;
    let (status, accepted) = h.call("POST", "/sessions", json!({
        "requestId":"fixture-foundry-again", "mode":"foundry", "target":"Mock.t.sol",
        "match":"testFixture", "pauseAtEntry":false, "breakpoints":["*0x1"]
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().unwrap();
    first = h.idle(id).await;
    assert_eq!(first["snapshot"]["capabilities"]["restart"], true, "{first}");
    let (status, _) = h.cmd(&first, "fixture-add", "breakpoint", json!({"action":"add", "location":"*0x2"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    first = h.idle(id).await;
    assert_eq!(first["snapshot"]["capabilities"]["restart"], true, "{first}");
    let (old_operation, old_worker) = {
        let registry = h.manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        (Operation::from(&session.envelope), session.worker.as_ref().unwrap().clone())
    };
    let (status, _) = h.cmd(&first, "fixture-restart", "navigate", json!({"action":"restart"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let next = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let (_, envelope) = h.call("GET", &format!("/sessions/{id}"), json!({})).await;
            if envelope["generation"] == json!(first["generation"].as_u64().unwrap() + 1)
                && envelope["busy"] == false { break envelope; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(next["state"], "paused", "{next}");
    assert_eq!(next["snapshot"]["capabilities"]["restart"], true, "{next}");
    assert!(!Arc::ptr_eq(&old_worker, h.manager.registry.lock().unwrap().session.as_ref().unwrap().worker.as_ref().unwrap()));
    assert_eq!(next["snapshot"]["params"]["pause_at_entry"], false);
    assert_eq!(next["snapshot"]["params"]["match"], "testFixture");
    assert_eq!(next["snapshot"]["params"]["breakpoints"], json!(["*0x1", "*0x2"]));
    assert!(!complete(&h.manager, &old_operation, "navigate", Ok(json!({"status":"paused"})), false, false, None));
    let (status, _) = h.cmd(&first, "fixture-stale", "navigate", json!({"action":"restart"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h.cmd(&next, "fixture-delete", "breakpoint", json!({"action":"delete", "id":1})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let after_delete = h.idle(id).await;
    assert_eq!(after_delete["snapshot"]["capabilities"]["restart"], true);
    let (status, _) = h.cmd(&after_delete, "fixture-restart-after-delete", "navigate", json!({"action":"restart"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let settled = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let (_, envelope) = h.call("GET", &format!("/sessions/{id}"), json!({})).await;
            if envelope["generation"] == json!(next["generation"].as_u64().unwrap() + 1)
                && envelope["busy"] == false { break envelope; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(settled["state"], "paused", "{settled}");
    assert_eq!(settled["snapshot"]["params"]["breakpoints"], json!(["*0x2"]));
    assert_eq!(h.records().iter().filter(|row| row["method"] == "start").count(), 4);
    assert!(!h.records().iter().any(|row| row["method"] == "navigate" && row["params"]["action"] == "restart"));
    h.manager.shutdown().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn foundry_restart_unconfirmed_kill_never_rearms() {
    let h = Harness::new(Duration::from_secs(5)).await;
    std::fs::write(h._dir.path().join("Mock.t.sol"), "pragma solidity ^0.8.20;").unwrap();
    std::fs::write(h._dir.path().join("foundry.toml"), "[profile.default]\n").unwrap();
    h.manager.foundry_restart_fixture.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, start) = h.call("POST", "/sessions", json!({
        "requestId":"unconfirmed-foundry", "mode":"foundry", "target":"Mock.t.sol"
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = start["id"].as_str().unwrap();
    let current = h.idle(id).await;
    assert_eq!(current["snapshot"]["capabilities"]["restart"], true);
    h.manager.native_owners.1.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, _) = h.cmd(&current, "unconfirmed-restart", "navigate", json!({"action":"restart"})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let failed = h.idle(id).await;
    assert_eq!(failed["state"], "failed", "{failed}");
    assert_eq!(failed["generation"], current["generation"]);
    assert_eq!(h.manager.registry.lock().unwrap().session.as_ref().unwrap().teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
    assert_eq!(h.records().iter().filter(|row| row["method"] == "start").count(), 1);
    let (status, _) = h.cmd(&failed, "retry-restart", "navigate", json!({"action":"restart"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    h.manager.native_owners.1.store(false, std::sync::atomic::Ordering::SeqCst);
    let (_, cancelled) = h.call("DELETE", &format!("/sessions/{id}"), json!({})).await;
    assert_eq!(cancelled["state"], "cancelled");
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn bootstrap_and_security_boundaries() {
    let h = Harness::new(Duration::from_secs(5)).await;
    for (host, origin, fetch) in [
        ("evil.test:3000", "http://localhost:3000", "same-origin"),
        ("localhost:3001", "http://localhost:3000", "same-origin"),
        ("localhost:3000", "http://evil.test", "same-origin"),
        ("localhost:3000", "http://127.0.0.1:3000", "same-origin"),
        ("localhost:3000", "null", "same-origin"),
        ("localhost:3000", "http://localhost:3000", "cross-site"),
    ] {
        let response = h
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/debugger/capabilities")
                    .header(header::HOST, host)
                    .header(header::ORIGIN, origin)
                    .header("sec-fetch-site", fetch)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }
    for (cookie, csrf) in [(false, false), (true, false)] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/debugger/resources")
            .header(header::HOST, "localhost:3000");
        if cookie {
            request = request.header(header::COOKIE, &h.cookie);
        }
        if csrf {
            request = request.header("x-chasm-csrf", &h.csrf);
        }
        let response = h
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        // Only the missing-owner case may be renewed by re-opening capabilities.
        let bytes = to_bytes(response.into_body(), MAX_BODY).await.unwrap();
        let code = serde_json::from_slice::<Value>(&bytes).unwrap()["error"]["code"].clone();
        assert_eq!(code == OWNER_EXPIRED, !cookie, "cookie={cookie}");
    }
    let response = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/debugger/capabilities")
                .header(header::HOST, "127.0.0.1:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Path=/api/debugger")
    );
    assert!(response
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_none());
    let response = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/debugger/capabilities?token=secret")
                .header(header::HOST, "localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (status, _) = h.call("GET", "/sessions/not-found/events", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST); // No WebSocket upgrade headers.
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn async_start_revision_dedupe_results_and_export() {
    let h = Harness::new(Duration::from_secs(5)).await;
    let first = h.start().await;
    assert_eq!(first["state"], "paused");
    assert_eq!(first["revision"], 1);
    assert!(first["snapshot"]["params"]["capture_path"].is_string());
    let (status, _) = h
        .call(
            "POST",
            "/sessions",
            json!({"requestId":"other-start", "mode":"offline", "captureId":"synthetic"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, accepted) = h
        .cmd(
            &first,
            "evaluate-once",
            "evaluate",
            json!({"expression":"1 + 41"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(accepted["busy"], true);
    let settled = h.idle(first["id"].as_str().unwrap()).await;
    assert_eq!(settled["snapshot"]["pc"], 1);
    assert_eq!(settled["result"]["evaluation"]["value"], "42");
    let (status, _) = h.cmd(&first, "stale", "mutate", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h
        .cmd(
            &first,
            "evaluate-once",
            "evaluate",
            json!({"expression":"1 + 41"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        h.records()
            .iter()
            .filter(|r| r["method"] == "evaluate")
            .count(),
        1
    );
    let (status, _) = h
        .cmd(
            &settled,
            "evaluate-once",
            "evaluate",
            json!({"expression":"changed"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h.cmd(&settled, "export", "export_capture", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let exported = h.idle(first["id"].as_str().unwrap()).await;
    assert_eq!(exported["result"]["capture"], "mock");
    assert_eq!(exported["snapshot"]["pc"], 1);
    let (status, _) = h
        .cmd(
            &exported,
            "mutation-target",
            "mutate",
            json!({"target":"storage", "slot":"0x0", "value":"0x1"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let mutated = h.idle(first["id"].as_str().unwrap()).await;
    assert!(mutated["error"].is_null());
    assert_eq!(
        h.records()
            .iter()
            .filter(|r| r["method"] == "mutate" && r["params"]["target"] == "storage")
            .count(),
        1
    );
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn resource_ownership_paths_and_size() {
    let h = Harness::new(Duration::from_secs(5)).await;
    let (status, resource) = h
        .call(
            "POST",
            "/resources",
            json!({"kind":"capture", "name":"../../browser-path.json", "content":{"steps":[]}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!resource["id"].as_str().unwrap().contains('/'));
    let registered = h.manager.registry.lock().unwrap().resources[resource["id"].as_str().unwrap()]
        .path
        .clone();
    assert!(registered.starts_with(h.manager.resources_dir.as_ref().unwrap().path()));
    for id in ["../../browser-path.json", "C:/secret.json", "/etc/passwd"] {
        let (status, _) = h
            .call(
                "POST",
                "/sessions",
                json!({"requestId":"bad-path", "mode":"offline", "captureId":id}),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    for target in [
        "../outside.sol",
        "C:/outside.sol",
        "missing.sol",
        "folder\\outside.sol",
        "file.txt",
    ] {
        let (status, _) = h
            .call(
                "POST",
                "/sessions",
                json!({"requestId":"bad-target", "mode":"foundry", "target":target}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let other = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/debugger/capabilities")
                .header(header::HOST, "localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = other.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = decode(other).await["csrfToken"]
        .as_str()
        .unwrap()
        .to_string();
    let response = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/debugger/sessions")
                .header(header::HOST, "localhost:3000")
                .header(header::COOKIE, cookie)
                .header("x-chasm-csrf", csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"requestId":"foreign", "mode":"offline", "captureId":resource["id"]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/debugger/resources")
                .header(header::HOST, "localhost:3000")
                .header(header::COOKIE, &h.cookie)
                .header("x-chasm-csrf", &h.csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(" ".repeat(MAX_BODY + 1)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let e = h.start().await;
    let (status, _) = h
        .cmd(&e, "unsafe", "command", json!({"path":"/tmp/secret"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_remains_responsive_and_kills_process_tree() {
    let h = Harness::new(Duration::from_secs(30)).await;
    let envelope = h.start().await;
    let id = envelope["id"].as_str().unwrap();
    let (status, _) = h
        .cmd(&envelope, "hang", "navigate", json!({"action":"hang"}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let child_file = h.script.with_extension("child");
    let pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pid) = std::fs::read_to_string(&child_file)
                .ok()
                .and_then(|content| content.trim().parse::<u32>().ok())
                .filter(|pid| *pid > 0)
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("mock worker did not publish a valid descendant PID");
    let (status, busy) = tokio::time::timeout(
        Duration::from_secs(2),
        h.call("GET", &format!("/sessions/{id}"), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(busy["busy"], true);
    let (status, _) = h.cmd(&envelope, "busy", "snapshot", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, cancelled) = tokio::time::timeout(
        Duration::from_secs(3),
        h.call("DELETE", &format!("/sessions/{id}"), json!({})),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["busy"], false);
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !handle.is_null() {
            let mut code = 0;
            GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            assert_ne!(
                code, STILL_ACTIVE as u32,
                "descendant survived cancellation"
            );
        }
    }
    #[cfg(unix)]
    unsafe {
        assert_eq!(
            libc::kill(pid as i32, 0),
            -1,
            "descendant survived cancellation"
        );
    }
    let (status, _) = h
        .call(
            "POST",
            "/sessions",
            json!({"requestId":"restart", "mode":"offline", "captureId":"synthetic"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn timeout_unknown_worker_error_and_bounded_stdout() {
    // The limit also covers starting Python, which is slow while other tests run.
    let h = Harness::new(Duration::from_secs(5)).await;
    let mut envelope = h.start().await;
    let id = envelope["id"].as_str().unwrap().to_string();
    let (status, _) = h
        .cmd(&envelope, "error", "navigate", json!({"action":"error"}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    envelope = h.idle(&id).await;
    assert_eq!(envelope["error"]["code"], "operation_failed");
    assert!(!envelope["error"]["message"]
        .as_str()
        .unwrap()
        .contains("secret.example"));
    assert_eq!(envelope["state"], "paused");
    let (status, _) = h
        .cmd(&envelope, "timeout", "mutate", json!({"action":"hang"}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    envelope = h.idle(&id).await;
    assert_eq!(envelope["state"], "failed");
    assert_eq!(envelope["error"]["code"], "timeout_unknown");
    let (status, _) = h.cmd(&envelope, "retry", "snapshot", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    h.call("DELETE", &format!("/sessions/{id}"), json!({}))
        .await;
    h.manager.shutdown().await.unwrap();
    // Oversized-output framing must not race the timeout above.
    let h = Harness::new(Duration::from_secs(10)).await;
    let (status, e) = h
        .call(
            "POST",
            "/sessions",
            json!({"requestId":"oversize-start", "mode":"offline", "captureId":"synthetic"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    envelope = h.idle(e["id"].as_str().unwrap()).await;
    let (status, _) = h
        .cmd(
            &envelope,
            "oversized",
            "navigate",
            json!({"action":"oversized"}),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let envelope = h.idle(e["id"].as_str().unwrap()).await;
    assert_eq!(envelope["state"], "failed");
    assert_eq!(envelope["error"]["code"], "worker_failed");
    h.manager.shutdown().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn fatal_start_unconfirmed_cleanup_blocks_new_start_until_dispose() {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };

    let h = Harness::new(Duration::from_secs(15)).await;
    std::fs::write(&h.manager.config.example, r#"{"mockStartFailure":true}"#).unwrap();
    h.manager.native_owners.1.store(true, Ordering::SeqCst);
    let (status, first) = h.call("POST", "/sessions", json!({
        "requestId":"fatal-start", "mode":"offline", "captureId":"synthetic"
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let old_id = first["id"].as_str().unwrap();
    let failed = h.idle(old_id).await;
    assert_eq!(first["generation"], 1);
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"]["code"], "worker_failed");
    assert!(failed["error"]["message"].as_str().unwrap().contains("unconfirmed"));
    let old_pid = h.records().iter().find(|r| r["method"] == "start")
        .unwrap()["workerPid"].as_u64().unwrap() as u32;
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, old_pid) };
    assert!(!process.is_null(), "failed worker must remain owned until cleanup");
    let mut exit_code = 0;
    assert_ne!(unsafe { GetExitCodeProcess(process, &mut exit_code) }, 0);
    assert_eq!(exit_code, STILL_ACTIVE as u32, "unconfirmed worker exited early");
    let old_worker = {
        let registry = h.manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
        assert_eq!(registry.generation, 1);
        session.worker.as_ref().unwrap().clone()
    };
    let (status, blocked) = h.call("POST", "/sessions", json!({
        "requestId":"blocked-start", "mode":"offline", "captureId":"synthetic"
    })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    let (status, unconfirmed) = h.call("DELETE", &format!("/sessions/{old_id}"), json!({})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{unconfirmed}");
    assert_eq!(unconfirmed["error"]["code"], "worker_failed");
    let (status, blocked) = h.call("POST", "/sessions", json!({
        "requestId":"still-blocked", "mode":"offline", "captureId":"synthetic"
    })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert_eq!(h.records().iter().filter(|r| r["method"] == "start").count(), 1);
    assert_eq!(h.manager.registry.lock().unwrap().generation, 1);

    h.manager.native_owners.1.store(false, Ordering::SeqCst);
    let (status, cancelled) = h.call("DELETE", &format!("/sessions/{old_id}"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["generation"], first["generation"]);
    assert_ne!(unsafe { GetExitCodeProcess(process, &mut exit_code) }, 0);
    assert_ne!(exit_code, STILL_ACTIVE as u32, "old worker survived confirmed cleanup");
    unsafe { CloseHandle(process) };

    std::fs::write(&h.manager.config.example, r#"{"mockHoldStart":true}"#).unwrap();
    let (status, next) = h.call("POST", "/sessions", json!({
        "requestId":"next-start", "mode":"offline", "captureId":"synthetic"
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{next}");
    assert_eq!(next["generation"].as_u64(), Some(first["generation"].as_u64().unwrap() + 1));
    assert_ne!(next["id"], first["id"]);
    let new_id = next["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.records().iter().filter(|r| r["method"] == "start").count() != 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("new worker did not reach synthetic start");
    let (status, preparing) = h.call("GET", &format!("/sessions/{new_id}"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preparing["state"], "preparing");
    assert_eq!(preparing["busy"], true);
    assert!(!Arc::ptr_eq(h.manager.registry.lock().unwrap().session.as_ref()
        .unwrap().worker.as_ref().unwrap(), &old_worker));
    let old_operation = Operation {
        id: old_id.into(), generation: first["generation"].as_u64().unwrap(),
        sequence: first["sequence"].as_u64().unwrap(),
    };
    assert!(!complete(&h.manager, &old_operation, "start", Ok(json!({
        "status":{"state":"finished"}, "pc":999
    })), false, false, Some(&old_worker)));
    let (status, after_stale) = h.call("GET", &format!("/sessions/{new_id}"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_stale, preparing);
    std::fs::write(h.script.with_extension("release"), "").unwrap();
    let settled = h.idle(new_id).await;
    assert_eq!(settled["state"], "paused");
    assert_eq!(settled["snapshot"]["workerPid"].as_u64(), Some(h.records().iter()
        .filter(|r| r["method"] == "start").last().unwrap()["workerPid"].as_u64().unwrap()));
    assert_ne!(settled["snapshot"]["workerPid"].as_u64(), Some(old_pid as u64));
    let (status, _) = h.call("GET", &format!("/sessions/{old_id}"), json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_native_worker_does_not_fall_back_to_python() {
    let workspace = tempfile::tempdir().unwrap();
    let mut config = Config::new(workspace.path().to_path_buf(), None, None, None);
    config.native_worker = Some(workspace.path().join("missing-native-worker"));
    let manager = Manager::new(config).await;
    let reason = manager.availability().expect("native worker should be unavailable");
    assert!(reason.contains("native debugger worker"), "{reason}");
    let error = manager.ensure_available().await.unwrap_err();
    assert!(error.message.contains("native debugger worker"), "{}", error.message);
    manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn real_python_offline_gateway_roundtrip() {
    real_offline_gateway_roundtrip(false).await;
}

/// Build `native-debugger` before running this explicit integration gate.
#[tokio::test]
#[ignore = "requires the locally built native debugger worker"]
async fn real_rust_offline_gateway_roundtrip() {
    real_offline_gateway_roundtrip(true).await;
}

async fn real_offline_gateway_roundtrip(use_native: bool) {
    let workspace = tempfile::tempdir().unwrap();
    let mut config = Config::new(workspace.path().to_path_buf(), None, None, None);
    config.providers.clear();
    if use_native {
        // This path deliberately does not exist: native launch must never consult it.
        config.python = workspace.path().join("missing-python");
        config.worker_path = Some(workspace.path().to_path_buf());
        assert_eq!(config.native_worker.as_ref(), Some(&crate::native_payload::worker().unwrap()));
    } else {
        config.native_worker = None; // The legacy worker is an explicit comparison.
    }
    let manager = Manager::new(config).await;
    // Start retries a boot probe that only timed out; so does this test.
    let _ = manager.ensure_available().await;
    assert!(
        manager.availability().is_none(),
        "Local debugger unavailable: {:?}",
        manager.availability()
    );
    let app = Router::new().nest("/api/debugger", router(manager.clone()));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/debugger/capabilities")
                .header(header::HOST, "localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let capabilities = decode(response).await;
    assert_eq!(capabilities["backend"], if use_native { "native" } else { "python" });
    let csrf = capabilities["csrfToken"]
        .as_str()
        .unwrap()
        .to_string();
    let h = Harness {
        manager,
        app,
        cookie,
        csrf,
        _dir: workspace,
        script: PathBuf::new(),
    };
    let (status, envelope) = h.call("POST", "/sessions", json!({"requestId":"real-start", "mode":"offline", "captureId":"source-demo", "buildInfoId":"source-demo-build"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{envelope}");
    let id = envelope["id"].as_str().unwrap();
    let mut current = h.idle(id).await;
    assert!(current["error"].is_null(), "{current}");
    assert_eq!(current["state"], "paused");
    assert_eq!(current["snapshot"]["capabilities"]["source"], true);
    let mut native=crate::desktop::debug_session::DebugSession::default();
    let launch=native.begin_start().unwrap();
    native.accept(&launch,&envelope).unwrap();
    native.accept(&launch,&current).unwrap();
    assert!(!native.snapshot.as_ref().unwrap().panes.source.is_null());
    assert!(!native.snapshot.as_ref().unwrap().panes.disassembly.is_null());
    for (request,method,params) in [
        ("native-window","snapshot",json!({"memoryOffset":"0","storageSlots":["0"],"sourceStart":"1","aroundPc":"0"})),
        ("native-opcode","navigate",json!({"action":"step_opcode"})),
        ("native-line","navigate",json!({"action":"step_line"})),
        ("native-next","navigate",json!({"action":"next_line"})),
        ("native-restart","navigate",json!({"action":"restart"})),
        ("native-discard-mutation","evaluate",json!({"expression":"feeBps = 999","keep":false})),
        ("native-discard-check","evaluate",json!({"expression":"feeBps","keep":false})),
    ] {
        let ticket=native.begin_command(method,params.get("action").and_then(Value::as_str)).unwrap();
        let (status,accepted)=h.cmd(&current,request,method,params).await;
        assert_eq!(status,StatusCode::ACCEPTED,"{request}: {accepted}");
        native.accept(&ticket,&accepted).unwrap();
        current=h.idle(id).await;
        assert!(current["error"].is_null(),"{request}: {current}");
        native.accept(&ticket,&current).unwrap();
        if request=="native-discard-check" {
            assert!(!current["result"].to_string().contains("999"),"discarded mutation persisted: {current}");
        }
    }
    for (request, method, params) in [
        (
            "real-break",
            "breakpoint",
            json!({"action":"add", "location":"withdraw"}),
        ),
        ("real-continue", "navigate", json!({"action":"continue"})),
        (
            "real-evaluate",
            "evaluate",
            json!({"expression":"feeBps", "keep":false}),
        ),
        (
            "real-mutate",
            "mutate",
            json!({"target":"storage", "key":"0", "value":"1000"}),
        ),
        ("real-export", "export_capture", json!({})),
    ] {
        let (status, accepted) = h.cmd(&current, request, method, params).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        current = h.idle(id).await;
        assert!(current["error"].is_null(), "{request}: {current}");
        assert!(!current["snapshot"].is_null());
    }
    let (_, cancelled) = h
        .call("DELETE", &format!("/sessions/{id}"), json!({}))
        .await;
    assert_eq!(cancelled["state"], "cancelled");
    h.manager.shutdown().await.unwrap();
}

/// Exercises the actual native worker and trusted, read-only Foundry launch through the
/// same gateway and desktop session envelope as the GUI. No fixed port or network is used.
#[tokio::test]
#[ignore = "set CHASM_TEST_NATIVE_WORKER to an offline-built worker; requires local solc 0.8.28"]
async fn real_rust_foundry_gateway_roundtrip() {
    let workspace = tempfile::tempdir().unwrap();
    let project = workspace.path().join("project");
    std::fs::create_dir_all(project.join("test")).unwrap();
    std::fs::write(project.join("foundry.toml"), "[profile.default]\nsolc = \"0.8.28\"\nevm_version = \"cancun\"\n").unwrap();
    let test_file = project.join("test/Fixture.t.sol");
    let source = "pragma solidity 0.8.28;\ncontract Fixture {\nuint value;\nfunction setUp() public { value = 7; }\nfunction testInert() public { require(value == 7); value += 1; }\n}\n";
    std::fs::write(&test_file, source).unwrap();
    let mut config = Config::new(project, None, None, None);
    config.providers.clear();
    config.python = workspace.path().join("missing-python");
    config.worker_path = Some(workspace.path().to_path_buf());
    let binary = PathBuf::from(std::env::var_os("CHASM_TEST_NATIVE_WORKER").expect("set CHASM_TEST_NATIVE_WORKER"));
    assert!(binary.is_absolute() && binary.is_file());
    config.native_worker = Some(binary);
    let manager = Manager::new(config).await;
    assert!(manager.availability().is_none(), "native worker unavailable: {:?}", manager.availability());
    let app = Router::new().nest("/api/debugger", router(manager.clone()));
    let response = app.clone().oneshot(
        Request::builder().uri("/api/debugger/capabilities").header(header::HOST, "localhost:3000")
            .body(Body::empty()).unwrap(),
    ).await.unwrap();
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string();
    let capabilities = decode(response).await;
    assert_eq!(capabilities["backend"], "native");
    let csrf = capabilities["csrfToken"].as_str().unwrap().to_string();
    let h = Harness { manager, app, cookie, csrf, _dir: workspace, script: PathBuf::new() };
    let (status, accepted) = h.call("POST", "/sessions", json!({
        "requestId":"native-foundry-start", "mode":"foundry", "target":"test/Fixture.t.sol",
        "match":"testInert", "breakpoints":["*0x0"]
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().unwrap();
    let mut current = h.idle(id).await;
    assert_eq!(current["state"], "paused", "{current}");
    assert!(current["error"].is_null(), "{current}");
    let mut desktop = crate::desktop::debug_session::DebugSession::default();
    let launch = desktop.begin_start().unwrap();
    desktop.accept(&launch, &accepted).unwrap();
    desktop.accept(&launch, &current).unwrap();
    for (request, method, params) in [
        ("foundry-snapshot", "snapshot", json!({})),
        ("foundry-step", "navigate", json!({"action":"step_opcode"})),
    ] {
        let ticket = desktop.begin_command(method, params.get("action").and_then(Value::as_str))
            .unwrap_or_else(|| panic!("{request} rejected after {current}"));
        let (status, pending) = h.cmd(&current, request, method, params).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{request}: {pending}");
        desktop.accept(&ticket, &pending).unwrap();
        current = h.idle(id).await;
        assert!(current["error"].is_null(), "{request}: {current}");
        desktop.accept(&ticket, &current).unwrap();
    }
    #[cfg(windows)]
    {
        assert_eq!(current["snapshot"]["capabilities"]["restart"], true, "{current}");
        let prior = h.manager.registry.lock().unwrap().session.as_ref().unwrap().worker.as_ref().unwrap().clone();
        let generation = current["generation"].as_u64().unwrap();
        let (status, _) = h.cmd(&current, "native-foundry-restart", "navigate", json!({"action":"restart"})).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        current = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let (_, envelope) = h.call("GET", &format!("/sessions/{id}"), json!({})).await;
                if envelope["generation"] == json!(generation + 1) && envelope["busy"] == false {
                    break envelope;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert_eq!(current["state"], "paused", "{current}");
        assert_eq!(current["snapshot"]["capabilities"]["restart"], true, "{current}");
        let breakpoints = current["snapshot"]["breakpoints"]["breakpoints"].as_array().unwrap();
        assert_eq!(breakpoints.len(), 2);
        assert!(breakpoints.iter().any(|row| row["description"].as_str().is_some_and(|text| text.contains("*0x0"))));
        assert_eq!(current["snapshot"]["panes"]["storage"]["items"][0]["value"], "7");
        assert!(!Arc::ptr_eq(&prior, h.manager.registry.lock().unwrap().session.as_ref().unwrap().worker.as_ref().unwrap()));
        let stale = h.cmd(&json!({"id":id, "generation":generation, "revision":0}), "native-foundry-stale", "navigate", json!({"action":"restart"})).await;
        assert_eq!(stale.0, StatusCode::CONFLICT);

        std::fs::write(&test_file, source.replace("value += 1", "value += 2")).unwrap();
        let (status, _) = h.cmd(&current, "native-foundry-changed-build", "navigate", json!({"action":"restart"})).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let rejected = h.idle(id).await;
        assert_eq!(rejected["generation"], generation + 2);
        assert_eq!(rejected["state"], "failed", "{rejected}");
        assert!(rejected["snapshot"].is_null(), "{rejected}");
        assert!(rejected["error"]["message"].as_str().is_some_and(|message|
            message.contains("refused before deploy or setUp")), "{rejected}");
    }
    let (_, cancelled) = h.call("DELETE", &format!("/sessions/{id}"), json!({})).await;
    assert_eq!(cancelled["state"], "cancelled");
    h.manager.shutdown().await.unwrap();
}

/// The Python fixture is only a synthetic loopback RPC server. The native worker gets
/// an empty PATH and a nonexistent Python executable, so it cannot use the legacy worker.
#[tokio::test]
#[ignore = "set CHASM_TEST_NATIVE_WORKER to an absolute offline-built native worker path; requires local synthetic RPC fixture"]
async fn real_rust_fork_and_replay_gateway_roundtrip() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    struct Fixture(std::process::Child);
    impl Drop for Fixture {
        fn drop(&mut self) {
            // Only terminate the fixture process created by this test, never by name.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct TestEnv(String);
    impl Drop for TestEnv {
        fn drop(&mut self) { std::env::remove_var(&self.0); }
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let python = root.join("debugger").join(config::WORKER_PYTHON);
    let script = root.join("tests/synthetic_fork_rpc.py");
    #[cfg(windows)]
    let mut command = {
        // The venv redirector is not the process that owns the fixture socket.
        let interpreter = tokio::time::timeout(Duration::from_secs(10), tokio::process::Command::new(&python)
            .args(["-I", "-S", "-c", "import sys; print(sys._base_executable)"])
            .kill_on_drop(true).output()).await.unwrap().unwrap();
        assert!(interpreter.status.success());
        let executable = PathBuf::from(String::from_utf8(interpreter.stdout).unwrap().trim());
        assert!(executable.is_absolute() && executable.is_file());
        let site_packages = python.parent().unwrap().parent().unwrap().join("Lib/site-packages");
        assert!(site_packages.is_dir());
        let mut command = Command::new(executable);
        command.args(["-I", "-B", "-S", "-u", "-c", "import runpy, site, sys; site.addsitedir(sys.argv[2]); runpy.run_path(sys.argv[1], run_name='__main__')"])
            .arg(&script).arg(site_packages);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new(python);
        command.args(["-I", "-u"]).arg(&script);
        command
    };
    let mut child = Fixture(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().expect("start the local synthetic RPC fixture"));
    let stdout = child.0.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout);
        let mut address = String::new();
        let result = reader.read_line(&mut address);
        let _ = send.send(result.map(|_| (address, reader)));
    });
    let (endpoint, mut fixture_output) = receive.recv_timeout(Duration::from_secs(20)).expect("synthetic RPC fixture did not start").unwrap();
    let endpoint = endpoint.trim().to_string();
    assert!(endpoint.starts_with("http://127.0.0.1:"), "fixture must be loopback");
    let port: u16 = endpoint["http://127.0.0.1:".len()..].parse().unwrap();
    assert_ne!(port, 0);
    let variable = format!("CHASM_TEST_GATEWAY_RPC_{}", std::process::id());
    assert!(std::env::var_os(&variable).is_none(), "test environment name already exists");
    std::env::set_var(&variable, &endpoint);
    let _env = TestEnv(variable.clone());

    let workspace = tempfile::tempdir().unwrap();
    let mut config = Config::new(workspace.path().to_path_buf(), None, None, None);
    config.python = workspace.path().join("missing-python");
    config.worker_path = Some(workspace.path().to_path_buf());
    let native = PathBuf::from(std::env::var_os("CHASM_TEST_NATIVE_WORKER").expect("set CHASM_TEST_NATIVE_WORKER"));
    assert!(native.is_absolute() && native.is_file());
    config.native_worker = Some(native);
    config.providers.clear();
    config.providers.insert("synthetic".to_string(), variable.clone());
    let manager = Manager::new(config).await;
    assert!(manager.availability().is_none(), "native worker unavailable: {:?}", manager.availability());
    let app = Router::new().nest("/api/debugger", router(manager.clone()));
    let response = app.clone().oneshot(
        Request::builder().uri("/api/debugger/capabilities").header(header::HOST, "localhost:3000")
            .body(Body::empty()).unwrap(),
    ).await.unwrap();
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string();
    let capabilities = decode(response).await;
    assert_eq!(capabilities["backend"], "native");
    let csrf = capabilities["csrfToken"].as_str().unwrap().to_string();
    let h = Harness { manager, app, cookie, csrf, _dir: workspace, script: PathBuf::new() };
    for (request_id, body) in [
        ("replay", json!({"mode":"replay", "txHash": format!("0x{}", "02".repeat(32)), "providerId":"synthetic"})),
        ("fork", json!({"mode":"fork", "blockNumber":199, "providerId":"synthetic",
            "to":format!("0x{}", "23".repeat(20)), "caller":format!("0x{}", "11".repeat(20)),
            "nonce":0, "gasPrice":"2", "gas":50000})),
    ] {
        let mut body = body;
        body["requestId"] = json!(request_id);
        let (status, accepted) = h.call("POST", "/sessions", body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{request_id}: {accepted}");
        let id = accepted["id"].as_str().unwrap();
        let initial = h.idle(id).await;
        assert_eq!(initial["state"], "paused", "{request_id}: {initial}");
        assert!(initial["error"].is_null(), "{request_id}: {initial}");
        let (status, pending) = h.cmd(&initial, &format!("{request_id}-step"), "navigate", json!({"action":"step_opcode"})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{request_id}: {pending}");
        let stepped = h.idle(id).await;
        assert!(stepped["error"].is_null(), "{request_id}: {stepped}");
        let (_, cancelled) = h.call("DELETE", &format!("/sessions/{id}"), json!({})).await;
        assert_eq!(cancelled["state"], "cancelled", "{request_id}: {cancelled}");
    }

    #[cfg(windows)]
    {
        // The callback routes through the PID-verified TCP receiver of this fixture.
        // It does not use the endpoint variable from the separate gateway test above.
        let owned = crate::desktop::owned_replay_fixture_reader(&child.0, port).unwrap();
        let worker = Worker::spawn(&h.manager.config, None, Arc::clone(&h.manager.native_owners)).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(15), worker.request_with_fork_rpc("start", json!({
            "mode": "replay", "tx_hash": format!("0x{}", "02".repeat(32)), "rpc_capability": true,
        }), Some(&owned))).await;
        worker.killer.kill().await.unwrap();
        let snapshot = result.expect("owned replay timed out").expect("owned replay failed");
        assert_eq!(snapshot_state(&snapshot), "paused");
    }

    std::env::set_var(&variable, format!("{endpoint}/fail-slot"));
    let (status, accepted) = h.call("POST", "/sessions", json!({
        "requestId":"invalid-fork", "mode":"fork", "blockNumber":199, "providerId":"synthetic",
        "to":format!("0x{}", "46".repeat(20)), "caller":format!("0x{}", "11".repeat(20)),
        "nonce":0, "gasPrice":"2", "gas":50000
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().unwrap();
    let initial = h.idle(id).await;
    assert_eq!(initial["state"], "paused", "{initial}");
    assert!(initial["error"].is_null(), "{initial}");
    assert!(!initial["snapshot"].is_null(), "{initial}");
    let mut desktop = crate::desktop::debug_session::DebugSession::default();
    let launch = desktop.begin_start().unwrap();
    desktop.accept(&launch, &accepted).unwrap();
    desktop.accept(&launch, &initial).unwrap();
    let list = desktop.begin_command("breakpoint", Some("list")).unwrap();
    let (status, pending) = h.cmd(&initial, "invalid-list", "breakpoint", json!({"action":"list"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{pending}");
    desktop.accept(&list, &pending).unwrap();
    let stale = h.idle(id).await;
    assert!(stale["error"].is_null(), "{stale}");
    assert!(!stale["snapshot"].is_null(), "{stale}");
    assert!(!stale["result"].is_null(), "{stale}");
    desktop.accept(&list, &stale).unwrap();
    assert!(desktop.snapshot.is_some());
    assert!(desktop.result.is_some());
    {
        let registry = h.manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(session.events.iter().any(|event| event.snapshot.is_some()));
        assert!(session.events.iter().any(|event| event.result.is_some()));
    }
    let command = desktop.begin_command("navigate", Some("continue")).unwrap();
    let (status, pending) = h.cmd(&stale, "invalid-continue", "navigate", json!({"action":"continue"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{pending}");
    desktop.accept(&command, &pending).unwrap();
    let marker = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        fixture_output.read_line(&mut line).unwrap();
        (line, fixture_output)
    });
    let (marker, mut fixture_output) = tokio::time::timeout(Duration::from_secs(20), marker)
        .await.expect("native worker did not request the synthetic failing slot").unwrap();
    assert_eq!(marker.trim(), "RPC_STORAGE_FAILED");
    let failed = h.idle(id).await;
    assert_eq!(failed["state"], "failed", "{failed}");
    assert_eq!(failed["error"]["code"], "session_invalid", "{failed}");
    assert!(failed["snapshot"].is_null(), "{failed}");
    assert!(failed["result"].is_null(), "{failed}");
    assert!(!failed.to_string().contains(&endpoint));
    {
        let registry = h.manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(!session.events.is_empty());
        assert!(session.events.iter().all(|event| event.snapshot.is_none() && event.result.is_none()));
        assert!(session.events.iter().all(|event| event.sequence > stale["sequence"].as_u64().unwrap()));
    }
    desktop.accept(&command, &failed).unwrap();
    assert!(desktop.snapshot.is_none());
    assert!(desktop.result.is_none());
    assert!(!desktop.can_command());
    assert!(desktop.notice.contains("session_invalid"));
    assert_eq!(desktop.accept(&command, &stale).unwrap(), crate::desktop::debug_session::Acceptance::Ignored);
    assert!(desktop.snapshot.is_none());
    assert!(desktop.result.is_none());
    assert!(!desktop.can_command());
    let (_, cancelled) = h.call("DELETE", &format!("/sessions/{id}"), json!({})).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");

    // Start another replay whose synthetic RPC deliberately stops responding. Once the
    // fixture confirms the request arrived, cancellation must not wait for the worker's
    // blocked JSONL response or the fixture's timeout.
    std::env::set_var(&variable, format!("{endpoint}/stall"));
    let (status, accepted) = h.call("POST", "/sessions", json!({
        "requestId":"stalled-replay", "mode":"replay", "txHash":format!("0x{}", "02".repeat(32)), "providerId":"synthetic"
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().unwrap();
    let marker = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        fixture_output.read_line(&mut line).unwrap();
        line
    });
    let marker = tokio::time::timeout(Duration::from_secs(20), marker).await.expect("native worker never reached the fixture").unwrap();
    assert_eq!(marker.trim(), "RPC_STALLED");
    let (status, cancelled) = tokio::time::timeout(
        Duration::from_secs(3), h.call("DELETE", &format!("/sessions/{id}"), json!({})),
    ).await.expect("cancellation waited for the stalled native worker");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["busy"], false);

    // Failures are also delivered through the gateway without leaking the configured
    // provider endpoint. The server still handles only the synthetic chain.
    std::env::set_var(&variable, &endpoint);
    let (status, accepted) = h.call("POST", "/sessions", json!({
        "requestId":"unknown-replay", "mode":"replay", "txHash":format!("0x{}", "09".repeat(32)), "providerId":"synthetic"
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().unwrap();
    let failed = h.idle(id).await;
    assert_eq!(failed["state"], "failed", "{failed}");
    assert!(!failed["error"].is_null(), "{failed}");
    assert!(!failed.to_string().contains(&endpoint), "provider endpoint leaked in error");
    let (_, cancelled) = h.call("DELETE", &format!("/sessions/{id}"), json!({})).await;
    assert_eq!(cancelled["state"], "cancelled");
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn websocket_ownership_origin_reconnect_and_resync() {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let h = Harness::new(Duration::from_secs(5)).await;
    let initial = h.start().await;
    let id = initial["id"].as_str().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = h.app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let url = format!("ws://{address}/api/debugger/sessions/{id}/events?after=0");
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert(header::HOST, "localhost:3000".parse().unwrap());
    request
        .headers_mut()
        .insert(header::ORIGIN, "http://evil.test".parse().unwrap());
    request
        .headers_mut()
        .insert(header::COOKIE, h.cookie.parse().unwrap());
    assert!(tokio_tungstenite::connect_async(request.clone())
        .await
        .is_err());
    request
        .headers_mut()
        .insert(header::ORIGIN, "http://localhost:3000".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request.clone())
        .await
        .unwrap();
    let mut last = 0;
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let envelope: Value = serde_json::from_str(event.to_text().unwrap()).unwrap();
        assert!(envelope["sequence"].as_u64().unwrap() > last);
        last = envelope["sequence"].as_u64().unwrap();
    }
    socket.close(None).await.unwrap();
    let (_, accepted) = h
        .cmd(&initial, "ws-step", "navigate", json!({"action":"finish"}))
        .await;
    assert_eq!(accepted["busy"], true);
    let finished = h.idle(id).await;
    assert_eq!(finished["state"], "finished");
    let url = format!("ws://{address}/api/debugger/sessions/{id}/events?after=99999");
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert(header::HOST, "localhost:3000".parse().unwrap());
    request
        .headers_mut()
        .insert(header::ORIGIN, "http://localhost:3000".parse().unwrap());
    request
        .headers_mut()
        .insert(header::COOKIE, h.cookie.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let envelope: Value = serde_json::from_str(event.to_text().unwrap()).unwrap();
    assert_eq!(envelope["sequence"], finished["sequence"]);
    assert_eq!(envelope["state"], "finished");
    socket.close(None).await.unwrap();
    server.abort();
    h.manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn unavailable_engine_does_not_crash_application() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(
        dir.path().to_path_buf(),
        Some(dir.path().join("nonexistent-python")),
        None,
        None,
    );
    let manager = Manager::new(config).await;
    assert!(manager.availability().is_some());
    let app = Router::new().nest("/api/debugger", router(manager));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/debugger/capabilities")
                .header(header::HOST, "localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = decode(response).await;
    assert_eq!(body["available"], false);
    assert!(body["reason"]
        .as_str()
        .unwrap()
        .contains("--debugger-python"));
}
