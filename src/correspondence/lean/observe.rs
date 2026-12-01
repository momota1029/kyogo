use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::{ObjectId, correspondence::{SourceSpan, UnitKey}};

use super::{
    BuildReceipt, Check, DeclKind, Declaration, Dependency, Expr, LeanError, LeanObservation,
    LeanRegistration, LeanToolchain, Name, Reference, Result,
    build::{io_error, tool_output},
};

const HELPER: &str = include_str!("../../../lean/Observe.lean");

#[derive(Serialize)]
struct Request<'a> {
    module: &'a Name,
    names: Vec<&'a Name>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Response {
    Unknown { unknown: Name },
    Complete { declarations: Vec<RawDeclaration>, dependencies: Vec<RawDependency>, imports: Vec<Name> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeclaration {
    name: Name,
    kind: DeclKind,
    command: [usize; 2],
    name_span: [usize; 2],
    signature: [usize; 2],
    body: [usize; 2],
    universe_parameters: Vec<Name>,
    r#type: Expr,
    value: Expr,
    type_dependencies: Vec<Reference>,
    value_dependencies: Vec<Reference>,
    axioms: Vec<Name>,
    has_sorry: bool,
    identifiers: Vec<Identifier>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDependency {
    reference: Reference,
    universe_count: usize,
    r#type: Expr,
    definition: Option<Expr>,
    type_dependencies: Vec<Reference>,
    definition_dependencies: Vec<Reference>,
}

/// Verifies the build and re-elaborates the registered module using its captured artifacts.
/// A changed prerequisite or a missing or unsupported declaration stops the observation.
pub fn observe(
    base: &Path, toolchain: &LeanToolchain, receipt: &BuildReceipt, registration: &LeanRegistration,
) -> Result<LeanObservation> {
    Ok(verified(base, toolchain, receipt, registration)?.observation)
}

pub(super) struct VerifiedObservation {
    pub observation: LeanObservation,
    pub source: String,
    pub declarations: BTreeMap<UnitKey, (SourceSpan, Vec<Identifier>)>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identifier {
    pub bytes: [usize; 2],
    pub target: Option<Name>,
}

pub(super) fn verified(
    base: &Path, toolchain: &LeanToolchain, receipt: &BuildReceipt, registration: &LeanRegistration,
) -> Result<VerifiedObservation> {
    let module = registration.module.module_path()
        .ok_or_else(|| LeanError::Registration("invalid module name".into()))?;
    let mut units = BTreeMap::new();
    let mut unit_ids = BTreeSet::new();
    for entry in &registration.declarations {
        let unit = UnitKey { artifact: registration.artifact.clone(), unit: entry.unit.clone() };
        unit.validate().map_err(|error| LeanError::Registration(error.to_string()))?;
        if entry.name.0.is_empty() || !unit_ids.insert(&entry.unit)
            || units.insert(&entry.name, unit).is_some()
        {
            return Err(LeanError::Registration("each declaration and stable ID must occur once".into()));
        }
    }
    if units.is_empty() {
        return Err(LeanError::Registration("expected at least one tracked declaration".into()));
    }

    let base = base.canonicalize().map_err(|source| io_error(base, source))?;
    let (library, sources) = receipt.verify(&base, toolchain)?;
    let source_path = module.with_extension("lean");
    let bytes = sources.get(&source_path)
        .ok_or_else(|| LeanError::Registration("module is outside the built package".into()))?;
    let source = std::str::from_utf8(bytes).map_err(protocol)?;
    let display = source_path.iter().map(|part| part.to_str().unwrap()).collect::<Vec<_>>().join("/");
    let request = Request { module: &registration.module, names: units.keys().copied().collect() };

    // Hand the helper private copies of the exact verified bytes. The receipt is checked
    // again before returning so a persistent edit during elaboration also stops observation.
    let work = tempfile::tempdir().map_err(|source| io_error(&std::env::temp_dir(), source))?;
    let library_copy = work.path().join("lib");
    receipt.copy_library(&library, &library_copy)?;
    let helper_path = work.path().join("KyogoObserve.lean");
    let file = work.path().join("source.lean");
    let request_path = work.path().join("request.json");
    let response_path = work.path().join("response.json");
    for (path, contents) in [
        (&helper_path, HELPER.as_bytes()), (&file, bytes),
        (&request_path, &serde_json::to_vec(&request).map_err(protocol)?),
    ] {
        fs::write(path, contents).map_err(|source| io_error(path, source))?;
    }
    let mut command = toolchain.command("lean");
    command.current_dir(work.path())
        .env("LEAN_PATH", &library_copy)
        .args(["--threads=2", "--run"])
        .arg(&helper_path).arg(&file).arg(&request_path).arg(&response_path).arg(&display);
    let output = tool_output(&mut command, "Lean observation helper")?;
    let raw = fs::read(&response_path).map_err(|error| LeanError::Protocol(format!(
        "{error}; {}", String::from_utf8_lossy(&output.stderr)
    )))?;
    let response: Response = serde_json::from_slice(&raw).map_err(protocol)?;
    receipt.verify(&base, toolchain)?;

    let (declarations, dependencies, imports) = match response {
        Response::Unknown { unknown } => return Err(LeanError::UnknownDeclaration(unknown)),
        Response::Complete { declarations, dependencies, imports } => (declarations, dependencies, imports),
    };
    for import in imports {
        if import.0.first() == registration.module.0.first() {
            let path = import.module_path().ok_or_else(|| protocol("invalid local import"))?;
            if !receipt.artifacts().contains_key(&path.with_extension("olean")) {
                return Err(LeanError::Stale(format!("unrecorded local import {import}")));
            }
        }
    }

    let file_hash = ObjectId::digest(bytes);
    let mut evidence = BTreeMap::new();
    let declarations = declarations.into_iter().map(|mut declaration| {
        let unit = units.remove(&declaration.name).ok_or_else(|| protocol("unexpected declaration"))?;
        let identifiers = std::mem::take(&mut declaration.identifiers);
        let (declaration, value) = declaration.checked(unit, &display, source, file_hash)?;
        evidence.insert(declaration.unit.clone(), (value, identifiers));
        Ok(declaration)
    }).collect::<Result<Vec<_>>>()?;
    if !units.is_empty() {
        return Err(protocol("helper omitted a registered declaration"));
    }
    let mut dependencies = dependencies.into_iter().map(RawDependency::checked)
        .collect::<Result<Vec<_>>>()?;
    dependencies.sort_by(|left, right| left.reference.cmp(&right.reference));

    Ok(VerifiedObservation {
        observation: LeanObservation {
            schema: 1, artifact: registration.artifact.clone(), module: registration.module.clone(),
            source: source_path, build: receipt.clone(), declarations, dependencies,
        },
        source: source.into(), declarations: evidence,
    })
}

impl RawDeclaration {
    fn checked(
        mut self, unit: UnitKey, path: &str, contents: &str, file_hash: ObjectId,
    ) -> Result<(Declaration, SourceSpan)> {
        let [start, end] = self.command;
        let span = |[first, last]: [usize; 2]| {
            let slice = contents.get(first..last)
                .filter(|slice| !slice.is_empty() && start <= first && last <= end)
                .ok_or_else(|| protocol("invalid source byte range"))?;
            Ok::<_, LeanError>((SourceSpan {
                path: path.into(), file_hash, start: first as u64, end: last as u64,
            }, slice))
        };
        let [_, name_end] = self.name_span;
        let [signature_start, signature_end] = self.signature;
        if name_end > signature_start || signature_end > self.body[0] {
            return Err(protocol("declaration ranges are out of order"));
        }
        let (command, _) = span(self.command)?;
        let (name_span, _) = span(self.name_span)?;
        let signature = if signature_start == signature_end && signature_start == name_end {
            SourceSpan { path: path.into(), file_hash, start: name_end as u64, end: name_end as u64 }
        } else {
            span(self.signature)?.0
        };
        let (value_span, value_src) = span(self.body)?;
        let universe_count = self.universe_parameters.len();
        let type_hash = expr_hash(&self.r#type, universe_count)?;
        let value_hash = expr_hash(&self.value, universe_count)?;
        let (definition, definition_hash, proof) = if self.kind == DeclKind::Def {
            (Some(self.value), Some(value_hash), None)
        } else {
            (None, None, Some(super::Proof {
                source: value_span.clone(), source_hash: ObjectId::digest(value_src.as_bytes()), term_hash: value_hash,
            }))
        };
        self.axioms.sort_unstable();
        self.axioms.dedup();
        sort_references(&mut self.type_dependencies);
        sort_references(&mut self.value_dependencies);
        Ok((Declaration {
            unit, name: self.name, kind: self.kind, command, name_span, signature,
            universe_parameters: self.universe_parameters, r#type: self.r#type, type_hash,
            type_dependencies: self.type_dependencies, value_dependencies: self.value_dependencies,
            definition, definition_hash, proof, check: Check { axioms: self.axioms, has_sorry: self.has_sorry },
        }, value_span))
    }
}

impl RawDependency {
    fn checked(mut self) -> Result<Dependency> {
        sort_references(&mut self.type_dependencies);
        sort_references(&mut self.definition_dependencies);
        Ok(Dependency {
            reference: self.reference,
            type_hash: expr_hash(&self.r#type, self.universe_count)?,
            definition_hash: self.definition.as_ref().map(|expr| expr_hash(expr, self.universe_count)).transpose()?,
            type_dependencies: self.type_dependencies, definition_dependencies: self.definition_dependencies,
        })
    }
}

fn sort_references(refs: &mut Vec<Reference>) {
    refs.sort_unstable();
    refs.dedup();
}

fn expr_hash(expr: &Expr, universes: usize) -> Result<ObjectId> {
    let mut value = serde_json::to_value(expr).map_err(protocol)?;
    erase_binder_names(&mut value);
    let bytes = serde_json::to_vec(&("kyogo-lean-expr-v1", universes, value)).map_err(protocol)?;
    Ok(ObjectId::digest(&bytes))
}

fn erase_binder_names(value: &mut serde_json::Value) {
    if let serde_json::Value::Object(fields) = value {
        fields.remove("binder");
        fields.values_mut().for_each(erase_binder_names);
    }
}

fn protocol(error: impl std::fmt::Display) -> LeanError {
    LeanError::Protocol(error.to_string())
}
