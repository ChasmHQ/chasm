mod config;
mod security;
mod worker;
#[cfg(all(windows, test))]
pub(crate) use worker::ForkRpcReader;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Extension, Path, Query, State,
    },
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
pub use config::Config;
use config::{MAX_BODY, MAX_REQUEST, PROTOCOL};
use rand::{rngs::OsRng, RngCore};
pub use security::Owner;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    hash::{Hash, Hasher},
    io::Write,
    path::{Component, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use worker::Worker;

/// Error code clients use to tell an expired browser owner from other 403s.
pub const OWNER_EXPIRED: &str = "owner_expired";

#[derive(Debug, Clone, Serialize)]
pub struct GatewayError {
    pub code: String,
    pub message: String,
    #[serde(skip)]
    status: StatusCode,
    #[serde(skip)]
    fatal: bool,
}

impl GatewayError {
    fn new(status: StatusCode, code: &str, message: &str) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.chars().take(2048).collect(),
            fatal: false,
        }
    }
    fn bad(message: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_params", message)
    }
    fn forbidden(message: &str) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }
    /// Distinct from other 403s: the owner idled out or never existed, so the
    /// client may re-open capabilities. Idle expiry never removes the owner of
    /// an active session, so no worker of that owner is still running.
    fn owner_expired() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            OWNER_EXPIRED,
            "Open debugger capabilities first to establish browser ownership.",
        )
    }
    fn conflict(message: &str) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }
    fn missing() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "Debugger session or resource was not found for this browser.",
        )
    }
    fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "Local debugger is unavailable. Set --debugger-python or CHASM_DEBUGGER_PYTHON to an installed chasm-debugger interpreter; no download is attempted.")
    }
    fn worker(message: &str) -> Self {
        let mut error = Self::new(StatusCode::BAD_GATEWAY, "worker_failed", message);
        error.fatal = true;
        error
    }
    fn service(code: &str, message: &str) -> Self {
        let code = if [
            "invalid_request",
            "invalid_params",
            "unknown_method",
            "no_session",
            "unsupported",
            "start_failed",
            "operation_failed",
            "session_invalid",
        ]
        .contains(&code)
        {
            code
        } else {
            "operation_failed"
        };
        let mut error = Self::new(StatusCode::BAD_REQUEST, code, message);
        error.fatal = code == "session_invalid";
        error
    }
}
impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}
impl std::error::Error for GatewayError {}
impl IntoResponse for GatewayError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self}))).into_response()
    }
}

pub(super) fn random_id() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInfo {
    pub id: String,
    pub name: String,
    pub kind: String,
}
struct Resource {
    info: ResourceInfo,
    owner: String,
    path: PathBuf,
    size: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    id: String,
    generation: u64,
    revision: u64,
    sequence: u64,
    state: String,
    busy: bool,
    snapshot: Option<Value>,
    error: Option<GatewayError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
}
#[derive(Clone, PartialEq, Eq)]
struct Operation {
    id: String,
    generation: u64,
    sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TeardownStatus {
    Killing,
    Unconfirmed,
}

struct Teardown {
    operation: Operation,
    attempt: u64,
    status: TeardownStatus,
    cancelled: bool,
    worker: Option<Arc<Worker>>,
    #[cfg(windows)]
    native_owner: bool,
}

impl From<&Envelope> for Operation {
    fn from(envelope: &Envelope) -> Self {
        Self {
            id: envelope.id.clone(),
            generation: envelope.generation,
            sequence: envelope.sequence,
        }
    }
}

const FOUNDRY_BUILD_IDENTITY: &str = "chasm-foundry-build/1";

struct FoundryRestart {
    prepared: Value,
    launch_specs: Vec<String>,
    breakpoints: Vec<(u64, String)>,
    automatic_breakpoints: Vec<u64>,
    build_identity: Option<String>,
}

struct Session {
    owner: String,
    envelope: Envelope,
    active: bool,
    worker: Option<Arc<Worker>>,
    spawning: bool,
    operation: Option<u64>,
    teardown: Option<Teardown>,
    foundry: bool,
    restart: Option<FoundryRestart>,
    pending_breakpoint: Option<Value>,
    requests: HashMap<String, u64>,
    events: VecDeque<Envelope>,
    event_bytes: usize,
    last_activity: Instant,
}
struct Registry {
    owners: HashMap<String, String>,
    owner_activity: HashMap<String, Instant>,
    resources: HashMap<String, Resource>,
    session: Option<Session>,
    generation: u64,
}

pub struct Manager {
    config: Config,
    registry: Mutex<Registry>,
    resources_dir: Option<tempfile::TempDir>,
    /// `None` when the worker answered its probe. A probe that only timed out
    /// is retried on the next Start, since startup competes with compile and Anvil.
    availability: Mutex<Option<String>>,
    probe_timed_out: std::sync::atomic::AtomicBool,
    events: broadcast::Sender<()>,
    build_admission: Arc<tokio::sync::Semaphore>,
    #[cfg(windows)]
    native_owners: Arc<worker::NativeOwners>,
    stopping: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    foundry_restart_fixture: std::sync::atomic::AtomicBool,
}

/// Start a worker, ask for hello, then terminate it. No worker is retained when idle.
/// Returns the unavailability reason and whether the probe only timed out.
async fn probe(config: &Config, limit: std::time::Duration, #[cfg(windows)] owners: &Arc<worker::NativeOwners>) -> (Option<String>, bool) {
    match Worker::spawn(config, None, #[cfg(windows)] Arc::clone(owners)).await {
        Ok(worker) => {
            let answer = tokio::time::timeout(config.timeout.min(limit), worker.hello()).await;
            if let Err(error) = worker.killer.kill().await {
                return (Some(error.message), false);
            }
            match answer {
                Ok(Ok(_)) => (None, false),
                Ok(Err(error)) => (Some(error.message), false),
                Err(_) => (Some("Debugger hello timed out; check the local debugger installation.".into()), true),
            }
        }
        Err(error) => {
            #[cfg(windows)]
            let retryable = error.message.contains("pipe connection timed out") && !owners.has_pending();
            #[cfg(not(windows))]
            let retryable = false;
            (Some(error.message), retryable)
        }
    }
}

impl Manager {
    fn availability(&self) -> Option<String> {
        self.availability.lock().unwrap().clone()
    }

    fn foundry_restart_enabled(&self) -> bool {
        if cfg!(windows) && self.config.native_worker.is_some() {
            return true;
        }
        #[cfg(test)]
        { self.foundry_restart_fixture.load(std::sync::atomic::Ordering::SeqCst) }
        #[cfg(not(test))]
        { false }
    }

    async fn ensure_available(&self) -> Result<(), GatewayError> {
        #[cfg(windows)]
        if self.native_owners.has_unconfirmed() {
            self.native_owners.retry().await?;
            self.probe_timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if self.availability().is_some() && self.probe_timed_out.load(std::sync::atomic::Ordering::SeqCst) {
            let (reason, timed_out) = probe(&self.config, std::time::Duration::from_secs(30), #[cfg(windows)] &self.native_owners).await;
            *self.availability.lock().unwrap() = reason;
            self.probe_timed_out.store(timed_out, std::sync::atomic::Ordering::SeqCst);
        }
        match self.availability() {
            Some(reason) if self.config.native_worker.is_some() => Err(GatewayError::new(
                StatusCode::SERVICE_UNAVAILABLE, "unavailable", &reason,
            )),
            Some(_) => Err(GatewayError::unavailable()),
            None => Ok(()),
        }
    }

    pub async fn new(config: Config) -> Arc<Self> {
        let resources_dir = tempfile::Builder::new()
            .prefix("chasm-debugger-")
            .tempdir()
            .ok();
        let mut availability = config.reason.clone();
        if resources_dir.is_none() {
            availability = Some("Could not create a private debugger resource directory.".into());
        }
        #[cfg(windows)]
        let native_owners = Arc::new(worker::NativeOwners::default());
        let mut timed_out = false;
        if availability.is_none() {
            (availability, timed_out) = probe(&config, std::time::Duration::from_secs(10), #[cfg(windows)] &native_owners).await;
        }
        let (events, _) = broadcast::channel(64);
        let manager = Arc::new(Self {
            config,
            availability: Mutex::new(availability),
            probe_timed_out: std::sync::atomic::AtomicBool::new(timed_out),
            resources_dir,
            events,
            build_admission: Arc::new(tokio::sync::Semaphore::new(1)),
            #[cfg(windows)]
            native_owners,
            stopping: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            foundry_restart_fixture: std::sync::atomic::AtomicBool::new(false),
            registry: Mutex::new(Registry {
                owners: HashMap::new(),
                owner_activity: HashMap::new(),
                resources: HashMap::new(),
                session: None,
                generation: 0,
            }),
        });
        let weak = Arc::downgrade(&manager);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                manager.cleanup_idle().await;
            }
        });
        manager
    }

    /// Compiler integration uses the same owner-scoped, server-generated resources as uploads.
    pub fn register_build_info(
        &self,
        owner: &Owner,
        name: &str,
        content: Value,
    ) -> Result<ResourceInfo, GatewayError> {
        self.register_resource(owner, "build_info", name, content)
    }

