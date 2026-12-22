#![cfg(windows)]

use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer},
};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_INFORMATION,
    STARTUPINFOW,
};

use super::foundry_build::{self, BuildFailure, FoundryPreflight, PendingCleanup, WindowsJob};

const SWITCH: &str = "--chasm-internal-forge-launcher";
const PIPE_PREFIX: &str = r"\\.\pipe\chasm-forge-";
const REQUEST_LIMIT: usize = 16 * 1024;
const RESPONSE_LIMIT: usize = 8 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchRequest {
    workspace: PathBuf,
    digest: String,
    output: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchResult {
    stdout: String,
    stderr: String,
    error: Option<String>,
}

fn pipe_name() -> String {
    format!("{PIPE_PREFIX}{:032x}", rand::random::<u128>())
}

fn valid_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    })
}

/// Foundry's own folder first, then PATH, where Chasm also finds Anvil.
/// Relative PATH entries are skipped: they could name a file in the workspace.
fn installed_forge(default: PathBuf, path: Option<&OsStr>) -> PathBuf {
    if default.is_file() {
        return default;
    }
    path.into_iter()
        .flat_map(std::env::split_paths)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join("forge.exe"))
        .find(|forge| forge.is_file())
        .unwrap_or(default)
}

pub(super) fn selected_forge(workspace: &std::path::Path) -> Result<PathBuf, String> {
    let forge = if let Some(configured) = std::env::var_os("CHASM_FORGE_EXE") {
        PathBuf::from(configured)
    } else {
        let home =
            std::env::var_os("USERPROFILE").ok_or("Cannot locate the local Forge installation")?;
        installed_forge(
            PathBuf::from(home).join(r".foundry\bin\forge.exe"),
            std::env::var_os("PATH").as_deref(),
        )
    };
    if !forge.is_absolute() || forge.file_name() != Some(OsStr::new("forge.exe")) {
        return Err("CHASM_FORGE_EXE must name an absolute forge.exe executable".into());
    }
    foundry_build::no_links(&forge)?;
    let metadata = std::fs::symlink_metadata(&forge).map_err(|error| format!("Cannot inspect local Forge at {}: {error}. It is not in PATH either. Install Foundry from https://getfoundry.sh or set CHASM_FORGE_EXE to an absolute forge.exe path.", forge.display()))?;
    if !metadata.is_file() {
        return Err("Local Forge must be a regular executable file".into());
    }
    let resolved = std::fs::canonicalize(&forge)
        .map_err(|error| format!("Cannot resolve local Forge: {error}"))?;
    let temp_root = std::fs::canonicalize(std::env::temp_dir())
        .map_err(|_| "Cannot resolve system temporary directory")?;
    if resolved.starts_with(workspace) || resolved.starts_with(&temp_root) {
        return Err("Forge executable must be outside the reviewed workspace and system temporary directory".into());
    }
    Ok(resolved)
}

pub(crate) fn launcher_entry(args: &[OsString]) -> Option<i32> {
    if args.first().map(OsString::as_os_str) != Some(OsStr::new(SWITCH)) {
        return None;
    }
    let valid = (|| {
        if args.len() != 3 {
            return None;
        }
        let name = args[1].to_str()?;
        let pid = args[2].to_str()?.parse::<u32>().ok()?;
        if !valid_pipe_name(name) || pid == 0 || args[2].to_string_lossy() != pid.to_string() {
            return None;
        }
        Some((name.to_owned(), pid))
    })();
    let Some((name, pid)) = valid else {
        return Some(2);
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return Some(2),
    };
    Some(if runtime.block_on(run_child(&name, pid)).is_ok() {
        0
    } else {
        2
    })
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R, limit: usize) -> io::Result<Vec<u8>> {
    let length = reader.read_u32_le().await? as usize;
    if length == 0 || length > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Forge IPC message exceeds its limit",
        ));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    limit: usize,
) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Forge IPC message exceeds its limit",
        ));
    }
    writer.write_u32_le(bytes.len() as u32).await?;
    writer.write_all(bytes).await?;
    writer.flush().await
}

