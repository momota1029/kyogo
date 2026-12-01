use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{BodyKind, Event, EventKind, Inventory, ObjectId, Record, Result, Store, schema::{self, Payload, invalid}};
use super::super::{
    Confirmation, Evidence, GroupRevision, ReviewBasis, StatementSnapshot, UnitKey,
    history::{History, State, read_blob, validate_shared}, model::validate_id,
};
use super::{response::{ReviewSummary, validate_answers}, wire::*};

/// Author identity supplied by the calling workflow, with its versioned answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorDecision {
    pub author: String,
    pub answers: Vec<AuthorAnswerV1>,
}

impl AuthorDecision {
    pub(super) fn canonical(&self) -> Self {
        let mut decision = self.clone();
        decision.answers.sort_by_key(|answer| answer.question_id);
        decision
    }
}

/// Structured review provenance in a published group confirmation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReviewEvidence {
    Model { summary: ReviewSummary },
    Author { questions: ObjectId, decision: AuthorDecision },
}

impl ReviewEvidence {
    pub(super) fn evidence(&self) -> Evidence {
        match self {
            Self::Model { summary } => Evidence {
                method: "model".into(), actor: summary.attribution.actor(),
                note: format!("{} {}", RESPONSE_SCHEMA, summary.response_digest),
            },
            Self::Author { questions, decision } => Evidence {
                method: "human".into(), actor: decision.author.clone(),
                note: format!("{} {}", ANSWER_SCHEMA, questions),
            },
        }
    }
}

/// An unresolved response or a recorded instruction to reobserve.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReviewJournalEntry {
    Questions { group: String, basis: Box<ReviewBasis>, summary: ReviewSummary },
    Restart { group: String, basis_digest: ObjectId, decision: AuthorDecision },
}

impl Payload for ReviewJournalEntry {
    const KIND: BodyKind = BodyKind::Diff;
}

pub(super) fn journal_target(group: &str, basis_digest: ObjectId) -> String {
    format!("review/{group}/{basis_digest}")
}

pub(in crate::correspondence) fn read_journal(
    store: &Store, inventory: &Inventory, receipt: ObjectId, event: &Event,
) -> Result<ReviewJournalEntry> {
    if !inventory.is_schema(receipt) || event.kind != EventKind::Update {
        return Err(invalid("review journal requires a typed update"));
    }
    validate_id("operation", &event.operation_id)?;
    let mut entry = None;
    for &id in &event.bodies {
        let body = read_typed_body(store, inventory, id)?;
        match body.kind {
            BodyKind::Diff if entry.is_none() => entry = Some(schema::decode(&body, |id| read_blob(store, id))?),
            BodyKind::Snapshot => {}
            _ => return Err(invalid("unexpected review journal body")),
        }
    }
    entry.ok_or_else(|| invalid("missing review journal entry"))
}

pub(in crate::correspondence) fn validate_journal(
    store: &Store, event: &Event, entry: &ReviewJournalEntry, history: &History,
) -> Result<()> {
    match entry {
        ReviewJournalEntry::Questions { group, basis, summary } => {
            let head = *basis.heads.first().ok_or_else(|| invalid("review question basis is empty"))?;
            let parent = history.state(group, head)?;
            if !event.parents.is_empty() || basis.heads.len() != 1
                || parent.head.revision.group_id != *group || parent.head.revision.retired
                || basis.group_revision != parent.head.revision_id
                || basis.last_confirmation != parent.head.confirmation_id
                || event.target != journal_target(group, summary.basis_digest)
                || summary.verdict == Verdict::Match
            {
                return Err(invalid("invalid question journal root"));
            }
            validate_shared(store, &history.inventory, &basis.context, &super::super::target(group)?)?;
            validate_summary(&parent.head.revision, basis, summary)?;
            let cited: BTreeSet<_> = summary.obligations.values()
                .flat_map(|item| item.evidence.iter().map(|quote| quote.snapshot)).collect();
            let mut witnesses = Vec::new();
            for &id in &event.bodies {
                let body = read_typed_body(store, &history.inventory, id)?;
                if body.kind != BodyKind::Snapshot {
                    continue;
                }
                if !cited.contains(&id) {
                    return Err(invalid("review journal contains an uncited snapshot"));
                }
                let snapshot: StatementSnapshot = schema::decode(&body, |id| read_blob(store, id))?;
                let source = basis.source_bases.get(&snapshot.unit.artifact)
                    .ok_or_else(|| invalid("review snapshot has no source basis"))?;
                snapshot.validate(source, &read_blob(store, snapshot.source)?.0)?;
                witnesses.push(snapshot);
            }
            validate_quotations(store, witnesses.iter(), history.previous_confirmation(head), summary)
        }
        ReviewJournalEntry::Restart { group, basis_digest, decision } => {
            let Some(ReviewJournalEntry::Questions { group: original, summary, .. }) =
                event.parents.first().and_then(|id| history.reviews.get(id))
            else {
                return Err(invalid("review restart must follow a question receipt"));
            };
            if event.parents.len() != 1 || event.bodies.len() != 1
                || original != group || *basis_digest != summary.basis_digest
                || event.target != journal_target(group, *basis_digest)
                || decision.canonical() != *decision
                || validate_answers(&summary.questions(group)?, &decision.author, &decision.answers)?.is_none()
            {
                return Err(invalid("invalid review restart"));
            }
            Ok(())
        }
    }
}

