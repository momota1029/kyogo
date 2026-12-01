//! Versioned model review and author questions over guarded source observations.

mod journal;
mod request;
mod response;
mod wire;

pub use journal::{AuthorDecision, ReviewEvidence, ReviewJournalEntry};
pub use request::{GlossaryV1, ReviewBlock, ReviewOptions, ReviewPlan, SymbolTableV1};
pub use response::{ModelAttribution, ModelFailure, ReviewModel, ReviewSummary, ReviewedObligation};
pub use wire::*;

pub(super) use journal::{read_journal, validate_confirmation_review, validate_journal};

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{Error, EventKind, ObjectId, Result, schema::invalid};
use super::{
    Correspondence, ReviewBasis, ReviewContext, ReviewObservation, Staged, UnitKey, basis,
    history::{History, State, validate_shared}, model::validate_id, single_head,
    synthetic::{Capture, Observation}, target,
};
use journal::journal_target;
use request::validate_request;
use response::{validate_answers, validate_response};

/// Result of applying a response or an author decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReviewApplication {
    Confirmed { receipt: ObjectId },
    Questions { receipt: ObjectId, questions: Vec<AuthorQuestionV1> },
    Reobserve { receipt: ObjectId, changes: BTreeSet<AuthorAction> },
}

/// Local execution can finish at planning or apply a validated response.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelRun {
    Plan { plan: ReviewPlan },
    Applied { application: ReviewApplication },
}

#[derive(Debug, thiserror::Error)]
pub enum ModelRunError {
    #[error(transparent)]
    Review(#[from] Error),
    #[error(transparent)]
    Runtime(#[from] ModelFailure),
}

/// A review over local observation inputs and a fixed task policy.
pub struct ReviewSession<'a> {
    domain: &'a Correspondence<'a>,
    group: &'a str,
    observation: ReviewObservation<'a>,
    context: &'a ReviewContext,
    options: &'a ReviewOptions,
}

struct Observed<'a> {
    state: &'a State,
    basis: ReviewBasis,
    capture: Capture,
    units: BTreeSet<UnitKey>,
}

impl Correspondence<'_> {
    pub fn review<'a>(
        &'a self, group: &'a str, observation: ReviewObservation<'a>,
        context: &'a ReviewContext, options: &'a ReviewOptions,
    ) -> ReviewSession<'a> {
        ReviewSession { domain: self, group, observation, context, options }
    }

    /// Replays unresolved responses and recorded requests to reobserve.
    pub fn review_history(&self) -> Result<BTreeMap<ObjectId, ReviewJournalEntry>> {
        Ok(History::read(self.store)?.reviews)
    }
}

