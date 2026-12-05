//! Stable C ownership boundary for Whisperbook Conductor v2.0.0.
//!
//! Exposes both:
//! 1. Local authority JSON dispatch (`wb_conductor_call`) conforming to
//!    `conductor-local-call.schema.json` / `conductor-local-response.schema.json` (schema v2).
//! 2. Uniform Contracts v2.0 processor C ABI (`wb_conductor_describe`, `wb_conductor_execute`,
//!    `wb_conductor_call_with_events`, `wb_conductor_free`) via `whisperbook_wire::cabi`.

use crate::{artifact::Store, protocol, BookCommand, Conductor, Error, Observation, Result};
use serde_json::{json, Map, Value};
use std::{
    ffi::{c_char, c_void, CString},
    panic::{catch_unwind, AssertUnwindSafe},
};
use whisperbook_wire::{
    cabi::{
        free_c_string, into_c_string as wire_into_c_string, run_cabi_call,
        run_cabi_call_with_events, WbCancelCallback, WbEventCallback,
    },
    canonical_bytes, Invocation, DEFAULT_MAX_JSON_BYTES,
};

/// Maximum UTF-8 byte length accepted for a single FFI or CLI JSON request.
pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;

const FALLBACK_ERROR: &[u8] = br#"{"ok":false,"error":{"code":"unavailable","message":"response encoding failed at C boundary","retryable":false}}"#;

pub fn dispatch(db_path: &str, request: Value) -> Result<Value> {
    if request["schema_version"] != 2 {
        return Err(Error::domain(
            "unsupported_version",
            "schema_version must be 2",
        ));
    }
    let action = request["action"]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_request", "action is required"))?;
    if action == "describe" {
        closed(&request, &["schema_version", "action", "store_path"])?;
        return Ok(protocol::describe_value());
    }
    if matches!(action, "head" | "page" | "command_bounded") {
        if request
            .get("store_path")
            .is_some_and(|path| path.as_str().is_none_or(str::is_empty))
            || (action == "command_bounded" && request.get("store_path").is_none())
        {
            return Err(Error::domain(
                "invalid_request",
                "a nonempty store_path is required for command_bounded and must be a string when supplied",
            ));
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
        closed(
            &request,
            &["schema_version", "action", "store_path", "invocation"],
        )?;
        let inv: Invocation = serde_json::from_value(request["invocation"].clone())?;
        let store_ref = store
            .as_ref()
            .ok_or_else(|| Error::domain("artifact_store_required", "store_path is required"))?;
        return Ok(json!(protocol::execute(store_ref, &inv)));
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
            let versions: Vec<u64> = serde_json::from_value(request["snapshot_versions"].clone())?;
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
            closed(
                &request,
                &["schema_version", "action", "store_path", "command"],
            )?;
            let cmd: BookCommand = serde_json::from_value(request["command"].clone())?;
            Ok(serde_json::to_value(authority.command(cmd)?)?)
        }
        "observe" => {
            closed(
                &request,
                &[
                    "schema_version",
                    "action",
                    "store_path",
                    "book_id",
                    "cursor",
                ],
            )?;
            Ok(observation_value(authority.observe(
                book(&request)?,
                request["cursor"].as_u64().unwrap_or(0),
            )?))
        }
        "work" => {
            closed(
                &request,
                &["schema_version", "action", "store_path", "book_id"],
            )?;
            authority.work(book(&request)?)
        }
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
        "compact_book" => {
            closed(
                &request,
                &[
                    "schema_version",
                    "action",
                    "store_path",
                    "book_id",
                    "retain_undo_takes",
                ],
            )?;
            let retain = match request.get("retain_undo_takes") {
                None => None,
                Some(v) => Some(v.as_u64().ok_or_else(|| {
                    Error::domain(
                        "invalid_request",
                        "retain_undo_takes must be a non-negative integer",
                    )
                })?),
            };
            authority.compact_book(book(&request)?, retain)
        }
        _ => Err(Error::domain("unsupported_action", action)),
    }
}