fn private_pipe(name: &str) -> io::Result<NamedPipeServer> {
    use windows_sys::Win32::{
        Security::*,
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
        },
        System::{
            Pipes::*,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    };
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut length,
        );
    }
    if length < std::mem::size_of::<TOKEN_USER>() as u32 || length > 65536 {
        return Err(io::Error::other("Invalid Forge pipe owner token"));
    }
    let mut user = vec![0u64; (length as usize + 7) / 8];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let sid = unsafe { (*(user.as_ptr() as *const TOKEN_USER)).User.Sid };
    let sid_size = unsafe { GetLengthSid(sid) } as usize;
    if sid_size == 0 || sid_size > 65536 {
        return Err(io::Error::other("Invalid Forge pipe owner SID"));
    }
    let acl_size =
        std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>() - 4 + sid_size;
    let mut acl = vec![0u32; acl_size.div_ceil(4)];
    let acl_ptr = acl.as_mut_ptr().cast::<ACL>();
    if unsafe { InitializeAcl(acl_ptr, acl_size as u32, ACL_REVISION) } == 0
        || unsafe { AddAccessAllowedAce(acl_ptr, ACL_REVISION, 0x1000_0000, sid) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    if unsafe { InitializeSecurityDescriptor(&mut descriptor as *mut _ as _, 1) } == 0
        || unsafe { SetSecurityDescriptorDacl(&mut descriptor as *mut _ as _, 1, acl_ptr, 0) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: &mut descriptor as *mut _ as _,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
    let raw = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            &attributes,
        )
    };
    if raw == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    unsafe { NamedPipeServer::from_raw_handle(raw) }
}

fn peer_is(pipe: &NamedPipeServer, pid: u32) -> bool {
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    let mut client = 0;
    (unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client) } != 0) && client == pid
}

async fn run_child(name: &str, expected_parent: u32) -> Result<(), String> {
    use windows_sys::Win32::System::{
        JobObjects::IsProcessInJob, Pipes::GetNamedPipeServerProcessId,
        Threading::GetCurrentProcess,
    };
    let mut in_job = 0;
    if unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_job) } == 0
        || in_job == 0
    {
        return Err("Forge launcher is not inside a process job".into());
    }
    let mut pipe = ClientOptions::new()
        .open(name)
        .map_err(|_| "Cannot connect to Forge parent".to_owned())?;
    let mut actual_parent = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut actual_parent) } == 0
        || actual_parent != expected_parent
    {
        return Err("Forge parent identity is unconfirmed".into());
    }
    let bytes = read_frame(&mut pipe, REQUEST_LIMIT)
        .await
        .map_err(|_| "Invalid Forge launch request")?;
    let request: LaunchRequest =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid Forge launch request")?;
    let result = run_reviewed(&request).await;
    let response = match result {
        Ok((stdout, stderr, status)) => LaunchResult {
            stdout,
            stderr,
            error: (!status.success()).then(|| format!("Forge exited with {status}.")),
        },
        Err(error) => LaunchResult {
            stdout: String::new(),
            stderr: String::new(),
            error: Some(error),
        },
    };
    let bytes = serde_json::to_vec(&response).map_err(|_| "Cannot encode Forge response")?;
    write_frame(&mut pipe, &bytes, RESPONSE_LIMIT)
        .await
        .map_err(|_| "Cannot send Forge response".to_owned())?;
    Ok(())
}

async fn run_reviewed(
    request: &LaunchRequest,
) -> Result<(String, String, std::process::ExitStatus), String> {
    if !request.workspace.is_absolute()
        || !request.output.is_absolute()
        || request.digest.len() != 66
    {
        return Err("Invalid Forge launch parameters".into());
    }
    let review = foundry_build::preflight(&request.workspace)?;
    if review.workspace != request.workspace
        || review.digest != request.digest
        || request.output.starts_with(&review.workspace)
        || !std::fs::symlink_metadata(&request.output)
            .map_err(|_| "Cannot inspect Forge output")?
            .is_dir()
    {
        return Err("Forge launch parameters differ from the reviewed workspace".into());
    }
    foundry_build::no_links(&request.output)?;
    let temp_root = std::fs::canonicalize(std::env::temp_dir())
        .map_err(|_| "Cannot resolve system temporary directory")?;
    let output_root = std::fs::canonicalize(&request.output)
        .map_err(|_| "Cannot resolve Forge output directory")?;
    if output_root.parent() != Some(temp_root.as_path())
        || !request
            .output
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.starts_with("chasm-foundry-"))
    {
        return Err("Forge output must be an isolated system temporary directory".into());
    }
    let solc = foundry_build::local_solc(&review.settings.solc)?;
    let forge = selected_forge(&review.workspace)?;
    let plan = foundry_build::command_plan(&review, &request.output, &solc);
    let mut child = foundry_build::into_contained_command(&plan, &forge)
        .spawn()
        .map_err(|error| format!("Cannot start local Forge: {error}"))?;
    let cancel = CancellationToken::new();
    let output = foundry_build::collect_process_status(
        &mut child,
        &cancel,
        foundry_build::BUILD_TIMEOUT,
        foundry_build::OUTPUT_LIMIT,
    )
    .await;
    if output.is_err() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    }
    output.map_err(foundry_build::process_error)
}

