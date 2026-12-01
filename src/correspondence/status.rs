use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{ObjectId, Result};
use super::history::{GroupHead, State};
use super::model::{ProofCheck, ReviewContext, StatementSnapshot};
use super::synthetic::{Observation, UnknownReason};

/// Summary status. The detail fields retain simultaneous changes and diagnostics.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusKind {
    Unconfirmed,
    Confirmed,
    Changed,
    Missing,
    Unknown,
    Conflict,
    Retired,
}

/// Statement and proof differences for one head.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HeadDiff {
    pub kind: StatusKind,
    pub changed_sides: BTreeSet<String>,
    pub missing_members: BTreeSet<String>,
    pub unknown_members: BTreeMap<String, UnknownReason>,
    pub pending_renames: BTreeSet<String>,
    pub proof_changes: BTreeSet<String>,
    pub proof_checks: BTreeMap<String, ProofCheck>,
}

impl Default for HeadDiff {
    fn default() -> Self {
        Self {
            kind: StatusKind::Unconfirmed,
            changed_sides: BTreeSet::new(),
            missing_members: BTreeSet::new(),
            unknown_members: BTreeMap::new(),
            pending_renames: BTreeSet::new(),
            proof_changes: BTreeSet::new(),
            proof_checks: BTreeMap::new(),
        }
    }
}

/// A head with its independent comparison to the supplied observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HeadComparison {
    pub head: GroupHead,
    pub diff: HeadDiff,
}

/// Derived state of a group, with all competing heads retained.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GroupStatus {
    pub kind: StatusKind,
    pub heads: BTreeMap<ObjectId, HeadComparison>,
}

pub(super) fn diff(state: &State, input: &super::ReviewInput<'_>, context: &ReviewContext) -> Result<HeadDiff> {
    let group = &state.head.revision;
    let mut diff = HeadDiff::default();
    if group.retired {
        diff.kind = StatusKind::Retired;
        return Ok(diff);
    }
    let capture = input.capture(group)?;
    let confirmation = state.head.confirmation.as_ref();
    for (side, id, member) in group.members() {
        let snapshot = match capture.observations.get(&member.unit) {
            Some(Observation::Found(found)) => &found.snapshot,
            Some(Observation::Missing) => {
                diff.missing_members.insert(id.clone());
                continue;
            }
            Some(Observation::Unknown(reason)) => {
                diff.unknown_members.insert(id.clone(), reason.clone());
                continue;
            }
            None => {
                diff.unknown_members.insert(id.clone(), UnknownReason::Unobserved);
                continue;
            }
        };
        if let Some(check) = snapshot.proof_check {
            diff.proof_checks.insert(id.clone(), check);
        }
        let closure = capture.closure(&member.unit);
        if let Err(unit) = &closure {
            diff.unknown_members.insert(id.clone(), UnknownReason::Dependency { unit: unit.clone() });
        }
        let Some(confirmation) = confirmation else {
            continue;
        };
        let proof_unobserved = matches!(input, super::ReviewInput::Tex { .. } | super::ReviewInput::Sources { .. })
            && snapshot.proof_check == Some(ProofCheck::Unknown);
        if !proof_unobserved && state.snapshots[&member.unit].proof_fingerprint != snapshot.proof_fingerprint {
            diff.proof_changes.insert(id.clone());
        }
        let units = closure.unwrap_or_else(|_| [member.unit.clone()].into());
        let compared = units.iter().map(|unit| {
            let Observation::Found(current) = &capture.observations[unit] else { unreachable!() };
            (state.snapshots.get(unit), &current.snapshot)
        });
        if confirmation.basis.context != *context || units.iter().any(|unit| {
            confirmation.basis.source_bases.get(&unit.artifact).map(|basis| &basis.profile)
                != capture.sources.get(&unit.artifact).map(|basis| &basis.profile)
        }) {
            diff.unknown_members.insert(id.clone(), UnknownReason::ReviewInputsChanged);
            continue;
        }
        for (prior, current) in compared {
            match prior {
                Some(prior) => {
                    if !same_claim(prior, current) {
                        diff.changed_sides.insert(side.clone());
                    }
                    if prior.locator != current.locator {
                        diff.pending_renames.insert(id.clone());
                    }
                }
                None => {
                    diff.changed_sides.insert(side.clone());
                }
            }
        }
    }
    diff.kind = if !diff.unknown_members.is_empty() || !diff.pending_renames.is_empty() {
        StatusKind::Unknown
    } else if !diff.missing_members.is_empty() {
        StatusKind::Missing
    } else if !diff.changed_sides.is_empty() {
        StatusKind::Changed
    } else if confirmation.is_some() {
        StatusKind::Confirmed
    } else {
        StatusKind::Unconfirmed
    };
    Ok(diff)
}

fn same_claim(prior: &StatementSnapshot, current: &StatementSnapshot) -> bool {
    prior.normalized == current.normalized
        && prior.references == current.references
        && prior.dependencies == current.dependencies
}