fn book(request: &Value) -> Result<&str> {
    request["book_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::domain("invalid_request", "book_id is required"))
}

fn bytes(request: &Value) -> Result<usize> {
    match request.get("max_bytes") {
        None => Ok(131_072),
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
                ("event_kind".into(), Value::String(event.event_kind)),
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

unsafe fn c_bytes_bounded<'a>(ptr: *const c_char, max_bytes: usize) -> Result<&'a [u8]> {
    #[cfg(unix)]
    let len = libc::strnlen(ptr, max_bytes.saturating_add(1));
    #[cfg(not(unix))]
    let len = std::ffi::CStr::from_ptr(ptr).to_bytes().len();
    if len > max_bytes {
        return Err(Error::domain(
            "resource_exhausted",
            format!("input exceeds {max_bytes} bytes"),
        ));
    }
    Ok(std::slice::from_raw_parts(ptr.cast::<u8>(), len))
}

unsafe fn read_c_str_bounded<'a>(
    ptr: *const c_char,
    label: &str,
    max_bytes: usize,
) -> Result<&'a str> {
    let bytes = c_bytes_bounded(ptr, max_bytes)?;
    std::str::from_utf8(bytes)
        .map_err(|_| Error::domain("invalid_request", format!("{label} must be UTF-8")))
}

fn into_c_string(bytes: Vec<u8>) -> *mut c_char {
    match CString::new(bytes) {
        Ok(encoded) => encoded.into_raw(),
        Err(_) => CString::new(FALLBACK_ERROR)
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut()),
    }
}

/// Local authority C/JSON call (`conductor-local-call.schema.json` v2).
///
/// # Safety
/// Inputs must be non-null, NUL-terminated UTF-8 valid for this call. The caller
/// owns the returned pointer and must release it exactly once with `wb_conductor_free`.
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
        let db = read_c_str_bounded(db_path, "db_path", MAX_INPUT_BYTES)?;
        let req = read_c_str_bounded(request_json, "request", MAX_INPUT_BYTES)?;
        let request: Value = whisperbook_wire::from_str_strict(req)?;
        bounded_response = matches!(
            request["action"].as_str(),
            Some("head" | "page" | "command_bounded")
        );
        dispatch(db, request)
    }));
    catch_unwind(AssertUnwindSafe(|| {
        let response = match outcome {
            Ok(Ok(result)) => Value::Object(Map::from_iter([
                ("ok".into(), Value::Bool(true)),
                ("result".into(), result),
            ])),
            Ok(Err(error)) => json!({"ok": false, "error": error.json()}),
            Err(_) => {
                json!({"ok": false, "error": {"code": "unavailable", "message": "panic caught at C boundary", "retryable": false}})
            }
        };
        let encoded = if bounded_response {
            crate::artifact::canonical(&response)
                .unwrap_or_else(|_| response.to_string().into_bytes())
        } else {
            response.to_string().into_bytes()
        };
        into_c_string(encoded)
    }))
    .unwrap_or_else(|_| {
        CString::new(FALLBACK_ERROR)
            .map(CString::into_raw)
            .unwrap_or(std::ptr::null_mut())
    })
}

/// Uniform Contracts v2.0 processor C ABI: returns canonical `Capabilities` JSON.
/// Free with `wb_conductor_free`.
#[no_mangle]
pub extern "C" fn wb_conductor_describe() -> *mut c_char {
    let json = catch_unwind(|| {
        canonical_bytes(&protocol::describe(), DEFAULT_MAX_JSON_BYTES)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_else(|| "{}".into())
    })
    .unwrap_or_else(|_| "{}".into());
    wire_into_c_string(json)
}