fn start_launcher(
    name: &str,
    temp: Arc<tempfile::TempDir>,
) -> Result<(PendingCleanup, u32), (String, Option<PendingCleanup>)> {
    let job = WindowsJob::new()
        .map_err(|error| (format!("Cannot create Forge launcher job: {error}"), None))?;
    let executable = std::env::current_exe().map_err(|error| {
        (
            format!("Cannot locate Forge launcher executable: {error}"),
            None,
        )
    })?;
    #[cfg(test)]
    let executable = std::env::var_os("TEST_CHASM_LAUNCHER_EXE")
        .map(PathBuf::from)
        .unwrap_or(executable);
    let program: Vec<u16> = executable
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut line: Vec<u16> = format!(
        "\"{}\" {SWITCH} {name} {}",
        executable.display(),
        std::process::id()
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut info,
        )
    } == 0
    {
        return Err((
            format!(
                "Cannot start contained Forge launcher: {}",
                io::Error::last_os_error()
            ),
            None,
        ));
    }
    let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
    let mut owner = PendingCleanup::native(
        unsafe { OwnedHandle::from_raw_handle(info.hProcess) },
        job,
        temp,
    );
    if let Err(error) = owner.assign_native() {
        return Err((
            format!("Cannot assign suspended Forge launcher to its job: {error}"),
            Some(owner),
        ));
    }
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err((
            format!(
                "Cannot resume contained Forge launcher: {}",
                io::Error::last_os_error()
            ),
            Some(owner),
        ));
    }
    owner.mark_resumed();
    Ok((owner, info.dwProcessId))
}