impl ReviewSession<'_> {
    /// Reobserves the current group and decides whether a model request is needed.
    pub fn prepare(&self) -> Result<ReviewPlan> {
        let history = History::read(self.domain.store)?;
        self.plan_current(&history)
    }

    /// Runs a local adapter only when planning leaves an open comparison.
    /// The response is applied after fresh observation.
    pub fn run_model(
        &self, operation: &str, model: &(impl ReviewModel + ?Sized),
    ) -> std::result::Result<ModelRun, ModelRunError> {
        validate_id("operation", operation)?;
        let attribution = || ModelAttribution::Adapter { provider: model.provider().into(), model: model.model().into() };
        let history = History::read(self.domain.store)?;
        if let Some(receipt) = history.inventory.operation(operation) {
            return Ok(ModelRun::Applied {
                application: self.retry_model(&history, operation, receipt, &attribution())?,
            });
        }
        let plan = self.plan_current(&history)?;
        let ReviewPlan::Request { request } = plan else { return Ok(ModelRun::Plan { plan }); };
        let attribution = attribution();
        attribution.validate()?;
        let response = ReviewResponseV1::from_json(&model.check(&request)?)?;
        Ok(ModelRun::Applied { application: self.apply(operation, &request, &response, attribution)? })
    }

    /// Imports an offline response. The supplied model name is an unverified claim.
    pub fn import_response(
        &self, operation: &str, request: &ReviewRequestV1, response: &ReviewResponseV1,
        importer: &str, claimed_model: Option<&str>,
    ) -> Result<ReviewApplication> {
        self.apply(operation, request, response, ModelAttribution::Imported {
            importer: importer.into(), claimed_model: claimed_model.map(str::to_owned),
        })
    }

    fn apply(
        &self, operation: &str, request: &ReviewRequestV1, response: &ReviewResponseV1, attribution: ModelAttribution,
    ) -> Result<ReviewApplication> {
        validate_id("operation", operation)?;
        validate_request(request)?;
        let summary = validate_response(request, response, attribution)?;
        let history = History::read(self.domain.store)?;
        let group_target = target(self.group)?;
        let current = single_head(self.group, &history.inventory.heads(&group_target))?;
        let expected = single_head(self.group, &request.basis.heads)?;
        let review = ReviewEvidence::Model { summary: summary.clone() };
        if let Some(id) = history.inventory.operation(operation) {
            let confirmed = history.states.get(&id).and_then(|state| state.head.confirmation.as_ref())
                .is_some_and(|confirmation| confirmation.basis == request.basis && confirmation.review.as_ref() == Some(&review));
            let questioned = matches!(history.reviews.get(&id), Some(ReviewJournalEntry::Questions {
                group, basis, summary: previous,
            }) if group == self.group && **basis == request.basis && *previous == summary);
            if !confirmed && !questioned {
                return Err(Error::OperationReuse(operation.into()));
            }
        }
        let current_confirmation = history.states[&current].head.confirmation.as_ref();
        let existing = current_confirmation.filter(|confirmation| {
            confirmation.basis == request.basis && confirmation.review.as_ref() == Some(&review)
        });
        if current != expected && existing.is_none() {
            return Err(self.stale());
        }
        let observed = self.observe(&history, expected, Some(&request.basis))?;
        let ReviewPlan::Request { request: regenerated } = self.plan_observed(&history, expected, &observed)? else {
            return Err(invalid("this observation does not need a model response"));
        };
        if *regenerated != *request {
            return Err(self.stale());
        }

        if existing.is_some() {
            require_operation(&history, operation, Some(current))?;
            return Ok(ReviewApplication::Confirmed { receipt: current });
        }
        let journal = journal_target(self.group, request.basis_digest);
        let journal_heads = history.inventory.heads(&journal);
        if let Some(receipt) = one_journal_head(&journal, &journal_heads)?
            && let ReviewJournalEntry::Questions { summary: prior, .. } = &history.reviews[&receipt]
            && *prior == summary
        {
            require_operation(&history, operation, Some(receipt))?;
            return self.question_result(receipt, prior);
        }
        require_operation(&history, operation, None)?;
        if !journal_heads.is_empty() {
            return Err(invalid("this observation already has a response or requires re-observation"));
        }
        if summary.verdict == Verdict::Match {
            self.confirm(operation, observed, review, journal, BTreeSet::new())
        } else {
            let entry = ReviewJournalEntry::Questions {
                group: self.group.into(), basis: Box::new(observed.basis.clone()), summary: summary.clone(),
            };
            let mut records = Staged::default();
            records.add(&entry)?;
            let cited: BTreeSet<_> = summary.obligations.values()
                .flat_map(|item| item.evidence.iter().map(|quote| quote.snapshot)).collect();
            for unit in &observed.units {
                let Observation::Found(found) = &observed.capture.observations[unit] else { unreachable!() };
                if cited.contains(&crate::schema::encode(&found.snapshot)?.0) {
                    records.add(&found.snapshot)?;
                    records.blob(found.snapshot.source, &found.raw);
                }
            }
            let receipt = self.append(operation, journal, &observed.basis, &BTreeSet::new(), records)?;
            self.question_result(receipt, &summary)
        }
    }

    /// Records author decisions against the journal receipt and its current observation.
    /// Changes close the review and require a fresh observation.
    pub fn answer(
        &self, operation: &str, questions: ObjectId, decision: &AuthorDecision,
    ) -> Result<ReviewApplication> {
        validate_id("operation", operation)?;
        let history = History::read(self.domain.store)?;
        let Some(ReviewJournalEntry::Questions { group, basis, summary }) = history.reviews.get(&questions) else {
            return Err(invalid("expected a published question receipt"));
        };
        if group != self.group {
            return Err(self.stale());
        }
        let decision = decision.canonical();
        let restart = validate_answers(&summary.questions(group)?, &decision.author, &decision.answers)?.is_some();
        let review = ReviewEvidence::Author { questions, decision: decision.clone() };
        let audit = journal_target(group, summary.basis_digest);
        if let Some(id) = history.inventory.operation(operation) {
            let confirmed = history.states.get(&id).and_then(|state| state.head.confirmation.as_ref())
                .is_some_and(|confirmation| confirmation.review.as_ref() == Some(&review));
            let restarted = matches!(history.reviews.get(&id), Some(ReviewJournalEntry::Restart {
                group: previous_group, basis_digest, decision: previous,
            }) if previous_group == group && basis_digest == &summary.basis_digest && previous == &decision
                && history.inventory.events()[&id].parents == [questions].into());
            if !confirmed && !restarted {
                return Err(Error::OperationReuse(operation.into()));
            }
        }
        let journal_heads = history.inventory.heads(&audit);
        let journal_head = one_journal_head(&audit, &journal_heads)?.ok_or_else(|| self.stale())?;
        let current = single_head(group, &history.inventory.heads(&target(group)?))?;
        let expected = single_head(group, &basis.heads)?;
        let existing = history.states[&current].head.confirmation.as_ref().is_some_and(|confirmation| {
            confirmation.basis == **basis && confirmation.review.as_ref() == Some(&review)
        });
        if current != expected && !existing {
            return Err(self.stale());
        }
        let observed = self.observe(&history, expected, Some(basis))?;
        if summary.request_id != request::request_id(self.group, summary.basis_digest, self.options)? {
            return Err(self.stale());
        }

        if existing && journal_head == questions {
            require_operation(&history, operation, Some(current))?;
            return Ok(ReviewApplication::Confirmed { receipt: current });
        }
        if journal_head != questions {
            if let ReviewJournalEntry::Restart { decision: prior, .. } = &history.reviews[&journal_head]
                && prior == &decision
            {
                require_operation(&history, operation, Some(journal_head))?;
                return Ok(restart_result(journal_head, &decision));
            }
            return Err(self.stale());
        }
        require_operation(&history, operation, None)?;
        if restart {
            let entry = ReviewJournalEntry::Restart {
                group: group.clone(), basis_digest: summary.basis_digest, decision: decision.clone(),
            };
            let mut records = Staged::default();
            records.add(&entry)?;
            let receipt = self.append(operation, audit, &observed.basis, &journal_heads, records)?;
            Ok(restart_result(receipt, &decision))
        } else {
            self.confirm(operation, observed, review, audit, journal_heads)
        }
    }

    fn plan_current(&self, history: &History) -> Result<ReviewPlan> {
        let receipt = single_head(self.group, &history.inventory.heads(&target(self.group)?))?;
        let observed = self.observe(history, receipt, None)?;
        let basis_digest = digest(&observed.basis)?;
        let journal = journal_target(self.group, basis_digest);
        if let Some(id) = one_journal_head(&journal, &history.inventory.heads(&journal))? {
            return Ok(match &history.reviews[&id] {
                ReviewJournalEntry::Questions { summary, .. } => {
                    if summary.request_id != request::request_id(self.group, basis_digest, self.options)? {
                        return Err(self.stale());
                    }
                    ReviewPlan::AwaitingAuthor { receipt: id, questions: summary.questions(self.group)? }
                },
                ReviewJournalEntry::Restart { .. } => ReviewPlan::Blocked { reason: ReviewBlock::Reobserve },
            });
        }
        self.plan_observed(history, receipt, &observed)
    }

    fn plan_observed(&self, history: &History, receipt: ObjectId, observed: &Observed<'_>) -> Result<ReviewPlan> {
        let claims = observed.units.iter().map(|unit| {
            let Observation::Found(found) = &observed.capture.observations[unit] else { unreachable!() };
            (unit.clone(), (&found.snapshot, found.raw.0.as_str()))
        }).collect();
        request::plan(self.domain.store, observed.state, history.previous_confirmation(receipt),
            observed.basis.clone(), &claims, self.options, !matches!(self.observation, ReviewObservation::Synthetic(_)))
    }

    fn observe<'a>(&self, history: &'a History, receipt: ObjectId, expected: Option<&ReviewBasis>) -> Result<Observed<'a>> {
        let group_target = target(self.group)?;
        let state = history.state(self.group, receipt)?;
        if state.head.revision.retired {
            return Err(invalid("cannot review a retired group"));
        }
        if self.context.shared_heads.keys().any(|target| target.starts_with("review/")) {
            return Err(invalid("review journals cannot be shared review inputs"));
        }
        validate_shared(self.domain.store, &history.inventory, self.context, &group_target)?;
        if self.context.shared_heads.iter().any(|(target, expected)| {
            history.inventory.heads(target) != *expected
        }) {
            return Err(self.stale());
        }
        let capture = self.observation.capture(&state.head.revision)?;
        let basis = basis(state, [receipt].into(), self.context, &capture);
        if expected.is_some_and(|expected| *expected != basis) {
            return Err(self.stale());
        }
        let units = capture.group_closure(&state.head.revision).map_err(|unit| Error::IncompleteObservation {
            group: self.group.into(), artifact: unit.artifact, unit: unit.unit,
        })?;
        Ok(Observed { state, basis, capture, units })
    }

    fn confirm(
        &self, operation: &str, observed: Observed<'_>, review: ReviewEvidence,
        journal: String, journal_heads: BTreeSet<ObjectId>,
    ) -> Result<ReviewApplication> {
        let receipt = self.domain.publish_confirmation(operation, &observed.state.head.revision,
            observed.basis, review.evidence(), None, Some(review), &observed.capture, observed.units,
            [(journal, journal_heads)].into())?;
        Ok(ReviewApplication::Confirmed { receipt })
    }

    fn append(
        &self, operation: &str, journal: String, basis: &ReviewBasis, parents: &BTreeSet<ObjectId>,
        records: Staged,
    ) -> Result<ObjectId> {
        let mut guards = basis.context.shared_heads.clone();
        guards.insert(target(self.group)?, basis.heads.clone());
        self.domain.publish_target(operation, journal, EventKind::Update, parents, records, guards)
    }

    fn retry_model(
        &self, history: &History, operation: &str, receipt: ObjectId, attribution: &ModelAttribution,
    ) -> Result<ReviewApplication> {
        let group_heads = history.inventory.heads(&target(self.group)?);
        if let Some(ReviewEvidence::Model { summary }) = history.states.get(&receipt)
            .filter(|state| state.head.revision.group_id == self.group)
            .and_then(|state| state.head.confirmation.as_ref()).and_then(|confirmation| confirmation.review.as_ref())
        {
            let confirmation = history.states[&receipt].head.confirmation.as_ref().unwrap();
            self.check_retry(operation, summary, attribution)?;
            if group_heads != [receipt].into() {
                return Err(self.stale());
            }
            self.observe_same(history, &confirmation.basis)?;
            return Ok(ReviewApplication::Confirmed { receipt });
        }
        if let Some(ReviewJournalEntry::Questions { group, basis, summary }) = history.reviews.get(&receipt)
            && group == self.group
        {
            self.check_retry(operation, summary, attribution)?;
            if group_heads != basis.heads
                || history.inventory.heads(&journal_target(group, summary.basis_digest)) != [receipt].into()
            {
                return Err(self.stale());
            }
            self.observe_same(history, basis)?;
            return self.question_result(receipt, summary);
        }
        Err(Error::OperationReuse(operation.into()))
    }

    fn check_retry(&self, operation: &str, summary: &ReviewSummary, attribution: &ModelAttribution) -> Result<()> {
        if summary.attribution != *attribution
            || summary.request_id != request::request_id(self.group, summary.basis_digest, self.options)?
        {
            return Err(Error::OperationReuse(operation.into()));
        }
        Ok(())
    }

    fn observe_same(&self, history: &History, expected: &ReviewBasis) -> Result<()> {
        self.observe(history, single_head(self.group, &expected.heads)?, Some(expected))?;
        Ok(())
    }

    fn question_result(&self, receipt: ObjectId, summary: &ReviewSummary) -> Result<ReviewApplication> {
        Ok(ReviewApplication::Questions { receipt, questions: summary.questions(self.group)? })
    }

    fn stale(&self) -> Error {
        Error::StaleBasis(self.group.into())
    }
}

fn restart_result(receipt: ObjectId, decision: &AuthorDecision) -> ReviewApplication {
    let changes = decision.answers.iter().map(|answer| answer.chosen_action)
        .filter(|&action| action != AuthorAction::ConfirmCorrespondence).collect();
    ReviewApplication::Reobserve { receipt, changes }
}

fn one_journal_head(journal: &str, heads: &BTreeSet<ObjectId>) -> Result<Option<ObjectId>> {
    if heads.len() > 1 {
        return Err(Error::GroupConflict { group: journal.into(), heads: heads.clone() });
    }
    Ok(heads.first().copied())
}

fn require_operation(history: &History, operation: &str, allowed: Option<ObjectId>) -> Result<()> {
    if history.inventory.operation(operation).is_some_and(|id| Some(id) != allowed) {
        return Err(Error::OperationReuse(operation.into()));
    }
    Ok(())
}
