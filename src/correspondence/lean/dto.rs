use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{ObjectId, correspondence::{SourceSpan, UnitKey}};

/// A kernel name in root-to-leaf order, with the empty name represented by an empty list.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Name(pub Vec<NamePart>);

/// One component of a Lean name. Numerals use decimal strings to preserve arbitrary precision.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum NamePart {
    String(String),
    Number(String),
}

impl Name {
    /// Builds a name from unquoted dot-separated string components.
    pub fn from_dotted(name: &str) -> Self {
        Self(name.split('.').map(|part| NamePart::String(part.into())).collect())
    }

    pub(super) fn module_path(&self) -> Option<PathBuf> {
        let mut path = PathBuf::new();
        for part in &self.0 {
            let NamePart::String(part) = part else { return None };
            let mut bytes = part.bytes();
            if !bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return None;
            }
            path.push(part);
        }
        (!self.0.is_empty()).then_some(path)
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, part) in self.0.iter().enumerate() {
            if index != 0 {
                f.write_str(".")?;
            }
            match part {
                NamePart::String(value) if value.is_empty() || value.contains('.') => {
                    write!(f, "«{value}»")?;
                }
                NamePart::String(value) | NamePart::Number(value) => f.write_str(value)?,
            }
        }
        Ok(())
    }
}

/// A universe level with parameters indexed by their declaration order.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Level {
    Zero,
    Succ { of: Box<Level> },
    Max { left: Box<Level>, right: Box<Level> },
    Imax { left: Box<Level>, right: Box<Level> },
    Param { index: usize },
}

/// The visibility of a binder in Lean's elaborated expression.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BinderInfo { Explicit, Implicit, StrictImplicit, InstanceImplicit }

/// A closed elaborated Lean expression with de Bruijn indices and display names for binders.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Expr {
    Bvar { index: usize },
    Sort { level: Level },
    Const { name: Name, levels: Vec<Level> },
    App { function: Box<Expr>, argument: Box<Expr> },
    Lambda { binder: Name, info: BinderInfo, domain: Box<Expr>, body: Box<Expr> },
    Forall { binder: Name, info: BinderInfo, domain: Box<Expr>, body: Box<Expr> },
    Let { binder: Name, domain: Box<Expr>, value: Box<Expr>, body: Box<Expr>, non_dependent: bool },
    Nat { value: String },
    String { value: String },
    Proj { structure: Name, index: usize, value: Box<Expr> },
}

/// An explicit, author-assigned unit ID and the fully qualified declaration to observe.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrackedDeclaration {
    pub unit: String,
    pub name: Name,
}

/// One module and its explicitly tracked declarations within a registered Lake package.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeanRegistration {
    pub artifact: String,
    pub module: Name,
    pub declarations: Vec<TrackedDeclaration>,
}

/// The source keyword of a supported declaration.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclKind { Theorem, Lemma, Def }

/// Direct references resolved to the module that owns the constant.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub module: Name,
    pub name: Name,
}

/// The value evidence for a theorem or lemma. Fingerprints omit binder display names.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Proof {
    pub source: SourceSpan,
    pub source_hash: ObjectId,
    pub term_hash: ObjectId,
}

/// A successfully elaborated declaration and the axioms it uses transitively.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Check {
    pub axioms: Vec<Name>,
    pub has_sorry: bool,
}

/// Source locations, elaborated statement, and separate proof or definition evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Declaration {
    pub unit: UnitKey,
    pub name: Name,
    pub kind: DeclKind,
    pub command: SourceSpan,
    pub name_span: SourceSpan,
    pub signature: SourceSpan,
    pub universe_parameters: Vec<Name>,
    pub r#type: Expr,
    pub type_hash: ObjectId,
    pub type_dependencies: Vec<Reference>,
    pub value_dependencies: Vec<Reference>,
    pub definition: Option<Expr>,
    pub definition_hash: Option<ObjectId>,
    pub proof: Option<Proof>,
    pub check: Check,
}

/// A read-only observation based on one verified Lake build.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LeanObservation {
    pub schema: u32,
    pub artifact: String,
    pub module: Name,
    pub source: PathBuf,
    pub build: super::BuildReceipt,
    pub declarations: Vec<Declaration>,
    pub dependencies: Vec<Dependency>,
}

/// Statement and definition evidence for a dependency inside the registered package.
/// Installed-toolchain dependencies are identified by their module and pinned toolchain.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Dependency {
    pub reference: Reference,
    pub type_hash: ObjectId,
    pub definition_hash: Option<ObjectId>,
    pub type_dependencies: Vec<Reference>,
    pub definition_dependencies: Vec<Reference>,
}
