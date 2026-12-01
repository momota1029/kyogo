use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{BodyKind, Error, ObjectId, Record, Result, Store, schema::{self, Payload, invalid}};
use super::super::{ArtifactKind, GroupRevision, RenameNamespace, RenameReviewReason, ReviewBasis, ScopedRename,
    StatementSnapshot, UnitKey, history::{State, read_blob}, rename, synthetic::closure};
use super::wire::*;

/// Local policy and explicit permissions used before considering a model.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewOptions {
    pub task_policy: TaskPolicy,
    #[serde(default)]
    pub permitted_renames: Vec<ScopedRename>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReviewPlan {
    Request { request: Box<ReviewRequestV1> },
    AlreadyConfirmed,
    AwaitingAuthor { receipt: ObjectId, questions: Vec<AuthorQuestionV1> },
    MechanicalAvailable { basis: Box<ReviewBasis> },
    Blocked { reason: ReviewBlock },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ReviewBlock {
    InputBudget,
    Reobserve,
    Structure { detail: RenameReviewReason },
}

/// Typed contents of a guarded shared symbol table body.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolTableV1 {
    pub entries: BTreeSet<ScopedSymbolEntry>,
}

impl Payload for SymbolTableV1 {
    const KIND: BodyKind = BodyKind::SymbolTable;
}

/// Typed contents of a guarded shared glossary body.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GlossaryV1 {
    pub entries: BTreeSet<ScopedGlossaryEntry>,
}

impl Payload for GlossaryV1 {
    const KIND: BodyKind = BodyKind::Glossary;
}

type Claims<'a> = BTreeMap<UnitKey, (&'a StatementSnapshot, &'a str)>;

pub(super) fn plan(
    store: &Store, parent: &State, previous: Option<&State>, basis: ReviewBasis,
    current: &Claims<'_>, options: &ReviewOptions, native: bool,
) -> Result<ReviewPlan> {
    options.task_policy.validate()?;
    if options.task_policy.ruleset != basis.context.ruleset {
        return Err(invalid("model task ruleset must match the review context"));
    }
    let group = &parent.head.revision;
    let previous_raw = previous.map(|state| rename::read_claims(store, &state.snapshots)).transpose()?;
    let old = previous.zip(previous_raw.as_ref())
        .map(|(state, raw)| rename::claims(&state.snapshots, raw)).unwrap_or_default();

    if let Some(published) = &parent.head.confirmation
        && published.basis.context == basis.context
        && same_claims(&old, current)
        && current.keys().all(|unit| {
            published.basis.source_bases[&unit.artifact].profile == basis.source_bases[&unit.artifact].profile
        })
    {
        return Ok(ReviewPlan::AlreadyConfirmed);
    }
    let reason = if native {
        match rename::verify(store, parent, group, &basis, current, &options.permitted_renames)? {
            Ok(_) => return Ok(ReviewPlan::MechanicalAvailable { basis: Box::new(basis) }),
            Err(detail @ RenameReviewReason::Collision { .. }) => {
                return Ok(ReviewPlan::Blocked { reason: ReviewBlock::Structure { detail } });
            }
            Err(reason) => reason,
        }
    } else {
        RenameReviewReason::UnverifiedAdapter
    };
    if group.sides.len() > 23 || group.members().count() > MAX_RESULTS
        || options.permitted_renames.len() > MAX_RESULTS
        || current.values().chain(old.values()).map(|(snapshot, raw)| {
            raw.len().saturating_add(snapshot.normalized.len())
        }).fold(0usize, usize::saturating_add) > MAX_REQUEST_BYTES
    {
        return Ok(ReviewPlan::Blocked { reason: ReviewBlock::InputBudget });
    }

    let basis_digest = digest(&basis)?;
    let request_id = request_id(&group.group_id, basis_digest, options)?;
    let mut request = ReviewRequestV1 {
        schema: REQUEST_SCHEMA.into(), request_id, basis, basis_digest, payload_digest: basis_digest,
        reason: ReviewReason::FirstReview, task_policy: options.task_policy.clone(),
        sides: BTreeMap::new(), removed_members: BTreeMap::new(), excerpts: BTreeMap::new(),
        diffs: BTreeMap::new(), symbols: Vec::new(), glossary: Vec::new(), mechanical_checks: BTreeMap::new(),
        obligations: BTreeMap::new(),
    };
    let before = map_claims(&old, &mut request.excerpts)?;
    let after = map_claims(current, &mut request.excerpts)?;
    let prior_group = previous.map(|state| &state.head.revision);
    fill_members(&mut request, group, prior_group, &before, &after, &old, current)?;
    fill_obligations(&mut request, reason);
    fill_tables(store, &mut request, current, &old)?;
    if canonical_size(&request)? > MAX_REQUEST_BYTES {
        return Ok(ReviewPlan::Blocked { reason: ReviewBlock::InputBudget });
    }
    request.payload_digest = request.compute_payload_digest()?;
    Ok(ReviewPlan::Request { request: Box::new(request) })
}

