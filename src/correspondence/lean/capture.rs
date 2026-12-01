use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}};

use serde::{Deserialize, Serialize};

use crate::{Blob, ObjectId, Record, Result, schema::{canonical_json, invalid}};
use crate::correspondence::{
    AdapterProfile, ArtifactKind, GroupRevision, ProofCheck, RenameNamespace, ResolvedClaim,
    ResolvedName, SourceBasis, SourceSpan, StatementSnapshot, UnitKey, UnknownReason,
    model::{validate_id, validate_path},
    synthetic::{Capture, Observation, ObservedStatement},
    tex::{self, TexInput},
};
use super::{BuildReceipt, DeclKind, Declaration, Dependency, Expr, LeanRegistration,
    LeanToolchain, Name, NamePart, Reference, observe::{Identifier, VerifiedObservation, verified}};

/// A Lean side observed from a current, verified build of its package.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeanReviewInput {
    pub package: PathBuf,
    pub toolchain: PathBuf,
    pub build: BuildReceipt,
    pub registration: LeanRegistration,
}

/// Native artifacts used in one review, including mixed TeX and Lean groups.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tex: Option<TexInput>,
    #[serde(default)]
    pub lean: Vec<LeanReviewInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tex_terms: Vec<tex::TexTerm>,
}

pub(in crate::correspondence) fn capture(
    group: &GroupRevision, base: &Path, input: &ReviewSources,
) -> Result<Capture> {
    let empty_tex = TexInput { artifacts: Vec::new() };
    let tex_input = input.tex.as_ref().unwrap_or(&empty_tex);
    let mut capture = tex::capture_with_terms(group, base, tex_input, &input.tex_terms)?;
    capture.digest = ObjectId::digest(canonical_json(&("kyogo-native-review-1", input))?.as_bytes());
    let mut ids: BTreeSet<_> = tex_input.artifacts.iter().map(|item| item.artifact.as_str()).collect();
    let base = base.canonicalize().map_err(|error| crate::Error::io(base, error))?;
    for item in &input.lean {
        let artifact = item.registration.artifact.as_str();
        validate_id("artifact", artifact)?;
        if !ids.insert(artifact) {
            return Err(invalid(format!("repeated source registration {artifact}")));
        }
        let Some(side) = group.sides.values().find(|side| side.artifact == artifact && side.kind == ArtifactKind::Lean)
            else { continue };
        let observed = observe(&base, item);
        match observed {
            Ok(observed) => insert(&mut capture, observed)?,
            Err(error) => {
                for member in side.members.values() {
                    capture.observations.insert(member.unit.clone(), Observation::Unknown(UnknownReason::Failed {
                        diagnostic: error.to_string(),
                    }));
                }
            }
        }
        for member in side.members.values() {
            if member.scope != "claim" {
                capture.observations.insert(member.unit.clone(), Observation::Unknown(UnknownReason::Unsupported {
                    diagnostic: "the Lean profile expects a 'claim' scope on a declaration".into(),
                }));
            }
        }
    }
    Ok(capture)
}

fn observe(base: &Path, input: &LeanReviewInput) -> super::Result<VerifiedObservation> {
    use super::LeanError;
    if input.package != Path::new(".") {
        validate_path(input.package.to_str().unwrap_or(""))
            .map_err(|error| LeanError::Registration(error.to_string()))?;
    }
    let package = base.join(&input.package);
    let package = package.canonicalize().map_err(|error| super::build::io_error(&package, error))?;
    if !package.starts_with(base) || !input.toolchain.is_absolute() {
        return Err(LeanError::Registration("expected a local package and an absolute installed toolchain path".into()));
    }
    let toolchain = LeanToolchain::open(&input.toolchain)?;
    verified(&package, &toolchain, &input.build, &input.registration)
}

