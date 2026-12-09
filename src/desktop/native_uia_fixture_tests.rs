//! Opt-in UIA smoke fixture for a separately provisioned interactive Windows test session.
//! The caller must verify the session is separate before opting in: neither the
//! environment marker nor a Job isolates a desktop or proves the session is safe.
//! Never run this fixture on a user's active desktop. It queries UI Automation,
//! not Narrator; the panel toggle below does not create a floating native window.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use std::{
    io::{Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
            IUIAutomationRangeValuePattern, OrientationType_Horizontal, TreeScope_Descendants,
            UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID, UIA_InvokePatternId,
            UIA_RangeValuePatternId, UIA_SliderControlTypeId,
        },
        WindowsAndMessaging::{GetWindowThreadProcessId, IsIconic, IsWindow, ShowWindowAsync, SW_MINIMIZE, SW_RESTORE},
    },
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, DuplicateHandle, HANDLE, DUPLICATE_SAME_ACCESS},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Pipes::CreatePipe,
        Threading::GetCurrentProcess,
    },
};

const CHILD_TEST: &str = "desktop::native_uia_fixture_tests::uia_fixture_child";
const FRAME_SIZE: usize = std::mem::size_of::<usize>();

slint::slint! {
    import { ActionControl } from "../../ui-slint/theme.slint";
    import { PanelData, PanelLogic, PanelHeader, Splitter } from "../../ui-slint/panels.slint";
    export { PanelData, PanelLogic } from "../../ui-slint/panels.slint";
    export component UiaFixture inherits Window {
        title: "UIA test fixture";
        width: 340px;
        height: 160px;
        in-out property <bool> pane-floating: false;
        in-out property <float> pane-extent: 150;
        callback action();
        VerticalLayout {
            padding: 10px;
            spacing: 12px;
            PanelHeader { title: "Fixture pane"; pane-id: "document:fixture"; floating: root.pane-floating; }
            ActionControl {
                label: "Fixture action";
                enabled: !PanelData.blocked;
                height: 40px;
                clicked => { root.action(); }
            }
            Splitter { zone: 0; extent: root.pane-extent; height: 8px; }
        }
    }
}

struct Handle(HANDLE);

// A HANDLE has process-wide validity; this wrapper transfers its sole owner.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0); }
    }
}

struct Job(Handle);

impl Job {
    fn new() -> Result<Self, String> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() { return Err(format!("CreateJobObjectW: {}", std::io::Error::last_os_error())); }
            let job = Self(Handle(handle));
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(handle, JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _, std::mem::size_of_val(&limits) as u32) == 0 {
                return Err(format!("SetInformationJobObject: {}", std::io::Error::last_os_error()));
            }
            Ok(job)
        }
    }

    fn empty_until(&self, deadline: Instant) -> bool {
        loop {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            let ok = unsafe { QueryInformationJobObject(self.0.0, JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _, std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut()) != 0 };
            if !ok { return false; }
            if info.ActiveProcesses == 0 { return true; }
            if Instant::now() >= deadline { return false; }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

struct ContainedChild {
    job: Job,
    child: Child,
    assigned: bool,
    cleaned: bool,
}

impl ContainedChild {
    fn cleanup(&mut self) -> String {
        if self.cleaned { return "already cleaned".into(); }
        let requested = if self.assigned {
            unsafe { TerminateJobObject(self.job.0.0, 1) != 0 }
        } else {
            self.child.kill().is_ok() || matches!(self.child.try_wait(), Ok(Some(_)))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let exited = loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break true,
                Err(_) => break false,
                Ok(None) if Instant::now() >= deadline => break false,
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            }
        };
        let empty = self.job.empty_until(deadline);
        self.cleaned = requested && exited && empty;
        format!("termination requested={requested}, child exit observed={exited}, job empty={empty}")
    }
}

impl Drop for ContainedChild {
    fn drop(&mut self) {
        if !self.cleaned {
            let result = self.cleanup();
            if !self.cleaned { eprintln!("UIA fixture cleanup unconfirmed: {result}"); }
        }
    }
}

fn read_frame(child: &mut Child, read: Handle) -> Result<usize, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut pipe = unsafe { std::fs::File::from_raw_handle(read.0 as _) };
        std::mem::forget(read); // the File now owns the pipe handle
        let mut bytes = [0u8; FRAME_SIZE];
        let result = pipe.read_exact(&mut bytes)
            .map(|_| usize::from_ne_bytes(bytes)).map_err(|e| format!("Read HWND pipe: {e}"));
        let _ = tx.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err("HWND pipe reader failed".into()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("Fixture child exited before sending HWND".into());
        }
        if Instant::now() >= deadline { return Err("Timed out waiting for fixture HWND".into()); }
    }
}

