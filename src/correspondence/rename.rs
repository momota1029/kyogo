use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{ObjectId, Result};
use crate::schema::invalid;
use super::{GroupRevision, ReviewBasis, StatementSnapshot, UnitKey};

pub(super) const RULE: &str = "kyogo.rename.v1";
pub(super) const IMPLEMENTATION: &str = "kyogo";

/// Names from different syntactic namespaces cannot substitute for each other.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RenameNamespace {
    TexLabel,
    TexCitation,
    TexMacro,
    LeanDeclaration,
}

/// One explicitly permitted spelling change on one side and in one scope.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedRename {
    pub side: String,
    pub namespace: RenameNamespace,
    pub scope: String,
    pub identity: String,
    pub old: String,
    pub new: String,
}

/// A spelling occurrence resolved by a source adapter.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedName {
    pub namespace: RenameNamespace,
    pub scope: String,
    pub identity: String,
    pub spelling: String,
    /// Fully qualified spelling when the source uses a shorter spelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// Half-open UTF-8 byte range in the captured statement blob.
    pub bytes: Option<(usize, usize)>,
}

impl ResolvedName {
    fn name(&self) -> &str {
        self.canonical.as_deref().unwrap_or(&self.spelling)
    }

    fn key(&self) -> (RenameNamespace, &str, &str) {
        (self.namespace, &self.scope, &self.identity)
    }
}

/// Per-unit adapter evidence. The shape preserves ordered resolved occurrences and their syntax.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedClaim {
    pub shape: String,
    pub names: Vec<ResolvedName>,
}

impl ResolvedClaim {
    pub(super) fn validate(&self, raw: &str) -> Result<()> {
        if self.shape.is_empty() {
            return Err(invalid("resolved claim requires a shape"));
        }
        let mut previous_end = 0;
        for name in &self.names {
            if name.scope.is_empty() || name.identity.is_empty() || name.spelling.is_empty() {
                return Err(invalid("resolved name requires a scope, identity and spelling"));
            }
            if let Some((start, end)) = name.bytes {
                if start < previous_end || raw.get(start..end) != Some(&name.spelling) {
                    return Err(invalid("invalid resolved name range"));
                }
                previous_end = end;
            }
        }
        Ok(())
    }

    fn text<'a>(&self, raw: &'a str) -> Vec<&'a str> {
        let mut start = 0;
        let mut parts = Vec::new();
        for (left, right) in self.names.iter().filter_map(|name| name.bytes) {
            parts.push(&raw[start..left]);
            start = right;
        }
        parts.push(&raw[start..]);
        parts
    }
}

/// Where a permitted rename was observed, in the order of the resolved claim names.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RenameOccurrence {
    pub unit: UnitKey,
    pub index: usize,
}

/// Replayable evidence for one mechanically confirmed transition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MechanicalEvidence {
    pub rule_version: String,
    pub implementation: String,
    pub old_confirmation: ObjectId,
    pub before: ReviewBasis,
    pub after: ReviewBasis,
    pub witness: Vec<RenameWitness>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RenameWitness {
    pub rename: ScopedRename,
    pub occurrences: Vec<RenameOccurrence>,
}

/// The outcome of a rename attempt. Only a published event reports confirmation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RenameOutcome {
    Confirmed { receipt: ObjectId },
    NeedsReview { reason: RenameReviewReason },
}

/// Why the group cannot inherit its confirmation mechanically.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RenameReviewReason {
    NoUniqueConfirmation,
    UnverifiedAdapter,
    ReviewBasisChanged,
    IncompleteObservation { unit: UnitKey },
    ClosureChanged,
    StatementChanged { unit: UnitKey },
    ResolutionChanged { unit: UnitKey },
    Collision { unit: UnitKey },
    UnpermittedRename { unit: UnitKey },
    UnusedOrEmptyTable,
}

type Claims<'a> = BTreeMap<UnitKey, (&'a StatementSnapshot, &'a str)>;