pub(super) fn request_id(group: &str, basis_digest: ObjectId, options: &ReviewOptions) -> Result<ObjectId> {
    let mut permissions: Vec<_> = options.permitted_renames.iter().collect();
    permissions.sort();
    digest(&(REQUEST_SCHEMA, group, basis_digest, &options.task_policy, permissions))
}

fn canonical_size(request: &ReviewRequestV1) -> Result<usize> {
    Ok(schema::canonical_json(request)?.len())
}

fn same_claims(before: &Claims<'_>, after: &Claims<'_>) -> bool {
    before.keys().eq(after.keys()) && before.iter().all(|(unit, old)| same_claim(*old, after[unit]))
}

fn same_claim(old: (&StatementSnapshot, &str), new: (&StatementSnapshot, &str)) -> bool {
    old.1 == new.1 && old.0.locator == new.0.locator
        && old.0.normalized == new.0.normalized
        && old.0.resolved_claim == new.0.resolved_claim
        && old.0.dependencies == new.0.dependencies && old.0.references == new.0.references
}

fn map_claims(
    claims: &Claims<'_>, excerpts: &mut BTreeMap<String, Excerpt>,
) -> Result<BTreeMap<UnitKey, SnapshotRef>> {
    let mut inputs = BTreeMap::new();
    for (unit, (snapshot, raw)) in claims {
        let id = schema::encode(*snapshot)?.0;
        let spans = if snapshot.fragments.is_empty() {
            std::slice::from_ref(&snapshot.span)
        } else {
            &snapshot.fragments
        };
        let mut rest = *raw;
        let mut statement = Vec::new();
        for (index, span) in spans.iter().enumerate() {
            let len = usize::try_from(span.end - span.start).map_err(|_| invalid("invalid fragment length"))?;
            let (text, next) = rest.split_at_checked(len).ok_or_else(|| invalid("invalid fragment range"))?;
            let key = format!("{id}-{index}");
            excerpts.entry(key.clone()).or_insert_with(|| Excerpt {
                snapshot: id, source: span.clone(), text: text.into(),
            });
            statement.push(key);
            rest = next;
        }
        inputs.insert(unit.clone(), SnapshotRef { id, statement, normalized_type: None, dependencies: Vec::new() });
    }
    Ok(inputs)
}

fn member_snapshot(
    unit: &UnitKey, kind: ArtifactKind, inputs: &BTreeMap<UnitKey, SnapshotRef>, claims: &Claims<'_>,
) -> Result<SnapshotRef> {
    let mut reference = inputs[unit].clone();
    if kind == ArtifactKind::Lean {
        reference.normalized_type = Some(claims[unit].0.normalized.clone());
    }
    let closure = closure(unit, |unit| claims.get(unit).map(|claim| claim.0))
        .map_err(|unit| invalid(format!("missing review dependency {unit:?}")))?;
    for dependency in closure.iter().filter(|dependency| *dependency != unit) {
        reference.dependencies.extend(inputs[dependency].statement.iter().cloned());
    }
    Ok(reference)
}

fn excerpts_of(snapshot: &SnapshotRef) -> impl Iterator<Item = &String> {
    snapshot.statement.iter().chain(&snapshot.dependencies)
}

fn dependency_changed(unit: &UnitKey, previous: &Claims<'_>, current: &Claims<'_>) -> Result<bool> {
    let get = |claims: &Claims<'_>| closure(unit, |key| claims.get(key).map(|claim| claim.0))
        .map_err(|key| invalid(format!("missing review dependency {key:?}")));
    let old = get(previous)?;
    let new = get(current)?;
    Ok(old != new || old.iter().filter(|key| *key != unit)
        .any(|key| !same_claim(previous[key], current[key])))
}

