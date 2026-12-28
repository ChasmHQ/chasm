use super::{
    config::{Config, MAX_REQUEST, MAX_RESPONSE, PROTOCOL},
    GatewayError,
};
use serde_json::{json, Value};
use std::{process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, Command},
};

#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

/// The child handle is deliberately independent of the serialized JSONL driver.
/// Cancellation must never wait for a wedged engine response or stdin lock.
pub(super) struct Killer(
    tokio::sync::Mutex<Option<ProcessTree>>,
    #[cfg(windows)] Arc<NativeOwners>,
);

struct ProcessTree {
    #[cfg(unix)]
    child: Child,
    #[cfg(windows)]
    child: WindowsChild,
    termination: Option<bool>,
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job: WindowsJob,
}

/// Signals the worker's process group; `false` means that no process is left in it.
#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) -> std::io::Result<bool> {
    if unsafe { libc::kill(-pgid, signal) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        // macOS answers EPERM while the group only holds ended processes that nobody collected yet.
        // Report it as not empty: the caller keeps checking until its time limit.
        Some(libc::EPERM) if cfg!(target_os = "macos") => Ok(true),
        _ => Err(error),
    }
}

impl ProcessTree {
    fn terminate(&mut self) -> Result<(), GatewayError> {
        let terminated = match self.termination {
            Some(true) => true,
            _ => {
                #[cfg(windows)]
                let terminated = self.job.terminate();
                #[cfg(unix)]
                let terminated = signal_group(self.pgid, libc::SIGKILL).is_ok();
                self.termination = Some(terminated);
                let _ = self.child.start_kill();
                terminated
            }
        };
        if terminated {
            Ok(())
        } else {
            Err(GatewayError::worker("Could not terminate the debugger process group; cleanup is unconfirmed."))
        }
    }

    fn is_empty(&self) -> Result<bool, GatewayError> {
        #[cfg(windows)]
        { self.job.is_empty() }
        #[cfg(unix)]
        {
            signal_group(self.pgid, 0).map(|occupied| !occupied).map_err(|_| {
                GatewayError::worker("Could not inspect the debugger process group; cleanup is unconfirmed.")
            })
        }
    }
}

async fn wait_until_empty(mut check: impl FnMut() -> Result<bool, GatewayError>) -> Result<(), GatewayError> {
    loop {
        if check()? {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

impl Killer {
    pub async fn kill(&self) -> Result<(), GatewayError> {
        #[cfg(all(windows, test))]
        if self.1.1.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(GatewayError::worker("Synthetic debugger cleanup is unconfirmed."));
        }
        self.kill_with_timeout(std::time::Duration::from_secs(5)).await
    }

    async fn kill_with_timeout(&self, limit: std::time::Duration) -> Result<(), GatewayError> {
        tokio::time::timeout(limit, async {
            let mut guard = self.0.lock().await;
            if let Some(tree) = guard.as_mut() {
                tree.terminate()?;
                tree.child.wait().await.map_err(|_| GatewayError::worker(
                    "Could not wait for the debugger worker; cleanup is unconfirmed.",
                ))?;
                wait_until_empty(|| tree.is_empty()).await?;
            }
            guard.take();
            Ok(())
        }).await.map_err(|_| GatewayError::worker(
            "Debugger cleanup timed out; process termination is unconfirmed.",
        ))?
    }
}

impl Drop for Killer {
    fn drop(&mut self) {
        if let Some(mut tree) = self.0.get_mut().take() {
            let _ = tree.terminate();
            #[cfg(windows)]
            if let WindowsChild::Native(process) = &tree.child {
                let owner = NativeOwner { process: Arc::clone(process), job: tree.job.clone() };
                self.1.track(owner.clone(), true);
                let owners = Arc::clone(&self.1);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn_blocking(move || owners.retry_one_blocking(owner));
                }
            }
        }
    }
}

#[cfg(windows)]
#[derive(Clone)]
struct WindowsJob(Arc<OwnedHandle>);

#[cfg(windows)]
impl WindowsJob {
    fn create() -> Result<Self, GatewayError> {
        use windows_sys::Win32::System::JobObjects::*;
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(GatewayError::worker("Could not create debugger process job."));
        }
        let job = Self(Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) }));
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe { SetInformationJobObject(job.0.as_raw_handle(), JobObjectExtendedLimitInformation,
            &limits as *const _ as *const _, std::mem::size_of_val(&limits) as u32) } == 0 {
            return Err(GatewayError::worker("Could not configure debugger process job."));
        }
        Ok(job)
    }

    fn terminate(&self) -> bool {
        unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0.as_raw_handle(), 1) != 0 }
    }

    fn is_empty(&self) -> Result<bool, GatewayError> {
        use windows_sys::Win32::System::JobObjects::*;
        let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let queried = unsafe {
            QueryInformationJobObject(self.0.as_raw_handle(), JobObjectBasicAccountingInformation,
                &mut accounting as *mut _ as *mut _, std::mem::size_of_val(&accounting) as u32,
                std::ptr::null_mut())
        };
        if queried == 0 {
            Err(GatewayError::worker("Could not inspect the debugger process job; cleanup is unconfirmed."))
        } else {
            Ok(accounting.ActiveProcesses == 0)
        }
    }
}

#[cfg(windows)]
#[derive(Clone)]
struct NativeOwner {
    process: Arc<OwnedHandle>,
    job: WindowsJob,
}

#[cfg(windows)]
#[derive(Default)]
pub(super) struct NativeOwners(
    std::sync::Mutex<Vec<(NativeOwner, bool)>>,
    #[cfg(test)] pub std::sync::atomic::AtomicBool,
);

