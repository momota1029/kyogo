use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::Serialize;
use tojihimo::{
    Snapshot, UnitKind,
    reconciliation::ScannedProofRelation,
    tex::{self, ScanOptions, Severity},
    v3,
};

use crate::{ObjectId, Result, schema::canonical_json};
use crate::correspondence::{
    AdapterProfile, SourceBasis, SourceSpan,
    model::{validate_id, validate_path},
};

use super::{
    Diagnostic, DiagnosticKind, Equation, TOJIHIMO_REVISION, TexRange, TexRegistration, TexTarget, UnitKey,
    extract::{Document, ExternalProof, ProofBasis, TexProof, TexStatement},
    identity::{Continuity, continuity, same_scan},
    lex::Input,
    resolve::{Resolver, title_reference},
    syntax::ReferenceKind,
};

const MAX_TRAVERSAL_BYTES: usize = 2 * 1024 * 1024;

/// Positionally observed theorem. An unconfirmed occurrence has no stable unit key.
#[derive(Clone, Debug, Serialize)]
pub struct TexCandidate {
    pub occurrence: usize,
    pub unit: Option<UnitKey>,
    pub ranges: Vec<TexRange>,
    pub statement: Option<TexStatement>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Read-only TeX observation, including the evidence needed to inspect blocked claims.
#[derive(Clone, Debug, Serialize)]
pub struct TexObservation {
    pub schema: u32,
    pub artifact: String,
    pub source: SourceBasis,
    pub complete: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub proof_diagnostics: Vec<Diagnostic>,
    pub candidates: Vec<TexCandidate>,
    pub equations: Vec<Equation>,
    pub ambiguous_ids: BTreeSet<String>,
    pub deleted_ids: BTreeSet<String>,
}

pub(super) struct Observed {
    pub view: TexObservation,
    pub snapshot: Snapshot,
    pub rename_guard: Option<ObjectId>,
}

/// Observe one registration within the specified directory without running TeX.
pub fn observe(base: &Path, registration: &TexRegistration) -> Result<TexObservation> {
    Ok(scan(base, registration)?.view)
}

pub(super) fn scan(base: &Path, registration: &TexRegistration) -> Result<Observed> {
    validate_id("artifact", &registration.artifact)?;
    let root = registration.root.to_str().unwrap_or("");
    validate_path(root)?;

    let base = base.canonicalize().map_err(|error| crate::Error::io(base, error))?;
    let root = base.join(&registration.root);
    let options = ScanOptions { base: Some(base.clone()) };
    let scanned = tex::scan_tex_with_options(&root, "kyogo-tex-1", &options);
    let proof_relations = scanned.proof_relations();
    let snapshot = scanned.snapshot;
    let sources = source_text(&snapshot);
    let mut diagnostics: Vec<_> = scanned.diagnostics.into_iter().filter(|d| d.severity != Severity::Info)
        .map(|d| Diagnostic::new(
            DiagnosticKind::Unsupported, "tojihimo_scan", d.to_string(),
            diagnostic_ranges(&snapshot, &sources, &base, &d.path, d.range.start, d.range.end),
        )).collect();
    if let Some(diagnostic) = repeated_range(&snapshot, &sources) {
        diagnostics.push(diagnostic);
    }
    let mut view = TexObservation {
        schema: 1,
        artifact: registration.artifact.clone(),
        source: SourceBasis {
            files: sources.iter().map(|(&path, &(_, hash))| (path.into(), hash)).collect(),
            git: None,
            profile: AdapterProfile {
                extractor: "kyogo-tex-1".into(),
                normalizer: "kyogo-formula-1".into(),
                configuration: ObjectId::digest(canonical_json(&(
                    &registration.equation_ids, &registration.citation_ids,
                ))?.as_bytes()).to_string(),
                toolchain: TOJIHIMO_REVISION.into(),
            },
        },
        complete: false,
        diagnostics,
        proof_diagnostics: Vec::new(),
        candidates: Vec::new(),
        equations: Vec::new(),
        ambiguous_ids: BTreeSet::new(),
        deleted_ids: BTreeSet::new(),
    };
    view.source.validate()?;
    for table in [&registration.equation_ids, &registration.citation_ids] {
        let mut ids = BTreeSet::new();
        for (key, id) in table {
            if key.is_empty() || !key.chars().all(super::syntax::key_char)
                || validate_id("local", id).is_err() || id.len() > 112
            {
                view.diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Unsupported, "invalid_local_id", format!("invalid local key or ID: {key}"), Vec::new(),
                ));
            } else if !ids.insert(id) {
                view.diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Ambiguous, "duplicate_local_id", format!("local ID {id} has multiple keys"), Vec::new(),
                ));
            }
        }
    }
    let bytes = snapshot.traversal.iter().map(|span| span.range.end - span.range.start).sum::<usize>();
    if bytes > MAX_TRAVERSAL_BYTES {
        view.diagnostics.push(Diagnostic::new(
            DiagnosticKind::Unsupported, "document_limit", "TeX traversal exceeds the 2 MiB profile limit", Vec::new(),
        ));
        return Ok(Observed { view, snapshot, rename_guard: None });
    }

    let current = match &registration.patch {
        Some(saved) => reconcile(registration, saved, &root, &options, &snapshot),
        None => v3::Patch::empty(&registration.confirmed).map_err(identity_error)
            .and_then(|saved| reconcile(registration, &saved, &root, &options, &snapshot)),
    };
    let (confirmed, deleted) = match current {
        Ok(current) => {
            view.ambiguous_ids = current.uncertain;
            (current.confirmed, current.deleted)
        }
        Err(diagnostic) => {
            view.diagnostics.push(diagnostic);
            (BTreeMap::new(), BTreeSet::new())
        }
    };
    let mut document = Document::default();
    let mut outside = Vec::new();
    let mut proofs = Vec::new();
    let mut position = 0;
    let root_source = snapshot.sources.first().map_or("", |source| &source.path);
    for (occurrence, unit) in snapshot.units.iter().enumerate() {
        let Some(&first) = unit.spans.first() else { continue };
        let gap = Input::new(&snapshot, &sources, position..first);
        match document.outside(&gap, root_source) {
            Ok(nodes) => outside.extend(nodes),
            Err(diagnostic) => view.diagnostics.push(diagnostic),
        }
        let input = Input::new(&snapshot, &sources, unit.spans.iter().copied());
        match unit.kind {
            UnitKind::Theorem => {
                let unit = confirmed.get(&occurrence).map(|id| UnitKey {
                    artifact: registration.artifact.clone(), unit: id.clone(),
                });
                let mut candidate = TexCandidate {
                    occurrence, unit, ranges: input.ranges(0..input.len),
                    statement: None, diagnostics: Vec::new(),
                };
                match document.statement(&input) {
                    Ok(statement) => candidate.statement = Some(statement),
                    Err(diagnostic) => {
                        view.diagnostics.push(diagnostic.clone());
                        candidate.diagnostics.push(diagnostic);
                    }
                }
                if candidate.unit.is_none() {
                    candidate.diagnostics.push(Diagnostic::new(
                        DiagnosticKind::Ambiguous, "unconfirmed_identity",
                        "the occurrence needs an unblocked one-to-one continuation in the confirmed map",
                        candidate.ranges.clone(),
                    ));
                }
                view.candidates.push(candidate);
            }
            UnitKind::Proof => match document.proof(&input) {
                Ok(proof) => proofs.push((occurrence, proof)),
                Err(diagnostic) => view.diagnostics.push(diagnostic),
            },
            _ => match document.outside(&input, root_source) {
                Ok(nodes) => outside.extend(nodes),
                Err(diagnostic) => view.diagnostics.push(diagnostic),
            },
        }
        position = unit.spans.last().unwrap() + 1;
    }
    let gap = Input::new(&snapshot, &sources, position..snapshot.traversal.len());
    match document.outside(&gap, root_source) {
        Ok(nodes) => outside.extend(nodes),
        Err(diagnostic) => view.diagnostics.push(diagnostic),
    }

    let mut resolver = Resolver::new(registration);
    for candidate in &mut view.candidates {
        if let Some(statement) = &candidate.statement {
            let unnumbered = document.environments.get(&statement.environment)
                .is_some_and(|declaration| !declaration.numbered);
            if unnumbered && !statement.labels.is_empty() {
                candidate.diagnostics.push(Diagnostic::new(
                    DiagnosticKind::Unsupported, "unnumbered_theorem_label",
                    "a label in an unnumbered theorem may refer to an earlier counter",
                    statement.labels.iter().flat_map(|label| label.ranges.clone()).collect(),
                ));
            }
            let target = if unnumbered { None } else { candidate.unit.as_ref() };
            resolver.statement(&statement.labels, target);
            resolver.formulas(&statement.title);
            resolver.formulas(&statement.body);
        }
    }
    resolver.formulas(&outside);
    view.diagnostics.extend(resolver.finish());
    resolver.nodes(&mut outside, &mut view.diagnostics);
    for candidate in &mut view.candidates {
        if let Some(statement) = &mut candidate.statement {
            resolver.nodes(&mut statement.title, &mut candidate.diagnostics);
            resolver.nodes(&mut statement.body, &mut candidate.diagnostics);
            for proof in &mut statement.proofs {
                let before = view.proof_diagnostics.len();
                resolver.nodes(&mut proof.body, &mut view.proof_diagnostics);
                statement.proof_ambiguous |= view.proof_diagnostics.len() != before;
            }
        }
    }
    for (occurrence, mut proof) in proofs {
        let mut diagnostics = Vec::new();
        resolver.nodes(&mut proof.title, &mut diagnostics);
        let mut references = Vec::new();
        title_reference(&proof.title, &mut references);
        let relation = proof_relations[occurrence].as_ref();
        let mut body_diagnostics = Vec::new();
        resolver.nodes(&mut proof.body, &mut body_diagnostics);
        bind_proof(&mut view, relation, proof, &references, diagnostics, body_diagnostics);
    }
    view.equations = resolver.equations();
    view.complete = view.diagnostics.is_empty() && !snapshot.sources.is_empty();
    if view.complete {
        view.deleted_ids = deleted;
    } else {
        view.ambiguous_ids.extend(deleted);
    }
    let rename_guard = super::rename::coverage(&view, &outside, registration, &document.environments)?;
    Ok(Observed { view, snapshot, rename_guard })
}

