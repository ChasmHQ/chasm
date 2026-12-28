//! Requests from the desktop to its own debugger gateway.
use super::*;

/// The gateway's owner token, and why no debugger can run although the gateway answers.
#[derive(Debug, PartialEq)]
pub struct DebuggerOwner {
    pub csrf: String,
    pub unavailable: Option<String>,
}

pub async fn establish_debugger(client: &reqwest::Client) -> Result<DebuggerOwner, String> {
    establish_debugger_at(client, Default::default()).await
}

pub(crate) async fn establish_debugger_at(client: &reqwest::Client, authority: crate::desktop::debug_transport::DebuggerAuthority) -> Result<DebuggerOwner, String> {
    let response = client
        .get(format!("{}/api/debugger/capabilities", authority.base()))
        .header("host", authority.host())
        .header("origin", authority.base())
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| "The local debugger gateway did not respond.".to_string())?;
    let status = response.status();
    let body = response.text().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        return Err(format!("debugger capabilities failed: {status} {body}"));
    }
    let value: Value = serde_json::from_str(&body).map_err(|error| error.to_string())?;
    debugger_owner(&value)
}

pub(super) fn debugger_owner(value: &Value) -> Result<DebuggerOwner, String> {
    let csrf = value["csrfToken"].as_str().ok_or("debugger did not return an owner token")?.to_string();
    let unavailable = (value["available"] == false).then(|| value["reason"].as_str().unwrap_or("The debugger worker is not available.").to_string());
    Ok(DebuggerOwner { csrf, unavailable })
}

pub async fn debugger_command(
    client: &reqwest::Client,
    authority: crate::desktop::debug_transport::DebuggerAuthority,
    csrf: &str,
    session_id: &str,
    generation: u64,
    revision: u64,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    debugger_post(
        client,
        authority,
        csrf,
        &format!("/api/debugger/sessions/{session_id}/commands"),
        json!({
            "requestId": request_id(),
            "generation": generation,
            "expectedRevision": revision,
            "method": method,
            "params": params
        }),
    )
    .await
}

/// Registers a capture with the gateway; returns its resource id.
pub async fn debugger_upload_capture(client: &reqwest::Client, authority: crate::desktop::debug_transport::DebuggerAuthority, csrf: &str, name: &str, content: Value) -> Result<String, String> {
    let value = debugger_post(client, authority, csrf, "/api/debugger/resources", json!({"kind": "capture", "name": name, "content": content})).await?;
    value["id"].as_str().map(str::to_string).ok_or_else(|| "The gateway did not return a resource id.".into())
}

pub async fn debugger_snapshot(client: reqwest::Client, authority: crate::desktop::debug_transport::DebuggerAuthority, session_id: &str) -> Result<Value, String> {
    let response = client
        .get(format!("{}/api/debugger/sessions/{session_id}", authority.base()))
        .header("host", authority.host())
        .header("origin", authority.base())
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| "The local debugger gateway did not respond.".to_string())?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|_| "The debugger session response could not be read.".to_string())?;
    if !status.is_success() {
        return Err(format!("Debugger session request failed ({status})."));
    }
    serde_json::from_str(&body).map_err(|_| "The debugger returned invalid session JSON.".into())
}

pub async fn cancel_debugger(
    client: &reqwest::Client,
    authority: crate::desktop::debug_transport::DebuggerAuthority,
    csrf: &str,
    session_id: &str,
) -> Result<(), String> {
    let response = client
        .delete(format!("{}/api/debugger/sessions/{session_id}", authority.base()))
        .header("host", authority.host())
        .header("origin", authority.base())
        .header("x-chasm-csrf", csrf)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| "Could not confirm debugger cancellation.".to_string())?;
    if response.status().is_success() {
        return Ok(());
    }
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    // The gateway only expires owners without an active session, so there is
    // no worker left to dispose.
    if status == reqwest::StatusCode::FORBIDDEN
        && crate::desktop::debug_transport::owner_expired(&body)
    {
        return Ok(());
    }
    Err(String::from_utf8(body.to_vec()).unwrap_or_else(|_| "cancel failed".into()))
}

async fn debugger_post(
    client: &reqwest::Client,
    authority: crate::desktop::debug_transport::DebuggerAuthority,
    csrf: &str,
    path: &str,
    body: Value,
) -> Result<Value, String> {
    let response = client
        .post(format!("{}{path}", authority.base()))
        .header("host", authority.host())
        .header("origin", authority.base())
        .header("x-chasm-csrf", csrf)
        .timeout(std::time::Duration::from_secs(10))
        .json(&body)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        return Err(format!("{status} {text}"));
    }
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

pub(super) fn request_id() -> String {
    format!(
        "desktop-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}