pub(super) fn compare(
    group: &GroupRevision,
    before: &Claims<'_>,
    after: &Claims<'_>,
    permitted: &[ScopedRename],
) -> std::result::Result<Vec<RenameWitness>, RenameReviewReason> {
    use RenameReviewReason::*;
    if before.keys().ne(after.keys()) {
        return Err(ClosureChanged);
    }
    let sides: BTreeMap<_, _> = group.sides.iter()
        .map(|(side, value)| (value.artifact.as_str(), side.as_str())).collect();
    let permission: BTreeSet<_> = permitted.iter().cloned().collect();
    if permission.len() != permitted.len()
        || permission.iter().any(|entry| entry.old == entry.new)
    {
        return Err(UnusedOrEmptyTable);
    }
    let mut used: BTreeMap<ScopedRename, Vec<RenameOccurrence>> = BTreeMap::new();
    let mut old_names = BTreeMap::new();
    let mut new_names = BTreeMap::new();
    for (unit, (old, old_raw)) in before {
        let Some(&side) = sides.get(unit.artifact.as_str()) else {
            return Err(IncompleteObservation { unit: unit.clone() });
        };
        let (new, new_raw) = after[unit];
        let (Some(left), Some(right)) = (&old.resolved_claim, &new.resolved_claim) else {
            return Err(IncompleteObservation { unit: unit.clone() });
        };
        if old.dependencies != new.dependencies || left.shape != right.shape
            || old.references.values().collect::<BTreeSet<_>>()
                != new.references.values().collect::<BTreeSet<_>>()
        {
            return Err(StatementChanged { unit: unit.clone() });
        }
        if left.text(old_raw) != right.text(new_raw) || left.names.len() != right.names.len() {
            return Err(StatementChanged { unit: unit.clone() });
        }
        for (index, (old_name, new_name)) in left.names.iter().zip(&right.names).enumerate() {
            if old_name.key() != new_name.key() || old_name.bytes.is_some() != new_name.bytes.is_some() {
                return Err(ResolutionChanged { unit: unit.clone() });
            }
            for (names, name) in [(&mut old_names, old_name), (&mut new_names, new_name)] {
                let key = (side, name.namespace, name.scope.as_str(), name.name());
                if names.insert(key, name.identity.as_str()).is_some_and(|prior| prior != name.identity) {
                    return Err(Collision { unit: unit.clone() });
                }
            }
            if old_name.canonical.is_some() != new_name.canonical.is_some()
                || (old_name.canonical.is_some()
                    && old_name.spelling.split('.').count() != new_name.spelling.split('.').count())
                || (old_name.name() == new_name.name() && old_name.spelling != new_name.spelling)
            {
                return Err(ResolutionChanged { unit: unit.clone() });
            }
            if old_name.name() != new_name.name() {
                let rename = ScopedRename {
                    side: side.into(), namespace: old_name.namespace, scope: old_name.scope.clone(),
                    identity: old_name.identity.clone(), old: old_name.name().into(), new: new_name.name().into(),
                };
                if !permission.contains(&rename) {
                    return Err(UnpermittedRename { unit: unit.clone() });
                }
                used.entry(rename).or_default().push(RenameOccurrence { unit: unit.clone(), index });
            }
        }
    }
    if used.is_empty() || used.len() != permission.len() {
        return Err(UnusedOrEmptyTable);
    }
    // Each identity must use a single spelling throughout each scope, including unchanged
    // occurrences. This also catches partially applied substitutions and aliases.
    for rename in used.keys() {
        for (names, spelling) in [(&old_names, &rename.old), (&new_names, &rename.new)] {
            if names.iter().any(|(&(side, namespace, scope, observed), &id)| {
                (side, namespace, scope, id)
                    == (&*rename.side, rename.namespace, &*rename.scope, &*rename.identity)
                    && observed != spelling
            }) {
                return Err(Collision { unit: used[rename][0].unit.clone() });
            }
        }
    }
    Ok(used.into_iter().map(|(rename, occurrences)| RenameWitness { rename, occurrences }).collect())
}

pub(super) fn read_claims(
    store: &crate::Store, snapshots: &BTreeMap<UnitKey, StatementSnapshot>,
) -> Result<BTreeMap<UnitKey, String>> {
    snapshots.iter().map(|(unit, snapshot)| {
        Ok((unit.clone(), super::history::read_blob(store, snapshot.source)?.0))
    }).collect()
}

pub(super) fn claims<'a>(
    snapshots: &'a BTreeMap<UnitKey, StatementSnapshot>, raw: &'a BTreeMap<UnitKey, String>,
) -> Claims<'a> {
    snapshots.iter().map(|(unit, snapshot)| (unit.clone(), (snapshot, raw[unit].as_str()))).collect()
}

pub(super) fn verify(
    store: &crate::Store, parent: &super::history::State, revision: &GroupRevision,
    basis: &ReviewBasis, current: &Claims<'_>, permitted: &[ScopedRename],
) -> Result<std::result::Result<MechanicalEvidence, RenameReviewReason>> {
    use RenameReviewReason::*;
    let (Some(prior), Some(old_confirmation)) = (&parent.head.confirmation, parent.head.confirmation_id) else {
        return Ok(Err(NoUniqueConfirmation));
    };
    if &parent.head.revision != revision || prior.basis.group_revision != basis.group_revision
        || prior.basis.context != basis.context
        || current.keys().any(|unit| {
            let old = prior.basis.source_bases.get(&unit.artifact).map(|source| &source.profile);
            let new = basis.source_bases.get(&unit.artifact).map(|source| &source.profile);
            match (old, new) {
                (Some(old), Some(new)) if old.extractor == "kyogo-tex-1" => {
                    // The resolved TeX shape separately guards the registry IDs and resolved uses.
                    old.extractor != new.extractor || old.normalizer != new.normalizer
                        || old.toolchain != new.toolchain
                }
                _ => old != new,
            }
        })
    {
        return Ok(Err(ReviewBasisChanged));
    }
    let raw = read_claims(store, &parent.snapshots)?;
    let old = claims(&parent.snapshots, &raw);
    Ok(compare(revision, &old, current, permitted).map(|witness| MechanicalEvidence {
        rule_version: RULE.into(), implementation: IMPLEMENTATION.into(),
        old_confirmation, before: prior.basis.clone(), after: basis.clone(), witness,
    }))
}

pub(super) fn evidence() -> super::Evidence {
    super::Evidence {
        method: "mechanical".into(),
        actor: IMPLEMENTATION.into(),
        note: RULE.into(),
    }
}
