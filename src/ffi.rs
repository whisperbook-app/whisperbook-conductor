//! Stable C ownership boundary. All host values cross as v1 JSON, never Rust layouts.
use crate::{artifact::Store, protocol, BookCommand, Conductor, Error, Observation, Result};
use serde_json::{json, Map, Value};
use std::{
    ffi::{c_char, CStr, CString},
    panic::{catch_unwind, AssertUnwindSafe},
};

pub fn dispatch(db_path: &str, request: Value) -> Result<Value> {
    if request["schema_version"] != 1 {
        return Err(Error::domain(
            "unsupported_version",
            "schema_version must be 1",
        ));
    }
    let action = request["action"]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_request", "action is required"))?;
    if action == "describe" {
        return Ok(protocol::describe());
    }
    let store = request["store_path"].as_str().map(Store::new);
    if action == "execute" {
        let inv: protocol::Invocation = serde_json::from_value(request["invocation"].clone())?;
        return Ok(json!(protocol::execute(
            &inv,
            store.as_ref().ok_or_else(|| Error::domain(
                "artifact_store_required",
                "store_path is required"
            ))?
        )));
    }
    let mut authority = if let Some(store) = store {
        Conductor::open_with_store(db_path, store)?
    } else {
        Conductor::open(db_path)?
    };
    match action {
        "command" => {
            let cmd: BookCommand = serde_json::from_value(request["command"].clone())?;
            Ok(serde_json::to_value(authority.command(cmd)?)?)
        }
        "observe" => Ok(observation_value(
            authority.observe(
                request["book_id"]
                    .as_str()
                    .ok_or_else(|| Error::domain("invalid_request", "book_id is required"))?,
                request["cursor"].as_u64().unwrap_or(0),
            )?,
        )),
        "work" => authority.work(
            request["book_id"]
                .as_str()
                .ok_or_else(|| Error::domain("invalid_request", "book_id is required"))?,
        ),
        _ => Err(Error::domain("unsupported_action", action)),
    }
}

/// Preserve the complete observation while transferring its existing DOMs.
/// Serializing an owned Value would still allocate another deep copy.
fn observation_value(observation: Observation) -> Value {
    let Observation {
        schema_version,
        snapshot,
        events,
        cursor,
        reset_required,
    } = observation;
    let events = events
        .into_iter()
        .map(|event| {
            Value::Object(Map::from_iter([
                ("cursor".into(), json!(event.cursor)),
                ("revision".into(), json!(event.revision)),
                ("type".into(), Value::String(event.event_type)),
                ("payload".into(), event.payload),
            ]))
        })
        .collect();
    Value::Object(Map::from_iter([
        ("schema_version".into(), json!(schema_version)),
        ("snapshot".into(), snapshot),
        ("events".into(), Value::Array(events)),
        ("cursor".into(), json!(cursor)),
        ("reset_required".into(), Value::Bool(reset_required)),
    ]))
}
/// # Safety
/// Inputs must be non-null, NUL terminated UTF-8 valid for this call. The caller
/// owns the returned pointer and must release it exactly once with wb_conductor_free.
#[no_mangle]
pub unsafe extern "C" fn wb_conductor_call(
    db_path: *const c_char,
    request_json: *const c_char,
) -> *mut c_char {
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Result<Value> {
        if db_path.is_null() || request_json.is_null() {
            return Err(Error::domain("invalid_request", "null C input"));
        }
        let db = CStr::from_ptr(db_path)
            .to_str()
            .map_err(|_| Error::domain("invalid_request", "db_path must be UTF-8"))?;
        let req = CStr::from_ptr(request_json)
            .to_str()
            .map_err(|_| Error::domain("invalid_request", "request must be UTF-8"))?;
        dispatch(db, serde_json::from_str(req)?)
    }));
    let response = match outcome {
        Ok(Ok(result)) => Value::Object(Map::from_iter([
            ("ok".into(), Value::Bool(true)),
            ("result".into(), result),
        ])),
        Ok(Err(error)) => json!({"ok":false,"error":error.json()}),
        Err(_) => {
            json!({"ok":false,"error":{"code":"unavailable","message":"panic caught at C boundary","retryable":false}})
        }
    };
    CString::new(response.to_string()).unwrap().into_raw()
}
/// # Safety
/// `pointer` must be null or a still-owned return value of wb_conductor_call.
#[no_mangle]
pub unsafe extern "C" fn wb_conductor_free(pointer: *mut c_char) {
    if !pointer.is_null() {
        drop(CString::from_raw(pointer));
    }
}
