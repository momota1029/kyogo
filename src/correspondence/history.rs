use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{Blob, Body, BodyKind, Event, EventKind, Inventory, ObjectId, Record, Result, Store};
use crate::schema::{self, Payload, invalid};
use super::model::{
    Confirmation, ConfirmationOrigin, GroupRevision, Resolution, ReviewContext, StatementSnapshot, UnitKey, validate_id,
};
use super::synthetic::closure;
use super::review::{self, ReviewJournalEntry};

/// Replayed data at an event, including any confirmation made by that event.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupHead {
    pub revision_id: ObjectId,
    pub revision: GroupRevision,
    pub confirmation_id: Option<ObjectId>,
    pub confirmation: Option<Confirmation>,
    pub resolution: Option<Resolution>,
}

pub(crate) struct State {
    pub head: GroupHead,
    pub snapshots: BTreeMap<UnitKey, StatementSnapshot>,
}

pub(crate) struct History {
    pub inventory: Inventory,
    pub states: BTreeMap<ObjectId, State>,
    pub reviews: BTreeMap<ObjectId, ReviewJournalEntry>,
}

impl History {
    pub fn read(store: &Store) -> Result<Self> {
        let inventory = store.verify()?;
        let mut states = BTreeMap::new();
        let mut reviews = BTreeMap::new();
        for (&receipt, event) in inventory.events() {
            if event.target.starts_with(crate::migration::PREFIX) {
                crate::migration::decode(store, &inventory, receipt, event)?;
            } else if event.target.starts_with("review/") {
                reviews.insert(receipt, review::read_journal(store, &inventory, receipt, event)?);
            } else if event.target.starts_with("group/") || inventory.is_schema(receipt) {
                let state = read_state(store, &inventory, receipt, event)?;
                states.insert(receipt, state);
            }
        }
        let history = Self { inventory, states, reviews };
        for (&receipt, entry) in &history.reviews {
            review::validate_journal(store, &history.inventory.events()[&receipt], entry, &history)?;
        }
        for (&receipt, state) in &history.states {
            validate_lineage(store, &history.inventory.events()[&receipt], state, &history)?;
        }
        Ok(history)
    }

    pub fn previous_confirmation(&self, mut receipt: ObjectId) -> Option<&State> {
        loop {
            let state = &self.states[&receipt];
            if state.head.confirmation.is_some() {
                return Some(state);
            }
            receipt = match &state.head.resolution {
                Some(resolution) => resolution.selected_head,
                None => *self.inventory.events()[&receipt].parents.first()?,
            };
        }
    }

    pub fn state(&self, group_id: &str, receipt: ObjectId) -> Result<&State> {
        self.states.get(&receipt).filter(|state| state.head.revision.group_id == group_id)
            .ok_or_else(|| invalid(format!("{receipt} is not an event for group/{group_id}")))
    }
}

pub(crate) fn read_blob(store: &Store, id: ObjectId) -> Result<Blob> {
    match store.read(id)? {
        Record::Blob(blob) => Ok(blob),
        _ => Err(invalid(format!("expected blob {id}"))),
    }
}