fn fill_members(
    request: &mut ReviewRequestV1, group: &GroupRevision, prior_group: Option<&GroupRevision>,
    before: &BTreeMap<UnitKey, SnapshotRef>, after: &BTreeMap<UnitKey, SnapshotRef>,
    old: &Claims<'_>, current: &Claims<'_>,
) -> Result<()> {
    let prior_members: BTreeMap<_, _> = prior_group.into_iter().flat_map(GroupRevision::members)
        .map(|(side, id, member)| (id, (side, member))).collect();
    let current_members: BTreeMap<_, _> = group.members().map(|(side, id, member)| (id, (side, member))).collect();
    for (side, value) in &group.sides {
        let mut members = BTreeMap::new();
        for (id, member) in &value.members {
            let now = member_snapshot(&member.unit, value.kind, after, current)?;
            let prior = prior_members.get(id).map(|(old_side, old_member)| {
                member_snapshot(&old_member.unit, prior_group.unwrap().sides[*old_side].kind, before, old)
            }).transpose()?;
            let diff = match prior_members.get(id) {
                None => Some(DiffKind::Added),
                Some((_, was)) if was.unit != member.unit || !same_claim(old[&was.unit], current[&member.unit]) => {
                    Some(DiffKind::StatementChanged)
                }
                Some(_) if dependency_changed(&member.unit, old, current)? => Some(DiffKind::DependenciesChanged),
                Some(_) => None,
            };
            if let Some(kind) = diff {
                request.diffs.insert(id.clone(), ClaimDiff {
                    member: id.clone(), old: prior.iter().flat_map(excerpts_of).cloned().collect(),
                    new: excerpts_of(&now).cloned().collect(), kind,
                });
            }
            if let Some(result) = current[&member.unit].0.proof_check {
                request.mechanical_checks.insert(format!("proof-{id}"), MechanicalCheck {
                    affected: [id.clone()].into(), evidence: now.statement.clone(),
                    outcome: CheckOutcome::ProofCheck { result },
                });
            }
            members.insert(id.clone(), MemberInput {
                role: member.role.clone(), scope: member.scope.clone(), identity: member.unit.clone(),
                previous: prior, current: now,
            });
        }
        request.sides.insert(side.clone(), SideInput { kind: value.kind, language: value.language.clone(), members });
    }
    for (id, (side, member)) in &prior_members {
        if !current_members.contains_key(id) {
            let previous = member_snapshot(&member.unit, prior_group.unwrap().sides[*side].kind, before, old)?;
            request.diffs.insert((*id).clone(), ClaimDiff {
                member: (*id).clone(), old: excerpts_of(&previous).cloned().collect(),
                new: Vec::new(), kind: DiffKind::Removed,
            });
            request.removed_members.insert((*id).clone(), RemovedMember {
                side: (*side).clone(), identity: member.unit.clone(), previous,
            });
        }
    }
    request.reason = match prior_group {
        None => ReviewReason::FirstReview,
        Some(previous) if previous != group => ReviewReason::MembershipChange,
        Some(_) if request.diffs.keys().any(|id| {
            let side = &group.sides[current_members[id].0];
            side.kind == ArtifactKind::Tex && side.language.is_some()
        }) && group.sides.values().filter(|side| side.kind == ArtifactKind::Tex).count() > 1 => {
            ReviewReason::TranslationChange
        }
        Some(_) => ReviewReason::StatementChange,
    };
    Ok(())
}