fn check_owned_window(hwnd: HWND, child_pid: u32) -> Result<(), String> {
    let mut actual_pid = 0;
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool()
        || unsafe { GetWindowThreadProcessId(hwnd, Some(&mut actual_pid)) } == 0
        || actual_pid != child_pid {
        return Err("HWND does not belong to the contained fixture child".into());
    }
    Ok(())
}

fn check_minimize_restore(hwnd: HWND, child_pid: u32) -> Result<(), String> {
    for (command, minimized) in [(SW_MINIMIZE, true), (SW_RESTORE, false)] {
        check_owned_window(hwnd, child_pid)?;
        if !unsafe { ShowWindowAsync(hwnd, command) }.as_bool() {
            return Err("Could not queue the fixture window state change".into());
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            check_owned_window(hwnd, child_pid)?;
            if unsafe { IsIconic(hwnd) }.as_bool() == minimized { break; }
            if Instant::now() >= deadline {
                return Err(format!("Fixture window did not reach minimized={minimized}"));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    Ok(())
}

fn inspect(hwnd_value: usize, child_pid: u32) -> Result<(), String> {
    let hwnd = HWND(hwnd_value as *mut _);
    check_minimize_restore(hwnd, child_pid)?;
    // Reacquire the UIA root after restoring the fixture window. The COM
    // apartment and every UIA element live on this worker thread.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = inspect_subtree(hwnd_value, child_pid);
        let _ = tx.send(result);
    });
    rx.recv_timeout(Duration::from_secs(20))
        .map_err(|_| "Timed out in UI Automation; child Job will be terminated".to_string())?
}

fn inspect_subtree(hwnd_value: usize, pid: u32) -> Result<(), String> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(|e| e.to_string())?;
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize() }; } }
    let _apartment = Apartment;
    let result: windows::core::Result<IUIAutomation> =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) };
    let automation = result.map_err(|e| e.to_string())?;
    let root = unsafe { automation.ElementFromHandle(HWND(hwnd_value as *mut _)) }
        .map_err(|e| e.to_string())?;
    if unsafe { root.CurrentProcessId() }.map_err(|e| e.to_string())? != pid as i32 {
        return Err("UIA fixture root belongs to another process".into());
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let button = loop {
        if let Some(button) = find_controls(&automation, &root, pid, true)? { break button; }
        if Instant::now() >= deadline {
            return Err("Enabled production Splitter/ActionControl missing from child HWND subtree".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let slider = find_named(&automation, &root, pid, "Resize left panel", UIA_SliderControlTypeId, true)?
        .ok_or("Enabled production Splitter disappeared from child HWND subtree")?;
    if !unsafe { slider.CurrentIsKeyboardFocusable() }.map_err(|e| e.to_string())?.as_bool()
        || unsafe { slider.CurrentOrientation() }.map_err(|e| e.to_string())? != OrientationType_Horizontal {
        return Err("Production Splitter is not keyboard-focusable or has the wrong UIA orientation".into());
    }
    let range = unsafe { slider.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId) }
        .map_err(|e| format!("Production Splitter has no RangeValue pattern: {e}"))?;
    if unsafe { range.CurrentValue() }.map_err(|e| e.to_string())? != 150.0 {
        return Err("Production Splitter reported the wrong UIA extent".into());
    }
    unsafe { slider.SetFocus() }.map_err(|e| format!("Focus fixture Splitter: {e}"))?;
    wait_focused(&automation, &root, pid, "Resize left panel", UIA_SliderControlTypeId)?;
    unsafe { range.SetValue(170.0) }.map_err(|e| format!("Set fixture Splitter extent: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if unsafe { range.CurrentValue() }.map_err(|e| e.to_string())? == 170.0 { break; }
        if Instant::now() >= deadline { return Err("Splitter RangeValue action did not update the fixture extent".into()); }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !unsafe { button.CurrentIsKeyboardFocusable() }.map_err(|e| e.to_string())?.as_bool() {
        return Err("Production ActionControl is not keyboard-focusable".into());
    }
    unsafe { button.SetFocus() }.map_err(|e| format!("Focus fixture ActionControl: {e}"))?;
    wait_focused(&automation, &root, pid, "Fixture action", UIA_ButtonControlTypeId)?;
    if unsafe { slider.CurrentHasKeyboardFocus() }.map_err(|e| e.to_string())?.as_bool() {
        return Err("Splitter retained UIA keyboard focus after ActionControl received it".into());
    }

    // Toggle the real PanelHeader control within this child window. This is
    // deliberately not a test of creating or navigating a second native window.
    invoke_named(&automation, &root, pid, "Undock panel")?;
    wait_named(&automation, &root, pid, "Dock panel", UIA_ButtonControlTypeId, true)?;
    if find_named(&automation, &root, pid, "Undock panel", UIA_ButtonControlTypeId, true)?.is_some() {
        return Err("Undock control remained exposed after the fixture entered floating state".into());
    }
    invoke_named(&automation, &root, pid, "Dock panel")?;
    wait_named(&automation, &root, pid, "Undock panel", UIA_ButtonControlTypeId, true)?;

    let invoke = unsafe { button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
        .map_err(|e| format!("Production ActionControl has no Invoke pattern: {e}"))?;
    unsafe { invoke.Invoke() }.map_err(|e| format!("Invoke fixture ActionControl: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if find_controls(&automation, &root, pid, false)?.is_some()
            && find_named(&automation, &root, pid, "Undock panel", UIA_ButtonControlTypeId, false)?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("ActionControl Invoke did not disable the fixture controls in the child HWND subtree".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn find_named(
    automation: &IUIAutomation, root: &IUIAutomationElement, pid: u32,
    name: &str, control_type: UIA_CONTROLTYPE_ID, enabled: bool,
) -> Result<Option<IUIAutomationElement>, String> {
    let condition = unsafe { automation.CreateTrueCondition() }.map_err(|e| e.to_string())?;
    let elements = unsafe { root.FindAll(TreeScope_Descendants, &condition) }.map_err(|e| e.to_string())?;
    let count = unsafe { elements.Length() }.map_err(|e| e.to_string())?;
    for index in 0..count {
        let element = unsafe { elements.GetElement(index) }.map_err(|e| e.to_string())?;
        if unsafe { element.CurrentName() }.map_err(|e| e.to_string())?.to_string() != name { continue; }
        if unsafe { element.CurrentProcessId() }.map_err(|e| e.to_string())? != pid as i32 {
            return Err(format!("{name} belongs to another process"));
        }
        if unsafe { element.CurrentControlType() }.map_err(|e| e.to_string())? != control_type {
            return Err(format!("{name} has the wrong UIA control type"));
        }
        if unsafe { element.CurrentIsEnabled() }.map_err(|e| e.to_string())?.as_bool() == enabled {
            return Ok(Some(element));
        }
    }
    Ok(None)
}

fn find_controls(automation: &IUIAutomation, root: &IUIAutomationElement, pid: u32, enabled: bool) -> Result<Option<IUIAutomationElement>, String> {
    let slider = find_named(automation, root, pid, "Resize left panel", UIA_SliderControlTypeId, enabled)?;
    let button = find_named(automation, root, pid, "Fixture action", UIA_ButtonControlTypeId, enabled)?;
    Ok(if slider.is_some() { button } else { None })
}

fn wait_named(
    automation: &IUIAutomation, root: &IUIAutomationElement, pid: u32,
    name: &str, control_type: UIA_CONTROLTYPE_ID, enabled: bool,
) -> Result<IUIAutomationElement, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(element) = find_named(automation, root, pid, name, control_type, enabled)? {
            return Ok(element);
        }
        if Instant::now() >= deadline { return Err(format!("{name} not exposed in the child HWND subtree with enabled={enabled}")); }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_focused(
    automation: &IUIAutomation, root: &IUIAutomationElement, pid: u32,
    name: &str, control_type: UIA_CONTROLTYPE_ID,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let focused = match find_named(automation, root, pid, name, control_type, true)? {
            Some(element) => unsafe { element.CurrentHasKeyboardFocus() }.map_err(|e| e.to_string())?.as_bool(),
            None => false,
        };
        if focused { return Ok(()); }
        if Instant::now() >= deadline { return Err(format!("{name} did not receive UIA keyboard focus")); }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn invoke_named(automation: &IUIAutomation, root: &IUIAutomationElement, pid: u32, name: &str) -> Result<(), String> {
    let element = wait_named(automation, root, pid, name, UIA_ButtonControlTypeId, true)?;
    let invoke = unsafe { element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
        .map_err(|e| format!("{name} has no Invoke pattern: {e}"))?;
    unsafe { invoke.Invoke() }.map_err(|e| format!("Invoke {name}: {e}"))
}

#[test]
#[ignore = "manual UIA only: provision a separate interactive Windows session first; the opt-in and Job do not isolate a desktop"]
fn native_uia_in_contained_child() {
    assert!(matches!(std::env::var("CHASM_UIA_ISOLATED_SESSION").as_deref(), Ok("I_ACCEPT_NATIVE_UI_WINDOW")),
        "Provision and verify a separate interactive session before CHASM_UIA_ISOLATED_SESSION opt-in; the marker does not isolate a desktop");
    let temp = tempfile::tempdir().expect("Create disposable fixture directory");
    let system_root = std::env::var_os("SystemRoot").expect("SystemRoot is required");
    let job = Job::new().expect("Create fixture Job");
    let mut read = std::ptr::null_mut();
    let mut write = std::ptr::null_mut();
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
        panic!("Create HWND pipe: {}", std::io::Error::last_os_error());
    }
    let read = Handle(read);
    let write = Handle(write);
    let mut command = Command::new(std::env::current_exe().expect("Locate fixture test executable"));
    command.args(["--ignored", "--exact", CHILD_TEST])
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .env_clear()
        .env("SystemRoot", &system_root).env("WINDIR", &system_root)
        .env("PATH", std::path::PathBuf::from(&system_root).join("System32"))
        .env("TEMP", temp.path()).env("TMP", temp.path())
        .env("USERPROFILE", temp.path()).env("HOME", temp.path())
        .env("APPDATA", temp.path()).env("LOCALAPPDATA", temp.path())
        .env("SLINT_BACKEND", "winit-skia")
        .env("CHASM_UIA_ISOLATED_SESSION", "I_ACCEPT_NATIVE_UI_WINDOW")
        .env("CHASM_UIA_CHILD", "1");
    // std::process::Command starts the test harness before assignment. The child
    // blocks on stdin before constructing or showing any GUI; this is NOT suspended-create.
    let child = command.spawn().expect("Start child awaiting Job release");
    let mut contained = ContainedChild { job, child, assigned: false, cleaned: false };
    let outcome = (|| -> Result<(), String> {
        let process = contained.child.as_raw_handle() as HANDLE;
        if unsafe { AssignProcessToJobObject(contained.job.0.0, process) } == 0 {
            return Err(format!("AssignProcessToJobObject: {}", std::io::Error::last_os_error()));
        }
        contained.assigned = true;
        let mut in_job = 0;
        if unsafe { IsProcessInJob(process, contained.job.0.0, &mut in_job) } == 0 || in_job == 0 {
            return Err("Fixture child Job membership unconfirmed".into());
        }
        let mut remote_job = std::ptr::null_mut();
        let mut remote_write = std::ptr::null_mut();
        if unsafe { DuplicateHandle(GetCurrentProcess(), contained.job.0.0, process,
            &mut remote_job, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return Err("Could not duplicate child Job verification handle".into());
        }
        if unsafe { DuplicateHandle(GetCurrentProcess(), write.0, process,
            &mut remote_write, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return Err("Could not duplicate child HWND pipe handle".into());
        }
        let mut release = [0u8; FRAME_SIZE * 2];
        release[..FRAME_SIZE].copy_from_slice(&(remote_job as usize).to_ne_bytes());
        release[FRAME_SIZE..].copy_from_slice(&(remote_write as usize).to_ne_bytes());
        contained.child.stdin.as_mut().ok_or("Missing release pipe")?
            .write_all(&release).map_err(|e| format!("Release child: {e}"))?;
        drop(write); // only the child now owns the pipe's write end
        let hwnd = read_frame(&mut contained.child, read)?;
        inspect(hwnd, contained.child.id())?;
        contained.child.stdin.take(); // EOF requests clean event-loop shutdown
        Ok(())
    })();
    let cleanup = contained.cleanup();
    assert!(contained.cleaned, "UIA fixture cleanup unconfirmed: {cleanup}; result={outcome:?}");
    if let Err(error) = outcome { panic!("UIA fixture failed: {error}; {cleanup}"); }
}

#[test]
#[ignore = "only started by the contained parent fixture"]
fn uia_fixture_child() {
    assert!(matches!(std::env::var("CHASM_UIA_CHILD").as_deref(), Ok("1")), "Child requires parent release");
    assert!(matches!(std::env::var("CHASM_UIA_ISOLATED_SESSION").as_deref(), Ok("I_ACCEPT_NATIVE_UI_WINDOW")),
        "Child requires explicit isolated-session opt-in");
    let mut stdin = std::io::stdin();
    let mut release = [0u8; FRAME_SIZE * 2];
    stdin.read_exact(&mut release).expect("Wait for Job containment and pipe handles");
    let job_raw = usize::from_ne_bytes(release[..FRAME_SIZE].try_into().unwrap()) as HANDLE;
    let pipe_raw = usize::from_ne_bytes(release[FRAME_SIZE..].try_into().unwrap()) as HANDLE;
    assert!(!job_raw.is_null() && !pipe_raw.is_null(), "Invalid parent release handles");
    let job = Handle(job_raw);
    let mut in_job = 0;
    assert!(unsafe { IsProcessInJob(GetCurrentProcess(), job.0, &mut in_job) } != 0 && in_job != 0,
        "Child must verify Job containment before making a GUI");
    let mut pipe = unsafe { std::fs::File::from_raw_handle(pipe_raw as _) };
    let ui = UiaFixture::new().expect("Create native fixture window");
    let weak = ui.as_weak();
    ui.on_action(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<PanelData>().set_blocked(true);
        }
    });
    let weak = ui.as_weak();
    ui.global::<PanelLogic>().on_float(move |id| {
        if id.as_str() == "document:fixture" {
            if let Some(ui) = weak.upgrade() { ui.set_pane_floating(true); }
        }
    });
    let weak = ui.as_weak();
    ui.global::<PanelLogic>().on_dock(move |id, zone| {
        if id.as_str() == "document:fixture" && zone == -1 {
            if let Some(ui) = weak.upgrade() { ui.set_pane_floating(false); }
        }
    });
    let weak = ui.as_weak();
    ui.global::<PanelLogic>().on_resize(move |zone, extent| {
        if zone == 0 {
            if let Some(ui) = weak.upgrade() { ui.set_pane_extent(extent); }
        }
    });
    ui.show().expect("Show native fixture window");
    let handle = ui.window().window_handle();
    let RawWindowHandle::Win32(native) = handle.window_handle().expect("Native window handle").as_raw() else {
        panic!("Fixture did not use the Win32 Slint backend");
    };
    pipe.write_all(&(native.hwnd.get() as usize).to_ne_bytes()).expect("Send fixture HWND to parent");
    drop(pipe);
    std::thread::spawn(move || {
        let mut shutdown = [0u8; 1];
        let _ = stdin.read(&mut shutdown); // parent closes stdin to request shutdown
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop().expect("Run fixture event loop");
}