fn read_state(store: &Store, inventory: &Inventory, receipt: ObjectId, event: &Event) -> Result<State> {
    if !inventory.is_schema(receipt) {
        return Err(crate::Error::SchemaRequired(event.target.clone()));
    }
    validate_id("operation", &event.operation_id)?;
    let mut group = None;
    let mut confirmation = None;
    let mut resolution = None;
    let mut snapshots = BTreeMap::new();
    for &id in &event.bodies {
        if !inventory.is_schema(id) {
            return Err(invalid(format!("expected typed body {id}")));
        }
        let Record::Body(body) = store.read(id)? else {
            return Err(invalid(format!("expected body {id}")));
        };
        match body.kind {
            BodyKind::Group if group.is_none() => group = Some((id, decode(store, &body)?)),
            BodyKind::Confirmation if event.kind == EventKind::Confirmation && confirmation.is_none() => {
                confirmation = Some((id, decode(store, &body)?));
            }
            BodyKind::Snapshot if event.kind == EventKind::Confirmation => {
                snapshots.insert(id, decode(store, &body)?);
            }
            BodyKind::Resolution if event.kind == EventKind::Resolution && resolution.is_none() => {
                resolution = Some(decode(store, &body)?);
            }
            _ => return Err(invalid(format!("unexpected {:?} body {id} in {receipt}", body.kind))),
        }
    }
    let (revision_id, revision): (_, GroupRevision) = group
        .ok_or_else(|| invalid(format!("event {receipt} is missing its group body")))?;
    revision.validate()?;
    if event.target != format!("group/{}", revision.group_id) {
        return Err(invalid(format!("group revision {revision_id} has the wrong target")));
    }
    let (confirmation_id, confirmation, snapshots) = match confirmation {
        Some((id, confirmation)) => {
            let snapshots = validate_confirmation(store, inventory, &revision, &confirmation, snapshots)?;
            (Some(id), Some(confirmation), snapshots)
        }
        None if event.kind == EventKind::Confirmation => {
            return Err(invalid(format!("event {receipt} is missing its confirmation")));
        }
        None => (None, None, BTreeMap::new()),
    };
    if event.kind == EventKind::Resolution && resolution.is_none() {
        return Err(invalid(format!("event {receipt} is missing its resolution")));
    }
    Ok(State {
        head: GroupHead { revision_id, revision, confirmation_id, confirmation, resolution },
        snapshots,
    })
}

fn decode<T: Payload>(store: &Store, body: &Body) -> Result<T> {
    schema::decode(body, |id| read_blob(store, id))
}

fn validate_confirmation(
    store: &Store,
    inventory: &Inventory,
    group: &GroupRevision,
    confirmation: &Confirmation,
    mut bodies: BTreeMap<ObjectId, StatementSnapshot>,
) -> Result<BTreeMap<UnitKey, StatementSnapshot>> {
    confirmation.evidence.validate()?;
    if (confirmation.evidence.origin() == ConfirmationOrigin::Mechanical) != confirmation.mechanical.is_some() {
        return Err(invalid("mechanical confirmation requires structured evidence"));
    }
    let basis = &confirmation.basis;
    validate_shared(store, inventory, &basis.context, &format!("group/{}", group.group_id))?;
    for (artifact, source) in &basis.source_bases {
        validate_id("artifact", artifact)?;
        source.validate()?;
    }
    if group.retired || group.sides.values().any(|side| !basis.source_bases.contains_key(&side.artifact)) {
        return Err(invalid("confirmation requires an active group and a source basis for each side"));
    }
    let mut snapshots = BTreeMap::new();
    for (artifact, index) in &confirmation.snapshots {
        if index.is_empty() {
            return Err(invalid(format!("empty snapshot index for {artifact}")));
        }
        for (unit, id) in index {
            let snapshot = bodies.remove(id).ok_or_else(|| invalid(format!("unexpected snapshot index entry {id}")))?;
            if &snapshot.unit.artifact != artifact || &snapshot.unit.unit != unit {
                return Err(invalid(format!("snapshot index {id} has the wrong unit")));
            }
            let source = basis.source_bases.get(artifact)
                .ok_or_else(|| invalid(format!("missing source basis for {artifact}")))?;
            snapshot.validate(source, &read_blob(store, snapshot.source)?.0)?;
            snapshots.insert(snapshot.unit.clone(), snapshot);
        }
    }
    let mut expected_members = BTreeMap::new();
    let mut reachable = BTreeSet::new();
    for (_, id, member) in group.members() {
        let snapshot_id = confirmation.snapshots.get(&member.unit.artifact)
            .and_then(|index| index.get(&member.unit.unit))
            .ok_or_else(|| invalid(format!("missing snapshot for member {id}")))?;
        expected_members.insert(id.clone(), *snapshot_id);
        reachable.extend(closure(&member.unit, |unit| snapshots.get(unit))
            .map_err(|unit| invalid(format!("missing dependency snapshot for {unit:?}")))?);
    }
    if !bodies.is_empty() || reachable.len() != snapshots.len() || expected_members != confirmation.members {
        return Err(invalid("snapshot and member indexes must cover exactly the group's dependency closure"));
    }
    Ok(snapshots)
}

