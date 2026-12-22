use crate::config::{validate_hardfork, ChainIdMode, NetworkSettings};
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::{AtomicBool, Ordering}, Mutex, MutexGuard};
use std::time::{Duration, Instant};

static UNCONFIRMED_CLEANUP: AtomicBool = AtomicBool::new(false);
// Serializes lifecycle operations in this process, not across Chasm processes.
static LIFECYCLE: Mutex<()> = Mutex::new(());
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const CLEANUP_POLL: Duration = Duration::from_millis(25);

pub struct AnvilNode {
    process: Option<Child>,
    /// Kills the node when Chasm exits by any path, including a hard kill
    /// that skips `Drop`. Declared after `process` so it closes last.
    #[cfg(windows)]
    job: Option<KillOnCloseJob>,
    port: u16,
    requested_port: u16,
    silent: bool,
    #[cfg(all(test, windows))]
    test_executable: Option<std::path::PathBuf>,
}

/// The bare error is only "program not found", which does not name the program.
fn spawn_error(error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::NotFound {
        anyhow::anyhow!("Anvil was not found in PATH. Chasm needs Foundry (forge, anvil and cast): install it from https://getfoundry.sh, restart Chasm, then open the project again.")
    } else {
        anyhow::anyhow!("Anvil could not start: {error}")
    }
}

impl AnvilNode {
    pub fn new(port: u16) -> Self {
        Self {
            process: None,
            #[cfg(windows)]
            job: None,
            port,
            requested_port: port,
            silent: false,
            #[cfg(all(test, windows))]
            test_executable: None,
        }
    }

    /// Spawn the node without inheriting a console: null stdio, and on Windows
    /// `CREATE_NO_WINDOW` so desktop builds never flash a terminal window.
    pub fn new_silent(port: u16) -> Self {
        let mut node = Self::new(port);
        node.silent = true;
        node
    }

    /// Test-only seam: the caller must select a trusted installed executable.
    #[cfg(all(test, windows))]
    pub(crate) fn use_test_executable(&mut self, path: &std::path::Path) -> anyhow::Result<()> {
        if self.requested_port != 0 || !self.silent {
            anyhow::bail!("The isolated Anvil fixture requires a silent ephemeral node.");
        }
        Self::validate_test_executable(path)?;
        self.test_executable = Some(path.to_owned());
        Ok(())
    }