#[cfg(windows)]
impl NativeOwners {
    fn track(&self, owner: NativeOwner, unconfirmed: bool) {
        let mut owners = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, status)) = owners.iter_mut().find(|(existing, _)| Arc::ptr_eq(&existing.process, &owner.process)) {
            *status |= unconfirmed;
        } else {
            owners.push((owner, unconfirmed));
        }
    }

    fn mark_unconfirmed(&self, process: &Arc<OwnedHandle>) {
        if let Some((_, status)) = self.0.lock().unwrap_or_else(|e| e.into_inner())
            .iter_mut().find(|(owner, _)| Arc::ptr_eq(&owner.process, process)) {
            *status = true;
        }
    }

    fn release(&self, process: &Arc<OwnedHandle>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
            .retain(|(owner, _)| !Arc::ptr_eq(&owner.process, process));
    }

    pub fn has_pending(&self) -> bool {
        !self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn has_unconfirmed(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(_, status)| *status)
    }

    fn retry_one_blocking(&self, owner: NativeOwner) -> bool {
        use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::{TerminateProcess, WaitForSingleObject}};
        #[cfg(test)]
        if self.1.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(250));
            return false;
        }
        let _ = owner.job.terminate();
        let _ = unsafe { TerminateProcess(owner.process.as_raw_handle(), 1) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut exited = false;
        loop {
            if unsafe { WaitForSingleObject(owner.process.as_raw_handle(), 25) } == WAIT_OBJECT_0 {
                exited = true;
            }
            if exited && matches!(owner.job.is_empty(), Ok(true)) {
                self.release(&owner.process);
                return true;
            }
            if std::time::Instant::now() >= deadline { return false; }
        }
    }

    fn retry_blocking(&self) -> bool {
        let owners: Vec<_> = self.0.lock().unwrap_or_else(|e| e.into_inner()).iter()
            .filter(|(_, unconfirmed)| *unconfirmed).map(|(owner, _)| owner.clone()).collect();
        for owner in owners {
            self.retry_one_blocking(owner);
        }
        !self.has_unconfirmed()
    }

    pub async fn retry(self: &Arc<Self>) -> Result<(), GatewayError> {
        let owners = Arc::clone(self);
        if tokio::task::spawn_blocking(move || owners.retry_blocking()).await
            .map_err(|_| GatewayError::worker("Debugger cleanup task failed; ownership is retained."))? {
            Ok(())
        } else {
            Err(GatewayError::worker("Debugger cleanup is unconfirmed; process and job remain owned for retry."))
        }
    }
}

#[cfg(windows)]
enum WindowsChild {
    Legacy(Child),
    Native(Arc<OwnedHandle>),
}

#[cfg(windows)]
impl WindowsChild {
    fn start_kill(&mut self) -> std::io::Result<()> {
        match self {
            Self::Legacy(child) => child.start_kill(),
            Self::Native(process) => {
                if unsafe { windows_sys::Win32::System::Threading::TerminateProcess(process.as_raw_handle(), 1) } == 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            }
        }
    }

    async fn wait(&mut self) -> std::io::Result<()> {
        match self {
            Self::Legacy(child) => child.wait().await.map(|_| ()),
            Self::Native(process) => {
                let process = Arc::clone(process);
                tokio::task::spawn_blocking(move || {
                    match unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(process.as_raw_handle(), u32::MAX) } {
                        windows_sys::Win32::Foundation::WAIT_OBJECT_0 => Ok(()),
                        _ => Err(std::io::Error::last_os_error()),
                    }
                }).await.map_err(std::io::Error::other)?
            }
        }
    }
}

#[cfg(windows)]
fn private_pipe(name: &str, first: bool) -> Result<tokio::net::windows::named_pipe::NamedPipeServer, GatewayError> {
    use windows_sys::Win32::{
        Security::*,
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX},
        System::{Pipes::*, Threading::{GetCurrentProcess, OpenProcessToken}},
    };
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(GatewayError::worker("Could not inspect debugger pipe owner."));
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0;
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, std::ptr::null_mut(), 0, &mut length); }
    if length < std::mem::size_of::<TOKEN_USER>() as u32 || length > 65536 {
        return Err(GatewayError::worker("Could not inspect debugger pipe owner."));
    }
    let mut user = vec![0u64; (length as usize + 7) / 8];
    if unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, user.as_mut_ptr().cast(), length, &mut length) } == 0 {
        return Err(GatewayError::worker("Could not inspect debugger pipe owner."));
    }
    let sid = unsafe { (*(user.as_ptr() as *const TOKEN_USER)).User.Sid };
    let sid_size = unsafe { GetLengthSid(sid) } as usize;
    if sid_size == 0 || sid_size > 65536 {
        return Err(GatewayError::worker("Invalid debugger pipe owner SID."));
    }
    let acl_size = std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>() - 4 + sid_size;
    let mut acl = vec![0u32; acl_size.div_ceil(4)];
    let acl_ptr = acl.as_mut_ptr().cast::<ACL>();
    if unsafe { InitializeAcl(acl_ptr, acl_size as u32, ACL_REVISION) } == 0 ||
        unsafe { AddAccessAllowedAce(acl_ptr, ACL_REVISION, 0x1000_0000, sid) } == 0 {
        return Err(GatewayError::worker("Could not restrict debugger pipe access."));
    }
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    if unsafe { InitializeSecurityDescriptor(&mut descriptor as *mut _ as _, 1) } == 0 ||
        unsafe { SetSecurityDescriptorDacl(&mut descriptor as *mut _ as _, 1, acl_ptr, 0) } == 0 {
        return Err(GatewayError::worker("Could not restrict debugger pipe access."));
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: &mut descriptor as *mut _ as _,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(std::ffi::OsStr::new(name)).chain(Some(0)).collect();
    let first_flag = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let raw = unsafe { CreateNamedPipeW(wide.as_ptr(), PIPE_ACCESS_DUPLEX | first_flag | FILE_FLAG_OVERLAPPED,
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
        2, 65536, 65536, 0, &attributes) };
    if raw == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(GatewayError::worker("Could not create private debugger pipe."));
    }
    // Tokio takes ownership even when reactor registration fails.
    unsafe { tokio::net::windows::named_pipe::NamedPipeServer::from_raw_handle(raw) }
        .map_err(|_| GatewayError::worker("Could not register private debugger pipe."))
}

#[cfg(windows)]
async fn spawn_native(command: &Command, owners: Arc<NativeOwners>) -> Result<(Arc<OwnedHandle>, WindowsJob, tokio::net::windows::named_pipe::NamedPipeServer), GatewayError> {
    spawn_native_with_options(command, owners, std::time::Duration::from_secs(10), None, false).await
}

