//! Symmetric correspondence groups and source observations.

pub mod lean;

mod history;
mod model;
mod rename;
pub mod review;
mod status;
mod synthetic;
pub mod tex;
pub mod yumark;

pub use history::GroupHead;
pub(crate) use model::validate_id;
pub use lean::{LeanReviewInput, ReviewSources};
pub use model::{
    AdapterProfile, ArtifactKind, Confirmation, ConfirmationOrigin, Evidence, GroupRevision, Member, ProofCheck,
    Resolution, ReviewBasis, ReviewContext, Side, SourceBasis, SourceSpan, StatementSnapshot,
    UnitKey,
};
pub use rename::{
    MechanicalEvidence, RenameNamespace, RenameOccurrence, RenameOutcome, RenameReviewReason,
    RenameWitness, ResolvedClaim, ResolvedName, ScopedRename,
};
pub use status::{GroupStatus, HeadComparison, HeadDiff, StatusKind};
pub use synthetic::{SyntheticArtifact, SyntheticInput, SyntheticObservation, SyntheticStatement, UnknownReason};

use std::{collections::{BTreeMap, BTreeSet}, path::Path};

use crate::{Blob, Body, CommitBatch, Error, Event, EventKind, ObjectId, Record, Result, Store};
use crate::schema::{self, Payload, invalid};
use history::{History, State, read_blob, validate_shared};
use synthetic::{Capture, Observation};
use tex::TexInput;

/// Source observations used by the guarded correspondence operations.
pub enum ReviewObservation<'a> {
    Synthetic(&'a SyntheticInput),
    Tex { base: &'a Path, input: &'a TexInput },
    Sources { base: &'a Path, input: &'a ReviewSources },
}

use ReviewObservation as ReviewInput;

impl ReviewObservation<'_> {
    fn capture(&self, group: &GroupRevision) -> Result<Capture> {
        match self {
            Self::Synthetic(input) => Capture::new(group, input),
            Self::Tex { base, input } => tex::capture(group, base, input),
            Self::Sources { base, input } => lean::capture(group, base, input),
        }
    }
}

/// Logical read and write operations for one store.
pub struct Correspondence<'a> {
    store: &'a Store,
}

