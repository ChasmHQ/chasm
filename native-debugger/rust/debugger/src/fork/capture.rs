//! Versioned credential-free offline bundles: `fork/capture.py`.

use std::io::Write;
use std::path::Path;

use super::plans::{BaselineResult, ForkPlan};
use super::validation::{ForkError, ForkResult, fail, obj};
use crate::web::json::{Json, ParseError};

pub const CAPTURE_FORMAT: &str = "chasm-fork-capture";
pub const CAPTURE_VERSION: u64 = 1;
const FORBIDDEN_KEYS: [&str; 7] = ["rpc_url", "url", "endpoint", "authorization", "password", "api_key", "token"];

pub fn credential_free(value: &Json) -> ForkResult<()> {
    match value {
        Json::Obj(entries) => {
            for (key, item) in entries {
                if FORBIDDEN_KEYS.contains(&key.to_lowercase().as_str()) {
                    return fail("capture contains a forbidden endpoint or credential field");
                }
                credential_free(item)?;
            }
        }
        Json::Arr(items) => {
            for item in items {
                credential_free(item)?;
            }
        }
        Json::Str(text) => {
            if text.contains("://") {
                return fail("capture cannot contain endpoint URLs");
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn capture_bundle(plan: &ForkPlan, baseline: &BaselineResult, witness: Option<&Json>) -> ForkResult<Json> {
    let remote = witness.unwrap_or(&baseline.witness);
    let remote = obj(remote, "remote-state witness")?;
    if matches!(remote, Json::Obj(entries) if entries.is_empty()) {
        return fail("capture requires a nonempty remote-state witness");
    }
    if baseline.report.get("identity").map(Json::sorted) != Some(plan.identity().sorted()) {
        return fail("baseline belongs to a different plan");
    }
    let bundle = Json::obj([
        ("format", Json::from(CAPTURE_FORMAT)),
        ("version", Json::from(CAPTURE_VERSION)),
        ("plan", plan.metadata().clone()),
        ("baseline", baseline.report.clone()),
        ("witness", remote.clone()),
    ]);
    credential_free(&bundle)?;
    Ok(bundle)
}

/// `save_capture`: sorted keys, compact separators, one trailing newline, never
/// overwriting an existing file unless asked.
pub fn save_capture(path: &Path, plan: &ForkPlan, baseline: &BaselineResult, witness: Option<&Json>, overwrite: bool) -> Result<(), String> {
    let bundle = capture_bundle(plan, baseline, witness).map_err(|error| error.0)?;
    let serialized = format!("{}\n", bundle.dumps_sorted());
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if overwrite {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let mut file = options.open(path).map_err(|error| python_os_error(&error, path))?;
    file.write_all(serialized.as_bytes()).map_err(|error| python_os_error(&error, path))
}

/// `str(OSError)` as Python words the common cases.
fn python_os_error(error: &std::io::Error, path: &Path) -> String {
    // `pathlib.Path` normalises separators, so Windows reports backslashes.
    let text = path.to_string_lossy();
    let text = if cfg!(windows) { text.replace('/', "\\") } else { text.into_owned() };
    let shown = crate::cheatcodes::util::str_repr(&text);
    match error.kind() {
        std::io::ErrorKind::AlreadyExists => format!("[Errno 17] File exists: {shown}"),
        std::io::ErrorKind::NotFound => format!("[Errno 2] No such file or directory: {shown}"),
        std::io::ErrorKind::PermissionDenied => format!("[Errno 13] Permission denied: {shown}"),
        _ => format!("{error}: {shown}"),
    }
}

pub fn load_capture(path: &Path) -> Result<ForkPlan, String> {
    let text = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return Err(python_os_error(&error, path)),
    };
    let invalid = || "invalid capture JSON".to_string();
    let text = String::from_utf8(text).map_err(|_| invalid())?;
    let bundle = match Json::parse(&text) {
        Ok(bundle) => bundle,
        Err(ParseError::Duplicate) => return Err("duplicate JSON key in capture".to_string()),
        Err(_) => return Err(invalid()),
    };
    let bundle = obj(&bundle, "capture").map_err(|error| error.0)?;
    if !bundle.has_exactly(&["format", "version", "plan", "baseline", "witness"]) {
        return Err("capture has missing or unsupported fields".to_string());
    }
    let format = bundle.get("format").and_then(Json::as_str);
    if !matches!(format, Some(CAPTURE_FORMAT | "sevm-fork-capture")) || bundle.get("version").and_then(Json::as_u64) != Some(CAPTURE_VERSION) {
        return Err("unsupported fork capture format/version".to_string());
    }
    credential_free(bundle).map_err(|error| error.0)?;
    let witness = obj(bundle.get("witness").expect("checked"), "remote-state witness").map_err(|error| error.0)?;
    if matches!(witness, Json::Obj(entries) if entries.is_empty()) {
        return Err("offline capture is missing its remote-state witness".to_string());
    }
    let metadata = obj(bundle.get("plan").expect("checked"), "capture plan").map_err(|error| error.0)?;
    let baseline = obj(bundle.get("baseline").expect("checked"), "capture baseline").map_err(|error| error.0)?;
    let plan = ForkPlan::new(metadata, None, Some(witness.clone()), Some(baseline.clone())).map_err(|ForkError(message)| message)?;
    if baseline.get("identity").map(Json::sorted) != Some(plan.identity().sorted()) {
        return Err("captured baseline identity differs from plan".to_string());
    }
    Ok(plan)
}