#[cfg(windows)]
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy)]
enum StartupFailure { Assign, Resume }

/// The test binary plays the native worker by running this one test. Everything
/// after `--` is a test filter that matches nothing; the test reads it itself.
#[cfg(test)]
pub(super) const MOCK_NATIVE_WORKER: &str = "debugger::worker::tests::mock_native_worker";
#[cfg(test)]
const MOCK_NATIVE_ARGS: [&str; 5] = ["--ignored", "--exact", "--nocapture", MOCK_NATIVE_WORKER, "--"];

#[cfg(windows)]
async fn spawn_native_with_options(command: &Command, owners: Arc<NativeOwners>, connect_limit: std::time::Duration, failure: Option<StartupFailure>, test_impostor: bool)
    -> Result<(Arc<OwnedHandle>, WindowsJob, tokio::net::windows::named_pipe::NamedPipeServer), GatewayError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::{JobObjects::*, Threading::*};
    let name = format!(r"\\.\pipe\chasm-debugger-{}", &super::random_id()[..32]);
    let mut pipe = Some(private_pipe(&name, true)?);
    let job = WindowsJob::create()?;
    let std_command = command.as_std();
    #[cfg(test)]
    let test_pause = std_command.get_args().any(|arg| arg == MOCK_NATIVE_WORKER);
    let program: Vec<u16> = std_command.get_program().encode_wide().chain(Some(0)).collect();
    let cwd: Vec<u16> = std_command.get_current_dir().ok_or_else(|| GatewayError::worker("Missing debugger service directory."))?
        .as_os_str().encode_wide().chain(Some(0)).collect();
    // Windows CreateProcess quoting for the single absolute executable argument.
    let quoted = std_command.get_program().to_string_lossy().replace('"', "\\\"");
    let mut command_line = format!("\"{quoted}\"");
    #[cfg(test)]
    for arg in std_command.get_args() {
        command_line.push_str(&format!(" \"{}\"", arg.to_string_lossy().replace('"', "\\\"")));
    }
    command_line.push_str(&format!(" --pipe {name} --parent-pid {}", std::process::id()));
    let mut args: Vec<u16> = command_line.encode_utf16().chain(Some(0)).collect();
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = std_command.get_envs()
        .filter_map(|(key, value)| value.map(|value| (key.to_os_string(), value.to_os_string()))).collect();
    env.sort_by(|a, b| a.0.to_string_lossy().to_lowercase().cmp(&b.0.to_string_lossy().to_lowercase()));
    let mut environment = Vec::new();
    for (key, value) in env {
        let entry: Vec<u16> = key.encode_wide().chain(Some('=' as u16)).chain(value.encode_wide()).chain(Some(0)).collect();
        if entry[..entry.len()-1].contains(&0) {
            return Err(GatewayError::worker("Invalid debugger worker environment."));
        }
        environment.extend(entry);
    }
    environment.push(0);
    if environment.len() == 1 { environment.push(0); }
    let (process, thread, pid) = {
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { CreateProcessW(program.as_ptr(), args.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0,
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, environment.as_ptr().cast(), cwd.as_ptr(),
            &startup, &mut info) } == 0 {
            return Err(GatewayError::worker("Could not start the bundled native debugger worker."));
        }
        (Arc::new(unsafe { OwnedHandle::from_raw_handle(info.hProcess) }),
            unsafe { OwnedHandle::from_raw_handle(info.hThread) }, info.dwProcessId)
    };
    owners.track(NativeOwner { process: Arc::clone(&process), job: job.clone() }, false);
    let mut pending = SuspendedNative { process, job: Some(job), owners, armed: true };
    #[cfg(test)]
    let mut impostor = if test_impostor {
        Some(std::fs::OpenOptions::new().read(true).write(true).open(&name)
            .map_err(|_| GatewayError::worker("Could not connect synthetic debugger impostor."))?)
    } else { None };
    #[cfg(not(test))]
    let _ = test_impostor;
    let started = async {
        if matches!(failure, Some(StartupFailure::Assign)) || unsafe { AssignProcessToJobObject(pending.job.as_ref().unwrap().0.as_raw_handle(), pending.process.as_raw_handle()) } == 0 {
            return Err(GatewayError::worker("Could not assign suspended debugger worker to its job."));
        }
        let mut in_job = 0;
        if unsafe { IsProcessInJob(pending.process.as_raw_handle(), pending.job.as_ref().unwrap().0.as_raw_handle(), &mut in_job) } == 0 || in_job == 0 {
            return Err(GatewayError::worker("Could not verify debugger worker containment."));
        }
        #[cfg(test)]
        if test_pause { tokio::time::sleep(std::time::Duration::from_millis(250)).await; }
        if matches!(failure, Some(StartupFailure::Resume)) || unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(GatewayError::worker("Could not resume contained debugger worker."));
        }
        let deadline = tokio::time::Instant::now() + connect_limit;
        loop {
            match tokio::time::timeout_at(deadline, pipe.as_ref().unwrap().connect()).await {
                Ok(Ok(())) => (),
                Ok(Err(_)) => return Err(GatewayError::worker("Debugger pipe connection failed.")),
                Err(_) => return Err(GatewayError::worker("Debugger pipe connection timed out.")),
            }
            if verified_pipe_client(pipe.as_ref().unwrap(), pid) {
                return Ok(());
            }
            let replacement = loop {
                if tokio::time::Instant::now() >= deadline {
                    return Err(GatewayError::worker("Debugger pipe client identity is unconfirmed."));
                }
                match private_pipe(&name, false) {
                    Ok(next) => break next,
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(25)).await,
                }
            };
            #[cfg(test)]
            drop(impostor.take());
            let rejected = pipe.take().unwrap();
            rejected.disconnect().map_err(|_| GatewayError::worker("Could not reject debugger pipe client."))?;
            drop(rejected);
            pipe = Some(replacement);
        }
    }.await;
    drop(thread);
    if let Err(error) = started {
        if pending.cleanup().await.is_err() {
            return Err(GatewayError::worker("Debugger startup failed; termination is unconfirmed and handles remain owned for retry."));
        }
        return Err(error);
    }
    pending.armed = false;
    pending.owners.release(&pending.process);
    Ok((Arc::clone(&pending.process), pending.job.take().unwrap(), pipe.unwrap()))
}