impl<'a> Correspondence<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    /// Verifies the domain history and returns every published group event by receipt.
    pub fn replay(&self) -> Result<BTreeMap<ObjectId, GroupHead>> {
        Ok(History::read(self.store)?.states.into_iter().map(|(id, state)| (id, state.head)).collect())
    }

    /// Lists current heads, including all tips from a merged store.
    pub fn heads(&self, group: &str) -> Result<BTreeSet<ObjectId>> {
        Ok(History::read(self.store)?.inventory.heads(&target(group)?))
    }

    /// Reads a published confirmation or review snapshot with its captured raw statement.
    pub fn snapshot(&self, id: ObjectId) -> Result<(StatementSnapshot, String)> {
        let history = History::read(self.store)?;
        if !history.inventory.is_schema(id) || !history.inventory.reachable_bodies().contains(&id) {
            return Err(Error::MissingObject(id));
        }
        let Record::Body(body) = self.store.read(id)? else {
            return Err(invalid(format!("expected a snapshot body at {id}")));
        };
        let snapshot: StatementSnapshot = schema::decode(&body, |id| read_blob(self.store, id))?;
        let raw = read_blob(self.store, snapshot.source)?.0;
        Ok((snapshot, raw))
    }

    /// Creates or revises one group against an empty or single expected head.
    pub fn revise(
        &self,
        operation: &str,
        parents: &BTreeSet<ObjectId>,
        revision: &GroupRevision,
    ) -> Result<ObjectId> {
        revision.validate()?;
        if parents.len() > 1 {
            return Err(group_conflict(&revision.group_id, parents.clone()));
        }
        History::read(self.store)?;
        let mut records = Staged::default();
        records.add(revision)?;
        self.publish(operation, &revision.group_id, EventKind::Update, parents, records, BTreeMap::new())
    }

    /// Derives a status and difference for every head using a caller-supplied observation.
    pub fn status(&self, group: &str, input: &SyntheticInput, context: &ReviewContext) -> Result<GroupStatus> {
        self.status_from(group, &ReviewInput::Synthetic(input), context)
    }

    /// Observes registered TeX sides and derives status against each current group head.
    pub fn status_tex(
        &self, group: &str, base: &Path, input: &TexInput, context: &ReviewContext,
    ) -> Result<GroupStatus> {
        self.status_from(group, &ReviewInput::Tex { base, input }, context)
    }

    /// Observes native TeX and Lean sides and derives status against each group head.
    pub fn status_sources(
        &self, group: &str, base: &Path, input: &ReviewSources, context: &ReviewContext,
    ) -> Result<GroupStatus> {
        self.status_from(group, &ReviewInput::Sources { base, input }, context)
    }

    fn status_from(&self, group: &str, input: &ReviewInput<'_>, context: &ReviewContext) -> Result<GroupStatus> {
        context.validate()?;
        let target = target(group)?;
        let history = History::read(self.store)?;
        let mut context = context.clone();
        for (target, heads) in &mut context.shared_heads {
            *heads = history.inventory.heads(target);
        }
        let mut heads = BTreeMap::new();
        let receipts = history.inventory.heads(&target);
        for receipt in receipts {
            let state = &history.states[&receipt];
            let diff = status::diff(state, input, &context)?;
            heads.insert(receipt, HeadComparison { head: state.head.clone(), diff });
        }
        let kind = match heads.len() {
            0 => return Err(Error::GroupNotFound(group.into())),
            1 => heads.values().next().unwrap().diff.kind,
            _ => StatusKind::Conflict,
        };
        Ok(GroupStatus { kind, heads })
    }

    /// Captures the current group tip and exact synthetic input without publishing objects.
    pub fn prepare(&self, group: &str, input: &SyntheticInput, context: &ReviewContext) -> Result<ReviewBasis> {
        self.prepare_from(group, &ReviewInput::Synthetic(input), context)
    }

    /// Captures the registered TeX input and the guarded group tip for review.
    pub fn prepare_tex(
        &self, group: &str, base: &Path, input: &TexInput, context: &ReviewContext,
    ) -> Result<ReviewBasis> {
        self.prepare_from(group, &ReviewInput::Tex { base, input }, context)
    }

    /// Captures a guarded review basis for native TeX and Lean sides.
    pub fn prepare_sources(
        &self, group: &str, base: &Path, input: &ReviewSources, context: &ReviewContext,
    ) -> Result<ReviewBasis> {
        self.prepare_from(group, &ReviewInput::Sources { base, input }, context)
    }

    fn prepare_from(&self, group: &str, input: &ReviewInput<'_>, context: &ReviewContext) -> Result<ReviewBasis> {
        let target = target(group)?;
        let history = History::read(self.store)?;
        let heads = history.inventory.heads(&target);
        let receipt = single_head(group, &heads)?;
        let state = &history.states[&receipt];
        validate_shared(self.store, &history.inventory, context, &target)?;
        for (target, expected) in &context.shared_heads {
            let actual = history.inventory.heads(target);
            if actual != *expected {
                return Err(Error::StaleParents { target: target.clone(), expected: expected.clone(), actual });
            }
        }
        let capture = input.capture(&state.head.revision)?;
        Ok(basis(state, heads, context, &capture))
    }

    /// Confirms every member and dependency against the captured basis and its guarded head sets.
    /// Supply a fresh read of the synthetic inputs and current rule/table context.
    pub fn confirm(
        &self,
        group: &str,
        operation: &str,
        expected: &ReviewBasis,
        input: &SyntheticInput,
        context: &ReviewContext,
        evidence: &Evidence,
    ) -> Result<ObjectId> {
        self.confirm_from(group, operation, expected, &ReviewInput::Synthetic(input), context, evidence)
    }

    /// Reobserves both TeX sides and their resolved dependencies before recording explicit review evidence.
    pub fn confirm_tex(
        &self,
        group: &str,
        operation: &str,
        expected: &ReviewBasis,
        base: &Path,
        input: &TexInput,
        context: &ReviewContext,
        evidence: &Evidence,
    ) -> Result<ObjectId> {
        self.confirm_from(group, operation, expected, &ReviewInput::Tex { base, input }, context, evidence)
    }

    /// Reobserves native TeX and Lean sides before publishing explicit confirmation evidence.
    pub fn confirm_sources(
        &self, group: &str, operation: &str, expected: &ReviewBasis, base: &Path,
        input: &ReviewSources, context: &ReviewContext, evidence: &Evidence,
    ) -> Result<ObjectId> {
        self.confirm_from(group, operation, expected, &ReviewInput::Sources { base, input }, context, evidence)
    }

    fn confirm_from(
        &self,
        group: &str,
        operation: &str,
        expected: &ReviewBasis,
        input: &ReviewInput<'_>,
        context: &ReviewContext,
        evidence: &Evidence,
    ) -> Result<ObjectId> {
        let target = target(group)?;
        let history = History::read(self.store)?;
        let receipt = single_head(group, &expected.heads)?;
        let state = history.state(group, receipt)?;
        let revision = &state.head.revision;
        if revision.retired {
            return Err(invalid("cannot confirm a retired group"));
        }
        evidence.validate()?;
        if matches!(evidence.origin(), ConfirmationOrigin::Mechanical | ConfirmationOrigin::Model) {
            return Err(invalid("mechanical and model evidence require the corresponding verification operation"));
        }
        validate_shared(self.store, &history.inventory, context, &target)?;
        let capture = input.capture(revision)?;
        let basis = basis(state, expected.heads.clone(), context, &capture);
        if &basis != expected {
            return Err(Error::StaleBasis(group.into()));
        }
        let units = capture.group_closure(revision).map_err(|unit| Error::IncompleteObservation {
            group: group.into(), artifact: unit.artifact, unit: unit.unit,
        })?;
        self.publish_confirmation(operation, revision, basis, evidence.clone(), None, None, &capture, units, BTreeMap::new())
    }

    fn publish_confirmation(
        &self, operation: &str, revision: &GroupRevision, basis: ReviewBasis, evidence: Evidence,
        mechanical: Option<MechanicalEvidence>, review: Option<review::ReviewEvidence>,
        capture: &Capture, units: BTreeSet<UnitKey>, guards: BTreeMap<String, BTreeSet<ObjectId>>,
    ) -> Result<ObjectId> {
        let mut records = Staged::default();
        records.add(revision)?;
        let mut ids = BTreeMap::new();
        let mut snapshots = BTreeMap::<String, BTreeMap<String, ObjectId>>::new();
        for unit in units {
            let Observation::Found(found) = &capture.observations[&unit] else { unreachable!() };
            let id = records.add(&found.snapshot)?;
            records.blob(found.snapshot.source, &found.raw);
            snapshots.entry(unit.artifact.clone()).or_default().insert(unit.unit.clone(), id);
            ids.insert(unit, id);
        }
        let members = revision.members().map(|(_, id, member)| (id.clone(), ids[&member.unit])).collect();
        let parents = basis.heads.clone();
        let mut shared = basis.context.shared_heads.clone();
        shared.extend(guards);
        records.add(&Confirmation { basis, evidence, mechanical, review, members, snapshots })?;
        self.publish(operation, &revision.group_id, EventKind::Confirmation, &parents, records, shared)
    }

    /// Reobserves a TeX group and publishes only a verified rename from its current confirmation.
    pub fn confirm_tex_rename(
        &self, group: &str, operation: &str, expected: &ReviewBasis, base: &Path,
        input: &TexInput, context: &ReviewContext, permitted: &[ScopedRename],
    ) -> Result<RenameOutcome> {
        self.confirm_rename_from(
            group, operation, expected, &ReviewInput::Tex { base, input }, context, permitted,
        )
    }

    /// Reobserves native TeX and Lean sides before mechanically inheriting a confirmation.
    pub fn confirm_sources_rename(
        &self, group: &str, operation: &str, expected: &ReviewBasis, base: &Path,
        input: &ReviewSources, context: &ReviewContext, permitted: &[ScopedRename],
    ) -> Result<RenameOutcome> {
        self.confirm_rename_from(
            group, operation, expected, &ReviewInput::Sources { base, input }, context, permitted,
        )
    }

    fn confirm_rename_from(
        &self, group: &str, operation: &str, expected: &ReviewBasis, input: &ReviewInput<'_>,
        context: &ReviewContext, permitted: &[ScopedRename],
    ) -> Result<RenameOutcome> {
        use RenameReviewReason::*;
        let needs = |reason| Ok(RenameOutcome::NeedsReview { reason });
        let target = target(group)?;
        let history = History::read(self.store)?;
        let heads = history.inventory.heads(&target);
        if heads.len() != 1 {
            return needs(NoUniqueConfirmation);
        }
        let receipt = *heads.first().unwrap();
        let state = &history.states[&receipt];
        let revision = &state.head.revision;
        if revision.retired || state.head.confirmation.is_none() {
            return needs(NoUniqueConfirmation);
        }
        validate_shared(self.store, &history.inventory, context, &target)?;
        if context.shared_heads.iter().any(|(target, heads)| history.inventory.heads(target) != *heads) {
            return needs(ReviewBasisChanged);
        }
        let capture = input.capture(revision)?;
        let published = state.head.confirmation.as_ref().and_then(|confirmation| confirmation.mechanical.as_ref());
        if let Some(published) = published
            && history.inventory.events()[&receipt].operation_id == operation
            && &published.after == expected
            && permitted.len() == published.witness.len()
            && permitted.iter().collect::<BTreeSet<_>>()
                == published.witness.iter().map(|entry| &entry.rename).collect()
        {
            let parent = &history.states[expected.heads.first().unwrap()];
            if basis(parent, expected.heads.clone(), context, &capture) == *expected {
                return Ok(RenameOutcome::Confirmed { receipt });
            }
        }
        let current = basis(state, heads, context, &capture);
        if &current != expected {
            return needs(ReviewBasisChanged);
        }
        let units = match capture.group_closure(revision) {
            Ok(units) => units,
            Err(unit) => return needs(IncompleteObservation { unit }),
        };
        let claims = units.iter().map(|unit| {
            let Observation::Found(found) = &capture.observations[unit] else { unreachable!() };
            (unit.clone(), (&found.snapshot, found.raw.0.as_str()))
        }).collect();
        let mechanical = match rename::verify(self.store, state, revision, &current, &claims, permitted)? {
            Ok(evidence) => evidence,
            Err(reason) => return needs(reason),
        };
        let evidence = rename::evidence();
        match self.publish_confirmation(operation, revision, current, evidence, Some(mechanical), None, &capture, units, BTreeMap::new()) {
            Ok(receipt) => Ok(RenameOutcome::Confirmed { receipt }),
            Err(Error::StaleParents { .. }) => needs(ReviewBasisChanged),
            Err(error) => Err(error),
        }
    }

    /// Resolves concurrent heads by selecting one parent's complete group revision.
    pub fn resolve(
        &self,
        group: &str,
        operation: &str,
        parents: &BTreeSet<ObjectId>,
        selected_head: ObjectId,
    ) -> Result<ObjectId> {
        target(group)?;
        if parents.len() < 2 || !parents.contains(&selected_head) {
            return Err(invalid("resolution requires all concurrent heads and a selected head among them"));
        }
        let history = History::read(self.store)?;
        let selected = history.state(group, selected_head)?;
        let mut records = Staged::default();
        records.add(&selected.head.revision)?;
        records.add(&Resolution { selected_head })?;
        self.publish(operation, group, EventKind::Resolution, parents, records, BTreeMap::new())
    }

    fn publish(
        &self,
        operation: &str,
        group: &str,
        kind: EventKind,
        parents: &BTreeSet<ObjectId>,
        staged: Staged,
        expected_heads: BTreeMap<String, BTreeSet<ObjectId>>,
    ) -> Result<ObjectId> {
        self.publish_target(operation, target(group)?, kind, parents, staged, expected_heads)
    }

    fn publish_target(
        &self, operation: &str, target: String, kind: EventKind, parents: &BTreeSet<ObjectId>,
        staged: Staged, expected_heads: BTreeMap<String, BTreeSet<ObjectId>>,
    ) -> Result<ObjectId> {
        validate_id("operation", operation)?;
        let event = Event {
            kind,
            target,
            operation_id: operation.into(),
            parents: parents.clone(),
            bodies: staged.bodies.keys().copied().collect(),
        };
        self.store.commit_schema(&event, &CommitBatch {
            blobs: &staged.blobs.into_values().collect::<Vec<_>>(),
            bodies: &staged.bodies.into_values().collect::<Vec<_>>(),
            expected_heads,
        })
    }
}