fn identity_error(message: String) -> Diagnostic {
    Diagnostic::new(DiagnosticKind::Ambiguous, "reconciliation", message, Vec::new())
}

fn reconcile(
    registration: &TexRegistration, saved: &v3::Patch, root: &Path, options: &ScanOptions, snapshot: &Snapshot,
) -> std::result::Result<Continuity, Diagnostic> {
    let current = v3::current_with_options(&registration.confirmed, saved, root, options).map_err(identity_error)?;
    if !same_scan(snapshot, &current.snapshot) {
        return Err(identity_error("source versions or scan ranges changed during observation".into()));
    }
    if !current.diagnostics.is_empty() {
        return Err(identity_error(current.diagnostics.join("\n")));
    }
    Ok(continuity(&registration.confirmed, saved, &current))
}

pub(super) fn source_text(snapshot: &Snapshot) -> BTreeMap<&str, (&str, ObjectId)> {
    snapshot.sources.iter().map(|source| (
        source.path.as_str(),
        (source.original_text.as_str(), ObjectId::digest(source.original_text.as_bytes())),
    )).collect()
}

fn diagnostic_ranges(
    snapshot: &Snapshot, sources: &BTreeMap<&str, (&str, ObjectId)>,
    base: &Path, file: &Path, start: usize, end: usize,
) -> Vec<TexRange> {
    let path = file.strip_prefix(base).unwrap_or(file).to_string_lossy();
    let Some(&(_, file_hash)) = sources.get(path.as_ref()) else { return Vec::new() };
    snapshot.traversal.iter().enumerate().filter_map(|(traversal, range)| {
        if range.source_path != path {
            return None;
        }
        let from = start.max(range.range.start);
        let to = end.min(range.range.end);
        (from < to || start == end && range.range.start <= start && start <= range.range.end).then(|| TexRange {
            traversal,
            span: SourceSpan { path: path.to_string(), file_hash, start: from as u64, end: to as u64 },
        })
    }).collect()
}