pub(in crate::correspondence) fn validate_confirmation_review(
    store: &Store, group: &GroupRevision, confirmation: &Confirmation,
    snapshots: &BTreeMap<UnitKey, StatementSnapshot>, previous: Option<&State>,
    entries: &BTreeMap<ObjectId, ReviewJournalEntry>,
) -> Result<()> {
    let Some(review) = &confirmation.review else { return Ok(()); };
    if confirmation.mechanical.is_some() || review.evidence() != confirmation.evidence {
        return Err(invalid("confirmation has inconsistent review provenance"));
    }
    match review {
        ReviewEvidence::Model { summary } => {
            validate_summary(group, &confirmation.basis, summary)?;
            if summary.verdict != Verdict::Match {
                return Err(invalid("model confirmation requires all obligations to match"));
            }
            validate_quotations(store, snapshots.values(), previous, summary)
        }
        ReviewEvidence::Author { questions, decision } => {
            let Some(ReviewJournalEntry::Questions { group: original, basis, summary }) = entries.get(questions)
            else {
                return Err(invalid("author confirmation refers to missing questions"));
            };
            if original != &group.group_id || **basis != confirmation.basis
                || decision.canonical() != *decision
                || validate_answers(&summary.questions(original)?, &decision.author, &decision.answers)?.is_some()
            {
                return Err(invalid("invalid author confirmation"));
            }
            validate_quotations(store, snapshots.values(), previous, summary)
        }
    }
}

fn read_typed_body(store: &Store, inventory: &Inventory, id: ObjectId) -> Result<crate::Body> {
    let Record::Body(body) = store.read(id)? else { return Err(invalid("missing review journal body")); };
    if !inventory.is_schema(id) {
        return Err(invalid("expected a typed review journal body"));
    }
    Ok(body)
}

fn validate_summary(group: &GroupRevision, basis: &ReviewBasis, summary: &ReviewSummary) -> Result<()> {
    summary.validate()?;
    if digest(basis)? != summary.basis_digest || basis.context.ruleset != summary.task_policy.ruleset {
        return Err(invalid("review summary basis or ruleset differs"));
    }
    let sides: Vec<_> = group.sides.values().collect();
    let mut count = 0;
    for (i, left) in sides.iter().enumerate() {
        for right in sides.iter().skip(i + 1) {
            count += 1;
            let members: BTreeSet<_> = left.members.keys().chain(right.members.keys()).cloned().collect();
            if summary.obligations.get(&format!("compare-{count}")).map(|item| &item.members) != Some(&members) {
                return Err(invalid("review summary does not cover the expected side pair"));
            }
        }
    }
    if count != summary.obligations.len() {
        return Err(invalid("review summary contains unexpected obligations"));
    }
    Ok(())
}

fn validate_quotations<'a>(
    store: &Store, snapshots: impl Iterator<Item = &'a StatementSnapshot>, previous: Option<&'a State>,
    summary: &ReviewSummary,
) -> Result<()> {
    let mut by_id = BTreeMap::new();
    for snapshot in snapshots.chain(previous.into_iter().flat_map(|state| state.snapshots.values())) {
        by_id.insert(schema::encode(snapshot)?.0, snapshot);
    }
    for quote in summary.obligations.values().flat_map(|result| &result.evidence) {
        let snapshot = by_id.get(&quote.snapshot).ok_or_else(|| invalid("review quotation references an unknown snapshot"))?;
        let raw = read_blob(store, snapshot.source)?.0;
        let spans = if snapshot.fragments.is_empty() { std::slice::from_ref(&snapshot.span) } else { &snapshot.fragments };
        let mut offset = 0;
        let mut matching = false;
        for span in spans {
            if span.path == quote.source.path && span.file_hash == quote.source.file_hash
                && span.start <= quote.source.start && quote.source.end <= span.end
            {
                let start = offset + (quote.source.start - span.start) as usize;
                let end = offset + (quote.source.end - span.start) as usize;
                matching |= raw.get(start..end) == Some(quote.text.as_str());
            }
            offset += (span.end - span.start) as usize;
        }
        if !matching {
            return Err(invalid("review quotation does not match its captured source"));
        }
    }
    Ok(())
}
