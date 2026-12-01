use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::{Blob, ObjectId, Record, Result, schema::{canonical_json, invalid}};
use crate::correspondence::{
    ArtifactKind, GroupRevision, ProofCheck, ResolvedClaim, SourceBasis, StatementSnapshot, UnknownReason,
    synthetic::{Capture, Observation, ObservedStatement},
};

use super::{
    Diagnostic, DiagnosticKind, Equation, TexRange, TexRegistration, TexStatement, TexTarget, UnitKey,
    extract::raw,
    observe::{scan, source_text},
    resolve::normal,
};

/// Manuscript registrations used in one correspondence review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TexInput {
    pub artifacts: Vec<TexRegistration>,
}

/// One concept and its literal word spelling, scoped to one registered theorem.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TexTerm {
    pub unit: UnitKey,
    pub concept: String,
    pub spelling: String,
}

pub(crate) fn capture(group: &GroupRevision, base: &Path, input: &TexInput) -> Result<Capture> {
    capture_with_terms(group, base, input, &[])
}

pub(crate) fn capture_with_terms(
    group: &GroupRevision, base: &Path, input: &TexInput, terms: &[TexTerm],
) -> Result<Capture> {
    let mut registrations = BTreeMap::new();
    for registration in &input.artifacts {
        if registrations.insert(&registration.artifact, registration).is_some() {
            return Err(invalid(format!("repeated TeX registration {}", registration.artifact)));
        }
    }
    let mut capture = Capture {
        sources: BTreeMap::new(),
        observations: BTreeMap::new(),
        digest: ObjectId::digest(canonical_json(&("kyogo-tex-review-1", &registrations))?.as_bytes()),
    };
    let incompatible: BTreeSet<_> = group.sides.values().filter(|side| side.kind != ArtifactKind::Tex)
        .map(|side| &side.artifact).collect();
    let mut blocked_documents = BTreeMap::new();
    for (artifact, registration) in registrations {
        if incompatible.contains(artifact) {
            continue;
        }
        let observed = scan(base, registration)?;
        let sources = source_text(&observed.snapshot);
        let guard = observed.rename_guard;
        let view = observed.view;
        let basis = &view.source;
        if view.complete {
            for id in view.deleted_ids {
                capture.observations.insert(key(artifact, id), Observation::Missing);
            }
            for candidate in view.candidates {
                let Some(unit) = candidate.unit else { continue };
                let observation = match (candidate.statement, candidate.diagnostics.first()) {
                    (Some(statement), None) => statement_snapshot(unit.clone(), statement, registration, basis, &sources, guard, terms)?,
                    (_, Some(issue)) => unknown(issue),
                    _ => Observation::Unknown(UnknownReason::Unsupported {
                        diagnostic: "the TeX statement could not be extracted".into(),
                    }),
                };
                capture.observations.insert(unit, observation);
            }
            for equation in view.equations {
                if let Some(TexTarget::Equation { unit, local }) = &equation.target {
                    let observation = equation_snapshot(unit.clone(), local, &equation, basis, &sources, guard)?;
                    capture.observations.insert(unit.clone(), observation);
                }
            }
        } else if let Some(issue) = view.diagnostics.first() {
            blocked_documents.insert(artifact, issue.clone());
        }
        capture.sources.insert(artifact.clone(), view.source);
    }

    for (_, _, member) in group.members() {
        let unit = &member.unit;
        if incompatible.contains(&unit.artifact) || member.scope != "claim"
            || tojihimo::PermanentId::new(unit.unit.as_str()).is_err()
        {
            capture.observations.insert(unit.clone(), Observation::Unknown(UnknownReason::Unsupported {
                diagnostic: "the TeX profile expects a 'claim' scope on a theorem unit".into(),
            }));
        } else if let Some(issue) = blocked_documents.get(&unit.artifact) {
            capture.observations.insert(unit.clone(), unknown(issue));
        } else if capture.sources.contains_key(&unit.artifact) {
            capture.observations.entry(unit.clone()).or_insert_with(|| Observation::Unknown(UnknownReason::Ambiguous {
                diagnostic: "no confirmed, unique continuation or verified deletion for this TeX unit".into(),
            }));
        } else {
            capture.observations.insert(unit.clone(), Observation::Unknown(UnknownReason::Unsupported {
                diagnostic: "the artifact has no TeX registration".into(),
            }));
        }
    }
    Ok(capture)
}

