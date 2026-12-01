//! Experimental, read-only observations of explicit Lean declarations.

mod build;
mod capture;
mod dto;
mod observe;

pub use observe::observe;
pub use capture::{LeanReviewInput, ReviewSources};
pub(super) use capture::capture;

pub use build::{BuildReceipt, LeanToolchain, build};
pub use dto::*;

use std::path::PathBuf;

/// A failed Lean observation or prerequisite. No partial observation is returned.
#[derive(Debug, thiserror::Error)]
pub enum LeanError {
    #[error("unsupported Lean profile: {0}")]
    Unsupported(String),
    #[error("invalid Lean registration: {0}")]
    Registration(String),
    #[error("unknown or unsupported explicit Lean declaration: {0}")]
    UnknownDeclaration(Name),
    #[error("stale Lean build: {0}")]
    Stale(String),
    #[error("{program} failed: {diagnostics}")]
    Process { program: String, diagnostics: String },
    #[error("invalid Lean helper response: {0}")]
    Protocol(String),
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
}

type Result<T> = std::result::Result<T, LeanError>;