#[cfg(windows)]
fn verified_pipe_client(pipe: &tokio::net::windows::named_pipe::NamedPipeServer, pid: u32) -> bool {
    let mut client_pid = 0;
    (unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client_pid) } != 0)
        && client_pid == pid
}

#[cfg(windows)]
struct SuspendedNative {
    process: Arc<OwnedHandle>,
    job: Option<WindowsJob>,
    owners: Arc<NativeOwners>,
    armed: bool,
}

#[cfg(windows)]
impl SuspendedNative {
    async fn cleanup(&mut self) -> Result<(), GatewayError> {
        self.armed = false;
        self.owners.mark_unconfirmed(&self.process);
        let owners = Arc::clone(&self.owners);
        let owner = NativeOwner { process: Arc::clone(&self.process), job: self.job.as_ref().unwrap().clone() };
        if tokio::task::spawn_blocking(move || owners.retry_one_blocking(owner)).await
            .map_err(|_| GatewayError::worker("Debugger cleanup task failed; ownership is retained."))? {
            Ok(())
        } else {
            Err(GatewayError::worker("Debugger cleanup is unconfirmed; process and job remain owned for retry."))
        }
    }
}

#[cfg(windows)]
impl Drop for SuspendedNative {
    fn drop(&mut self) {
        if !self.armed { return; }
        self.owners.mark_unconfirmed(&self.process);
        let owners = Arc::clone(&self.owners);
        let owner = NativeOwner { process: Arc::clone(&self.process), job: self.job.as_ref().unwrap().clone() };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(move || owners.retry_one_blocking(owner));
        }
    }
}

const MAX_FORK_RPC_REPLY: usize = 8 * 1024 * 1024;
const MAX_FORK_RPC_CALLS: u64 = 4096;

