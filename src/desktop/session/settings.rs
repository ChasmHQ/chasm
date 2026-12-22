//! Zoom and sidebar settings in `.chasm/desktop-settings.json`.
use super::*;

pub(super) fn zoom_index_for(zoom: f32) -> i32 {
    ZOOM_LEVELS
        .iter()
        .position(|&level| level == zoom)
        .unwrap_or(0) as i32
}

pub fn load_zoom(workspace: &Path) -> f32 {
    std::fs::read_to_string(workspace.join(".chasm").join("desktop-settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("zoom").and_then(Value::as_f64))
        .map(|zoom| zoom as f32)
        .filter(|zoom| ZOOM_LEVELS.contains(zoom))
        .unwrap_or(1.0)
}

pub fn save_zoom(workspace: &Path, zoom: f32) -> Result<(), String> {
    if !ZOOM_LEVELS.contains(&zoom) {
        return Err("Unsupported zoom level.".into());
    }
    save_setting_fields(workspace, &[("zoom", json!(zoom))])
}

pub fn load_sidebar(workspace: &Path) -> (f32, bool) {
    let settings = std::fs::read_to_string(workspace.join(".chasm").join("desktop-settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    let width = settings
        .get("sidebarWidth")
        .and_then(Value::as_f64)
        .map(|value| value as f32)
        .filter(|value| value.is_finite() && (180.0..=460.0).contains(value))
        .unwrap_or(250.0);
    (
        width,
        settings
            .get("sidebarCollapsed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    )
}

pub fn save_sidebar(workspace: &Path, width: f32, collapsed: bool) -> Result<(), String> {
    if !width.is_finite() || !(180.0..=460.0).contains(&width) {
        return Err("Invalid sidebar width.".into());
    }
    save_setting_fields(
        workspace,
        &[
            ("sidebarWidth", json!(width)),
            ("sidebarCollapsed", json!(collapsed)),
        ],
    )
}

pub(in crate::desktop) fn save_setting_fields(
    workspace: &Path,
    fields: &[(&str, Value)],
) -> Result<(), String> {
    let dir = workspace.join(".chasm");
    let path = dir.join("desktop-settings.json");
    let mut settings = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .map_err(|error| format!("Invalid desktop settings: {error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error.to_string()),
    };
    let object = settings
        .as_object_mut()
        .ok_or("Desktop settings must be a JSON object.")?;
    for (name, value) in fields {
        object.insert((*name).into(), value.clone());
    }
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
    temp.write_all(&bytes).map_err(|error| error.to_string())?;
    temp.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    let temp = temp.into_temp_path();
    #[cfg(windows)]
    let mut temp = temp;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
        use windows_sys::Win32::Storage::FileSystem::{
            ReplaceFileW, SetFileAttributesW, FILE_ATTRIBUTE_NORMAL,
        };

        let target: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let staging: Vec<u16> = temp
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // Both NUL-terminated path buffers remain valid throughout these calls.
        unsafe {
            if SetFileAttributesW(staging.as_ptr(), FILE_ATTRIBUTE_NORMAL) == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            if ReplaceFileW(
                target.as_ptr(),
                staging.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            ) != 0
            {
                temp.disable_cleanup(true);
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_FILE_NOT_FOUND as i32) {
                return Err(error.to_string());
            }
        }
    }
    temp.persist(&path)
        .map(|_| ())
        .map_err(|error| error.to_string())
}