    #[cfg(all(test, windows))]
    pub(crate) fn validate_test_executable(path: &std::path::Path) -> anyhow::Result<()> {
        use std::{os::windows::fs::MetadataExt, path::{Component, Prefix}};
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else { anyhow::bail!("Expected an absolute local executable path."); };
        let drive = match prefix.kind() {
            Prefix::Disk(letter) => letter,
            _ => anyhow::bail!("Expected a local drive executable path."),
        };
        if parts.next() != Some(Component::RootDir) { anyhow::bail!("Expected an absolute local executable path."); }
        let root_path = format!("{}:\\", drive as char);
        let root: Vec<u16> = root_path.encode_utf16().chain(Some(0)).collect();
        // DRIVE_FIXED; network, removable and unknown drives are not accepted.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != 3 { anyhow::bail!("Expected a fixed local drive."); }
        let mut current = std::path::PathBuf::from(root_path);
        for part in parts {
            let Component::Normal(name) = part else { anyhow::bail!("Invalid executable path component."); };
            current.push(name);
            let metadata = std::fs::symlink_metadata(&current)?;
            if metadata.file_attributes() & 0x400 != 0 { anyhow::bail!("Executable path contains a reparse point."); }
        }
        if !path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("anvil.exe"))
            || !std::fs::metadata(path)?.is_file()
        {
            anyhow::bail!("Expected an installed anvil.exe file.");
        }
        Ok(())
    }

    pub fn start(&mut self) -> anyhow::Result<()> {
        let _lifecycle = lock_start(&LIFECYCLE, &UNCONFIRMED_CLEANUP)?;
        self.ensure_not_running()?;
        let child = self.base_command().spawn().map_err(spawn_error)?;
        self.adopt(child)?;
        Ok(())
    }

    pub fn start_fork(&mut self, settings: &NetworkSettings, resolved_optimism: bool) -> anyhow::Result<()> {
        let _lifecycle = lock_start(&LIFECYCLE, &UNCONFIRMED_CLEANUP)?;
        self.ensure_not_running()?;
        let child = self.fork_command(
            &settings.fork_url, settings.fork_block, settings.chain_id_mode, &settings.hardfork, resolved_optimism,
        )?.spawn().map_err(spawn_error)?;
        self.adopt(child)
    }

    /// A throwaway fork for replaying one transaction in the debugger. Unlike
    /// `start_fork` it always keeps the forked chain's own id. Chasm never
    /// signs on this node; it only traces calls on it.
    pub fn start_replay(&mut self, fork_url: &str, block: u64, hardfork: &str, optimism: bool) -> anyhow::Result<()> {
        let _lifecycle = lock_start(&LIFECYCLE, &UNCONFIRMED_CLEANUP)?;
        self.ensure_not_running()?;
        let child = self.fork_command(fork_url, Some(block), ChainIdMode::Source, hardfork, optimism)?.spawn().map_err(spawn_error)?;
        self.adopt(child)
    }

    fn fork_command(&self, fork_url: &str, fork_block: Option<u64>, chain_id_mode: ChainIdMode, hardfork: &str, optimism: bool) -> anyhow::Result<Command> {
        validate_hardfork(hardfork, Some(optimism)).map_err(anyhow::Error::msg)?;
        let mut cmd = self.base_command();
        cmd.arg("--fork-url").arg(fork_url);
        cmd.args(FORK_RETRY_ARGS);
        // Only Source mode lets Anvil use the forked chain's own id.
        if chain_id_mode.is_local() {
            cmd.arg("--chain-id").arg("31337");
        }
        if let Some(block) = fork_block {
            cmd.arg("--fork-block-number").arg(block.to_string());
        }
        if !hardfork.is_empty() {
            cmd.arg("--hardfork").arg(hardfork);
        }
        if optimism {
            cmd.arg("--optimism");
        }
        Ok(cmd)
    }

    /// Contain the child before keeping it. A node that cannot be contained
    /// is killed rather than left able to outlive Chasm on the shared port.
    fn adopt(&mut self, child: Child) -> anyhow::Result<()> {
        #[cfg(windows)]
        match KillOnCloseJob::containing(&child) {
            Ok(job) => self.job = Some(job),
            Err(error) => {
                // The child may have created descendants before containment failed.
                // Reaping the direct child cannot establish that they exited.
                UNCONFIRMED_CLEANUP.store(true, Ordering::SeqCst);
                self.process = Some(child);
                return match self.stop_locked() {
                    Ok(()) => Err(anyhow::anyhow!("Could not contain Anvil in a process job: {error}; child exit confirmed, descendants were not verified")),
                    Err(cleanup) => Err(anyhow::anyhow!("Could not contain Anvil in a process job: {error}; child cleanup unconfirmed: {cleanup:#}; descendants were not verified")),
                };
            }
        }
        self.process = Some(child);
        if self.requested_port == 0 {
            match self.discover_ephemeral_port() {
                Ok(port) => self.port = port,
                Err(error) => {
                    return match self.stop_locked() {
                        Ok(()) => Err(error),
                        Err(cleanup) => Err(anyhow::anyhow!("{error:#}; Anvil cleanup unconfirmed: {cleanup:#}")),
                    };
                }
            }
        }
        Ok(())
    }

    /// Shared `anvil` invocation for `start`/`start_fork`. Console output is
    /// kept unless the node was built silent, so existing callers are unchanged.
    fn base_command(&self) -> Command {
        #[cfg(all(test, windows))]
        let mut cmd = Command::new(self.test_executable.as_deref().unwrap_or_else(|| std::path::Path::new("anvil")));
        #[cfg(not(all(test, windows)))]
        let mut cmd = Command::new("anvil");
        #[cfg(all(test, windows))]
        if self.test_executable.is_some() {
            cmd.args(["--accounts", "0", "--quiet"]);
        }
        cmd.arg("--port").arg(self.requested_port.to_string());
        if self.requested_port == 0 {
            cmd.arg("--host").arg("127.0.0.1");
        }
        if self.silent {
            // The owned workspace node records opcode steps so mined
            // transactions can be stepped through in the debugger.
            cmd.arg("--steps-tracing");
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
            }
        }
        cmd
    }

    /// Refuse a second spawn while a live child is held; an exited child is
    /// reaped so the caller can retry after "exited before becoming ready".
    fn ensure_not_running(&mut self) -> anyhow::Result<()> {
        #[cfg(not(windows))]
        if self.requested_port == 0 {
            anyhow::bail!("Owned ephemeral Anvil ports are not supported on this platform.");
        }
        if UNCONFIRMED_CLEANUP.load(Ordering::SeqCst) {
            anyhow::bail!("A previous Anvil cleanup was not confirmed; restart is disabled.");
        }
        if let Some(child) = self.process.as_mut() {
            if child.try_wait()?.is_none() {
                anyhow::bail!("Anvil is already running on port {}.", self.port);
            }
            self.stop_locked()?;
        }
        Ok(())
    }

    fn discover_ephemeral_port(&self) -> anyhow::Result<u16> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use std::time::{Duration, Instant};

            let child = self.process.as_ref().ok_or_else(|| anyhow::anyhow!("Anvil is not running."))?;
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if Instant::now() >= deadline {
                    anyhow::bail!("Timed out discovering the owned Anvil listener.");
                }
                if let Some(port) = owned_ephemeral_listener(child.as_raw_handle())? {
                    if Instant::now() >= deadline {
                        anyhow::bail!("Timed out discovering the owned Anvil listener.");
                    }
                    return Ok(port);
                }
                std::thread::sleep(Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())));
            }
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("Owned ephemeral Anvil ports are not supported on this platform.")
        }
    }

    pub fn duplicate_process_handle(&self) -> anyhow::Result<usize> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
            use windows_sys::Win32::System::Threading::GetCurrentProcess;
            let child = self
                .process
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Anvil is not running."))?;
            let mut duplicate = std::ptr::null_mut();
            if unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    child.as_raw_handle(),
                    GetCurrentProcess(),
                    &mut duplicate,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(duplicate as usize)
        }
        #[cfg(not(windows))]
        {
            Err(anyhow::anyhow!(
                "Owned signing process handles are not available on this platform."
            ))
        }
    }

    pub fn check_process(&mut self) -> anyhow::Result<()> {
        let process = self
            .process
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Anvil is not running."))?;
        if let Some(status) = process.try_wait()? {
            anyhow::bail!("Anvil exited before becoming ready ({status}).");
        }
        #[cfg(windows)]
        if self.requested_port == 0 {
            use std::os::windows::io::AsRawHandle;
            if owned_ephemeral_listener(process.as_raw_handle())? != Some(self.port) {
                anyhow::bail!("The owned Anvil listener is no longer available.");
            }
        }
        Ok(())
    }

    /// Confirm child exit and, on Windows when available, an empty Job.
    /// This does not verify descendants outside that Job.
    pub fn stop(&mut self) -> anyhow::Result<()> {
        let _lifecycle = lock_stop(&LIFECYCLE, &UNCONFIRMED_CLEANUP);
        self.stop_locked()
    }

    // Caller holds LIFECYCLE; start's rollback must not lock it a second time.
    fn stop_locked(&mut self) -> anyhow::Result<()> {
        record_cleanup_result(&UNCONFIRMED_CLEANUP, self.stop_inner())
    }

    fn stop_inner(&mut self) -> anyhow::Result<()> {
        let Some(child) = self.process.as_mut() else {
            #[cfg(windows)]
            if self.job.is_some() {
                anyhow::bail!("Anvil cleanup unconfirmed: child handle is missing.");
            }
            self.port = self.requested_port;
            return Ok(());
        };
        #[cfg(windows)]
        {
            let Some(job) = self.job.as_ref() else {
                stop_child(child)?;
                self.process = None;
                self.port = self.requested_port;
                return Ok(());
            };
            job.terminate()?;
            cleanup_until(CLEANUP_TIMEOUT, || {
                let exited = child.try_wait()?.is_some();
                let active = job.active_processes()?;
                Ok(exited && active == 0)
            })?;
            self.process = None;
            self.job = None;
            self.port = self.requested_port;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            stop_child(child)?;
            self.process = None;
            self.port = self.requested_port;
            Ok(())
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

#[cfg(any(windows, test))]
fn select_ephemeral_listener(pid: u32, ipv4: &[(u32, [u8; 4], u16)], ipv6: &[(u32, u16)]) -> anyhow::Result<Option<u16>> {
    if pid == 0 || ipv6.iter().any(|(owner, _)| *owner == pid) {
        anyhow::bail!("Ambiguous owned Anvil listeners.");
    }
    let mut result = None;
    for &(_, address, port) in ipv4.iter().filter(|(owner, _, _)| *owner == pid) {
        if address != [127, 0, 0, 1] || port == 0 || result.is_some() {
            anyhow::bail!("Ambiguous or non-loopback owned Anvil listeners.");
        }
        result = Some(port);
    }
    if let Some(port) = result {
        if ipv4.iter().any(|(owner, address, other_port)| *owner != pid && *other_port == port && (*address == [127, 0, 0, 1] || *address == [0, 0, 0, 0]))
            || ipv6.iter().any(|(owner, other_port)| *owner != pid && *other_port == port)
        {
            anyhow::bail!("Anvil listener port is ambiguous.");
        }
    }
    Ok(result)
}

#[cfg(windows)]
fn listener_table(family: u32) -> anyhow::Result<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
        NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER},
    };
    let mut length = 0;
    let status = unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut length, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    if status != ERROR_INSUFFICIENT_BUFFER || !(4..=16 * 1024 * 1024).contains(&length) {
        anyhow::bail!("Could not inspect the Anvil listener table.");
    }
    let mut table = vec![0u8; length as usize];
    let status = unsafe { GetExtendedTcpTable(table.as_mut_ptr().cast(), &mut length, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    if status != NO_ERROR || length < 4 || length as usize > table.len() {
        anyhow::bail!("Could not inspect the Anvil listener table.");
    }
    table.truncate(length as usize);
    Ok(table)
}

#[cfg(windows)]
fn listener_rows<T: Copy>(table: &[u8]) -> anyhow::Result<Vec<T>> {
    let count = table.get(..4).and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map(u32::from_ne_bytes).ok_or_else(|| anyhow::anyhow!("Invalid Anvil listener table."))? as usize;
    let size = std::mem::size_of::<T>();
    let needed = count.checked_mul(size).and_then(|bytes| bytes.checked_add(4))
        .ok_or_else(|| anyhow::anyhow!("Invalid Anvil listener table."))?;
    if size == 0 || needed > table.len() {
        anyhow::bail!("Invalid Anvil listener table.");
    }
    Ok((0..count).map(|index| unsafe { std::ptr::read_unaligned(table.as_ptr().add(4 + index * size).cast::<T>()) }).collect())
}

#[cfg(windows)]
pub(crate) fn owned_ephemeral_listener(handle: std::os::windows::io::RawHandle) -> anyhow::Result<Option<u16>> {
    use windows_sys::Win32::{
        Foundation::WAIT_TIMEOUT,
        NetworkManagement::IpHelper::{MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID},
        Networking::WinSock::{AF_INET, AF_INET6},
        System::Threading::{GetProcessId, WaitForSingleObject},
    };
    if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT {
        anyhow::bail!("Anvil child is not running.");
    }
    let pid = unsafe { GetProcessId(handle) };
    let snapshot = (|| {
        let ipv4 = listener_rows::<MIB_TCPROW_OWNER_PID>(&listener_table(AF_INET as u32)?)?
            .into_iter().map(|row| (row.dwOwningPid, row.dwLocalAddr.to_ne_bytes(), u16::from_be(row.dwLocalPort as u16))).collect::<Vec<_>>();
        let ipv6 = listener_rows::<MIB_TCP6ROW_OWNER_PID>(&listener_table(AF_INET6 as u32)?)?
            .into_iter().map(|row| (row.dwOwningPid, u16::from_be(row.dwLocalPort as u16))).collect::<Vec<_>>();
        select_ephemeral_listener(pid, &ipv4, &ipv6)
    })();
    if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT {
        anyhow::bail!("Anvil child exited during listener discovery.");
    }
    snapshot
}

/// How Anvil treats a slow or rate-limited fork RPC: retries with backoff
/// (public RPCs answer 429 under load) and a per-request timeout.
const FORK_RETRY_ARGS: [&str; 6] = ["--retries", "8", "--fork-retry-backoff", "1000", "--timeout", "45000"];

fn lock_start<'a>(gate: &'a Mutex<()>, latch: &AtomicBool) -> anyhow::Result<MutexGuard<'a, ()>> {
    let guard = match gate.lock() {
        Ok(guard) => guard,
        Err(_) => {
            latch.store(true, Ordering::SeqCst);
            anyhow::bail!("Anvil lifecycle state is unconfirmed; restart is disabled.");
        }
    };
    if latch.load(Ordering::SeqCst) {
        anyhow::bail!("A previous Anvil cleanup was not confirmed; restart is disabled.");
    }
    Ok(guard)
}