fn key(artifact: &str, unit: String) -> UnitKey {
    UnitKey { artifact: artifact.into(), unit }
}

fn unknown(issue: &Diagnostic) -> Observation {
    let diagnostic = format!("{}: {}", issue.code, issue.message);
    Observation::Unknown(match issue.kind {
        DiagnosticKind::Unsupported => UnknownReason::Unsupported { diagnostic },
        DiagnosticKind::Ambiguous => UnknownReason::Ambiguous { diagnostic },
    })
}

struct Claim<'a> {
    locator: String,
    normalized: String,
    resolved_claim: Option<ResolvedClaim>,
    references: BTreeMap<String, UnitKey>,
    ranges: &'a [TexRange],
    proof_fingerprint: Option<String>,
    proof_check: Option<ProofCheck>,
}

impl Claim<'_> {
    fn snapshot(
        self, unit: UnitKey, basis: &SourceBasis, sources: &BTreeMap<&str, (&str, ObjectId)>,
    ) -> Result<Observation> {
        let mut spans = self.ranges.iter().map(|range| range.span.clone());
        let span = spans.next().ok_or_else(|| invalid("TeX claim has no source ranges"))?;
        let mut fragments = Vec::new();
        if self.ranges.len() > 1 {
            fragments.push(span.clone());
            fragments.extend(spans);
        }
        let raw = Blob(raw(self.ranges, sources));
        let snapshot = StatementSnapshot {
            unit, locator: self.locator, span, fragments,
            source: Record::Blob(raw.clone()).id()?,
            excerpt: raw.0.chars().take(240).collect(),
            normalized: self.normalized,
            resolved_claim: self.resolved_claim,
            references: self.references,
            dependencies: BTreeSet::new(),
            proof_fingerprint: self.proof_fingerprint,
            proof_check: self.proof_check,
        };
        snapshot.validate(basis, &raw.0)?;
        Ok(Observation::Found(Box::new(ObservedStatement { snapshot, raw })))
    }
}

fn statement_snapshot(
    unit: UnitKey, statement: TexStatement, registration: &TexRegistration,
    basis: &SourceBasis, sources: &BTreeMap<&str, (&str, ObjectId)>, guard: Option<ObjectId>,
    terms: &[TexTerm],
) -> Result<Observation> {
    let mut references = BTreeMap::new();
    let title = normal(&statement.title, &registration.equation_ids, &mut references);
    let body = normal(&statement.body, &registration.equation_ids, &mut references);
    let normalized = canonical_json(&serde_json::json!({
        "environment": statement.environment, "title": title, "body": body,
    }))?;
    let locator = if statement.labels.is_empty() {
        format!("{}@{}", statement.environment, statement.claim_ranges[0].span.path)
    } else {
        statement.labels.iter().map(|label| label.key.as_str()).collect::<Vec<_>>().join(",")
    };
    let proof_fingerprint = if statement.proof_ambiguous || statement.proofs.is_empty() {
        None
    } else {
        let proofs: Vec<_> = statement.proofs.iter().map(|proof| (proof.basis, raw(&proof.ranges, sources))).collect();
        Some(ObjectId::digest(canonical_json(&proofs)?.as_bytes()).to_string())
    };
    let resolved_claim = match guard {
        Some(guard) if !statement.proof_ambiguous => {
            super::rename::statement(&unit, &statement, sources, &registration.equation_ids, guard, terms)?
        }
        _ => None,
    };
    Claim {
        locator, normalized, resolved_claim, references, ranges: &statement.claim_ranges,
        proof_fingerprint, proof_check: statement.proof_ambiguous.then_some(ProofCheck::Unknown),
    }.snapshot(unit, basis, sources)
}

fn equation_snapshot(
    unit: UnitKey, local: &str, equation: &Equation, basis: &SourceBasis,
    sources: &BTreeMap<&str, (&str, ObjectId)>, guard: Option<ObjectId>,
) -> Result<Observation> {
    let normalized = canonical_json(&serde_json::json!({
        "equation": local, "mode": equation.mode, "row": equation.row, "cells": equation.cells,
    }))?;
    let resolved_claim = match guard {
        Some(guard) => super::rename::equation(&unit, equation, sources, &normalized, guard)?,
        None => None,
    };
    Claim {
        locator: equation.label.key.clone(), normalized, resolved_claim,
        references: BTreeMap::new(), ranges: &equation.ranges,
        proof_fingerprint: None, proof_check: None,
    }.snapshot(unit, basis, sources)
}
