//! Conservative TeX statement observations using a pinned tojihimo parser.

mod capture;
mod extract;
mod identity;
mod lex;
mod math;
mod rename;
mod observe;
mod resolve;
mod syntax;

pub use capture::{TexInput, TexTerm};
pub(crate) use capture::{capture, capture_with_terms};
pub use extract::{ProofBasis, TexProof, TexStatement};
pub use math::{Atom, Formula, MathMode, MathRow};
pub use observe::{TexCandidate, TexObservation, observe};
pub use resolve::Equation;
pub use syntax::{Label, MacroUse, NodeForm, ReferenceKind, TexNode};

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
pub use tojihimo::v3::{ConfirmedMap, Patch};

use super::{SourceSpan, UnitKey};

pub const TOJIHIMO_REVISION: &str = "569ba0b8817b47e1bfeb8b39b1afc3b8df0d820b";

/// Review input for one manuscript. The root is relative to the observation boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TexRegistration {
    pub artifact: String,
    pub root: PathBuf,
    pub confirmed: ConfirmedMap,
    #[serde(default)]
    pub patch: Option<Patch>,
    #[serde(default)]
    pub equation_ids: BTreeMap<String, String>,
    #[serde(default)]
    pub citation_ids: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    Unsupported,
    Ambiguous,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub code: String,
    pub message: String,
    pub ranges: Vec<TexRange>,
}

impl Diagnostic {
    fn new(
        kind: DiagnosticKind, code: &str, message: impl Into<String>, ranges: Vec<TexRange>,
    ) -> Self {
        Self { kind, code: code.into(), message: message.into(), ranges }
    }
}

/// A half-open original-byte span at a specific occurrence in document traversal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TexRange {
    pub traversal: usize,
    pub span: SourceSpan,
}

/// A resolved TeX reference is scoped to an artifact and a namespace.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TexTarget {
    Statement { unit: UnitKey },
    Equation { unit: UnitKey, local: String },
    Citation { artifact: String, local: String },
}