fn validate_lineage(
    store: &Store,
    event: &Event,
    state: &State,
    history: &History,
) -> Result<()> {
    let states = &history.states;
    let inventory = &history.inventory;
    match event.kind {
        EventKind::Update if event.parents.len() <= 1 => Ok(()),
        EventKind::Confirmation if event.parents.len() == 1 => {
            let parent = &states[event.parents.first().unwrap()];
            let confirmation = state.head.confirmation.as_ref().unwrap();
            let basis = &confirmation.basis;
            if basis.heads != event.parents
                || basis.group_revision != state.head.revision_id
                || basis.group_revision != parent.head.revision_id
                || basis.last_confirmation != parent.head.confirmation_id
            {
                return Err(invalid("confirmation basis does not match its parent"));
            }
            if let Some(mechanical) = &confirmation.mechanical {
                let raw = super::rename::read_claims(store, &state.snapshots)?;
                let claims = super::rename::claims(&state.snapshots, &raw);
                let permitted: Vec<_> = mechanical.witness.iter().map(|entry| entry.rename.clone()).collect();
                let regenerated = super::rename::verify(
                    store, parent, &state.head.revision, basis, &claims, &permitted,
                )?;
                if regenerated.as_ref() != Ok(mechanical) || confirmation.evidence != super::rename::evidence() {
                    return Err(invalid("invalid mechanical confirmation witness"));
                }
            }
            review::validate_confirmation_review(store, &state.head.revision, confirmation, &state.snapshots,
                history.previous_confirmation(*event.parents.first().unwrap()), &history.reviews)
        }
        EventKind::Resolution if event.parents.len() >= 2 => {
            let selected = state.head.resolution.as_ref().unwrap().selected_head;
            if !event.parents.contains(&selected) || states[&selected].head.revision_id != state.head.revision_id {
                return Err(invalid("resolved group must match the selected parent"));
            }
            if ancestors(inventory, event.parents.iter().flat_map(|parent| &inventory.events()[parent].parents))
                .iter().any(|ancestor| event.parents.contains(ancestor))
            {
                return Err(invalid("resolution parents must be concurrent"));
            }
            Ok(())
        }
        _ => Err(invalid(format!("invalid parent count for {:?}", event.kind))),
    }
}

pub(crate) fn validate_shared(
    store: &Store,
    inventory: &Inventory,
    context: &ReviewContext,
    target: &str,
) -> Result<()> {
    context.validate()?;
    for (shared, heads) in &context.shared_heads {
        if shared == target || heads.iter().any(|head| {
            inventory.events().get(head).is_none_or(|event| &event.target != shared)
        }) {
            return Err(invalid(format!("invalid guarded heads for {shared}")));
        }
    }
    if context.symbol_table_revision.is_none() && context.glossary_revision.is_none() {
        return Ok(());
    }
    let allowed: BTreeSet<_> = ancestors(inventory, context.shared_heads.values().flatten())
        .into_iter().flat_map(|event| inventory.events()[&event].bodies.iter().copied()).collect();
    for (id, kind) in [
        (context.symbol_table_revision, BodyKind::SymbolTable),
        (context.glossary_revision, BodyKind::Glossary),
    ] {
        if let Some(id) = id
            && (!allowed.contains(&id) || !matches!(store.read(id)?, Record::Body(body) if body.kind == kind))
        {
            return Err(invalid(format!("{kind:?} revision {id} is outside guarded history")));
        }
    }
    Ok(())
}