/// Uniform Contracts v2.0 processor C ABI: execute synchronously, returning a JSON array of Events.
///
/// # Safety
/// `invocation_json` and `store_path` must be valid NUL-terminated UTF-8 strings (or null).
#[no_mangle]
pub unsafe extern "C" fn wb_conductor_execute(
    invocation_json: *const c_char,
    store_path: *const c_char,
) -> *mut c_char {
    run_cabi_call(invocation_json, store_path, protocol::handle_execution)
}

/// Uniform Contracts v2.0 processor C ABI: stream events live via `event_cb` and poll `cancel_cb`.
///
/// # Safety
/// Pointers and callbacks must remain valid for the duration of the synchronous call.
#[no_mangle]
pub unsafe extern "C" fn wb_conductor_call_with_events(
    invocation_json: *const c_char,
    store_path: *const c_char,
    event_cb: Option<WbEventCallback>,
    cancel_cb: Option<WbCancelCallback>,
    user_data: *mut c_void,
) -> *mut c_char {
    run_cabi_call_with_events(
        invocation_json,
        store_path,
        event_cb,
        cancel_cb,
        user_data,
        protocol::handle_execution,
    )
}

/// Release a string previously returned by any `wb_conductor_*` C ABI function.
///
/// # Safety
/// `pointer` must be null or a still-owned return value of `wb_conductor_*`.
#[no_mangle]
pub unsafe extern "C" fn wb_conductor_free(pointer: *mut c_char) {
    free_c_string(pointer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn dispatch_rejects_v1_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("book.db");
        let db = db.to_str().unwrap();
        let store = dir.path().join("store");
        let store = store.to_str().unwrap();

        let err = dispatch(db, json!({"schema_version": 1, "action": "describe"})).unwrap_err();
        assert_eq!(err.code(), "unsupported_version");

        assert!(dispatch(db, json!({"schema_version": 2, "action": "describe"})).is_ok());
        assert!(dispatch(
            db,
            json!({"schema_version": 2, "action": "describe", "store_path": store})
        )
        .is_ok());

        for bad in [
            json!({"schema_version": 2, "action": "describe", "extra": true}),
            json!({"schema_version": 2, "action": "execute", "store_path": store, "invocation": {}, "extra": 1}),
            json!({"schema_version": 2, "action": "command", "store_path": store, "command": {}, "extra": 1}),
            json!({"schema_version": 2, "action": "observe", "book_id": "b", "cursor": 0, "extra": 1}),
            json!({"schema_version": 2, "action": "work", "book_id": "b", "extra": 1}),
            json!({"schema_version": 2, "action": "compact_book", "book_id": "b", "extra": 1}),
        ] {
            let err = dispatch(db, bad.clone()).unwrap_err();
            assert_eq!(
                err.code(),
                "invalid_request",
                "expected rejection for {bad}"
            );
        }
    }

    #[test]
    fn wb_conductor_call_bounds_input_and_describe_works() {
        let dir = tempfile::tempdir().unwrap();
        let db = CString::new(dir.path().join("book.db").to_str().unwrap()).unwrap();
        let oversized = vec![b' '; MAX_INPUT_BYTES + 1];
        let request = CString::new(oversized).unwrap();
        let response: Value = unsafe {
            let ptr = wb_conductor_call(db.as_ptr(), request.as_ptr());
            assert!(!ptr.is_null());
            let parsed = serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();
            wb_conductor_free(ptr);
            parsed
        };
        assert_eq!(response["ok"], false);
        assert_eq!(response["error"]["code"], "resource_exhausted");

        let caps_json = unsafe {
            let ptr = wb_conductor_describe();
            assert!(!ptr.is_null());
            let s = CStr::from_ptr(ptr).to_str().unwrap().to_owned();
            wb_conductor_free(ptr);
            s
        };
        let caps: Value = serde_json::from_str(&caps_json).unwrap();
        assert_eq!(caps["wire_version"], crate::artifact::WIRE_VERSION);
        assert_eq!(caps["adapter_id"], "whisperbook-conductor");
        assert_eq!(caps["adapter_version"], crate::protocol::ADAPTER_VERSION);
    }
}