fn lock_stop<'a>(gate: &'a Mutex<()>, latch: &AtomicBool) -> MutexGuard<'a, ()> {
    match gate.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            // Cleanup must still be attempted, but no later start may trust this process.
            latch.store(true, Ordering::SeqCst);
            poisoned.into_inner()
        }
    }
}

fn record_cleanup_result(latch: &AtomicBool, result: anyhow::Result<()>) -> anyhow::Result<()> {
    if result.is_err() {
        latch.store(true, Ordering::SeqCst);
    }
    result
}

fn stop_child(child: &mut Child) -> anyhow::Result<()> {
    if child.try_wait()?.is_none() {
        if let Err(error) = child.kill() {
            if child.try_wait()?.is_none() {
                return Err(error.into());
            }
        }
    }
    cleanup_until(CLEANUP_TIMEOUT, || Ok(child.try_wait()?.is_some()))
}

fn cleanup_until(timeout: Duration, mut confirmed: impl FnMut() -> anyhow::Result<bool>) -> anyhow::Result<()> {
    let start = Instant::now();
    loop {
        if confirmed()? {
            return Ok(());
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            anyhow::bail!("Timed out waiting for Anvil cleanup confirmation.");
        }
        std::thread::sleep(CLEANUP_POLL.min(remaining));
    }
}