pub(crate) trait ForkRpcReader: Send + Sync {
    fn read<'a>(&'a self, method: &'a str, params: Value)
        -> futures::future::BoxFuture<'a, Result<Value, ()>>;
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkRpcFrame {
    #[serde(rename = "type")]
    kind: String,
    request_id: String,
    rpc_id: u64,
    method: String,
    params: Vec<Value>,
}

struct Driver {
    input: Box<dyn AsyncWrite + Unpin + Send>,
    output: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    next_id: u64,
}

pub(super) struct Worker {
    driver: tokio::sync::Mutex<Driver>,
    pub killer: Arc<Killer>,
    stderr: tokio::task::JoinHandle<()>,
    secrets: Vec<String>,
    native: bool,
}

impl Worker {
    pub async fn spawn(config: &Config, provider_env: Option<&str>, #[cfg(windows)] owners: Arc<NativeOwners>) -> Result<Arc<Self>, GatewayError> {
        // Both backends use the same bounded JSONL transport and process containment.
        // Native is an explicit selection; never silently fall back to Python.
        let mut command = if let Some(path) = &config.native_worker {
            let native = std::path::absolute(path).map_err(|_| GatewayError::worker("Invalid native debugger payload path."))?;
            if !native.is_file() {
                return Err(GatewayError::worker("The native debugger worker is missing from this installation. Install Chasm again, or build native-debugger when you run it from source."));
            }
            let mut command = Command::new(native);
            #[cfg(test)]
            if config.worker_script.as_deref() == Some(std::path::Path::new(MOCK_NATIVE_WORKER)) {
                command.args(MOCK_NATIVE_ARGS);
            }
            command
        } else {
            // Keep the venv's interpreter symlink: Python finds pyvenv.cfg beside it.
            let python = std::path::absolute(&config.python).map_err(|_| GatewayError::unavailable())?;
            if !python.is_file() {
                return Err(GatewayError::unavailable());
            }
            let mut command = Command::new(python);
            command.arg("-I").arg("-u");
            #[cfg(test)]
            if let Some(script) = &config.worker_script {
                command.arg(script);
            } else {
                command.arg("-m").arg("chasm_debugger.web_service");
            }
            #[cfg(not(test))]
            command.arg("-m").arg("chasm_debugger.web_service");
            command
        };
        // Never import Python modules from an uploaded resource or analyzed project.
        command
            .current_dir(&config.service_dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in [
            "PATH",
            "SystemRoot",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LANG",
            "LC_ALL",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        #[cfg(test)]
        if let Some(path) = &config.worker_path {
            command.env("PATH", path);
        }
        // Only the selected server-configured provider alias gets a credential.
        let mut secrets = Vec::new();
        for name in config.providers.values() {
            if let Ok(value) = std::env::var(name) {
                if !value.is_empty() {
                    secrets.push(value);
                }
            }
            // PATH and other runtime keys are rejected by Config validation.
            command.env_remove(name);
        }
        if let Some(name) = provider_env {
            let value = std::env::var(name).map_err(|_| {
                GatewayError::bad("Configured provider environment variable is not set.")
            })?;
            if value.is_empty() {
                return Err(GatewayError::bad(
                    "Configured provider environment variable is empty.",
                ));
            }
            command.env(name, value);
        }
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        if config.native_worker.is_some() {
            #[cfg(test)]
            let native = if config.worker_script.as_deref() == Some(std::path::Path::new("test-probe-timeout")) {
                spawn_native_with_options(&command, Arc::clone(&owners), std::time::Duration::from_millis(100), None, false).await
            } else if config.worker_script.as_deref() == Some(std::path::Path::new("test-assign-failure")) {
                spawn_native_with_options(&command, Arc::clone(&owners), std::time::Duration::from_secs(1), Some(StartupFailure::Assign), false).await
            } else {
                spawn_native(&command, Arc::clone(&owners)).await
            };
            #[cfg(not(test))]
            let native = spawn_native(&command, Arc::clone(&owners)).await;
            let (child, job, pipe) = native?;
            let (read, write) = tokio::io::split(pipe);
            return Ok(Arc::new(Self {
                driver: tokio::sync::Mutex::new(Driver {
                    input: Box::new(write),
                    output: BufReader::new(Box::new(read)),
                    next_id: 0,
                }),
                killer: Arc::new(Killer(tokio::sync::Mutex::new(Some(ProcessTree {
                    child: WindowsChild::Native(child),
                    job,
                    termination: None,
                })), Arc::clone(&owners))),
                stderr: tokio::spawn(async {}),
                secrets,
                native: true,
            }));
        }
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|_| {
            if config.native_worker.is_some() {
                GatewayError::worker("Could not start the bundled native debugger worker.")
            } else {
                GatewayError::unavailable()
            }
        })?;
        #[cfg(unix)]
        let pgid = child.id().unwrap() as i32;
        #[cfg(windows)]
        let job = match WindowsJob::create() {
            Ok(job) => job,
            Err(error) => {
                let _ = child.start_kill();
                return Err(error);
            }
        };
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::{JobObjects::AssignProcessToJobObject, Threading::*};
            let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, child.id().unwrap()) };
            if process.is_null() || unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), process) } == 0 {
                if !process.is_null() { unsafe { windows_sys::Win32::Foundation::CloseHandle(process); } }
                let _ = child.start_kill();
                return Err(GatewayError::worker("Could not contain legacy debugger subprocess in a process job."));
            }
            unsafe { windows_sys::Win32::Foundation::CloseHandle(process); }
        }
        let input: Box<dyn AsyncWrite + Unpin + Send> = Box::new(child.stdin.take().unwrap());
        let output: Box<dyn AsyncRead + Unpin + Send> = Box::new(child.stdout.take().unwrap());
        let mut stderr = child.stderr.take().unwrap();
        let stderr = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(count) = stderr.read(&mut chunk).await {
                if count == 0 { break; }
            }
        });
        Ok(Arc::new(Self {
            driver: tokio::sync::Mutex::new(Driver { input, output: BufReader::new(output), next_id: 0 }),
            killer: Arc::new(Killer(tokio::sync::Mutex::new(Some(ProcessTree {
                #[cfg(unix)]
                child,
                #[cfg(windows)]
                child: WindowsChild::Legacy(child),
                termination: None,
                #[cfg(unix)]
                pgid,
                #[cfg(windows)]
                job,
            })), #[cfg(windows)] Arc::clone(&owners))),
            stderr,
            secrets,
            native: config.native_worker.is_some(),
        }))
    }

    pub async fn hello(&self) -> Result<Value, GatewayError> {
        const OUTCOME_SCHEMA: &str = "chasm-execution/1";
        let hello = if self.native {
            match self.request("hello", json!({"execution_schema": OUTCOME_SCHEMA})).await {
                Ok(hello) => {
                    if hello.pointer("/capabilities/execution_schema").and_then(Value::as_str) != Some(OUTCOME_SCHEMA) {
                        return Err(GatewayError::worker("Debugger service did not acknowledge the requested execution schema."));
                    }
                    hello
                }
                Err(error) if matches!(error.code.as_str(), "invalid_params" | "unsupported") => {
                    self.request("hello", json!({})).await?
                }
                Err(error) => return Err(error),
            }
        } else {
            self.request("hello", json!({})).await?
        };
        if hello.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
            return Err(GatewayError::worker(
                "Debugger service protocol mismatch; update the local debugger installation.",
            ));
        }
        if hello.get("available").and_then(Value::as_bool) == Some(false) {
            return Err(GatewayError::worker("Debugger native engine is unavailable; rebuild/install the local chasm-debugger environment."));
        }
        Ok(hello)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, GatewayError> {
        self.request_with_fork_rpc(method, params, None).await
    }

    pub(super) async fn request_with_fork_rpc(
        &self, method: &str, params: Value, rpc: Option<&dyn ForkRpcReader>,
    ) -> Result<Value, GatewayError> {
        if rpc.is_some() && !(cfg!(windows) && self.native) {
            return Err(GatewayError::worker("The worker does not have a verified fork transport."));
        }
        let mut driver = self.driver.lock().await;
        driver.next_id = driver.next_id.checked_add(1)
            .ok_or_else(|| GatewayError::worker("Debugger request ids exhausted."))?;
        let id = driver.next_id.to_string();
        let mut request =
            serde_json::to_vec(&json!({"id": id, "method": method, "params": params}))
                .map_err(|_| GatewayError::bad("Request could not be serialized."))?;
        if request.len() > MAX_REQUEST {
            return Err(GatewayError::bad(
                "Debugger command exceeds the 256 KiB service limit.",
            ));
        }
        request.push(b'\n');
        driver
            .input
            .write_all(&request)
            .await
            .map_err(|_| GatewayError::worker("Debugger service input closed."))?;
        driver
            .input
            .flush()
            .await
            .map_err(|_| GatewayError::worker("Debugger service input closed."))?;
        let mut value = driver.receive(&id, rpc).await?;
        if value.get("id").and_then(Value::as_str) != Some(&id) {
            return Err(GatewayError::worker(
                "Debugger service response id mismatch.",
            ));
        }
        scrub(&mut value, &self.secrets);
        if let Some(error) = value.get("error") {
            let code = error
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("operation_failed");
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Debugger operation failed.");
            return Err(GatewayError::service(code, message));
        }
        value
            .get("result")
            .cloned()
            .ok_or_else(|| GatewayError::worker("Debugger service response has no result."))
    }
}

impl Driver {
    async fn receive(&mut self, id: &str, rpc: Option<&dyn ForkRpcReader>) -> Result<Value, GatewayError> {
        let mut rpc_id = 0;
        loop {
            let line = bounded_line(&mut self.output).await?;
            let value: Value = serde_json::from_slice(&line)
                .map_err(|_| GatewayError::worker("Debugger service returned invalid JSON."))?;
            match value.get("type") {
                None => return Ok(value),
                Some(kind) if kind.as_str() == Some("fork_rpc") => {}
                Some(_) => return Err(GatewayError::worker("Unexpected debugger service frame type.")),
            }
            let reader = rpc.ok_or_else(|| GatewayError::worker("Unexpected debugger fork RPC request."))?;
            rpc_id += 1;
            if line.len() > MAX_REQUEST || rpc_id > MAX_FORK_RPC_CALLS {
                return Err(GatewayError::worker("Debugger fork RPC exceeded its request limit."));
            }
            let frame: ForkRpcFrame = serde_json::from_slice(&line)
                .map_err(|_| GatewayError::worker("Invalid debugger fork RPC frame."))?;
            if frame.kind != "fork_rpc" || frame.request_id != id || frame.rpc_id != rpc_id {
                return Err(GatewayError::worker("Debugger fork RPC frame does not match the active request."));
            }
            self.answer_fork_rpc(reader, frame).await?;
        }
    }

