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
    if matches!(action, "head" | "page" | "command_bounded") {
        if request
            .get("store_path")
            .is_some_and(|path| path.as_str().is_none_or(str::is_empty))
            || (action == "command_bounded" && request.get("store_path").is_none())
        {
            return Err(Error::domain("invalid_request", "a nonempty store_path is required for command_bounded and must be a string when supplied"));
        }
        if action == "page" && request.get("cursor").is_some_and(Value::is_null) {
            return Err(Error::domain(
                "invalid_request",
                "page cursor must be an object when supplied",
            ));
        }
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
        "head" => {
            closed(
                &request,
                &[
                    "schema_version",
                    "action",
                    "store_path",
                    "book_id",
                    "snapshot_versions",
                    "max_bytes",
                ],
            )?;
            let versions: Vec<u32> = serde_json::from_value(request["snapshot_versions"].clone())?;
            authority.head(book(&request)?, &versions, bytes(&request)?)
        }
        "page" => {
            let mut query = request.clone();
            let object = query
                .as_object_mut()
                .ok_or_else(|| Error::domain("invalid_request", "expected object"))?;
            object.remove("schema_version");
            object.remove("action");
            object.remove("store_path");
            authority.page(serde_json::from_value(query)?)
        }
        "command_bounded" => {
            closed(
                &request,
                &[
                    "schema_version",
                    "action",
                    "store_path",
                    "command",
                    "max_bytes",
                ],
            )?;
            authority.command_bounded(
                serde_json::from_value(request["command"].clone())?,
                bytes(&request)?,
            )
        }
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
        // Host housekeeping (conductor.forget_book.v1): the book's rows go, and
        // what the remaining rows name is listed. Objects are the host's.
        "forget_book" => {
            closed(
                &request,
                &["schema_version", "action", "store_path", "book_id"],
            )?;
            authority.forget_book(book(&request)?)
        }
        "referenced_digests" => {
            closed(&request, &["schema_version", "action", "store_path"])?;
            authority.referenced_digests()
        }
        _ => Err(Error::domain("unsupported_action", action)),
    }
}
fn book(request: &Value) -> Result<&str> {
    request["book_id"]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_request", "book_id is required"))
}
fn bytes(request: &Value) -> Result<usize> {
    match request.get("max_bytes") {
        None => Ok(131072),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| Error::domain("invalid_request", "max_bytes must be an integer")),
    }
}
fn closed(request: &Value, fields: &[&str]) -> Result<()> {
    if request
        .as_object()
        .is_none_or(|o| o.keys().any(|k| !fields.contains(&k.as_str())))
    {
        Err(Error::domain("invalid_request", "unknown request field"))
    } else {
        Ok(())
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
    let mut bounded_response = false;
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
        let request: Value = serde_json::from_str(req)?;
        bounded_response = matches!(
            request["action"].as_str(),
            Some("head" | "page" | "command_bounded")
        );
        dispatch(db, request)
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
    let encoded = if bounded_response {
        crate::artifact::canonical(&response).unwrap_or_else(|_| response.to_string().into_bytes())
    } else {
        response.to_string().into_bytes()
    };
    CString::new(encoded).unwrap().into_raw()
}
/// # Safety
/// `pointer` must be null or a still-owned return value of wb_conductor_call.
#[no_mangle]
pub unsafe extern "C" fn wb_conductor_free(pointer: *mut c_char) {
    if !pointer.is_null() {
        drop(CString::from_raw(pointer));
    }
}
