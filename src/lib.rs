//! Whisperbook Conductor v2.0.0: pure script/window planner, normalized durable
//! book authority, and bounded reader for Contracts v2.0.

pub mod analysis;
pub mod artifact;
pub mod authority;
pub mod capabilities;
pub mod ffi;
pub mod grants;
pub mod identity;
pub mod language;
pub mod passages;
pub mod planner;
pub mod protocol;
pub mod scheduler;
pub mod validation;
pub mod window_plan;

pub use authority::{
    BookCommand, BookEvent, CommandReceipt, Conductor, Observation, PageCursor, PageQuery,
};
pub use whisperbook_wire as wire;

use thiserror::Error;
use whisperbook_wire::ErrorCode;

#[derive(Debug, Error)]
pub enum Error {
    #[error("{code}: {message}")]
    Domain { code: String, message: String },
    #[error("wire: {0}")]
    Wire(#[from] whisperbook_wire::WireError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
}

impl Error {
    pub fn domain(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Domain {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Domain { code, .. } => code,
            Self::Wire(e) => match e.code {
                ErrorCode::Unsupported => "unsupported",
                ErrorCode::InvalidInput => "invalid_input",
                ErrorCode::Conflict => "conflict",
                ErrorCode::ResourceExhausted => "resource_exhausted",
                ErrorCode::Unavailable => "unavailable",
                ErrorCode::IntegrityFailure => "integrity_failure",
                ErrorCode::Cancelled => "cancelled",
            },
            Self::Io(_) => "io_error",
            Self::Json(_) => "invalid_json",
            Self::Sql(_) => "storage_error",
        }
    }

    pub fn protocol_code(&self) -> &'static str {
        match self.protocol_error_code() {
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::InvalidInput => "invalid_input",
            ErrorCode::Conflict => "conflict",
            ErrorCode::ResourceExhausted => "resource_exhausted",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::IntegrityFailure => "integrity_failure",
            ErrorCode::Cancelled => "cancelled",
        }
    }

    pub fn protocol_error_code(&self) -> ErrorCode {
        match self {
            Self::Wire(e) => e.code,
            Self::Domain { code, .. } => match code.as_str() {
                "unsupported"
                | "unsupported_operation"
                | "unsupported_version"
                | "unsupported_feature"
                | "unsupported_command"
                | "unsupported_correction"
                | "unsupported_audio"
                | "unsupported_fragment_adoption"
                | "unsupported_window_reader" => ErrorCode::Unsupported,
                "conflict"
                | "book_exists"
                | "command_id_conflict"
                | "revision_conflict"
                | "correction_id_conflict"
                | "bookmark_id_conflict"
                | "stale_proposal"
                | "stale_script"
                | "stale_render"
                | "stale_take"
                | "stale_timing"
                | "stale_wanted_key"
                | "stale_placement"
                | "stale_analysis"
                | "analysis_conflict"
                | "unaccepted_proposal"
                | "unaccepted_character"
                | "unaccepted_reading"
                | "reading_required"
                | "script_required"
                | "analysis_not_planned"
                | "overlapping_corrections"
                | "not_ready"
                | "excluded_utterance"
                | "missing_voice"
                | "quality_rejected"
                | "dependency_mismatch"
                | "profile_mismatch"
                | "unconfirmed_merge" => ErrorCode::Conflict,
                "artifact_integrity" | "storage_invariant" => ErrorCode::IntegrityFailure,
                "resource_exhausted" => ErrorCode::ResourceExhausted,
                "unavailable" | "artifact_store_required" => ErrorCode::Unavailable,
                "cancelled" => ErrorCode::Cancelled,
                _ => ErrorCode::InvalidInput,
            },
            Self::Io(_) | Self::Sql(_) => ErrorCode::Unavailable,
            Self::Json(_) => ErrorCode::InvalidInput,
        }
    }

    pub fn retryable(&self) -> bool {
        match self {
            Self::Wire(e) => e.retryable,
            _ => matches!(
                self.protocol_error_code(),
                ErrorCode::Unavailable | ErrorCode::Conflict
            ),
        }
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "code": self.protocol_code(),
            "message": self.to_string(),
            "retryable": self.retryable(),
        })
    }

    pub fn into_wire(self) -> whisperbook_wire::WireError {
        match self {
            Self::Wire(e) => e,
            other => {
                let code = other.protocol_error_code();
                let retryable = other.retryable();
                whisperbook_wire::WireError::new(code, other.to_string()).with_retryable(retryable)
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