    async fn answer_fork_rpc(&mut self, reader: &dyn ForkRpcReader, frame: ForkRpcFrame) -> Result<(), GatewayError> {
        let budget = match frame.method.as_str() {
            "eth_getBalance" | "eth_getTransactionCount" | "eth_getCode" | "eth_getStorageAt" => Some(2),
            "eth_chainId" | "eth_getBlockByNumber" | "eth_getBlockByHash" | "eth_getTransactionByHash"
                | "eth_getTransactionReceipt" => Some(30),
            _ => None,
        };
        let result = match budget {
            Some(seconds) => tokio::time::timeout(std::time::Duration::from_secs(seconds),
                reader.read(&frame.method, Value::Array(frame.params))).await.ok().and_then(Result::ok),
            None => None,
        };
        let mut response = json!({"type": "fork_rpc_result", "request_id": frame.request_id, "rpc_id": frame.rpc_id});
        let mut bytes = result.and_then(|value| {
            response["result"] = value;
            let bytes = serde_json::to_vec(&response).ok()?;
            (bytes.len() < MAX_FORK_RPC_REPLY).then_some(bytes)
        }).unwrap_or_else(|| {
            let map = response.as_object_mut().unwrap();
            map.remove("result");
            map.insert("error".into(), json!("unavailable"));
            serde_json::to_vec(&response).expect("fork RPC error frame is serializable")
        });
        bytes.push(b'\n');
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            self.input.write_all(&bytes).await?;
            self.input.flush().await
        }).await.map_err(|_| GatewayError::worker("Debugger fork RPC response timed out."))?
            .map_err(|_| GatewayError::worker("Debugger service input closed."))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stderr.abort();
    }
}

