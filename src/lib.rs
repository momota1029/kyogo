//! Experimental append-only storage for collation records.

mod format;
mod layout;
mod record;
mod schema;
mod store;

pub use format::{FORMAT_VERSION, MAX_RECORD_BYTES};
pub use record::{Blob, Body, BodyKind, Event, EventKind, ObjectId, Record};
pub use store::{CommitBatch, Inventory, Store, StoreLimits};

use std::{io, path::PathBuf};

/// Failure to encode, verify, or publish a store record.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("unsupported {component}: {value}")]
    Unsupported {
        component: &'static str,
        value: String,
    },
    #[error("invalid record: {0}")]
    Invalid(String),
    #[error("{path}: {source}")]
    Object {
        path: PathBuf,
        #[source]
        source: Box<Error>,
    },
    #[error(
        "{operation} exceeds store limits: {records} objects and {bytes} bytes \
         (maximum {max_records} objects and {max_bytes} bytes)"
    )]
    CapacityExceeded {
        operation: &'static str,
        records: usize,
        bytes: u64,
        max_records: usize,
        max_bytes: u64,
    },
    #[error("object {0} has different bytes at its content address")]
    AddressConflict(ObjectId),
    #[error("invalid logical schema: {0}")]
    InvalidSchema(String),
    #[error("target {0} requires a typed correspondence operation")]
    SchemaRequired(String),
    #[error("event refers to missing object {0}")]
    MissingObject(ObjectId),
    #[error("staged blob {0} is not referenced by a staged body")]
    UnreferencedBlob(ObjectId),
    #[error("operation ID already used by a different event: {0}")]
    OperationReuse(String),
    #[error("stale parents for {target}: expected {expected:?}, found {actual:?}")]
    StaleParents {
        target: String,
        expected: std::collections::BTreeSet<ObjectId>,
        actual: std::collections::BTreeSet<ObjectId>,
    },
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

    fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    fn at_object(self, path: PathBuf) -> Self {
        Self::Object {
            path,
            source: Box::new(self),
        }
    }
}

/// Result of a storage operation.
pub type Result<T> = std::result::Result<T, Error>;