fn repeated_range(snapshot: &Snapshot, sources: &BTreeMap<&str, (&str, ObjectId)>) -> Option<Diagnostic> {
    let mut ranges: Vec<_> = snapshot.traversal.iter().enumerate().collect();
    ranges.sort_unstable_by_key(|(_, span)| (&span.source_path, span.range.start, span.range.end));
    let overlap = ranges.windows(2).find(|pair| {
        let (_, first) = pair[0];
        let (_, second) = pair[1];
        first.source_path == second.source_path && second.range.start < first.range.end
    })?;
    let positions = overlap.iter().map(|&(traversal, span)| TexRange {
        traversal,
        span: SourceSpan {
            path: span.source_path.clone(), file_hash: sources[span.source_path.as_str()].1,
            start: span.range.start as u64, end: span.range.end as u64,
        },
    }).collect();
    Some(Diagnostic::new(
        DiagnosticKind::Ambiguous, "repeated_source", "the same bytes occur more than once in the document traversal", positions,
    ))
}

fn bind_proof(
    view: &mut TexObservation, relation: Option<&ScannedProofRelation>, proof: ExternalProof,
    references: &[(ReferenceKind, Option<TexTarget>)], diagnostics: Vec<Diagnostic>,
    body_diagnostics: Vec<Diagnostic>,
) {
    let assignment = match (relation, references) {
        (Some(ScannedProofRelation::AdjacentImmediatelyAfter { theorem }), []) => Some((*theorem, ProofBasis::Adjacent)),
        (Some(ScannedProofRelation::Reference { theorem, .. }), [(ReferenceKind::Ref, Some(TexTarget::Statement { unit }))])
            if view.candidates.iter().any(|candidate| candidate.occurrence == *theorem && candidate.unit.as_ref() == Some(unit)) =>
        {
            Some((*theorem, ProofBasis::Reference))
        }
        _ => None,
    };
    if let Some((occurrence, basis)) = assignment {
        if let Some(statement) = view.candidates.iter_mut().find(|candidate| candidate.occurrence == occurrence)
            .and_then(|candidate| candidate.statement.as_mut())
        {
            statement.proof_ambiguous |= !body_diagnostics.is_empty();
            view.proof_diagnostics.extend(body_diagnostics);
            statement.proofs.push(TexProof { basis, ranges: proof.ranges, title: proof.title, body: proof.body });
            return;
        }
    }
    let affected = match relation {
        Some(ScannedProofRelation::Unresolved { candidate_theorems, .. }) => candidate_theorems.as_slice(),
        Some(ScannedProofRelation::AdjacentImmediatelyAfter { theorem } | ScannedProofRelation::Reference { theorem, .. }) =>
            std::slice::from_ref(theorem),
        Some(ScannedProofRelation::NestedReference { unit, .. }) => std::slice::from_ref(unit),
        None => &[],
    };
    for candidate in &mut view.candidates {
        if (affected.is_empty() || affected.contains(&candidate.occurrence))
            && let Some(statement) = &mut candidate.statement
        {
            statement.proof_ambiguous = true;
        }
    }
    view.proof_diagnostics.extend(diagnostics);
    view.proof_diagnostics.extend(body_diagnostics);
    view.proof_diagnostics.push(Diagnostic::new(
        DiagnosticKind::Ambiguous, "proof_attribution", "external proof attribution is not unique", proof.ranges,
    ));
}
