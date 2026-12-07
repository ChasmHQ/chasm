//! Noninteractive native transaction drain and receipt comparison: `fork/execution.py`.

use std::time::Duration;

use chasm_revm_core::{DebugEngine, DebugEvent, Finished};

use super::validation::{ForkError, ForkResult, address, fail, logs, native_request, obj, required, sequence};
use crate::artifact::hex_lower;
use crate::web::json::Json;

/// The engine's finished event as the Python bridge reports it (`event_dict`).
pub fn finished_event(finished: &Finished) -> Json {
    let logs = finished
        .logs
        .iter()
        .map(|log| {
            Json::obj([
                ("address", Json::from(format!("{:#x}", log.address))),
                ("topics", Json::Arr(log.topics.iter().map(|topic| Json::from(format!("{:#x}", revm::primitives::U256::from_be_slice(topic.as_slice())))).collect())),
                ("data", Json::from(format!("0x{}", hex_lower(&log.data)))),
            ])
        })
        .collect();
    Json::obj([
        ("type", Json::from("finished")),
        ("success", Json::Bool(finished.success)),
        ("gas_used", Json::from(finished.gas_used)),
        ("output", Json::from(format!("0x{}", hex_lower(&finished.output)))),
        ("created_address", finished.created_address.map_or(Json::Null, |created| Json::from(format!("{created:#x}")))),
        (
            "storage",
            Json::Arr(
                finished
                    .storage
                    .iter()
                    .map(|slot| Json::Arr(vec![Json::from(format!("{:#x}", slot.address)), Json::from(format!("{:#x}", slot.key)), Json::from(format!("{:#x}", slot.value))]))
                    .collect(),
            ),
        ),
        ("logs", Json::Arr(logs)),
    ])
}

pub fn drain_transaction(chain: &DebugEngine, request: &Json) -> ForkResult<Json> {
    native_request(request)?;
    let redacted = || ForkError("native transaction failed (endpoint details redacted)".to_string());
    chain.transact_json(&request.dumps_sorted()).map_err(|_| redacted())?;
    for _ in 0..10_000 {
        match chain.wait(Duration::from_secs(30)).map_err(|_| redacted())? {
            DebugEvent::Paused(_) => chain.resume().map_err(|_| redacted())?,
            DebugEvent::Finished(finished) => return execution_receipt(&finished_event(&finished)),
            DebugEvent::HostCall(_) => return fail("host calls are forbidden during strict historical execution"),
            DebugEvent::Failed(_) => return fail("strict native transaction failed (provider details redacted)"),
        }
    }
    fail("too many native pauses during noninteractive execution")
}

pub fn execution_receipt(event: &Json) -> ForkResult<Json> {
    let Some(Json::Bool(success)) = event.get("success") else { return fail("native receipt has no boolean success") };
    let mut normalized = Vec::new();
    for item in sequence(required(event, "logs")?, "native logs")? {
        let item = obj(item, "native log")?;
        let mut topics = Vec::new();
        for topic in sequence(required(item, "topics")?, "native log topics")? {
            // The bridge emits quantity-form topics, unlike RPC DATA32.
            let Some(digits) = topic.as_str().and_then(|text| text.strip_prefix("0x")) else { return fail("invalid native log topic") };
            if !(1..=64).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
                return fail("invalid native log topic");
            }
            topics.push(Json::from(format!("0x{digits:0>64}")));
        }
        normalized.push(Json::obj([("address", item.get("address").cloned().unwrap_or(Json::Null)), ("topics", Json::Arr(topics)), ("data", item.get("data").cloned().unwrap_or(Json::Null))]));
    }
    let created = required(event, "created_address")?.clone();
    if created != Json::Null {
        address(&created, "native created_address")?;
        if !*success { return fail("failed native transaction cannot create a contract"); }
    }
    // REVM may expose diagnostic logs from a failed execution; a receipt contains
    // only committed logs. Still validate the original entries before discarding them.
    let validated_logs = logs(&Json::Arr(normalized))?;
    Ok(Json::obj([
        ("status", Json::from(u64::from(*success))),
        ("gas_used", Json::from(event.get("gas_used").and_then(Json::as_u64).ok_or_else(|| ForkError("invalid native gas_used: expected unsigned integer".to_string()))?)),
        ("logs", if *success { validated_logs } else { Json::Arr(Vec::new()) }),
        ("contract_address", created),
    ]))
}

pub fn compare_receipt(expected: &Json, actual: &Json) -> Json {
    let mut differences = Vec::new();
    for key in ["status", "gas_used", "logs", "contract_address"] {
        let (left, right) = (expected.get(key).cloned().unwrap_or(Json::Null), actual.get(key).cloned().unwrap_or(Json::Null));
        if left != right {
            differences.push((key.to_string(), Json::obj([("expected", left), ("actual", right)])));
        }
    }
    Json::obj([
        ("identity", expected.get("identity").cloned().unwrap_or(Json::Null)),
        ("matched", Json::Bool(differences.is_empty())),
        ("differences", Json::Obj(differences)),
        ("actual", actual.clone()),
    ])
}

pub fn export_witness(chain: &DebugEngine) -> ForkResult<Json> {
    let failed = || ForkError("native witness export failed (endpoint details redacted)".to_string());
    let text = chain.export_fork().map_err(|_| failed())?;
    let witness = Json::parse(&text).map_err(|_| failed())?;
    match &witness {
        Json::Obj(entries) if entries.is_empty() => fail("native witness export is empty"),
        Json::Obj(_) => Ok(witness),
        _ => Err(failed()),
    }
}