fn insert(capture: &mut Capture, verified: VerifiedObservation) -> Result<()> {
    let view = &verified.observation;
    let files: BTreeMap<_, _> = view.build.sources().iter().map(|(path, &hash)| {
        (path.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/"), hash)
    }).collect();
    let configuration: BTreeMap<_, _> = files.iter()
        .filter(|(path, _)| !path.ends_with(".lean") || path.ends_with("lakefile.lean")).collect();
    let source = SourceBasis {
        git: None,
        profile: AdapterProfile {
            extractor: "kyogo-lean-review-1".into(), normalizer: "kyogo-lean-expr-1".into(),
            configuration: ObjectId::digest(canonical_json(&(&view.module, configuration))?.as_bytes()).to_string(),
            toolchain: view.build.toolchain_fingerprint(),
        },
        files,
    };
    source.validate()?;
    let names: BTreeMap<_, _> = view.declarations.iter()
        .map(|declaration| (&declaration.name, &declaration.unit)).collect();
    let dependencies: BTreeMap<_, _> = view.dependencies.iter()
        .map(|dependency| (&dependency.reference, dependency)).collect();
    for declaration in &view.declarations {
        let (value, identifiers) = &verified.declarations[&declaration.unit];
        let found = snapshot(declaration, value, identifiers, &verified.source, &source, &names, &dependencies)?;
        capture.observations.insert(declaration.unit.clone(), Observation::Found(Box::new(found)));
    }
    capture.sources.insert(view.artifact.clone(), source);
    Ok(())
}

type Tracked<'a> = BTreeMap<&'a Name, &'a UnitKey>;

fn snapshot(
    declaration: &Declaration, value: &SourceSpan, identifiers: &[Identifier], contents: &str,
    source: &SourceBasis, names: &Tracked<'_>, available: &BTreeMap<&Reference, &Dependency>,
) -> Result<ObservedStatement> {
    let unit = declaration.unit.clone();
    let mut span = declaration.command.clone();
    if declaration.kind != DeclKind::Def {
        span.end = declaration.signature.end;
    } else {
        span.end = value.end;
    }
    let start = span.start as usize;
    let end = span.end as usize;
    let raw = Blob(contents.get(start..end).ok_or_else(|| invalid("invalid Lean statement span"))?.into());
    let signature = shape_expr(&declaration.r#type, names);
    let definition = declaration.definition.as_ref().map(|expr| shape_expr(expr, names));
    let (type_edges, value_edges) = (
        edges(&declaration.type_dependencies, names), edges(&declaration.value_dependencies, names),
    );
    let (dependencies, package_guard) = closure(declaration, names, available);
    let normalized = canonical_json(&(
        declaration.kind, &declaration.universe_parameters, signature, definition,
        type_edges, value_edges, &declaration.check, package_guard,
    ))?;
    let resolved_claim = if declaration.check.has_sorry {
        None
    } else {
        resolved_names(declaration, identifiers, &raw.0, start, names).map(|names| ResolvedClaim {
            shape: normalized.clone(), names,
        })
    };
    let snapshot = StatementSnapshot {
        locator: declaration.name.to_string(), unit, span, fragments: Vec::new(),
        source: Record::Blob(raw.clone()).id()?, excerpt: raw.0.chars().take(240).collect(),
        normalized, resolved_claim, references: BTreeMap::new(), dependencies,
        proof_fingerprint: declaration.proof.as_ref().map(|proof| proof.source_hash.to_string()),
        proof_check: Some(if declaration.check.has_sorry { ProofCheck::Failed } else { ProofCheck::Passed }),
    };
    snapshot.validate(source, &raw.0)?;
    Ok(ObservedStatement { snapshot, raw })
}

fn resolved_names(
    declaration: &Declaration, identifiers: &[Identifier], raw: &str, start: usize, names: &Tracked<'_>,
) -> Option<Vec<ResolvedName>> {
    let mut occurrences = BTreeMap::<_, BTreeSet<_>>::new();
    let declaration_bytes = [declaration.name_span.start as usize, declaration.name_span.end as usize];
    occurrences.entry(declaration_bytes).or_default().insert(Some(&declaration.name));
    for identifier in identifiers.iter().filter(|item| item.bytes[1] <= start + raw.len()) {
        occurrences.entry(identifier.bytes).or_default().insert(identifier.target.as_ref());
    }
    let names = occurrences.into_iter().filter_map(|([left, right], targets)| {
        let target = targets.first().copied().flatten()?;
        if targets.len() != 1 {
            return None;
        }
        let unit = names.get(target)?;
        let left = left.checked_sub(start)?;
        let right = right.checked_sub(start)?;
        let spelling = raw.get(left..right)?;
        let canonical = plain_name(target)?;
        if spelling != canonical && !canonical.strip_suffix(spelling).is_some_and(|prefix| prefix.ends_with('.')) {
            // Alias spellings may remain unchanged in the raw statement.
            return None;
        }
        Some(ResolvedName {
            namespace: RenameNamespace::LeanDeclaration, scope: unit.artifact.clone(), identity: unit.unit.clone(),
            spelling: spelling.into(), canonical: Some(canonical), bytes: (left, right),
        })
    }).try_fold(Vec::new(), |mut out, name| {
        if out.last().is_some_and(|prior: &ResolvedName| prior.bytes.1 > name.bytes.0)
        {
            return None;
        }
        out.push(name);
        Some(out)
    })?;
    let anchor = (declaration_bytes[0].checked_sub(start)?, declaration_bytes[1].checked_sub(start)?);
    names.iter().any(|name| name.bytes == anchor && name.identity == declaration.unit.unit).then_some(names)
}

fn plain_name(name: &Name) -> Option<String> {
    let parts: Option<Vec<_>> = name.0.iter().map(|part| match part {
        NamePart::String(text) if !text.is_empty() && text.chars().all(|ch| ch.is_alphanumeric() || ch == '_') => {
            Some(text.as_str())
        }
        _ => None,
    }).collect();
    Some(parts?.join("."))
}

fn shape_expr(expr: &Expr, names: &Tracked<'_>) -> (Expr, Vec<UnitKey>) {
    fn replace(expr: &mut Expr, names: &Tracked<'_>, ids: &mut Vec<UnitKey>) {
        match expr {
            Expr::Const { name, .. } | Expr::Proj { structure: name, .. } => {
                if let Some(&unit) = names.get(name) {
                    ids.push(unit.clone());
                    // An anonymous name cannot denote a kernel constant or structure.
                    name.0.clear();
                }
                if let Expr::Proj { value, .. } = expr {
                    replace(value, names, ids);
                }
            }
            Expr::App { function, argument } => {
                replace(function, names, ids);
                replace(argument, names, ids);
            }
            Expr::Lambda { domain, body, .. } | Expr::Forall { domain, body, .. } => {
                replace(domain, names, ids);
                replace(body, names, ids);
            }
            Expr::Let { domain, value, body, .. } => {
                replace(domain, names, ids);
                replace(value, names, ids);
                replace(body, names, ids);
            }
            _ => {}
        }
    }
    let mut expr = expr.clone();
    let mut ids = Vec::new();
    replace(&mut expr, names, &mut ids);
    (expr, ids)
}

#[derive(Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Edge<'a> {
    Tracked(&'a UnitKey),
    External(&'a Reference),
}

fn edges<'a>(refs: &'a [Reference], names: &'a Tracked<'_>) -> BTreeSet<Edge<'a>> {
    refs.iter().map(|reference| {
        names.get(&reference.name).map_or(Edge::External(reference), |unit| Edge::Tracked(unit))
    }).collect()
}

fn closure<'a>(
    declaration: &'a Declaration, names: &Tracked<'_>, available: &BTreeMap<&Reference, &'a Dependency>,
) -> (BTreeSet<UnitKey>, Vec<&'a Dependency>) {
    let mut units = BTreeSet::new();
    let mut guard = BTreeMap::new();
    let mut pending: Vec<_> = declaration.type_dependencies.iter().chain(&declaration.value_dependencies).collect();
    while let Some(reference) = pending.pop() {
        if let Some(&unit) = names.get(&reference.name) {
            units.insert(unit.clone());
        } else if let Some(&dependency) = available.get(reference) {
            if guard.insert(&dependency.reference, dependency).is_none() {
                pending.extend(dependency.type_dependencies.iter().chain(&dependency.definition_dependencies));
            }
        }
    }
    (units, guard.into_values().collect())
}