async fn bounded_line(reader: &mut BufReader<Box<dyn AsyncRead + Unpin + Send>>) -> Result<Vec<u8>, GatewayError> {
    let mut line = Vec::new();
    loop {
        let bytes = reader
            .fill_buf()
            .await
            .map_err(|_| GatewayError::worker("Debugger service output failed."))?;
        if bytes.is_empty() {
            return Err(GatewayError::worker(
                "Debugger service exited before responding.",
            ));
        }
        let end = bytes.iter().position(|b| *b == b'\n');
        let count = end.map_or(bytes.len(), |index| index + 1);
        if line.len() + count > MAX_RESPONSE {
            return Err(GatewayError::worker(
                "Debugger service response exceeds the 16 MiB limit.",
            ));
        }
        line.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{wait_until_empty, GatewayError, Killer};
    use std::time::Duration;
    #[cfg(windows)]
    use std::{process::Stdio, sync::Arc};

    fn fork_rpc_driver(stream: tokio::io::DuplexStream) -> super::Driver {
        let (input, output) = tokio::io::split(stream);
        super::Driver { input: Box::new(output), output: tokio::io::BufReader::new(Box::new(input)), next_id: 1 }
    }

    struct SyntheticForkRpc(std::sync::atomic::AtomicUsize);

    impl super::ForkRpcReader for SyntheticForkRpc {
        fn read<'a>(&'a self, method: &'a str, params: serde_json::Value)
            -> futures::future::BoxFuture<'a, Result<serde_json::Value, ()>> {
            Box::pin(async move {
                assert_eq!(method, "eth_chainId");
                assert_eq!(params, serde_json::json!([]));
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(serde_json::json!("0x1"))
            })
        }
    }

    #[tokio::test]
    async fn fork_rpc_bridge_routes_reads_and_denies_writes() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (host, peer) = tokio::io::duplex(1024);
        let mut driver = fork_rpc_driver(host);
        let mut peer = tokio::io::BufReader::new(peer);
        let reader = SyntheticForkRpc(0.into());
        let exchange = async {
            for (rpc_id, method, field, expected) in [(1, "eth_chainId", "result", "0x1"), (2, "eth_sendTransaction", "error", "unavailable")] {
                let request = serde_json::json!({"type": "fork_rpc", "request_id": "1", "rpc_id": rpc_id, "method": method, "params": []});
                peer.write_all(format!("{request}\n").as_bytes()).await.unwrap();
                let mut line = String::new();
                peer.read_line(&mut line).await.unwrap();
                let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(reply["type"], "fork_rpc_result");
                assert_eq!(reply["request_id"], "1");
                assert_eq!(reply["rpc_id"], rpc_id);
                assert_eq!(reply[field], expected);
            }
            peer.write_all(b"{\"id\":\"1\",\"result\":{}}\n").await.unwrap();
        };
        let (response, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(driver.receive("1", Some(&reader)), exchange)
        }).await.unwrap();
        assert_eq!(response.unwrap()["id"], "1");
        assert_eq!(reader.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn fork_rpc_bridge_rejects_unsolicited_and_mismatched_frames() {
        use tokio::io::AsyncWriteExt;
        let reader = SyntheticForkRpc(0.into());
        for (frame, enabled) in [
            (r#"{"type":"fork_rpc","request_id":"1","rpc_id":1,"method":"eth_chainId","params":[]}"#, false),
            (r#"{"type":"fork_rpc","request_id":"2","rpc_id":1,"method":"eth_chainId","params":[]}"#, true),
            (r#"{"type":"fork_rpc","request_id":"1","rpc_id":1,"rpc_id":1,"method":"eth_chainId","params":[]}"#, true),
            (r#"{"type":"fork_rpc","request_id":"1","rpc_id":2,"method":"eth_chainId","params":[]}"#, true),
            (r#"{"type":"unknown","id":"1","result":{}}"#, true),
        ] {
            let (host, mut peer) = tokio::io::duplex(1024);
            peer.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
            let mut driver = fork_rpc_driver(host);
            assert!(driver.receive("1", enabled.then_some(&reader as &dyn super::ForkRpcReader)).await.is_err());
        }
        assert_eq!(reader.0.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "set CHASM_TEST_NATIVE_WORKER to the absolute offline-built chasm-native-worker.exe"]
    async fn native_worker_pipe_requests_fork_metadata_without_a_url() {
        struct Denied(std::sync::atomic::AtomicUsize);
        impl super::ForkRpcReader for Denied {
            fn read<'a>(&'a self, method: &'a str, _params: serde_json::Value)
                -> futures::future::BoxFuture<'a, Result<serde_json::Value, ()>> {
                Box::pin(async move {
                    if method == "eth_chainId" {
                        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(())
                })
            }
        }
        let binary = std::path::PathBuf::from(std::env::var_os("CHASM_TEST_NATIVE_WORKER").expect("set CHASM_TEST_NATIVE_WORKER"));
        assert!(binary.is_absolute() && binary.is_file());
        let dir = tempfile::tempdir().unwrap();
        let mut config = super::Config::new(dir.path().to_path_buf(), None, None, None);
        config.native_worker = Some(binary);
        config.providers.clear();
        config.service_dir = dir.path().to_path_buf();
        let worker = super::Worker::spawn(&config, None, Arc::new(super::NativeOwners::default())).await.unwrap();
        let reader = Denied(0.into());
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let hello = worker.hello().await?;
            assert_eq!(hello.pointer("/capabilities/owned_replay_rpc").and_then(serde_json::Value::as_bool), Some(true));
            worker.request_with_fork_rpc("start", serde_json::json!({
                "mode": "replay", "tx_hash": format!("0x{}", "aa".repeat(32)), "rpc_capability": true,
            }), Some(&reader)).await
        }).await;
        worker.killer.kill().await.unwrap();
        let error = result.expect("native fork RPC request timed out").unwrap_err();
        assert_eq!(error.code, "start_failed");
        assert_eq!(reader.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn suspended_spawn_failures_terminate_process_and_empty_job() {
        use super::{spawn_native_with_options, StartupFailure};
        use tokio::process::Command;
        for failure in [Some(StartupFailure::Assign), Some(StartupFailure::Resume), None] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.current_dir(std::env::temp_dir()).env_clear();
            let error = match spawn_native_with_options(&command, Arc::new(super::NativeOwners::default()), Duration::from_millis(150), failure, false).await {
                Ok(_) => panic!("test harness unexpectedly connected as a native worker"),
                Err(error) => error,
            };
            assert!(!error.message.contains("unconfirmed"), "{}", error.message);
            match failure {
                Some(StartupFailure::Assign) => assert!(error.message.contains("assign")),
                Some(StartupFailure::Resume) => assert!(error.message.contains("resume")),
                None => assert!(error.message.contains("timed out")),
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn failed_startup_cleanup_yields_runtime_and_retains_retryable_owner() {
        use super::{spawn_native_with_options, NativeOwners, StartupFailure};
        let owners = Arc::new(NativeOwners::default());
        owners.1.store(true, std::sync::atomic::Ordering::SeqCst);
        let task_owners = Arc::clone(&owners);
        let task = tokio::spawn(async move {
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            command.current_dir(std::env::temp_dir()).env_clear();
            spawn_native_with_options(&command, task_owners, Duration::from_secs(1),
                Some(StartupFailure::Assign), false).await.err().unwrap()
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !owners.has_pending() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.unwrap();
        tokio::time::timeout(Duration::from_millis(80), tokio::time::sleep(Duration::from_millis(20))).await.unwrap();
        assert!(!task.is_finished(), "cleanup blocked the async runtime");
        let error = task.await.unwrap();
        assert!(error.message.contains("unconfirmed"));
        assert!(owners.has_pending());
        owners.1.store(false, std::sync::atomic::Ordering::SeqCst);
        owners.retry().await.unwrap();
        assert!(!owners.has_pending());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn replacement_pipe_reserves_name_before_original_closes() {
        let name = format!(r"\\.\pipe\chasm-debugger-{}", &super::super::random_id()[..32]);
        let first = super::private_pipe(&name, true).unwrap();
        let replacement = super::private_pipe(&name, false).unwrap();
        drop(first);
        assert!(super::private_pipe(&name, true).is_err());
        drop(replacement);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn untrusted_named_pipe_client_is_rejected_by_pid() {
        use super::{private_pipe, verified_pipe_client};
        let name = format!(r"\\.\pipe\chasm-debugger-{}", &super::super::random_id()[..32]);
        let pipe = private_pipe(&name, true).unwrap();
        let client = std::thread::spawn(move || std::fs::OpenOptions::new().read(true).write(true).open(name));
        pipe.connect().await.unwrap();
        let client = client.join().unwrap().unwrap();
        assert!(!verified_pipe_client(&pipe, u32::MAX));
        pipe.disconnect().unwrap();
        drop(client);
    }

    /// Starts a descendant, reports its process ID over the pipe and stays alive.
    #[cfg(windows)]
    #[test]
    #[ignore = "started by other tests as a stand-in native worker"]
    fn mock_native_worker() {
        use std::io::Write;
        let args: Vec<String> = std::env::args().collect();
        let Some(index) = args.iter().position(|arg| arg == "--pipe") else { return };
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let mut descendant = std::process::Command::new(system.join("System32/ping.exe"))
            .args(["-n", "31", "127.0.0.1"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().unwrap();
        // The pipe is busy until the host has rejected an impostor.
        let mut pipe = (0..500).find_map(|_| {
            let opened = std::fs::OpenOptions::new().read(true).write(true).open(&args[index + 1]);
            if opened.is_err() { std::thread::sleep(Duration::from_millis(20)); }
            opened.ok()
        }).unwrap();
        writeln!(pipe, "{}", descendant.id()).unwrap();
        descendant.wait().unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn early_descendant_is_contained_and_job_kill_reaps_it() {
        use super::{spawn_native_with_options, WindowsChild};
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use tokio::io::{AsyncBufReadExt, BufReader};
        use windows_sys::Win32::{
            Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::{JobObjects::IsProcessInJob, Threading::{OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION}},
        };
        let dir = tempfile::tempdir().unwrap();
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command.args(super::MOCK_NATIVE_ARGS).current_dir(dir.path()).env_clear().env("TEMP", dir.path());
        for key in ["SystemRoot", "WINDIR", "PATH"] {
            if let Some(value) = std::env::var_os(key) { command.env(key, value); }
        }
        let (process, job, pipe) = spawn_native_with_options(&command, Arc::new(super::NativeOwners::default()), Duration::from_secs(10), None, true).await.unwrap();
        let mut reader = BufReader::new(pipe);
        let mut line = String::new();
        let count = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await.unwrap().unwrap();
        assert!(count > 0);
        let pid: u32 = line.trim().parse().unwrap();
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | 0x0010_0000, 0, pid) };
        assert!(!raw.is_null());
        let descendant = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut in_job = 0;
        assert_ne!(unsafe { IsProcessInJob(descendant.as_raw_handle(), job.0.as_raw_handle(), &mut in_job) }, 0);
        assert_ne!(in_job, 0, "descendant escaped before JSONL exchange");
        assert_eq!(unsafe { WaitForSingleObject(descendant.as_raw_handle(), 0) }, WAIT_TIMEOUT);
        assert!(job.terminate());
        let mut child = WindowsChild::Native(process);
        child.wait().await.unwrap();
        assert_eq!(unsafe { WaitForSingleObject(descendant.as_raw_handle(), 5000) }, WAIT_OBJECT_0);
        tokio::time::timeout(Duration::from_secs(5), super::wait_until_empty(|| job.is_empty())).await.unwrap().unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "set CHASM_TEST_NATIVE_WORKER to the absolute offline-built chasm-native-worker.exe"]
    async fn native_worker_jsonl_and_job_cleanup() {
        use super::{Config, Worker, WindowsChild};
        use std::path::PathBuf;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        let binary = PathBuf::from(std::env::var_os("CHASM_TEST_NATIVE_WORKER").expect("set CHASM_TEST_NATIVE_WORKER"));
        assert!(binary.is_absolute() && binary.is_file());
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new(dir.path().to_path_buf(), None, None, None);
        config.native_worker = Some(binary);
        config.providers.clear();
        config.service_dir = dir.path().to_path_buf();
        let worker = Worker::spawn(&config, None, Arc::new(super::NativeOwners::default())).await.unwrap();
        let hello = worker.hello().await.unwrap();
        assert!(hello.get("protocol").is_some());
        let mut guard = worker.killer.0.lock().await;
        let tree = guard.as_mut().unwrap();
        let WindowsChild::Native(process) = &tree.child else { panic!("native worker expected") };
        let mut contained = 0;
        assert_ne!(unsafe { IsProcessInJob(process.as_raw_handle(), tree.job.0.as_raw_handle(), &mut contained) }, 0);
        assert_ne!(contained, 0);
        tree.termination = Some(false);
        drop(guard);
        worker.killer.kill().await.unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "set CHASM_TEST_NATIVE_WORKER to the absolute offline-built chasm-native-worker.exe"]
    async fn native_worker_rejects_wrong_server_pid_before_jsonl() {
        let binary = std::path::PathBuf::from(std::env::var_os("CHASM_TEST_NATIVE_WORKER").expect("set CHASM_TEST_NATIVE_WORKER"));
        assert!(binary.is_absolute() && binary.is_file());
        let name = format!(r"\\.\pipe\chasm-debugger-{}", &super::super::random_id()[..32]);
        let _pipe = super::private_pipe(&name, true).unwrap();
        let mut child = std::process::Command::new(binary)
            .args(["--pipe", &name, "--parent-pid", &u32::MAX.to_string()])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().unwrap();
        let status = tokio::time::timeout(Duration::from_secs(5), tokio::task::spawn_blocking(move || child.wait()))
            .await.unwrap().unwrap().unwrap();
        assert_eq!(status.code(), Some(3), "native worker must reject the wrong pipe server PID");
    }

    #[tokio::test]
    async fn cleanup_lock_wait_is_bounded_and_retryable() {
        let killer = Killer(tokio::sync::Mutex::new(None), #[cfg(windows)] Arc::new(super::NativeOwners::default()));
        let guard = killer.0.lock().await;
        let error = killer.kill_with_timeout(Duration::from_millis(10)).await.unwrap_err();
        assert!(error.message.contains("unconfirmed"));
        drop(guard);
        assert!(killer.kill_with_timeout(Duration::from_secs(1)).await.is_ok());
    }

    #[tokio::test]
    async fn cleanup_waits_until_containment_is_empty() {
        let mut checks = 0;
        let result = tokio::time::timeout(Duration::from_secs(1), wait_until_empty(|| {
            checks += 1;
            Ok(checks >= 2)
        })).await;
        assert!(result.unwrap().is_ok());
        assert_eq!(checks, 2);
    }

    #[tokio::test]
    async fn cleanup_does_not_confirm_nonempty_or_uninspectable_containment() {
        let pending = tokio::time::timeout(Duration::from_millis(40), wait_until_empty(|| Ok(false))).await;
        assert!(pending.is_err());

        let error = wait_until_empty(|| Err(GatewayError::worker("Inspection failed; cleanup is unconfirmed.")))
            .await
            .unwrap_err();
        assert!(error.message.contains("unconfirmed"));
    }
}

fn scrub(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(text) => {
            for secret in secrets {
                *text = text.replace(secret, "[redacted]");
            }
            // Service diagnostics may include an RPC URL not equal to the whole env value.
            for prefix in ["https://", "http://", "wss://", "ws://"] {
                while let Some(start) = text.find(prefix) {
                    let end = text[start..]
                        .find(|c: char| c.is_whitespace() || c == '\"' || c == '\'')
                        .map_or(text.len(), |n| start + n);
                    text.replace_range(start..end, "[redacted-url]");
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| scrub(item, secrets)),
        Value::Object(items) => items.values_mut().for_each(|item| scrub(item, secrets)),
        _ => {}
    }
}
