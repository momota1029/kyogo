//! Experimental content-addressed records for collation.

mod format;
mod record;

pub use format::{FORMAT_VERSION, MAX_RECORD_BYTES};
pub use record::{Blob, Body, BodyKind, Event, EventKind, ObjectId, Record};

/// Failure to encode or decode a canonical record.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unsupported {component}: {value}")]
    Unsupported {
        component: &'static str,
        value: String,
    },
    #[error("invalid record: {0}")]
    Invalid(String),
}

impl Error {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    fn unsupported(component: &'static str, value: impl ToString) -> Self {
        Self::Unsupported {
            component,
            value: value.to_string(),
        }
    }
}

/// Result of an operation on a record.
pub type Result<T> = std::result::Result<T, Error>;