fn fill_obligations(request: &mut ReviewRequestV1, reason: RenameReviewReason) {
    let sides: Vec<_> = request.sides.iter().collect();
    for (i, (left_id, left)) in sides.iter().enumerate() {
        for (right_id, right) in sides.iter().skip(i + 1) {
            let members: BTreeSet<_> = left.members.keys().chain(right.members.keys()).cloned().collect();
            let excerpts: BTreeSet<_> = left.members.values().chain(right.members.values()).flat_map(|member| {
                excerpts_of(&member.current).chain(member.previous.iter().flat_map(excerpts_of))
            }).chain(request.removed_members.values().filter(|member| {
                &member.side == *left_id || &member.side == *right_id || !request.sides.contains_key(&member.side)
            }).flat_map(|member| excerpts_of(&member.previous))).cloned().collect();
            // Indices keep pair IDs independent of the characters in a side ID.
            let id = format!("compare-{}", request.obligations.len() + 1);
            request.obligations.insert(id, Obligation {
                members, excerpts,
                question: format!("Do sides {left_id} and {right_id} express the same claim, including assumptions and dependencies?"),
            });
        }
    }
    let affected: BTreeSet<_> = sides.iter().flat_map(|(_, side)| side.members.keys()).cloned().collect();
    let evidence = sides.iter().flat_map(|(_, side)| side.members.values())
        .flat_map(|member| &member.current.statement).cloned().collect();
    request.mechanical_checks.insert("dependency-closure".into(), MechanicalCheck {
        affected: affected.clone(), evidence, outcome: CheckOutcome::DependencyClosureComplete,
    });
    request.mechanical_checks.insert("rename".into(), MechanicalCheck {
        affected, evidence: Vec::new(), outcome: CheckOutcome::RenameNeedsReview { reason },
    });
}

fn read_table<T: Payload>(store: &Store, id: ObjectId) -> Result<T> {
    let Record::Body(body) = store.read(id)? else { return Err(invalid("expected a shared review table body")); };
    schema::decode(&body, |id| read_blob(store, id))
}

fn fill_tables(store: &Store, request: &mut ReviewRequestV1, current: &Claims<'_>, old: &Claims<'_>) -> Result<()> {
    let mut artifact_sides: BTreeMap<_, _> = request.removed_members.values()
        .map(|member| (&member.identity.artifact, &member.side)).collect();
    for (id, side) in &request.sides {
        artifact_sides.extend(side.members.values().map(|member| (&member.identity.artifact, id)));
    }
    let mut symbols = BTreeSet::new();
    let mut glossary = BTreeSet::new();
    for (unit, (snapshot, _)) in current.iter().chain(old) {
        let Some(&side) = artifact_sides.get(&unit.artifact) else { continue; };
        for name in snapshot.resolved_claim.iter().flat_map(|claim| &claim.names) {
            if name.namespace == RenameNamespace::TexTerm {
                glossary.insert(ScopedGlossaryEntry {
                    side: side.clone(), scope: name.scope.clone(), concept: name.identity.clone(),
                    spelling: name.spelling.clone(),
                });
            } else {
                symbols.insert(ScopedSymbolEntry {
                    side: side.clone(), namespace: name.namespace, scope: name.scope.clone(),
                    identity: name.identity.clone(), spelling: name.spelling.clone(),
                });
            }
        }
    }
    let relevant = |side: &str, scope: &str, spelling: &str| {
        !spelling.is_empty() && request.sides.get(side).is_some_and(|input| input.members.values().any(|member| {
            (member.scope == scope || member.identity.artifact == scope || member.identity.unit == scope)
                && excerpts_of(&member.current).chain(member.previous.iter().flat_map(excerpts_of))
                    .any(|id| request.excerpts[id].text.contains(spelling))
        }))
    };
    if let Some(id) = request.basis.context.symbol_table_revision {
        let table: SymbolTableV1 = read_table(store, id)?;
        symbols.extend(table.entries.into_iter().filter(|entry| {
            relevant(&entry.side, &entry.scope, &entry.spelling)
        }));
    }
    if let Some(id) = request.basis.context.glossary_revision {
        let table: GlossaryV1 = read_table(store, id)?;
        glossary.extend(table.entries.into_iter().filter(|entry| {
            relevant(&entry.side, &entry.scope, &entry.spelling)
        }));
    }
    request.symbols = symbols.into_iter().collect();
    request.glossary = glossary.into_iter().collect();
    Ok(())
}

pub(super) fn validate_request(request: &ReviewRequestV1) -> Result<()> {
    if request.schema != REQUEST_SCHEMA {
        return Err(Error::unsupported("review request schema", &request.schema));
    }
    if canonical_size(request)? > MAX_REQUEST_BYTES || request.basis_digest != digest(&request.basis)?
        || request.payload_digest != request.compute_payload_digest()?
    {
        return Err(invalid("review request exceeds its byte limit or has invalid digests"));
    }
    Ok(())
}