fn target(group: &str) -> Result<String> {
    validate_id("group", group)?;
    Ok(format!("group/{group}"))
}

fn single_head(group: &str, heads: &BTreeSet<ObjectId>) -> Result<ObjectId> {
    match heads.len() {
        0 => Err(Error::GroupNotFound(group.into())),
        1 => Ok(*heads.first().unwrap()),
        _ => Err(group_conflict(group, heads.clone())),
    }
}

fn group_conflict(group: &str, heads: BTreeSet<ObjectId>) -> Error {
    Error::GroupConflict { group: group.into(), heads }
}

fn basis(state: &State, heads: BTreeSet<ObjectId>, context: &ReviewContext, capture: &Capture) -> ReviewBasis {
    ReviewBasis {
        heads,
        group_revision: state.head.revision_id,
        last_confirmation: state.head.confirmation_id,
        source_bases: capture.sources.clone(),
        observation_digest: capture.digest,
        context: context.clone(),
    }
}

#[derive(Default)]
struct Staged {
    bodies: BTreeMap<ObjectId, Body>,
    blobs: BTreeMap<ObjectId, Blob>,
}

impl Staged {
    fn add<T: Payload>(&mut self, payload: &T) -> Result<ObjectId> {
        let (id, body, blob) = schema::encode(payload)?;
        self.blobs.insert(Record::Blob(blob.clone()).id()?, blob);
        self.bodies.insert(id, body);
        Ok(id)
    }

    fn blob(&mut self, id: ObjectId, blob: &Blob) {
        self.blobs.entry(id).or_insert_with(|| blob.clone());
    }
}