    fn register_resource(
        &self,
        owner: &Owner,
        kind: &str,
        name: &str,
        content: Value,
    ) -> Result<ResourceInfo, GatewayError> {
        if !["capture", "build_info"].contains(&kind)
            || !content.is_object()
            || name.is_empty()
            || name.len() > 128
            || name.chars().any(char::is_control)
        {
            return Err(GatewayError::bad("Resource requires capture/build_info kind, a name (1–128 characters), and object content."));
        }
        let bytes = serde_json::to_vec(&content)
            .map_err(|_| GatewayError::bad("Invalid resource JSON."))?;
        if bytes.len() > MAX_BODY {
            return Err(GatewayError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "Debugger resources are limited to 8 MiB.",
            ));
        }
        let mut registry = self.registry.lock().unwrap();
        if !registry.owners.contains_key(&owner.0) {
            return Err(GatewayError::owner_expired());
        }
        if registry.resources.len() >= 64
            || registry.resources.values().map(|r| r.size).sum::<usize>() + bytes.len()
                > 64 * 1024 * 1024
        {
            return Err(GatewayError::conflict(
                "Debugger resource capacity reached; restart the local server to clear resources.",
            ));
        }
        let directory = self
            .resources_dir
            .as_ref()
            .ok_or_else(GatewayError::unavailable)?;
        let info = ResourceInfo {
            id: random_id(),
            name: name.into(),
            kind: kind.into(),
        };
        let path = directory.path().join(format!("{}.json", info.id));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| GatewayError::worker("Could not store debugger resource."))?;
        if file.write_all(&bytes).is_err() {
            let _ = std::fs::remove_file(&path);
            return Err(GatewayError::worker("Could not store debugger resource."));
        }
        registry.resources.insert(
            info.id.clone(),
            Resource {
                info: info.clone(),
                owner: owner.0.clone(),
                path,
                size: bytes.len(),
            },
        );
        Ok(info)
    }

    pub async fn shutdown(&self) -> Result<(), GatewayError> {
        self.stopping
            .store(true, std::sync::atomic::Ordering::Release);
        let session = {
            let registry = self.registry.lock().unwrap();
            registry.session.as_ref().map(|s| (s.envelope.id.clone(), s.envelope.generation))
        };
        if let Some((id, generation)) = session {
            cancel_session(self, &id, generation).await?;
        }
        #[cfg(windows)]
        {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(7);
            while self.native_owners.has_pending() {
                if tokio::time::Instant::now() >= deadline {
                    return Err(GatewayError::worker("Debugger shutdown has an in-flight or unconfirmed worker."));
                }
                if self.native_owners.has_unconfirmed() {
                    self.native_owners.retry().await?;
                } else {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
        Ok(())
    }

    async fn cleanup_idle(&self) {
        let expired = {
            let mut registry = self.registry.lock().unwrap();
            let active_owner = registry
                .session
                .as_ref()
                .filter(|s| s.active)
                .map(|s| s.owner.clone());
            let owners: Vec<_> = registry
                .owner_activity
                .iter()
                .filter(|(owner, seen)| {
                    seen.elapsed() > Duration::from_secs(30 * 60)
                        && active_owner.as_ref() != Some(owner)
                })
                .map(|(owner, _)| owner.clone())
                .collect();
            for owner in &owners {
                registry.owners.remove(owner);
                registry.owner_activity.remove(owner);
            }
            registry.resources.retain(|_, resource| {
                if owners.contains(&resource.owner) {
                    let _ = std::fs::remove_file(&resource.path);
                    false
                } else {
                    true
                }
            });
            registry
                .session
                .as_mut()
                .filter(|s| {
                    s.active
                        && !s.envelope.busy
                        && s.teardown.is_none()
                        && s.last_activity.elapsed() > Duration::from_secs(10 * 60)
                })
                .map(|s| {
                    let operation = Operation::from(&s.envelope);
                    let worker = s.worker.clone();
                    if worker.is_some() {
                        s.teardown = Some(Teardown {
                            operation: operation.clone(), attempt: 1,
                            status: TeardownStatus::Killing, cancelled: true,
                            worker: worker.clone(),
                            #[cfg(windows)] native_owner: false,
                        });
                    }
                    begin_cancellation(s);
                    self.publish(s);
                    (operation, worker)
                })
        };
        if let Some((operation, worker)) = expired {
            let mut guard = worker.as_ref().map(|worker| TeardownGuard::new(self, &operation, 1, Some(worker)));
            let result = match &worker {
                Some(worker) => worker.killer.kill().await,
                None => {
                    #[cfg(windows)]
                    { if self.native_owners.has_unconfirmed() { self.native_owners.retry().await } else { Ok(()) } }
                    #[cfg(not(windows))]
                    { Ok(()) }
                }
            };
            let mut registry = self.registry.lock().unwrap();
            if let Some(s) = registry.session.as_mut().filter(|s| {
                s.envelope.id == operation.id && s.envelope.generation == operation.generation
                    && worker.as_ref().map_or(true, |worker| teardown_is_current(s, &operation, 1, Some(worker)))
            }) {
                if worker.is_some() {
                    settle_teardown(s, result.is_ok());
                }
                s.active = result.is_err();
                s.envelope.state = if result.is_ok() { "cancelled" } else { "failed" }.into();
                s.envelope.error = result.err();
                s.envelope.busy = false;
                s.envelope.revision += 1;
                self.publish(s);
                if let Some(guard) = guard.as_mut() {
                    guard.disarm();
                }
            }
        }
    }

    fn publish(&self, session: &mut Session) {
        session.envelope.sequence += 1;
        session.event_bytes += envelope_bytes(&session.envelope);
        session.events.push_back(session.envelope.clone());
        while session.events.len() > 1
            && (session.events.len() > 64 || session.event_bytes > 16 * 1024 * 1024)
        {
            if let Some(event) = session.events.pop_front() {
                session.event_bytes = session.event_bytes.saturating_sub(envelope_bytes(&event));
            }
        }
        let _ = self.events.send(());
    }

    fn resolve_resource(
        &self,
        owner: &Owner,
        id: &str,
        kind: &str,
    ) -> Result<PathBuf, GatewayError> {
        let builtin = match (id, kind) {
            ("synthetic", "capture") => Some(self.config.example.clone()),
            ("source-demo", "capture") => Some(
                self.config
                    .service_dir
                    .join("examples/web-debugger/source-replay.json"),
            ),
            ("source-demo-build", "build_info") => Some(
                self.config
                    .service_dir
                    .join("examples/web-debugger/build-info.json"),
            ),
            _ => None,
        };
        if let Some(path) = builtin {
            return path
                .canonicalize()
                .ok()
                .filter(|p| p.is_file())
                .ok_or_else(GatewayError::missing);
        }
        let registry = self.registry.lock().unwrap();
        let resource = registry
            .resources
            .get(id)
            .filter(|r| r.owner == owner.0 && r.info.kind == kind)
            .ok_or_else(GatewayError::missing)?;
        let path = resource
            .path
            .canonicalize()
            .map_err(|_| GatewayError::missing())?;
        let root = self
            .resources_dir
            .as_ref()
            .unwrap()
            .path()
            .canonicalize()
            .map_err(|_| GatewayError::missing())?;
        if !path.starts_with(root) || !path.is_file() {
            return Err(GatewayError::missing());
        }
        Ok(path)
    }

    fn target(&self, target: &str) -> Result<PathBuf, GatewayError> {
        let relative = std::path::Path::new(target);
        if target.contains('\\')
            || target.contains(':')
            || relative.is_absolute()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || relative.extension().and_then(|s| s.to_str()) != Some("sol")
        {
            return Err(GatewayError::bad(
                "Foundry target must be a workspace-relative .sol file without traversal.",
            ));
        }
        let root = self
            .config
            .workspace
            .canonicalize()
            .map_err(|_| GatewayError::bad("Debugger workspace does not exist."))?;
        let path = root
            .join(relative)
            .canonicalize()
            .map_err(|_| GatewayError::bad("Foundry target does not exist."))?;
        if !path.starts_with(&root) || !path.is_file() {
            return Err(GatewayError::bad(
                "Foundry target must remain inside the trusted workspace.",
            ));
        }
        // The driver's nearest foundry.toml lookup must not climb into an ancestor project.
        let foundry_root = path
            .parent()
            .unwrap()
            .ancestors()
            .find(|dir| dir.join("foundry.toml").is_file());
        if !foundry_root.is_some_and(|dir| dir.starts_with(&root)) {
            return Err(GatewayError::bad("Foundry mode requires foundry.toml inside the trusted workspace; ancestor projects are not allowed."));
        }
        Ok(path)
    }
}

pub fn router(manager: Arc<Manager>) -> Router {
    Router::new()
        .route("/capabilities", get(capabilities))
        .route("/resources", post(upload))
        .route("/build-info", post(build_info))
        .route("/sessions", post(start))
        .route("/sessions/:id", get(session).delete(dispose))
        .route("/sessions/:id/commands", post(command))
        .route("/sessions/:id/events", get(events))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(
            manager.clone(),
            security::protect,
        ))
        .with_state(manager)
}

async fn capabilities(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
) -> Json<Value> {
    let csrf = manager.registry.lock().unwrap().owners[&owner.0].clone();
    let providers: Vec<_> = manager
        .config
        .providers
        .keys()
        .map(|id| json!({"id": id, "label": id}))
        .collect();
    let mut examples = vec![];
    if manager.config.example.is_file() {
        examples.push(json!({"id":"synthetic", "label":"Synthetic offline replay"}));
    }
    if manager
        .config
        .service_dir
        .join("examples/web-debugger/source-replay.json")
        .is_file()
        && manager
            .config
            .service_dir
            .join("examples/web-debugger/build-info.json")
            .is_file()
    {
        examples.push(json!({"id":"source-demo", "label":"Withdrawal lab (synthetic)", "buildInfoId":"source-demo-build"}));
    }
    Json(
        json!({"available":manager.availability().is_none(), "protocol":PROTOCOL, "providers":providers,
        "backend":if manager.config.native_worker.is_some() { "native" } else { "python" },
        "modes":["offline","replay","fork","foundry"], "reason":manager.availability(), "csrfToken":csrf, "examples":examples}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    kind: String,
    name: String,
    content: Value,
}
async fn upload(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
    Json(body): Json<Upload>,
) -> Result<Json<ResourceInfo>, GatewayError> {
    tokio::task::spawn_blocking(move || {
        manager.register_resource(&owner, &body.kind, &body.name, body.content)
    })
    .await
    .map_err(|_| GatewayError::worker("Resource registration failed."))?
    .map(Json)
}

async fn build_info(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
) -> Result<Json<ResourceInfo>, GatewayError> {
    let build = manager.config.build_info.clone().ok_or_else(|| {
        GatewayError::bad(
            "Workspace build-info generation is unavailable; upload a build_info resource instead.",
        )
    })?;
    let permit = manager
        .build_admission
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            GatewayError::conflict("Workspace build-info generation is already in progress.")
        })?;
    {
        let registry = manager.registry.lock().unwrap();
        // Reserve enough capacity for the largest build before invoking a compiler.
        if registry.resources.len() >= 63
            || registry.resources.values().map(|r| r.size).sum::<usize>() > 56 * 1024 * 1024
        {
            return Err(GatewayError::conflict(
                "Debugger resource capacity is insufficient for a workspace build.",
            ));
        }
    }
    tokio::task::spawn_blocking(move || {
        // Keep admission even if the HTTP client disconnects: blocking compilation is not cancellable.
        let _permit = permit;
        let content = build().map_err(|_| GatewayError::bad("Workspace build-info generation failed. Compile with a locally installed Solidity compiler or upload build-info JSON."))?;
        manager.register_build_info(&owner, "Workspace build info", content)
    }).await.map_err(|_| GatewayError::worker("Workspace build-info task failed."))?.map(Json)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    request_id: String,
    mode: String,
    capture_id: Option<String>,
    build_info_id: Option<String>,
    tx_hash: Option<String>,
    provider_id: Option<String>,
    block_number: Option<u64>,
    to: Option<String>,
    caller: Option<String>,
    data: Option<String>,
    value: Option<String>,
    gas: Option<u64>,
    nonce: Option<u64>,
    gas_price: Option<String>,
    target: Option<String>,
    r#match: Option<String>,
    /// Foundry only: stop on the test's first line (default) or run to the
    /// first breakpoint.
    pause_at_entry: Option<bool>,
    /// Foundry only: `File.sol:LINE`, `*PC` or function names, set before the
    /// first step.
    breakpoints: Option<Vec<String>>,
}

fn fingerprint<T: Serialize>(request: &T) -> Result<u64, GatewayError> {
    let bytes = serde_json::to_vec(request).map_err(|_| GatewayError::bad("Invalid request."))?;
    if bytes.len() > MAX_REQUEST - 1024 {
        return Err(GatewayError::bad("Debugger command is too large."));
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    Ok(hasher.finish())
}
fn request_id(id: &str) -> Result<(), GatewayError> {
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err(GatewayError::bad(
            "requestId must contain 1–128 non-control characters.",
        ));
    }
    Ok(())
}

async fn start(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
    Json(body): Json<Start>,
) -> Result<(StatusCode, Json<Envelope>), GatewayError> {
    request_id(&body.request_id)?;
    let hash = fingerprint(&body)?;
    {
        let registry = manager.registry.lock().unwrap();
        if let Some(session) = &registry.session {
            if session.owner == owner.0 {
                if let Some(previous) = session.requests.get(&body.request_id) {
                    if *previous == hash {
                        return Ok((StatusCode::ACCEPTED, Json(session.envelope.clone())));
                    }
                    return Err(GatewayError::conflict(
                        "requestId was already used for a different request.",
                    ));
                }
            }
            if session.active || session.worker.is_some() || session.teardown.is_some() {
                return Err(GatewayError::conflict(
                    "Dispose the active debugger session before starting another.",
                ));
            }
        }
    }
    manager.ensure_available().await?;
    if !["offline", "replay", "fork", "foundry"].contains(&body.mode.as_str()) {
        return Err(GatewayError::bad("Unsupported debugger mode."));
    }
    let mut params = json!({"mode":body.mode});
    if let Some(id) = &body.capture_id {
        params["capture_path"] = json!(manager.resolve_resource(&owner, id, "capture")?);
    }
    if let Some(id) = &body.build_info_id {
        params["build_info_path"] = json!(manager.resolve_resource(&owner, id, "build_info")?);
    }
    let provider_env = body
        .provider_id
        .as_ref()
        .map(|id| {
            manager
                .config
                .providers
                .get(id)
                .cloned()
                .ok_or_else(|| GatewayError::bad("Unknown configured provider alias."))
        })
        .transpose()?;
    if let Some(env) = &provider_env {
        params["rpc_env"] = json!(env);
    }
    match body.mode.as_str() {
        "offline" if body.capture_id.is_none() => {
            return Err(GatewayError::bad("Offline mode requires captureId."))
        }
        "replay" if body.tx_hash.is_none() || provider_env.is_none() => {
            return Err(GatewayError::bad(
                "Replay requires txHash and a configured providerId.",
            ))
        }
        "fork" if provider_env.is_none() => {
            return Err(GatewayError::bad("Fork requires a configured providerId."))
        }
        "foundry" if body.target.is_none() => {
            return Err(GatewayError::bad(
                "Foundry mode requires a trusted workspace target.",
            ))
        }
        _ => {}
    }
    if let Some(target) = &body.target {
        if body.mode != "foundry" {
            return Err(GatewayError::bad(
                "target is supported only in foundry mode.",
            ));
        }
        params["target_path"] = json!(manager.target(target)?);
    }
    for (key, value) in [
        ("tx_hash", json!(body.tx_hash)),
        ("block_number", json!(body.block_number)),
        ("to", json!(body.to)),
        ("caller", json!(body.caller)),
        ("data", json!(body.data)),
        ("value", json!(body.value)),
        ("gas", json!(body.gas)),
        ("nonce", json!(body.nonce)),
        ("gas_price", json!(body.gas_price)),
        ("match", json!(body.r#match)),
        ("pause_at_entry", json!(body.pause_at_entry)),
        ("breakpoints", json!(body.breakpoints)),
    ] {
        if !value.is_null() {
            params[key] = value;
        }
    }
    let allowed: &[&str] = match body.mode.as_str() {
        "offline" => &["mode", "capture_path", "build_info_path"],
        "replay" => &[
            "mode",
            "capture_path",
            "build_info_path",
            "tx_hash",
            "rpc_env",
        ],
        "fork" => &[
            "mode",
            "build_info_path",
            "block_number",
            "rpc_env",
            "to",
            "caller",
            "data",
            "value",
            "gas",
            "nonce",
            "gas_price",
        ],
        "foundry" => &["mode", "target_path", "match", "pause_at_entry", "breakpoints"],
        _ => unreachable!(),
    };
    if params
        .as_object()
        .unwrap()
        .keys()
        .any(|key| !allowed.contains(&key.as_str()))
    {
        return Err(GatewayError::bad(
            "Request contains fields that are not supported in the selected debugger mode.",
        ));
    }
    let envelope = {
        let mut registry = manager.registry.lock().unwrap();
        if manager.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return Err(GatewayError::unavailable());
        }
        if registry.session.as_ref().is_some_and(|s| s.active || s.worker.is_some() || s.spawning || s.teardown.is_some()) {
            return Err(GatewayError::conflict(
                "A debugger session is already active.",
            ));
        }
        registry.generation += 1;
        let restart = (body.mode == "foundry" && manager.foundry_restart_enabled()).then(|| FoundryRestart {
            launch_specs: body.breakpoints.clone().unwrap_or_default(),
            prepared: params.clone(),
            breakpoints: Vec::new(),
            automatic_breakpoints: Vec::new(),
            build_identity: None,
        });
        let mut session = Session {
            owner: owner.0,
            active: true,
            worker: None,
            spawning: true,
            operation: None,
            teardown: None,
            foundry: body.mode == "foundry",
            restart,
            pending_breakpoint: None,
            events: VecDeque::new(),
            event_bytes: 0,
            last_activity: Instant::now(),
            requests: HashMap::from([(body.request_id, hash)]),
            envelope: Envelope {
                id: random_id(),
                generation: registry.generation,
                revision: 0,
                sequence: 0,
                state: "preparing".into(),
                busy: true,
                snapshot: None,
                error: None,
                result: None,
            },
        };
        manager.publish(&mut session);
        session.operation = Some(session.envelope.sequence);
        let envelope = session.envelope.clone();
        registry.session = Some(session);
        envelope
    };
    let task_manager = manager.clone();
    let operation = Operation::from(&envelope);
    tokio::spawn(async move {
        run_start(task_manager, operation, params, provider_env).await;
    });
    Ok((StatusCode::ACCEPTED, Json(envelope)))
}

async fn run_start(manager: Arc<Manager>, operation: Operation, params: Value, provider_env: Option<String>) {
    let worker = Worker::spawn(&manager.config, provider_env.as_deref(), #[cfg(windows)] Arc::clone(&manager.native_owners)).await;
    let mut cancelling = None;
    let mut published = false;
    {
        let mut registry = manager.registry.lock().unwrap();
        if let Some(session) = registry.session.as_mut().filter(|s| {
            s.envelope.id == operation.id && s.envelope.generation == operation.generation && s.spawning
        }) {
            session.spawning = false;
            if let Some(teardown) = session.teardown.as_mut().filter(|t| {
                t.status == TeardownStatus::Killing && t.cancelled && t.worker.is_none()
            }) {
                if let Ok(worker) = &worker {
                    session.worker = Some(worker.clone());
                    teardown.worker = Some(worker.clone());
                }
                cancelling = Some((teardown.operation.clone(), teardown.attempt));
                manager.publish(session);
            } else if operation_is_current(session, &operation, "start", None) && session.worker.is_none() {
                if let Ok(worker) = &worker {
                    session.worker = Some(worker.clone());
                }
                published = true;
            }
        }
    }
    if let Some((teardown_operation, attempt)) = cancelling {
        let mut guard = TeardownGuard::new(&manager, &teardown_operation, attempt, worker.as_ref().ok());
        let cleanup = match &worker {
            Ok(worker) => worker.killer.kill().await,
            Err(_) => {
                #[cfg(windows)]
                { if manager.native_owners.has_pending() { manager.native_owners.retry().await } else { Ok(()) } }
                #[cfg(not(windows))]
                { Ok(()) }
            }
        };
        let mut registry = manager.registry.lock().unwrap();
        if let Some(session) = registry.session.as_mut().filter(|s| {
            teardown_is_current(s, &teardown_operation, attempt, worker.as_ref().ok())
        }) {
            #[cfg(windows)]
            if worker.is_err() && cleanup.is_err() && manager.native_owners.has_unconfirmed() {
                session.teardown.as_mut().unwrap().native_owner = true;
            }
            settle_teardown(session, cleanup.is_ok());
            session.active = cleanup.is_err();
            session.envelope.state = if cleanup.is_ok() { "cancelled" } else { "failed" }.into();
            session.envelope.busy = false;
            session.envelope.error = cleanup.err();
            session.envelope.revision += 1;
            manager.publish(session);
            guard.disarm();
        }
        return;
    }
    if !published {
        if let Ok(worker) = worker {
            if let Err(error) = worker.killer.kill().await {
                *manager.availability.lock().unwrap() = Some(error.message);
                manager.probe_timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        return;
    }
    match worker {
        Ok(worker) => {
            let request = async {
                let hello = worker.hello().await?;
                let mut params = params;
                let expected = params.get("expected_build_identity").and_then(Value::as_str).map(str::to_owned);
                let identify = params.get("mode").and_then(Value::as_str) == Some("foundry")
                    && manager.foundry_restart_enabled()
                    && hello.pointer("/capabilities/foundry_build_identity").and_then(Value::as_str) == Some(FOUNDRY_BUILD_IDENTITY);
                if expected.is_some() && !identify {
                    return Err(GatewayError::worker("The new worker cannot verify the Foundry build identity."));
                }
                if identify {
                    params["foundry_build_identity"] = json!(FOUNDRY_BUILD_IDENTITY);
                }
                let result = worker.request("start", params).await?;
                if identify {
                    let observed = result.get("build_identity").and_then(Value::as_str).filter(|value| valid_foundry_identity(value));
                    if observed.is_none() || expected.as_deref().is_some_and(|expected| observed != Some(expected)) {
                        return Err(GatewayError::worker("The new worker did not confirm the expected Foundry build identity."));
                    }
                }
                Ok(result)
            };
            let result = deadline(&manager, request).await;
            finish(&manager, &operation, "start", result, worker).await;
        }
        Err(error) => {
            let mut registry = manager.registry.lock().unwrap();
            if let Some(session) = registry.session.as_mut().filter(|s| {
                s.envelope.id == operation.id && s.envelope.generation == operation.generation
                    && session_start_failed(s, &operation)
            }) {
                session.operation = None;
                session.envelope.busy = false;
                session.envelope.state = "failed".into();
                session.envelope.revision += 1;
                session.envelope.error = Some(error);
                manager.publish(session);
            }
        }
    }
}

fn session_start_failed(session: &Session, operation: &Operation) -> bool {
    session.operation == Some(operation.sequence) && session.teardown.is_none() && session.worker.is_none()
}

async fn deadline<F>(manager: &Manager, operation: F) -> Result<Value, GatewayError>
where
    F: std::future::Future<Output = Result<Value, GatewayError>>,
{
    tokio::time::timeout(manager.config.timeout, operation).await.unwrap_or_else(|_| {
        let mut error = GatewayError::worker("Debugger operation timed out. Its outcome is unknown; worker termination is being attempted. Dispose this session before restarting; do not retry mutations.");
        error.code = "timeout_unknown".into(); Err(error)
    })
}

fn clear_session_snapshot(session: &mut Session) {
    session.envelope.snapshot = None;
    session.envelope.result = None;
    session.envelope.revision += 1;
    session.events.clear();
    session.event_bytes = 0;
}

fn begin_cancellation(session: &mut Session) {
    if session.envelope.busy && session.envelope.state != "cancelling" {
        clear_session_snapshot(session);
    }
    session.operation = None;
    if let Some(teardown) = session.teardown.as_mut() {
        teardown.cancelled = true;
    }
    session.envelope.state = "cancelling".into();
    session.envelope.busy = true;
}

fn same_worker<T>(current: Option<&Arc<T>>, worker: &Arc<T>) -> bool {
    current.is_some_and(|current| Arc::ptr_eq(current, worker))
}

fn operation_is_current(
    session: &Session,
    operation: &Operation,
    method: &str,
    worker: Option<&Arc<Worker>>,
) -> bool {
    session.envelope.id == operation.id
        && session.envelope.generation == operation.generation
        && session.operation == Some(operation.sequence)
        && session.teardown.is_none()
        && session.active
        && session.envelope.busy
        && session.envelope.state == (if method == "start" { "preparing" } else { "running" })
        && worker.map_or(true, |worker| same_worker(session.worker.as_ref(), worker))
}

fn claim_teardown(
    session: &mut Session,
    operation: &Operation,
    method: &str,
    worker: Option<&Arc<Worker>>,
) -> bool {
    if !operation_is_current(session, operation, method, worker) {
        return false;
    }
    session.teardown = Some(Teardown {
        operation: operation.clone(),
        attempt: 1,
        status: TeardownStatus::Killing,
        cancelled: false,
        worker: worker.cloned(),
        #[cfg(windows)] native_owner: false,
    });
    true
}

fn teardown_is_current(
    session: &Session,
    operation: &Operation,
    attempt: u64,
    worker: Option<&Arc<Worker>>,
) -> bool {
    session.envelope.id == operation.id
        && session.envelope.generation == operation.generation
        && session.teardown.as_ref().is_some_and(|teardown| {
            teardown.operation == *operation
                && teardown.attempt == attempt
                && teardown.status == TeardownStatus::Killing
        })
        && worker.map_or(true, |worker| {
            same_worker(session.worker.as_ref(), worker)
                && same_worker(session.teardown.as_ref().and_then(|t| t.worker.as_ref()), worker)
        })
}

fn settle_teardown(session: &mut Session, successful: bool) -> bool {
    let cancelled = session.teardown.as_ref().unwrap().cancelled;
    if successful {
        session.worker = None;
        session.teardown = None;
    } else {
        session.teardown.as_mut().unwrap().status = TeardownStatus::Unconfirmed;
    }
    cancelled
}

struct TeardownGuard<'a> {
    manager: &'a Manager,
    operation: Operation,
    attempt: u64,
    worker: Option<Arc<Worker>>,
    armed: bool,
}

impl<'a> TeardownGuard<'a> {
    fn new(manager: &'a Manager, operation: &Operation, attempt: u64, worker: Option<&Arc<Worker>>) -> Self {
        Self {
            manager,
            operation: operation.clone(),
            attempt,
            worker: worker.cloned(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TeardownGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(mut registry) = self.manager.registry.lock() else { return; };
        let Some(session) = registry.session.as_mut().filter(|s| {
            teardown_is_current(s, &self.operation, self.attempt, self.worker.as_ref())
        }) else { return; };
        if session.envelope.busy && session.envelope.state != "cancelling" {
            clear_session_snapshot(session);
        }
        settle_teardown(session, false);
        session.operation = None;
        session.active = true;
        session.envelope.busy = false;
        session.envelope.state = "failed".into();
        session.envelope.error = Some(GatewayError::worker("Debugger cleanup unconfirmed; termination task stopped before confirmation."));
        session.envelope.result = None;
        session.envelope.revision += 1;
        self.manager.publish(session);
    }
}

fn invalidate_session(
    session: &mut Session,
    operation: &Operation,
    method: &str,
    worker: Option<&Arc<Worker>>,
    error: &GatewayError,
) -> bool {
    if !operation_is_current(session, operation, method, worker) {
        return false;
    }
    clear_session_snapshot(session);
    session.envelope.error = Some(error.clone());
    true
}

fn apply_failure(envelope: &mut Envelope, error: GatewayError, fatal: bool) {
    envelope.state = if fatal {
        "failed"
    } else {
        envelope.snapshot.as_ref().map(snapshot_state).unwrap_or("paused")
    }.into();
    envelope.error = Some(error);
    envelope.result = None;
}

async fn finish(
    manager: &Manager,
    operation: &Operation,
    method: &str,
    mut result: Result<Value, GatewayError>,
    worker: Arc<Worker>,
) {
    let invalid = result.as_ref().err().is_some_and(|e| e.code == "session_invalid");
    let fatal =
        result.as_ref().err().is_some_and(|e| e.fatal) || (method == "start" && result.is_err());
    if !fatal {
        complete(manager, operation, method, result, false, false, Some(&worker));
        return;
    }
    {
        let mut registry = manager.registry.lock().unwrap();
        let Some(session) = registry.session.as_mut() else { return; };
        if !operation_is_current(session, operation, method, Some(&worker)) {
            return;
        }
        if invalid && invalidate_session(session, operation, method, Some(&worker), result.as_ref().unwrap_err()) {
            manager.publish(session);
        }
        if !claim_teardown(session, operation, method, Some(&worker)) {
            return;
        }
    }
    let mut guard = TeardownGuard::new(manager, operation, 1, Some(&worker));
    let cleanup = worker.killer.kill().await;
    let mut registry = manager.registry.lock().unwrap();
    let Some(session) = registry.session.as_mut().filter(|s| teardown_is_current(s, operation, 1, Some(&worker))) else {
        return;
    };
    let cancelled = settle_teardown(session, cleanup.is_ok());
    session.operation = None;
    session.envelope.busy = false;
    session.envelope.revision += 1;
    if cancelled {
        session.active = cleanup.is_err();
        session.envelope.state = if cleanup.is_ok() { "cancelled" } else { "failed" }.into();
        session.envelope.error = cleanup.err();
        session.envelope.result = None;
    } else {
        if let Err(error) = cleanup {
            if invalid {
                if let Err(original) = &mut result {
                    original.message = format!("Worker cleanup unconfirmed. {}", original.message)
                        .chars().take(2048).collect();
                }
            } else {
                result = Err(error);
            }
        }
        apply_failure(&mut session.envelope, result.unwrap_err(), true);
    }
    manager.publish(session);
    guard.disarm();
}

fn complete(
    manager: &Manager,
    operation: &Operation,
    method: &str,
    result: Result<Value, GatewayError>,
    fatal: bool,
    cleanup_failed: bool,
    worker: Option<&Arc<Worker>>,
) -> bool {
    let mut registry = manager.registry.lock().unwrap();
    let Some(session) = registry
        .session
        .as_mut()
        .filter(|s| operation_is_current(s, operation, method, worker))
    else {
        return false;
    };
    session.operation = None;
    session.envelope.busy = false;
    session.envelope.revision += 1;
    match result {
        Ok(result) => {
            let snapshot = if ["start", "snapshot", "navigate"].contains(&method) {
                Some(result.clone())
            } else {
                result.get("snapshot").filter(|v| v.is_object()).cloned()
            };
            if let Some(mut snapshot) = snapshot {
                if method == "start" && session.foundry {
                    let identity = snapshot.as_object_mut().and_then(|snapshot| snapshot.remove("build_identity"))
                        .and_then(|value| value.as_str().filter(|value| valid_foundry_identity(value)).map(str::to_owned));
                    let automatic = snapshot.as_object_mut().and_then(|snapshot| snapshot.remove("automatic_breakpoints"))
                        .and_then(|value| value.as_array().and_then(|ids| ids.iter().map(Value::as_u64).collect::<Option<Vec<_>>>()));
                    if manager.config.native_worker.is_some() && (identity.is_none() || automatic.is_none()) {
                        session.restart = None;
                    } else if let Some(plan) = session.restart.as_mut() {
                        plan.build_identity = identity;
                        plan.automatic_breakpoints = automatic.unwrap_or_default();
                    }
                }
                reconcile_foundry_breakpoints(session, &mut snapshot, method == "start");
                session.envelope.state = snapshot_state(&snapshot).into();
                session.envelope.snapshot = Some(snapshot);
            } else if session.envelope.state == "running" {
                session.envelope.state = "paused".into();
                if ["breakpoint", "command"].contains(&method) {
                    session.restart = None;
                }
            }
            session.envelope.result = if ["start", "snapshot", "navigate"].contains(&method) {
                None
            } else {
                let mut result = result;
                if let Some(object) = result.as_object_mut() {
                    object.remove("snapshot");
                }
                Some(result)
            };
            session.envelope.error = None;
        }
        Err(error) => {
            if method == "breakpoint" {
                session.restart = None;
            }
            apply_failure(&mut session.envelope, error, fatal);
        }
    }
    session.pending_breakpoint = None;
    if session.foundry && session.restart.is_none() {
        if let Some(capabilities) = session.envelope.snapshot.as_mut()
            .and_then(|snapshot| snapshot.get_mut("capabilities"))
            .and_then(Value::as_object_mut)
        {
            capabilities.insert("restart".into(), json!(false));
        }
    }
    if fatal && !cleanup_failed {
        session.worker = None;
    }
    manager.publish(session);
    true
}

fn valid_foundry_identity(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| hex.len() == 64
        && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

fn foundry_breakpoint_rows(snapshot: &Value) -> Option<Vec<&Value>> {
    snapshot.get("breakpoints")?.get("breakpoints")?.as_array().map(|rows| rows.iter().collect())
}

fn foundry_breakpoint_matches(spec: &str, row: &Value) -> bool {
    let Some(actual) = row.get("description").and_then(Value::as_str)
        .and_then(|text| text.split_whitespace().nth(2)) else { return false; };
    if actual == spec {
        return true;
    }
    if let (Some((file, line)), Some((actual_file, actual_line))) =
        (spec.rsplit_once(':'), actual.rsplit_once(':')) {
        return file == actual_file && line.parse::<usize>().is_ok()
            && actual_line.parse::<usize>().is_ok_and(|line| line > 0);
    }
    if let (Some(pc), Some(actual_pc)) = (spec.strip_prefix('*'), actual.strip_prefix("*0x")) {
        let pc = pc.strip_prefix("0x").map(|value| usize::from_str_radix(value, 16))
            .unwrap_or_else(|| pc.parse());
        return matches!((pc, usize::from_str_radix(actual_pc, 16)),
            (Ok(expected), Ok(actual)) if expected == actual);
    }
    !spec.contains([':', '*']) && actual.ends_with(&format!(".{spec}"))
}

fn reconcile_foundry_breakpoints(session: &mut Session, snapshot: &mut Value, initial: bool) {
    let Some(plan) = session.restart.as_mut() else { return; };
    let Some(mut rows) = foundry_breakpoint_rows(snapshot) else {
        session.restart = None;
        return;
    };
    for id in &plan.automatic_breakpoints {
        let Some(index) = rows.iter().position(|row| row.get("id").and_then(Value::as_u64) == Some(*id)
            && row.get("enabled").and_then(Value::as_bool) == Some(true)
            && row.get("temporary").and_then(Value::as_bool) == Some(false)
            && row.get("condition").is_some_and(Value::is_null)) else {
            session.restart = None;
            return;
        };
        rows.remove(index);
    }
    let mut expected = plan.breakpoints.clone();
    if initial {
        if rows.len() != plan.launch_specs.len() {
            session.restart = None;
            return;
        }
        expected = rows.iter().zip(&plan.launch_specs).filter_map(|(row, spec)|
            Some((row.get("id")?.as_u64()?, spec.clone()))).collect();
    } else if let Some(change) = session.pending_breakpoint.as_ref() {
        match change.get("action").and_then(Value::as_str) {
            Some("add") if change.get("condition").is_none() => {
                let Some(spec) = change.get("location").and_then(Value::as_str) else {
                    session.restart = None;
                    return;
                };
                let added: Vec<_> = rows.iter().filter_map(|row| {
                    let id = row.get("id")?.as_u64()?;
                    (!expected.iter().any(|(existing, _)| *existing == id)).then_some(id)
                }).collect();
                if added.len() != 1 {
                    session.restart = None;
                    return;
                }
                expected.push((added[0], spec.to_owned()));
            }
            Some("delete") => {
                let Some(id) = change.get("id").and_then(Value::as_u64) else {
                    session.restart = None;
                    return;
                };
                expected.retain(|(existing, _)| *existing != id);
            }
            Some("list") => {}
            _ => {
                session.restart = None;
                return;
            }
        }
    }
    expected.sort_by_key(|(id, _)| *id);
    if expected.len() > 32 || expected.len() != rows.len() || rows.iter().zip(&expected).any(|(row, (id, spec))| {
        row.get("id").and_then(Value::as_u64) != Some(*id)
            || row.get("enabled").and_then(Value::as_bool) != Some(true)
            || row.get("temporary").and_then(Value::as_bool) != Some(false)
            || !row.get("condition").is_some_and(Value::is_null)
            || !foundry_breakpoint_matches(spec, row)
    }) {
        session.restart = None;
        return;
    }
    plan.breakpoints = expected;
    if let Some(capabilities) = snapshot.get_mut("capabilities").and_then(Value::as_object_mut) {
        capabilities.insert("restart".into(), json!(true));
    } else {
        session.restart = None;
    }
}

fn envelope_bytes(envelope: &Envelope) -> usize {
    // Counting serialization avoids retaining an extra large encoded copy in the event ring.
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, envelope);
    count.0
}

fn snapshot_state(snapshot: &Value) -> &'static str {
    let status = snapshot.get("status");
    let state = status
        .and_then(Value::as_str)
        .or_else(|| status.and_then(|s| s.get("state")).and_then(Value::as_str))
        .or_else(|| status.and_then(|s| s.get("status")).and_then(Value::as_str));
    if status.is_some_and(|s| {
        s.get("finished").and_then(Value::as_bool) == Some(true)
            || s.get("halted").and_then(Value::as_bool) == Some(true)
    }) || snapshot.get("finished").and_then(Value::as_bool) == Some(true)
    {
        return "finished";
    }
    match state {
        Some("finished" | "halted" | "completed" | "reverted" | "stopped") => "finished",
        Some("running") => "running",
        _ => "paused",
    }
}

async fn session(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
    Path(id): Path<String>,
) -> Result<Json<Envelope>, GatewayError> {
    let registry = manager.registry.lock().unwrap();
    let session = owned_session(&registry, &owner, &id)?;
    Ok(Json(session.envelope.clone()))
}
fn owned_session<'a>(
    registry: &'a Registry,
    owner: &Owner,
    id: &str,
) -> Result<&'a Session, GatewayError> {
    registry
        .session
        .as_ref()
        .filter(|s| s.envelope.id == id && s.owner == owner.0)
        .ok_or_else(GatewayError::missing)
}

fn owned_generation<'a>(
    registry: &'a Registry,
    owner: &Owner,
    id: &str,
    generation: u64,
) -> Result<&'a Session, GatewayError> {
    owned_session(registry, owner, id).and_then(|session| {
        if session.envelope.generation == generation {
            Ok(session)
        } else {
            Err(GatewayError::missing())
        }
    })
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommandRequest {
    request_id: String,
    generation: u64,
    expected_revision: u64,
    method: String,
    params: Value,
}

fn safe_params(params: &Value, method: &str) -> bool {
    match params {
        Value::Object(map) => map.iter().all(|(key, value)| {
            let key = key.to_ascii_lowercase();
            if key == "target" {
                return method == "mutate"
                    && value.as_str().is_some_and(|target| {
                        ["storage", "memory", "stack", "gas", "pc", "variable"].contains(&target)
                    });
            }
            ![
                "path",
                "capture_path",
                "build_info_path",
                "target_path",
                "captureid",
                "buildinfoid",
                "rpc_url",
                "rpcurl",
                "rpc_env",
                "providerid",
                "url",
                "workspace",
                "cwd",
                "output_path",
                "filename",
            ]
            .contains(&key.as_str())
                && safe_params(value, method)
        }),
        Value::Array(items) => items.iter().all(|item| safe_params(item, method)),
        _ => true,
    }
}

async fn command(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
    Path(id): Path<String>,
    Json(body): Json<CommandRequest>,
) -> Result<(StatusCode, Json<Envelope>), GatewayError> {
    request_id(&body.request_id)?;
    if ![
        "snapshot",
        "navigate",
        "breakpoint",
        "evaluate",
        "mutate",
        "command",
        "export_capture",
    ]
    .contains(&body.method.as_str())
        || !body.params.is_object()
        || !safe_params(&body.params, &body.method)
    {
        return Err(GatewayError::bad(
            "Unsupported debugger method or unsafe command parameters.",
        ));
    }
    let hash = fingerprint(&body)?;
    let restart = body.method == "navigate"
        && body.params.get("action").and_then(Value::as_str) == Some("restart");
    let (worker, envelope, foundry_restart) = {
        let mut registry = manager.registry.lock().unwrap();
        let next_generation = registry.generation.checked_add(1);
        let session = registry
            .session
            .as_mut()
            .filter(|s| s.envelope.id == id && s.owner == owner.0)
            .ok_or_else(GatewayError::missing)?;
        if let Some(previous) = session.requests.get(&body.request_id) {
            if *previous == hash {
                return Ok((StatusCode::ACCEPTED, Json(session.envelope.clone())));
            }
            return Err(GatewayError::conflict(
                "requestId was already used for a different request.",
            ));
        }
        if !session.active || session.envelope.state == "failed" || session.teardown.is_some() {
            return Err(GatewayError::conflict(
                "Debugger session must be disposed and restarted.",
            ));
        }
        if session.envelope.generation != body.generation
            || session.envelope.revision != body.expected_revision
        {
            return Err(GatewayError::conflict(
                "Stale debugger generation or revision; fetch the latest session.",
            ));
        }
        if session.envelope.busy {
            return Err(GatewayError::conflict(
                "A debugger operation is already in flight.",
            ));
        }
        let foundry_restart = restart && session.foundry;
        if foundry_restart && body.params != json!({"action":"restart"}) {
            return Err(GatewayError::bad("Foundry restart accepts no additional parameters."));
        }
        if foundry_restart && (!manager.foundry_restart_enabled() || session.restart.is_none()
            || next_generation != session.envelope.generation.checked_add(1)
            || !matches!(session.envelope.state.as_str(), "paused" | "finished")) {
            return Err(GatewayError::service("unsupported", "Foundry restart requires a confirmed native session and reproducible breakpoints."));
        }
        if session.requests.len() >= 256 {
            return Err(GatewayError::conflict("Session request history is full; dispose and start another session. Request ids are never evicted or replayed."));
        }
        let worker = session
            .worker
            .clone()
            .ok_or_else(|| GatewayError::conflict("Debugger worker is unavailable."))?;
        session.requests.insert(body.request_id, hash);
        session.pending_breakpoint = (body.method == "breakpoint").then(|| body.params.clone());
        session.last_activity = Instant::now();
        session.envelope.busy = true;
        session.envelope.state = "running".into();
        session.envelope.result = None;
        session.envelope.error = None;
        manager.publish(session);
        session.operation = Some(session.envelope.sequence);
        (worker, session.envelope.clone(), foundry_restart)
    };
    let task_manager = manager.clone();
    let operation = Operation::from(&envelope);
    tokio::spawn(async move {
        if foundry_restart {
            run_foundry_restart(task_manager, operation, worker).await;
        } else {
            let result = deadline(&task_manager, worker.request(&body.method, body.params)).await;
            finish(&task_manager, &operation, &body.method, result, worker).await;
        }
    });
    Ok((StatusCode::ACCEPTED, Json(envelope)))
}

async fn run_foundry_restart(manager: Arc<Manager>, operation: Operation, worker: Arc<Worker>) {
    {
        let mut registry = manager.registry.lock().unwrap();
        let Some(session) = registry.session.as_mut() else { return; };
        if !claim_teardown(session, &operation, "navigate", Some(&worker)) {
            return;
        }
    }
    let mut guard = TeardownGuard::new(&manager, &operation, 1, Some(&worker));
    let cleanup = worker.killer.kill().await;
    let next = {
        let mut registry = manager.registry.lock().unwrap();
        let Some(next_generation) = registry.generation.checked_add(1) else { return; };
        let Some(session) = registry.session.as_mut().filter(|session|
            teardown_is_current(session, &operation, 1, Some(&worker))) else { return; };
        let cancelled = settle_teardown(session, cleanup.is_ok());
        session.operation = None;
        match cleanup {
            Err(error) => {
                session.envelope.busy = false;
                session.envelope.state = "failed".into();
                session.envelope.error = Some(error);
                session.envelope.result = None;
                session.envelope.revision += 1;
                manager.publish(session);
                guard.disarm();
                return;
            }
            Ok(()) if cancelled || manager.stopping.load(std::sync::atomic::Ordering::Acquire) => {
                session.active = false;
                session.envelope.busy = false;
                session.envelope.state = "cancelled".into();
                session.envelope.snapshot = None;
                session.envelope.result = None;
                session.envelope.revision += 1;
                manager.publish(session);
                guard.disarm();
                return;
            }
            Ok(()) => {}
        }
        if session.envelope.generation.checked_add(1) != Some(next_generation) {
            session.envelope.busy = false;
            session.envelope.state = "failed".into();
            session.envelope.error = Some(GatewayError::conflict("Debugger generation ownership changed; restart was not rearmed."));
            session.envelope.snapshot = None;
            session.envelope.result = None;
            session.envelope.revision += 1;
            manager.publish(session);
            guard.disarm();
            return;
        }
        let Some(plan) = session.restart.as_mut() else { return; };
        plan.launch_specs = plan.breakpoints.iter().map(|(_, spec)| spec.clone()).collect();
        plan.breakpoints.clear();
        let mut params = plan.prepared.clone();
        params["breakpoints"] = json!(plan.launch_specs.clone());
        if let Some(identity) = &plan.build_identity {
            params["expected_build_identity"] = json!(identity);
        }
        registry.generation = next_generation;
        let session = registry.session.as_mut().unwrap();
        session.envelope.generation = next_generation;
        session.envelope.revision = 0;
        session.envelope.sequence = 0;
        session.envelope.snapshot = None;
        session.envelope.result = None;
        session.envelope.error = None;
        session.envelope.state = "preparing".into();
        session.envelope.busy = true;
        session.spawning = true;
        session.pending_breakpoint = None;
        session.events.clear();
        session.event_bytes = 0;
        manager.publish(session);
        session.operation = Some(session.envelope.sequence);
        guard.disarm();
        Some((Operation::from(&session.envelope), params))
    };
    drop(guard);
    if let Some((next_operation, params)) = next {
        run_start(manager, next_operation, params, None).await;
    }
}

async fn dispose(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
    Path(id): Path<String>,
) -> Result<Json<Envelope>, GatewayError> {
    let generation = {
        let registry = manager.registry.lock().unwrap();
        owned_session(&registry, &owner, &id)?.envelope.generation
    };
    let cleanup = manager.clone();
    tokio::spawn(async move {
        cancel_session(&cleanup, &id, generation).await.map(Json)
    })
    .await
    .map_err(|_| GatewayError::worker("Debugger cancellation failed."))?
}

async fn cancel_session(manager: &Manager, id: &str, generation: u64) -> Result<Envelope, GatewayError> {
    cancel_session_until(manager, id, generation, tokio::time::Instant::now() + Duration::from_secs(7)).await
}

async fn cleanup_before_deadline(
    deadline: tokio::time::Instant,
    cleanup: impl std::future::Future<Output = Result<(), GatewayError>>,
) -> Result<(), GatewayError> {
    tokio::time::timeout_at(deadline, cleanup).await.unwrap_or_else(|_| {
        Err(GatewayError::worker("Debugger cleanup deadline elapsed; termination is unconfirmed."))
    })
}

async fn cancel_session_until(
    manager: &Manager,
    id: &str,
    generation: u64,
    cleanup_deadline: tokio::time::Instant,
) -> Result<Envelope, GatewayError> {
    let mut receiver = manager.events.subscribe();
    let mut waiting: Option<(Operation, u64)> = None;
    loop {
        let cleanup = {
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut()
                .filter(|s| s.envelope.id == id && s.envelope.generation == generation)
                .ok_or_else(GatewayError::missing)?;
            if !session.active {
                return Ok(session.envelope.clone());
            }
            if tokio::time::Instant::now() >= cleanup_deadline {
                return Err(GatewayError::worker("Debugger cleanup deadline elapsed; termination is unconfirmed."));
            }
            if let Some((operation, attempt)) = &waiting {
                if !session.teardown.as_ref().is_some_and(|t| {
                    t.operation == *operation && t.attempt == *attempt && t.status == TeardownStatus::Killing
                }) {
                    return Err(session.envelope.error.clone().unwrap_or_else(|| GatewayError::worker(
                        "Debugger cleanup unconfirmed; termination owner changed before confirmation.")));
                }
            }
            if session.spawning {
                if session.teardown.is_none() {
                    let operation = Operation::from(&session.envelope);
                    session.teardown = Some(Teardown {
                        operation, attempt: 1, status: TeardownStatus::Killing,
                        cancelled: true, worker: None,
                        #[cfg(windows)] native_owner: false,
                    });
                }
                if session.envelope.state != "cancelling" {
                    begin_cancellation(session);
                    manager.publish(session);
                }
                let teardown = session.teardown.as_ref().unwrap();
                waiting = Some((teardown.operation.clone(), teardown.attempt));
                None
            } else if session.teardown.as_ref().is_some_and(|t| t.status == TeardownStatus::Killing) {
                if waiting.is_none() {
                    let teardown = session.teardown.as_ref().unwrap();
                    waiting = Some((teardown.operation.clone(), teardown.attempt));
                }
                if session.envelope.state != "cancelling" {
                    begin_cancellation(session);
                    manager.publish(session);
                }
                None
            } else {
                if session.teardown.as_ref().is_some_and(|teardown| {
                    teardown.status == TeardownStatus::Unconfirmed
                        && !session.worker.as_ref().is_some_and(|worker| {
                            teardown.worker.as_ref().is_some_and(|claimed| Arc::ptr_eq(claimed, worker))
                        })
                        && {
                            #[cfg(windows)]
                            { !teardown.native_owner }
                            #[cfg(not(windows))]
                            { true }
                        }
                }) {
                    return Err(GatewayError::worker("Debugger cleanup unconfirmed; worker ownership cannot be verified."));
                }
                begin_cancellation(session);
                let worker = session.worker.clone();
                #[cfg(windows)]
                let native_owner = session.teardown.as_ref().is_some_and(|t| t.native_owner)
                    || (session.teardown.is_none() && manager.native_owners.has_unconfirmed());
                #[cfg(not(windows))]
                let native_owner = false;
                let claim = (worker.is_some() || native_owner).then(|| {
                    if let Some(teardown) = session.teardown.as_mut() {
                        teardown.attempt += 1;
                        teardown.status = TeardownStatus::Killing;
                        (teardown.operation.clone(), teardown.attempt)
                    } else {
                        let operation = Operation::from(&session.envelope);
                        session.teardown = Some(Teardown {
                            operation: operation.clone(), attempt: 1,
                            status: TeardownStatus::Killing, cancelled: true,
                            worker: worker.clone(),
                            #[cfg(windows)] native_owner: worker.is_none() && manager.native_owners.has_unconfirmed(),
                        });
                        (operation, 1)
                    }
                });
                manager.publish(session);
                Some((worker, claim))
            }
        };
        let Some((worker, claim)) = cleanup else {
            match tokio::time::timeout_at(cleanup_deadline, receiver.recv()).await {
                Ok(Ok(())) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => return Err(GatewayError::worker("Debugger cancellation interrupted; cleanup is unconfirmed.")),
                Err(_) => return Err(GatewayError::worker("Debugger cleanup unconfirmed; termination did not finish before the wait deadline.")),
            }
        };
        let mut guard = claim.as_ref().map(|(operation, attempt)|
            TeardownGuard::new(manager, operation, *attempt, worker.as_ref()));
        let result = match &worker {
            Some(worker) => cleanup_before_deadline(cleanup_deadline, worker.killer.kill()).await,
            None => {
                #[cfg(windows)]
                { if manager.native_owners.has_pending() {
                    cleanup_before_deadline(cleanup_deadline, manager.native_owners.retry()).await
                } else { Ok(()) } }
                #[cfg(not(windows))]
                { Ok(()) }
            }
        };
        let mut registry = manager.registry.lock().unwrap();
        let session = registry.session.as_mut()
            .filter(|s| s.envelope.id == id && s.envelope.generation == generation)
            .ok_or_else(GatewayError::missing)?;
        if let Some((operation, attempt)) = &claim {
            if !teardown_is_current(session, operation, *attempt, worker.as_ref()) {
                return Err(GatewayError::conflict("Debugger cleanup ownership changed."));
            }
            settle_teardown(session, result.is_ok());
        }
        session.active = result.is_err();
        session.envelope.busy = false;
        session.envelope.state = if result.is_ok() { "cancelled" } else { "failed" }.into();
        session.envelope.error = result.as_ref().err().cloned();
        session.envelope.result = None;
        session.envelope.revision += 1;
        manager.publish(session);
        if let Some(guard) = guard.as_mut() {
            guard.disarm();
        }
        result?;
        return Ok(session.envelope.clone());
    }
}

#[derive(Deserialize)]
struct EventQuery {
    after: Option<u64>,
    sequence: Option<u64>,
}
async fn events(
    State(manager): State<Arc<Manager>>,
    Extension(owner): Extension<Owner>,
    Path(id): Path<String>,
    Query(query): Query<EventQuery>,
    websocket: WebSocketUpgrade,
) -> Result<Response, GatewayError> {
    let generation = {
        let registry = manager.registry.lock().unwrap();
        owned_session(&registry, &owner, &id)?.envelope.generation
    };
    Ok(websocket.on_upgrade(move |socket| {
        event_socket(socket, manager, owner, id, generation, query.after.or(query.sequence))
    }))
}

async fn event_socket(
    mut socket: WebSocket,
    manager: Arc<Manager>,
    owner: Owner,
    id: String,
    generation: u64,
    after: Option<u64>,
) {
    let mut receiver = manager.events.subscribe();
    let initial = {
        let registry = manager.registry.lock().unwrap();
        match owned_generation(&registry, &owner, &id, generation) {
            Ok(session) => {
                let missed: Vec<_> = after
                    .filter(|n| {
                        *n < session.envelope.sequence
                            && session
                                .events
                                .front()
                                .is_some_and(|e| n.saturating_add(1) >= e.sequence)
                    })
                    .map(|n| {
                        session
                            .events
                            .iter()
                            .filter(|e| e.sequence > n)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                if missed.is_empty() {
                    vec![session.envelope.clone()]
                } else {
                    missed
                }
            }
            Err(_) => return,
        }
    };
    let mut last = 0;
    for envelope in initial {
        last = envelope.sequence;
        if !send_event(&mut socket, &envelope).await {
            return;
        }
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if manager.stopping.load(std::sync::atomic::Ordering::Acquire) {
                    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
                    return;
                }
            },
            incoming = socket.recv() => match incoming { Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return, _ => {} },
            event = receiver.recv() => {
                let envelope = match event {
                    Err(broadcast::error::RecvError::Closed) => return,
                    Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {
                        let registry = manager.registry.lock().unwrap();
                        match owned_generation(&registry, &owner, &id, generation) { Ok(s) => s.envelope.clone(), Err(_) => return }
                    }
                };
                if envelope.sequence <= last { continue; }
                last = envelope.sequence;
                if !send_event(&mut socket, &envelope).await { return; }
            }
        }
    }
}

async fn send_event(socket: &mut WebSocket, envelope: &Envelope) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(5),
            socket.send(Message::Text(serde_json::to_string(envelope).unwrap()))
        )
        .await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
mod invalid_session_tests {
    use super::*;

    #[test]
    fn foundry_breakpoint_normalization_keeps_only_replayable_locations() {
        let line = json!({"description":"1 line Token.t.sol:18"});
        assert!(foundry_breakpoint_matches("Token.t.sol:17", &line));
        assert!(!foundry_breakpoint_matches("Other.t.sol:17", &line));
        assert!(foundry_breakpoint_matches("testMintAsOwner", &json!({"description":"2 function TokenTest.testMintAsOwner"})));
        assert!(foundry_breakpoint_matches("*1", &json!({"description":"3 pc *0x1"})));
        assert!(!foundry_breakpoint_matches("*2", &json!({"description":"3 pc *0x1"})));
    }

    fn synthetic_session() -> Session {
        let envelope = Envelope {
            id: "synthetic".into(), generation: 1, revision: 1, sequence: 1,
            state: "running".into(), busy: true,
            snapshot: Some(json!({"status": {"state": "paused"}, "pc": 42})),
            error: None, result: Some(json!({"old": true})),
        };
        Session {
            owner: "owner".into(), events: VecDeque::from([envelope.clone()]),
            event_bytes: envelope_bytes(&envelope), envelope, active: true, worker: None, spawning: false,
            operation: Some(1), teardown: None, foundry: false, restart: None,
            pending_breakpoint: None, requests: HashMap::new(), last_activity: Instant::now(),
        }
    }

    fn synthetic_manager(session: Session) -> Arc<Manager> {
        let (events, _) = broadcast::channel(8);
        Arc::new(Manager {
            config: Config {
                workspace: PathBuf::new(), python: PathBuf::new(), native_worker: None,
                service_dir: PathBuf::new(), example: PathBuf::new(), port: 0,
                dev_origin: None, providers: Default::default(), timeout: Duration::from_secs(1),
                build_info: None, reason: None, worker_script: None, worker_path: None,
            },
            registry: Mutex::new(Registry {
                owners: HashMap::new(), owner_activity: HashMap::new(), resources: HashMap::new(),
                session: Some(session), generation: 1,
            }),
            resources_dir: None,
            availability: Mutex::new(None),
            probe_timed_out: std::sync::atomic::AtomicBool::new(false),
            events,
            build_admission: Arc::new(tokio::sync::Semaphore::new(1)),
            #[cfg(windows)]
            native_owners: Arc::new(worker::NativeOwners::default()),
            stopping: std::sync::atomic::AtomicBool::new(false),
            foundry_restart_fixture: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[cfg(windows)]
    fn preparing_mock_manager() -> (Arc<Manager>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = synthetic_manager(synthetic_session());
        let config = &mut Arc::get_mut(&mut manager).unwrap().config;
        config.native_worker = Some(PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"));
        config.worker_script = Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/debugger/mock_native_worker.ps1"));
        config.service_dir = dir.path().to_path_buf();
        let mut registry = manager.registry.lock().unwrap();
        let session = registry.session.as_mut().unwrap();
        session.envelope.state = "preparing".into();
        session.spawning = true;
        drop(registry);
        (manager, dir)
    }

    #[cfg(windows)]
    async fn wait_for_native_spawn(manager: &Manager) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !manager.native_owners.has_pending() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn dispose_during_suspended_spawn_waits_for_job_cleanup() {
        let (manager, _dir) = preparing_mock_manager();
        let task_manager = manager.clone();
        let task = tokio::spawn(async move {
            run_start(task_manager, Operation { id: "synthetic".into(), generation: 1, sequence: 1 }, json!({}), None).await;
        });
        wait_for_native_spawn(&manager).await;
        let cancel_manager = manager.clone();
        let cancellation = tokio::spawn(async move {
            dispose(State(cancel_manager), Extension(Owner("owner".into())), Path("synthetic".into())).await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!cancellation.is_finished(), "dispose returned before suspended spawn settled");
        let Json(envelope) = cancellation.await.unwrap().unwrap();
        task.await.unwrap();
        assert_eq!(envelope.state, "cancelled");
        assert!(!manager.native_owners.has_pending());
        assert!(manager.registry.lock().unwrap().session.as_ref().unwrap().teardown.is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancel_during_spawn_retains_unconfirmed_owner_for_retry() {
        let (manager, _dir) = preparing_mock_manager();
        manager.native_owners.1.store(true, std::sync::atomic::Ordering::SeqCst);
        let task_manager = manager.clone();
        let task = tokio::spawn(async move {
            run_start(task_manager, Operation { id: "synthetic".into(), generation: 1, sequence: 1 }, json!({}), None).await;
        });
        wait_for_native_spawn(&manager).await;
        let error = match cancel_session_until(&manager, "synthetic", 1,
            tokio::time::Instant::now() + Duration::from_secs(6)).await {
            Ok(_) => panic!("unconfirmed cleanup was reported as cancelled"),
            Err(error) => error,
        };
        task.await.unwrap();
        assert!(error.message.contains("unconfirmed"));
        {
            let registry = manager.registry.lock().unwrap();
            let session = registry.session.as_ref().unwrap();
            assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
            assert!(session.worker.is_some());
        }
        manager.native_owners.1.store(false, std::sync::atomic::Ordering::SeqCst);
        let envelope = cancel_session(&manager, "synthetic", 1).await.unwrap();
        assert_eq!(envelope.state, "cancelled");
        assert!(!manager.native_owners.has_pending());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn failed_spawn_without_worker_retries_and_allows_new_start() {
        let (mut manager, dir) = preparing_mock_manager();
        let capture = dir.path().join("capture.json");
        std::fs::write(&capture, "{}").unwrap();
        let config = &mut Arc::get_mut(&mut manager).unwrap().config;
        config.native_worker = Some(std::env::current_exe().unwrap());
        config.worker_script = Some(PathBuf::from("test-assign-failure"));
        config.example = capture;
        manager.native_owners.1.store(true, std::sync::atomic::Ordering::SeqCst);
        let task_manager = manager.clone();
        let task = tokio::spawn(async move {
            run_start(task_manager, Operation { id: "synthetic".into(), generation: 1, sequence: 1 }, json!({}), None).await;
        });
        wait_for_native_spawn(&manager).await;
        let first = dispose(State(manager.clone()), Extension(Owner("owner".into())), Path("synthetic".into())).await;
        assert!(first.err().unwrap().message.contains("unconfirmed"));
        task.await.unwrap();
        assert!(manager.native_owners.has_unconfirmed());
        let retry = dispose(State(manager.clone()), Extension(Owner("owner".into())), Path("synthetic".into())).await;
        assert!(retry.err().unwrap().message.contains("unconfirmed"));
        {
            let registry = manager.registry.lock().unwrap();
            let session = registry.session.as_ref().unwrap();
            assert!(session.active);
            assert!(session.worker.is_none());
            assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
            assert!(session.teardown.as_ref().unwrap().native_owner);
        }
        manager.native_owners.1.store(false, std::sync::atomic::Ordering::SeqCst);
        let Json(cancelled) = dispose(State(manager.clone()), Extension(Owner("owner".into())), Path("synthetic".into())).await.unwrap();
        assert_eq!(cancelled.state, "cancelled");
        assert!(!manager.native_owners.has_pending());
        assert!(manager.registry.lock().unwrap().session.as_ref().unwrap().teardown.is_none());
        let body: Start = serde_json::from_value(json!({"requestId":"next", "mode":"offline", "captureId":"synthetic"})).unwrap();
        let (status, Json(started)) = start(State(manager.clone()), Extension(Owner("owner".into())), Json(body)).await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if !manager.registry.lock().unwrap().session.as_ref().unwrap().spawning { break; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        cancel_session(&manager, &started.id, started.generation).await.unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn spawn_pipe_timeout_is_reprobed_after_confirmed_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new(dir.path().to_path_buf(), None, None, None);
        config.native_worker = Some(std::env::current_exe().unwrap());
        config.worker_script = Some(PathBuf::from("test-probe-timeout"));
        config.service_dir = dir.path().to_path_buf();
        config.providers.clear();
        let manager = Manager::new(config).await;
        assert!(manager.probe_timed_out.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!manager.native_owners.has_pending());
        let start = tokio::time::Instant::now();
        let error = manager.ensure_available().await.unwrap_err();
        assert!(error.message.contains("pipe connection timed out"));
        assert!(start.elapsed() >= Duration::from_millis(80), "probe was not retried");
        assert!(manager.probe_timed_out.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!manager.native_owners.has_pending());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn late_spawn_after_replaced_session_retains_failed_cleanup_for_retry() {
        let (manager, _dir) = preparing_mock_manager();
        manager.native_owners.1.store(true, std::sync::atomic::Ordering::SeqCst);
        let task_manager = manager.clone();
        let task = tokio::spawn(async move {
            run_start(task_manager, Operation { id: "synthetic".into(), generation: 1, sequence: 1 }, json!({}), None).await;
        });
        wait_for_native_spawn(&manager).await;
        manager.registry.lock().unwrap().session = None;
        task.await.unwrap();
        assert!(manager.native_owners.has_pending());
        assert!(manager.availability().unwrap().contains("unconfirmed"));
        manager.native_owners.1.store(false, std::sync::atomic::Ordering::SeqCst);
        manager.native_owners.retry().await.unwrap();
        assert!(!manager.native_owners.has_pending());
    }

    #[tokio::test]
    async fn dispose_and_shutdown_publish_no_pending_snapshot() {
        for shutdown in [false, true] {
            let manager = synthetic_manager(synthetic_session());
            if shutdown {
                manager.shutdown().await.unwrap();
            } else {
                let Json(envelope) = dispose(
                    State(manager.clone()), Extension(Owner("owner".into())),
                    Path("synthetic".into()),
                ).await.unwrap();
                assert_eq!(envelope.state, "cancelled");
                assert!(envelope.snapshot.is_none());
                assert!(envelope.result.is_none());
            }
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            assert_eq!(session.envelope.state, "cancelled");
            assert!(!session.active);
            assert!(session.envelope.snapshot.is_none());
            assert!(session.events.iter().all(|event| event.snapshot.is_none() && event.result.is_none()));
            let before = serde_json::to_value(&session.envelope).unwrap();
            let error = GatewayError::service("session_invalid", "late");
            let operation = Operation::from(&session.envelope);
            assert!(!invalidate_session(session, &operation, "command", None, &error));
            assert_eq!(serde_json::to_value(&session.envelope).unwrap(), before);
        }
    }

    #[test]
    fn invalid_session_drops_snapshot_result_and_replay_history() {
        let mut session = synthetic_session();
        let error = GatewayError::service("session_invalid", "restart required");
        let operation = Operation::from(&session.envelope);
        assert!(error.fatal);
        assert!(invalidate_session(&mut session, &operation, "command", None, &error));
        assert!(session.envelope.snapshot.is_none());
        assert!(session.envelope.result.is_none());
        assert!(session.events.is_empty());
        assert_eq!(session.event_bytes, 0);
        assert_eq!(session.envelope.error.as_ref().unwrap().code, "session_invalid");
        apply_failure(&mut session.envelope, error, true);
        assert_eq!(session.envelope.state, "failed");
        assert!(session.envelope.snapshot.is_none());
    }

    #[test]
    fn cancelling_a_pending_operation_discards_snapshot_and_replay_before_publish() {
        for state in ["preparing", "running"] {
            let mut session = synthetic_session();
            session.envelope.state = state.into();
            begin_cancellation(&mut session);
            assert_eq!(session.envelope.state, "cancelling");
            assert!(session.envelope.busy);
            assert!(session.envelope.snapshot.is_none());
            assert!(session.envelope.result.is_none());
            assert!(session.events.is_empty());
            assert_eq!(session.event_bytes, 0);
            assert_eq!(session.envelope.revision, 2);
        }
    }

    #[test]
    fn cancelling_a_settled_session_keeps_snapshot_for_inspection() {
        let mut session = synthetic_session();
        session.envelope.state = "paused".into();
        session.envelope.busy = false;
        begin_cancellation(&mut session);
        assert_eq!(session.envelope.state, "cancelling");
        assert_eq!(session.envelope.snapshot.as_ref().unwrap()["pc"], 42);
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.envelope.revision, 1);
        begin_cancellation(&mut session);
        assert!(session.envelope.snapshot.is_some());
        assert_eq!(session.events.len(), 1);
    }

    #[test]
    fn late_invalid_completion_cannot_modify_cancelled_or_replaced_session() {
        let error = GatewayError::service("session_invalid", "restart required");
        let mut session = synthetic_session();
        let operation = Operation::from(&session.envelope);
        begin_cancellation(&mut session);
        for (state, active, busy) in [
            ("cancelling", true, true),
            ("cancelled", false, false),
            ("failed", true, false),
        ] {
            session.envelope.state = state.into();
            session.active = active;
            session.envelope.busy = busy;
            let before = serde_json::to_value(&session.envelope).unwrap();
            let revision = session.envelope.revision;
            assert!(!operation_is_current(&session, &operation, "command", None));
            assert!(!invalidate_session(&mut session, &operation, "command", None, &error));
            assert_eq!(serde_json::to_value(&session.envelope).unwrap(), before);
            assert_eq!(session.envelope.revision, revision);
        }
        let mut replacement = synthetic_session();
        replacement.envelope.id = "replacement".into();
        let before = serde_json::to_value(&replacement.envelope).unwrap();
        assert!(!operation_is_current(&replacement, &operation, "command", None));
        assert!(!invalidate_session(&mut replacement, &operation, "command", None, &error));
        assert_eq!(serde_json::to_value(&replacement.envelope).unwrap(), before);
        assert_eq!(replacement.events.len(), 1);
    }

    #[test]
    fn stale_completion_after_cancel_or_timeout_does_not_publish() {
        for error in [
            GatewayError::worker("timed out"),
            GatewayError::service("session_invalid", "late"),
        ] {
            let manager = synthetic_manager(synthetic_session());
            let operation = {
                let mut registry = manager.registry.lock().unwrap();
                let session = registry.session.as_mut().unwrap();
                let operation = Operation::from(&session.envelope);
                begin_cancellation(session);
                manager.publish(session);
                operation
            };
            let before = {
                let registry = manager.registry.lock().unwrap();
                serde_json::to_value(&registry.session.as_ref().unwrap().envelope).unwrap()
            };
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            assert!(!invalidate_session(session, &operation, "command", None, &error));
            drop(registry);
            assert!(!complete(&manager, &operation, "command", Err(error), true, false, None));
            let registry = manager.registry.lock().unwrap();
            let session = registry.session.as_ref().unwrap();
            assert_eq!(serde_json::to_value(&session.envelope).unwrap(), before);
            assert_eq!(session.events.len(), 1);
        }
    }

    #[test]
    fn stale_operation_and_replaced_generation_cannot_mutate_or_replay() {
        let manager = synthetic_manager(synthetic_session());
        let old = {
            let registry = manager.registry.lock().unwrap();
            Operation::from(&registry.session.as_ref().unwrap().envelope)
        };
        {
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            session.envelope.sequence += 1;
            session.operation = Some(session.envelope.sequence);
        }
        assert!(!complete(&manager, &old, "command", Ok(json!({"status": "finished"})), false, false, None));
        {
            let mut registry = manager.registry.lock().unwrap();
            let mut replacement = synthetic_session();
            replacement.envelope.generation = 2;
            replacement.events = VecDeque::from([replacement.envelope.clone()]);
            replacement.event_bytes = envelope_bytes(&replacement.envelope);
            registry.generation = 2;
            registry.session = Some(replacement);
        }
        let owner = Owner("owner".into());
        let before = {
            let registry = manager.registry.lock().unwrap();
            let session = registry.session.as_ref().unwrap();
            assert!(owned_generation(&registry, &owner, "synthetic", old.generation).is_err());
            assert!(owned_generation(&registry, &owner, "synthetic", 2).is_ok());
            serde_json::to_value(&session.envelope).unwrap()
        };
        let error = GatewayError::service("session_invalid", "late");
        {
            let mut registry = manager.registry.lock().unwrap();
            assert!(!invalidate_session(registry.session.as_mut().unwrap(), &old, "command", None, &error));
        }
        assert!(!complete(&manager, &old, "command", Err(error), true, false, None));
        let registry = manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert_eq!(serde_json::to_value(&session.envelope).unwrap(), before);
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.operation, Some(1));
    }

    #[test]
    fn teardown_identity_excludes_reused_id_and_different_worker() {
        let worker = Arc::new(());
        let other = Arc::new(());
        assert!(same_worker(Some(&worker), &worker));
        assert!(!same_worker(Some(&other), &worker));
        let mut session = synthetic_session();
        let old = Operation::from(&session.envelope);
        session.envelope.sequence += 1;
        session.operation = Some(session.envelope.sequence);
        assert!(!claim_teardown(&mut session, &old, "command", None));
        session.envelope.generation += 1;
        session.envelope.sequence = old.sequence;
        session.operation = Some(old.sequence);
        assert!(!claim_teardown(&mut session, &old, "command", None));
        assert!(session.teardown.is_none());
    }

    #[test]
    fn teardown_claim_is_exclusive_and_unconfirmed_cleanup_keeps_lease() {
        let mut session = synthetic_session();
        let operation = Operation::from(&session.envelope);
        let mut kills = 0;
        if claim_teardown(&mut session, &operation, "command", None) {
            kills += 1;
        }
        assert_eq!(kills, 1);
        assert!(!claim_teardown(&mut session, &operation, "command", None));
        begin_cancellation(&mut session);
        assert!(teardown_is_current(&session, &operation, 1, None));
        assert!(settle_teardown(&mut session, false));
        assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
        assert!(!claim_teardown(&mut session, &operation, "command", None));
        let teardown = session.teardown.as_mut().unwrap();
        teardown.attempt += 1;
        teardown.status = TeardownStatus::Killing;
        assert!(!teardown_is_current(&session, &operation, 1, None));
        assert!(teardown_is_current(&session, &operation, 2, None));
        kills += 1;
        assert!(settle_teardown(&mut session, true));
        assert!(session.teardown.is_none());
        assert_eq!(kills, 2);
    }

    #[tokio::test]
    async fn teardown_claim_blocks_rearm_during_cancel_race() {
        let manager = synthetic_manager(synthetic_session());
        let operation = {
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            let operation = Operation::from(&session.envelope);
            assert!(claim_teardown(session, &operation, "command", None));
            operation
        };
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let task_manager = manager.clone();
        let task_operation = operation.clone();
        let cleanup = tokio::spawn(async move {
            started_tx.send(()).unwrap();
            resume_rx.await.unwrap();
            let mut registry = task_manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            assert!(teardown_is_current(session, &task_operation, 1, None));
            assert!(settle_teardown(session, true));
            session.active = false;
            session.envelope.busy = false;
            session.envelope.state = "cancelled".into();
            task_manager.publish(session);
        });
        started_rx.await.unwrap();
        {
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            begin_cancellation(session);
            manager.publish(session);
            assert!(session.envelope.busy);
            assert!(session.active);
            assert!(!claim_teardown(session, &operation, "command", None));
            assert!(teardown_is_current(session, &operation, 1, None));
        }
        resume_tx.send(()).unwrap();
        cleanup.await.unwrap();
        let registry = manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(session.teardown.is_none());
        assert!(!session.active);
    }

    #[tokio::test]
    async fn killing_wait_has_absolute_deadline_and_late_owner_can_finish() {
        let manager = synthetic_manager(synthetic_session());
        let operation = {
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            let operation = Operation::from(&session.envelope);
            assert!(claim_teardown(session, &operation, "command", None));
            operation
        };
        let kills = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let owner_manager = manager.clone();
        let owner_operation = operation.clone();
        let owner_kills = kills.clone();
        let owner = tokio::spawn(async move {
            let mut guard = TeardownGuard::new(&owner_manager, &owner_operation, 1, None);
            owner_kills.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            let mut registry = owner_manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            assert!(teardown_is_current(session, &owner_operation, 1, None));
            settle_teardown(session, true);
            session.active = false;
            session.envelope.busy = false;
            session.envelope.state = "cancelled".into();
            owner_manager.publish(session);
            guard.disarm();
        });
        entered_rx.await.unwrap();
        let wake_manager = manager.clone();
        let wake = tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(3)).await;
                let _ = wake_manager.events.send(());
            }
        });
        let result = cancel_session_until(&manager, "synthetic", 1, tokio::time::Instant::now() + Duration::from_millis(25)).await;
        assert_eq!(result.err().unwrap().code, "worker_failed");
        wake.await.unwrap();
        {
            let registry = manager.registry.lock().unwrap();
            let session = registry.session.as_ref().unwrap();
            assert!(session.active);
            assert!(session.envelope.busy);
            assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Killing);
            assert_eq!(kills.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
        release_tx.send(()).unwrap();
        owner.await.unwrap();
        let registry = manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(!session.active);
        assert!(session.teardown.is_none());
    }

    #[tokio::test]
    async fn aborted_cleanup_owner_marks_claim_unconfirmed_without_releasing_it() {
        let manager = synthetic_manager(synthetic_session());
        let operation = {
            let mut registry = manager.registry.lock().unwrap();
            let session = registry.session.as_mut().unwrap();
            let operation = Operation::from(&session.envelope);
            assert!(claim_teardown(session, &operation, "command", None));
            operation
        };
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let owner_manager = manager.clone();
        let owner = tokio::spawn(async move {
            let _guard = TeardownGuard::new(&owner_manager, &operation, 1, None);
            entered_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        entered_rx.await.unwrap();
        owner.abort();
        assert!(owner.await.is_err());
        let registry = manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(session.active);
        assert!(!session.envelope.busy);
        assert_eq!(session.envelope.state, "failed");
        assert_eq!(session.envelope.error.as_ref().unwrap().code, "worker_failed");
        assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
        assert!(session.envelope.snapshot.is_none());
    }

    #[tokio::test]
    async fn shutdown_reports_unconfirmed_claim_without_unverified_retry() {
        let mut session = synthetic_session();
        let operation = Operation::from(&session.envelope);
        assert!(claim_teardown(&mut session, &operation, "command", None));
        assert!(!settle_teardown(&mut session, false));
        session.operation = None;
        session.envelope.busy = false;
        session.envelope.state = "failed".into();
        let manager = synthetic_manager(session);
        let before = {
            let registry = manager.registry.lock().unwrap();
            serde_json::to_value(&registry.session.as_ref().unwrap().envelope).unwrap()
        };
        let error = manager.shutdown().await.err().unwrap();
        assert_eq!(error.code, "worker_failed");
        let registry = manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(session.active);
        assert_eq!(session.teardown.as_ref().unwrap().status, TeardownStatus::Unconfirmed);
        assert_eq!(session.teardown.as_ref().unwrap().attempt, 1);
        assert_eq!(serde_json::to_value(&session.envelope).unwrap(), before);
    }

    #[tokio::test]
    async fn total_cleanup_deadline_cancels_pending_kill_future() {
        struct DropFlag(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_release, pending) = tokio::sync::oneshot::channel::<()>();
        let flag = dropped.clone();
        let result = cleanup_before_deadline(tokio::time::Instant::now() + Duration::from_millis(20), async move {
            let _guard = DropFlag(flag);
            pending.await.map_err(|_| GatewayError::worker("Synthetic cleanup was interrupted."))?;
            Ok(())
        }).await;
        assert_eq!(result.err().unwrap().code, "worker_failed");
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn expired_total_deadline_does_not_claim_or_publish() {
        let manager = synthetic_manager(synthetic_session());
        let result = cancel_session_until(&manager, "synthetic", 1, tokio::time::Instant::now() - Duration::from_millis(1)).await;
        assert_eq!(result.err().unwrap().code, "worker_failed");
        let registry = manager.registry.lock().unwrap();
        let session = registry.session.as_ref().unwrap();
        assert!(session.active);
        assert!(session.envelope.busy);
        assert!(session.teardown.is_none());
        assert_eq!(session.events.len(), 1);
    }

    #[test]
    fn ordinary_service_errors_keep_snapshot_and_unknown_codes_keep_old_contract() {
        let mut session = synthetic_session();
        let error = GatewayError::service("operation_failed", "rejected");
        assert!(!error.fatal);
        apply_failure(&mut session.envelope, error, false);
        assert_eq!(session.envelope.state, "paused");
        assert_eq!(session.envelope.snapshot.as_ref().unwrap()["pc"], 42);
        let unknown = GatewayError::service("future_error", "rejected");
        assert_eq!(unknown.code, "operation_failed");
        assert!(!unknown.fatal);
    }
}

#[cfg(test)]
mod tests;
