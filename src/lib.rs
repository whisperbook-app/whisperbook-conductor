//! Book authority, independent of processors and execution ledgers.
//! Public calls are versioned JSON at host boundaries; Rust types are local APIs.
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
mod validation;
pub mod window_plan;

pub use authority::{BookCommand, CommandReceipt, Conductor, Observation};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{code}: {message}")]
    Domain { code: String, message: String },
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
impl Error {
    pub fn domain(code: &str, message: impl Into<String>) -> Self {
        Self::Domain {
            code: code.into(),
            message: message.into(),
        }
    }
    pub fn code(&self) -> &str {
        match self {
            Self::Domain { code, .. } => code,
            Self::Sql(_) => "storage_error",
            Self::Json(_) => "invalid_json",
            Self::Io(_) => "artifact_io",
        }
    }
    pub fn json(&self) -> serde_json::Value {
        let domain = self.code();
        let code = if domain.starts_with("unsupported") {
            "unsupported"
        } else if domain.starts_with("stale_")
            || domain.ends_with("conflict")
            || domain == "book_exists"
            || domain == "cast_not_convertible"
        {
            "conflict"
        } else {
            match domain {
                "resource_exhausted" => "resource_exhausted",
                "cancelled" => "cancelled",
                "artifact_integrity" | "digest_collision" => "integrity_failure",
                "storage_error" | "artifact_io" => "unavailable",
                _ => "invalid_input",
            }
        };
        serde_json::json!({"code":code,"message":self.to_string(),"retryable":false})
    }
}
pub type Result<T> = std::result::Result<T, Error>;