impl Drop for AnvilNode {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            UNCONFIRMED_CLEANUP.store(true, Ordering::SeqCst);
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "Chasm: Anvil cleanup unconfirmed: {error:#}");
        }
    }
}

/// Held only for its handle: closing it is what kills the contained node.
#[cfg(windows)]
struct KillOnCloseJob(#[allow(dead_code)] std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl KillOnCloseJob {
    fn terminate(&self) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn active_processes(&self) -> std::io::Result<u32> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicAccountingInformation, QueryInformationJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        };
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses)
    }

    fn containing(child: &Child) -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0
            || unsafe { AssignProcessToJobObject(handle.as_raw_handle(), child.as_raw_handle()) } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

#[cfg(test)]
#[path = "p1_anvil_tests.rs"]
mod p1_anvil_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn cleanup_requires_child_exit_and_empty_job() {
        let mut snapshots = [(false, 0), (true, 1), (true, 0)].into_iter();
        let mut polls = 0;
        cleanup_until(Duration::from_secs(1), || {
            polls += 1;
            let (exited, active) = snapshots.next().unwrap();
            Ok(exited && active == 0)
        }).unwrap();
        assert_eq!(polls, 3);
    }

    #[test]
    fn cleanup_timeout_and_query_error_can_be_retried() {
        assert!(cleanup_until(Duration::ZERO, || Ok(false)).is_err());
        assert!(cleanup_until(Duration::ZERO, || anyhow::bail!("synthetic query failure")).is_err());
        assert!(cleanup_until(Duration::ZERO, || Ok(true)).is_ok());
    }

    #[test]
    fn failed_cleanup_latches_even_if_a_later_attempt_succeeds() {
        let latch = AtomicBool::new(false);
        assert!(record_cleanup_result(&latch, Ok(())).is_ok());
        assert!(!latch.load(Ordering::SeqCst));
        assert!(record_cleanup_result(&latch, Err(anyhow::anyhow!("synthetic cleanup failure"))).is_err());
        assert!(latch.load(Ordering::SeqCst));
        assert!(record_cleanup_result(&latch, Ok(())).is_ok());
        assert!(latch.load(Ordering::SeqCst));
    }

    #[test]
    fn cleanup_failure_blocks_a_waiting_start() {
        use std::{sync::{mpsc, Arc}, thread};
        let gate = Arc::new(Mutex::new(()));
        let latch = Arc::new(AtomicBool::new(false));
        let guard = lock_stop(&gate, &latch);
        let (attempted, observed) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let start_gate = gate.clone();
        let start_latch = latch.clone();
        let starter = thread::spawn(move || {
            attempted.send(()).unwrap();
            let allowed = lock_start(&start_gate, &start_latch).is_ok();
            finished.send(allowed).unwrap();
        });
        observed.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(record_cleanup_result(&latch, Err(anyhow::anyhow!("synthetic cleanup failure"))).is_err());
        drop(guard);
        assert!(!result.recv_timeout(Duration::from_secs(2)).unwrap());
        starter.join().unwrap();
        assert!(lock_start(&gate, &latch).is_err());
    }

    #[test]
    fn start_gate_serializes_a_waiting_stop() {
        use std::{sync::{mpsc, Arc}, thread};
        let gate = Arc::new(Mutex::new(()));
        let latch = Arc::new(AtomicBool::new(false));
        let guard = lock_start(&gate, &latch).unwrap();
        let (attempted, observed) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let stop_gate = gate.clone();
        let stop_latch = latch.clone();
        let stopper = thread::spawn(move || {
            attempted.send(()).unwrap();
            let _guard = lock_stop(&stop_gate, &stop_latch);
            finished.send(()).unwrap();
        });
        observed.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(result.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(guard);
        result.recv_timeout(Duration::from_secs(2)).unwrap();
        stopper.join().unwrap();
        assert!(!latch.load(Ordering::SeqCst));
    }

    #[test]
    fn poisoned_lifecycle_rejects_start_but_allows_cleanup() {
        use std::{sync::Arc, thread};
        let gate = Arc::new(Mutex::new(()));
        let latch = AtomicBool::new(false);
        let poison_gate = gate.clone();
        assert!(thread::spawn(move || {
            let _guard = poison_gate.lock().unwrap();
            panic!("synthetic lifecycle panic");
        }).join().is_err());
        assert!(lock_start(&gate, &latch).is_err());
        assert!(latch.load(Ordering::SeqCst));
        let guard = lock_stop(&gate, &latch);
        drop(guard);
        assert!(lock_start(&gate, &latch).is_err());
    }

    #[test]
    fn locked_cleanup_does_not_reacquire_lifecycle_gate() {
        let mut node = AnvilNode::new(1234);
        {
            let _guard = lock_stop(&LIFECYCLE, &UNCONFIRMED_CLEANUP);
            node.stop_locked().unwrap();
        }
        // Drop takes the gate again only after the preceding guard is released.
        drop(node);
    }

    #[test]
    fn empty_node_stop_is_idempotent() {
        let mut node = AnvilNode::new(1234);
        node.stop().unwrap();
        node.stop().unwrap();
        assert_eq!(node.port(), 1234);
    }

    #[test]
    fn console_mode_is_default_and_silent_is_opt_in() {
        assert!(!AnvilNode::new(8545).silent);
        assert!(AnvilNode::new_silent(8545).silent);
    }

    #[test]
    fn base_command_carries_the_port() {
        let cmd = AnvilNode::new(8545).base_command();
        assert_eq!(cmd.get_program().to_string_lossy(), "anvil");
        assert_eq!(args(&cmd), ["--port", "8545"]);
    }

    #[test]
    fn silent_builder_changes_only_stdio_not_args() {
        let console = AnvilNode::new(8545).base_command();
        let silent = AnvilNode::new_silent(8545).base_command();
        assert_eq!(args(&console), ["--port", "8545"]);
        assert_eq!(args(&silent), ["--port", "8545", "--steps-tracing"]);
    }

    #[test]
    fn fork_arguments_survive_the_shared_builder() {
        let node = AnvilNode::new(8545);
        let cmd = node.fork_command("https://example.test/rpc", Some(42), ChainIdMode::Local, "cancun", false).unwrap();
        assert_eq!(
            args(&cmd),
            [
                "--port", "8545",
                "--fork-url", "https://example.test/rpc",
                "--retries", "8", "--fork-retry-backoff", "1000", "--timeout", "45000",
                "--chain-id", "31337",
                "--fork-block-number", "42",
                "--hardfork", "cancun",
            ]
        );

        let cmd = node.fork_command("https://example.test/rpc", None, ChainIdMode::Local, "", false).unwrap();
        assert_eq!(args(&cmd)[2..4], ["--fork-url", "https://example.test/rpc"]);
        assert_eq!(args(&cmd)[10..], ["--chain-id", "31337"]);
    }

    #[test]
    fn source_chain_id_mode_keeps_the_forked_chains_own_id() {
        let node = AnvilNode::new(8545);
        let cmd = node.fork_command("https://example.test/rpc", Some(7), ChainIdMode::Source, "holocene", true).unwrap();
        let argv = args(&cmd);
        assert!(!argv.iter().any(|arg| arg == "--chain-id"), "{argv:?}");
        assert_eq!(argv[10..], ["--fork-block-number", "7", "--hardfork", "holocene", "--optimism"]);
        let auto = node.fork_command("https://example.test/rpc", Some(7), ChainIdMode::Source, "", true).unwrap();
        assert_eq!(args(&auto)[10..], ["--fork-block-number", "7", "--optimism"]);
        assert!(node.fork_command("https://example.test/rpc", Some(7), ChainIdMode::Source, "cancun", true).is_err());
    }
}