pub(super) async fn run(
    review: &FoundryPreflight,
    output: Arc<tempfile::TempDir>,
    cancel: &CancellationToken,
) -> Result<(String, String), BuildFailure> {
    if cancel.is_cancelled() {
        return Err("Foundry build cancelled before starting.".into());
    }
    let name = pipe_name();
    let mut pipe = private_pipe(&name)
        .map_err(|error| format!("Cannot create private Forge pipe: {error}"))?;
    let (mut owner, pid) = match start_launcher(&name, output.clone()) {
        Ok(result) => result,
        Err((error, Some(pending))) => {
            return Err(foundry_build::cleanup_after_failure(error, pending).await)
        }
        Err((error, None)) => return Err(error.into()),
    };
    let work = async {
        tokio::time::timeout(CONNECT_TIMEOUT, pipe.connect())
            .await
            .map_err(|_| "Forge launcher did not connect".to_owned())?
            .map_err(|_| "Forge launcher pipe connection failed".to_owned())?;
        if !peer_is(&pipe, pid) {
            return Err("Unknown Forge pipe client; launch request was not sent".into());
        }
        let request = LaunchRequest {
            workspace: review.workspace.clone(),
            digest: review.digest.clone(),
            output: output.path().to_path_buf(),
        };
        let bytes = serde_json::to_vec(&request)
            .map_err(|_| "Cannot encode Forge launch request".to_owned())?;
        write_frame(&mut pipe, &bytes, REQUEST_LIMIT)
            .await
            .map_err(|_| "Cannot send Forge launch request".to_owned())?;
        let bytes = read_frame(&mut pipe, RESPONSE_LIMIT)
            .await
            .map_err(|_| "Cannot read bounded Forge result".to_owned())?;
        let response: LaunchResult = serde_json::from_slice(&bytes)
            .map_err(|_| "Invalid Forge launcher result".to_owned())?;
        if response.stdout.len().saturating_add(response.stderr.len())
            > foundry_build::OUTPUT_LIMIT * 3
        {
            return Err("Forge launcher exceeded its bounded output".into());
        }
        if let Some(error) = response.error {
            return Err(format!("{error}\n{}\n{}", response.stderr, response.stdout));
        }
        Ok((response.stdout, response.stderr))
    };
    let result = match foundry_build::catch_process_panic(async {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("Foundry build cancelled.".into()),
            result = tokio::time::timeout(foundry_build::BUILD_TIMEOUT + CONNECT_TIMEOUT + Duration::from_secs(5), work) =>
                result.unwrap_or_else(|_| Err("Foundry build exceeded 120 seconds.".into())),
        }
    }).await {
        Ok(result) => result,
        Err(()) => Err("Foundry launcher IPC worker failed unexpectedly.".into()),
    };
    let result = if result.is_ok() {
        match owner.native_exit_code(Duration::from_secs(5)).await {
            Ok(0) => result,
            Ok(code) => Err(format!(
                "Forge launcher exited with code {code} after sending a result"
            )),
            Err(error) => Err(error),
        }
    } else {
        result
    };
    match foundry_build::catch_process_panic(owner.verify_completion()).await {
        Ok(Ok(())) => result.map_err(BuildFailure::from),
        Ok(Err(error)) => Err(BuildFailure {
            message: format!(
                "{}; {error}",
                result
                    .err()
                    .unwrap_or_else(|| "Forge launcher cleanup is unconfirmed".into())
            ),
            pending: Some(owner),
        }),
        Err(()) => Err(foundry_build::cleanup_interrupted(
            result
                .err()
                .unwrap_or_else(|| "Forge launcher cleanup worker failed".into()),
            owner,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forge_is_found_in_its_own_folder_then_in_path() {
        let temp = tempfile::tempdir().unwrap();
        let (own, other) = (temp.path().join("own"), temp.path().join("other"));
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&other).unwrap();
        let default = own.join("forge.exe");
        let path = std::env::join_paths([PathBuf::from("relative"), other.clone()]).unwrap();
        assert_eq!(installed_forge(default.clone(), Some(&path)), default);
        std::fs::write(other.join("forge.exe"), "").unwrap();
        assert_eq!(installed_forge(default.clone(), Some(&path)), other.join("forge.exe"));
        std::fs::write(&default, "").unwrap();
        assert_eq!(installed_forge(default.clone(), Some(&path)), default);
    }

    #[test]
    fn invalid_dispatch_never_falls_through_to_desktop() {
        assert_eq!(launcher_entry(&[SWITCH.into()]), Some(2));
        assert_eq!(
            launcher_entry(&[SWITCH.into(), "arbitrary".into(), "123".into()]),
            Some(2)
        );
        assert_eq!(
            launcher_entry(&[SWITCH.into(), pipe_name().into(), "0".into()]),
            Some(2)
        );
        assert_eq!(launcher_entry(&["--other-mode".into()]), None);
    }

    #[tokio::test]
    async fn oversized_frames_are_rejected_before_allocation() {
        let (mut writer, mut reader) = tokio::io::duplex(8);
        writer
            .write_u32_le((REQUEST_LIMIT + 1) as u32)
            .await
            .unwrap();
        assert_eq!(
            read_frame(&mut reader, REQUEST_LIMIT)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert!(
            write_frame(&mut writer, &vec![0; REQUEST_LIMIT + 1], REQUEST_LIMIT)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_CHASM_LAUNCHER_EXE pointing to a staged chasm desktop binary"]
    async fn stage_launcher_rejects_unreviewed_request_before_forge() {
        assert!(
            std::env::var_os("TEST_CHASM_LAUNCHER_EXE").is_some(),
            "Set TEST_CHASM_LAUNCHER_EXE to the staged desktop executable"
        );
        let temp = Arc::new(tempfile::tempdir().unwrap());
        let name = pipe_name();
        let mut pipe = private_pipe(&name).unwrap();
        let (mut owner, pid) =
            start_launcher(&name, temp.clone()).unwrap_or_else(|(error, _)| panic!("{error}"));
        tokio::time::timeout(CONNECT_TIMEOUT, pipe.connect())
            .await
            .unwrap()
            .unwrap();
        assert!(peer_is(&pipe, pid));
        let bogus = LaunchRequest {
            workspace: temp.path().join("nonexistent"),
            digest: "0x".to_owned() + &"0".repeat(64),
            output: temp.path().to_owned(),
        };
        let bytes = serde_json::to_vec(&bogus).unwrap();
        write_frame(&mut pipe, &bytes, REQUEST_LIMIT).await.unwrap();
        let response = tokio::time::timeout(CONNECT_TIMEOUT, read_frame(&mut pipe, RESPONSE_LIMIT))
            .await
            .unwrap()
            .unwrap();
        let response: LaunchResult = serde_json::from_slice(&response).unwrap();
        assert!(response.error.is_some());
        assert!(response.stdout.is_empty() && response.stderr.is_empty());
        owner.verify_completion().await.unwrap();
    }
}