fn ancestors<'a>(
    inventory: &Inventory,
    roots: impl IntoIterator<Item = &'a ObjectId>,
) -> BTreeSet<ObjectId> {
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().copied().collect();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            pending.extend(&inventory.events()[&id].parents);
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommitBatch, Error, correspondence::Correspondence, format::{self, Generation}};

    fn revision() -> GroupRevision {
        serde_json::from_str(include_str!("../../tests/fixtures/k02/group.json")).unwrap()
    }

    #[test]
    fn physical_verification_is_distinct_and_unknown_schema_blocks_group_writes() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let mut revision = revision();
        let (_, mut body, blob) = schema::encode(&revision).unwrap();
        body.fields.insert("schema".into(), "2".into());
        let id = format::encode_for(&Record::Body(body.clone()), Generation::SCHEMA).unwrap().id;
        let event = Event {
            kind: EventKind::Update,
            operation_id: "future-revision".into(),
            target: "group/bounds".into(),
            parents: Default::default(),
            bodies: [id].into(),
        };
        store.commit_schema(&event, &CommitBatch {
            bodies: &[body],
            blobs: &[blob],
            ..CommitBatch::default()
        }).unwrap();
        let physical = store.verify().unwrap();

        revision.group_id = "other".into();
        assert!(matches!(
            Correspondence::new(&store).revise("register-other", &BTreeSet::new(), &revision),
            Err(Error::Unsupported { component: "logical body schema", value }) if value == "2"
        ));
        assert_eq!(store.verify().unwrap().objects(), physical.objects());
    }

    #[test]
    fn typed_replay_preserves_mutual_references_without_counting_snapshots_twice() {
        use crate::correspondence::{SyntheticInput, SyntheticObservation};

        #[derive(Deserialize)]
        struct Review {
            input: SyntheticInput,
            context: ReviewContext,
        }

        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let domain = Correspondence::new(&store);
        let mut review: Review =
            serde_json::from_str(include_str!("../../tests/fixtures/k02/review.json")).unwrap();
        let other_paper = UnitKey { artifact: "paper-en".into(), unit: "bounds".into() };
        let original = UnitKey { artifact: "paper-ja".into(), unit: "bounds".into() };
        for (from, to) in [(&original, &other_paper), (&other_paper, &original)] {
            let artifact = review.input.artifacts.get_mut(&from.artifact).unwrap();
            let SyntheticObservation::Found(statement) = artifact.observations.get_mut(&from.unit).unwrap() else {
                panic!("expected a statement");
            };
            statement.references.insert("parallel".into(), to.clone());
        }
        let evidence = serde_json::from_str(include_str!("../../tests/fixtures/k02/evidence.json")).unwrap();
        domain.revise("register", &BTreeSet::new(), &revision()).unwrap();
        let basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
        let receipt = domain.confirm("bounds", "review", &basis, &review.input, &review.context, &evidence).unwrap();

        let reopened = Store::new(repo.path());
        let history = History::read(&reopened).unwrap();
        let state = &history.states[&receipt];
        assert_eq!(state.snapshots.len(), 6);
        assert_eq!(state.snapshots[&original].references["parallel"], other_paper);
        assert_eq!(state.snapshots[&other_paper].references["parallel"], original);
    }

    #[test]
    fn domain_replay_requires_the_right_body_kinds_for_the_event() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let (revision_id, revision_body, revision_blob) = schema::encode(&revision()).unwrap();
        let selected_head = "00".repeat(32).parse().unwrap();
        let (resolution_id, resolution_body, resolution_blob) = schema::encode(&Resolution { selected_head }).unwrap();
        let event = Event {
            kind: EventKind::Update,
            operation_id: "wrong-body-kind".into(),
            target: "group/bounds".into(),
            parents: Default::default(),
            bodies: [revision_id, resolution_id].into(),
        };
        store.commit_schema(&event, &CommitBatch {
            bodies: &[revision_body, resolution_body],
            blobs: &[revision_blob, resolution_blob],
            ..CommitBatch::default()
        }).unwrap();
        assert!(store.verify().is_ok());
        assert!(matches!(Correspondence::new(&store).replay(), Err(Error::InvalidSchema(_))));
    }
}
