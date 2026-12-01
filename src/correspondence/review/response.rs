use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{Error, ObjectId, Result, schema::{canonical_json, invalid}};
use super::wire::*;

/// Attribution supplied by the local execution or import boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelAttribution {
    Adapter { provider: String, model: String },
    Imported { importer: String, claimed_model: Option<String> },
}

impl ModelAttribution {
    pub(super) fn validate(&self) -> Result<()> {
        match self {
            Self::Adapter { provider, model } => {
                validate_text("provider", provider, 256)?;
                validate_text("model", model, 256)
            }
            Self::Imported { importer, claimed_model } => {
                validate_text("importer", importer, 256)?;
                if let Some(model) = claimed_model {
                    validate_text("claimed model", model, 256)?;
                }
                Ok(())
            }
        }
    }

    pub(super) fn actor(&self) -> String {
        match self {
            Self::Adapter { provider, model } => format!("{provider}/{model}"),
            Self::Imported { importer, .. } => importer.clone(),
        }
    }
}

/// Runtime adapter boundary. Responses and attribution travel through separate methods.
pub trait ReviewModel {
    fn provider(&self) -> &str;
    fn model(&self) -> &str;
    fn check(&self, request: &ReviewRequestV1) -> std::result::Result<Vec<u8>, ModelFailure>;
}

/// Runtime failures leave the request eligible for retry.
#[derive(Debug, thiserror::Error)]
pub enum ModelFailure {
    #[error("model review timed out")]
    Timeout,
    #[error("model review is unavailable: {0}")]
    Unavailable(String),
}

/// Validated evidence persisted with the outcome of a review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSummary {
    pub request_id: ObjectId,
    pub basis_digest: ObjectId,
    pub payload_digest: ObjectId,
    pub response_digest: ObjectId,
    pub task_policy: TaskPolicy,
    pub attribution: ModelAttribution,
    pub verdict: Verdict,
    pub obligations: BTreeMap<String, ReviewedObligation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedObligation {
    pub members: BTreeSet<String>,
    pub verdict: Verdict,
    pub reason_code: String,
    pub rationale: String,
    pub evidence: Vec<Quotation>,
    pub query: Option<Query>,
}

impl ReviewSummary {
    pub(super) fn validate(&self) -> Result<()> {
        self.attribution.validate()?;
        self.task_policy.validate()?;
        if self.obligations.is_empty() || self.obligations.len() > MAX_RESULTS
            || self.obligations.values().map(|item| item.verdict).max() != Some(self.verdict)
            || canonical_json(self)?.len() > MAX_REQUEST_BYTES
        {
            return Err(invalid("invalid review summary size or verdict"));
        }
        for item in self.obligations.values() {
            validate_result(item.verdict, &item.reason_code, &item.rationale, item.query.as_ref())?;
            if item.members.is_empty() || item.evidence.is_empty() || item.evidence.len() > 32
                || item.evidence.iter().any(|quote| {
                    quote.text.is_empty()
                        || quote.source.end.checked_sub(quote.source.start) != Some(quote.text.len() as u64)
                })
            {
                return Err(invalid("invalid review summary evidence"));
            }
        }
        Ok(())
    }

    pub(super) fn questions(&self, group: &str) -> Result<Vec<AuthorQuestionV1>> {
        self.obligations.iter().filter_map(|(id, result)| result.query.as_ref().map(|query| {
            Ok(AuthorQuestionV1 {
                schema: QUESTION_SCHEMA.into(),
                question_id: digest(&(QUESTION_SCHEMA, self.request_id, self.response_digest, id))?,
                group: group.into(),
                request_id: self.request_id,
                basis_digest: self.basis_digest,
                obligation: id.clone(),
                members: result.members.clone(),
                verdict: result.verdict,
                reason_code: result.reason_code.clone(),
                rationale: result.rationale.clone(),
                evidence: result.evidence.clone(),
                query: query.clone(),
            })
        })).collect()
    }
}

impl TaskPolicy {
    pub(super) fn validate(&self) -> Result<()> {
        validate_text("ruleset", &self.ruleset, 256)?;
        validate_text("prompt revision", &self.prompt_revision, 256)?;
        validate_text("comparison language", &self.comparison_language, 64)
    }
}

fn validate_result(verdict: Verdict, reason: &str, rationale: &str, query: Option<&Query>) -> Result<()> {
    super::super::model::validate_id("reason code", reason)?;
    validate_text("reason code", reason, 64)?;
    validate_text("rationale", rationale, 4096)?;
    match (verdict, query) {
        (Verdict::Match, None) => Ok(()),
        (Verdict::Mismatch | Verdict::Uncertain, Some(query)) => {
            validate_text("question prompt", &query.prompt, 2048)?;
            let actions: BTreeSet<_> = query.choices.iter().map(|choice| choice.action).collect();
            if query.choices.len() < 2 || actions.len() != query.choices.len() {
                return Err(invalid("question requires two or more distinct actions"));
            }
            for choice in &query.choices {
                validate_text("choice label", &choice.label, 256)?;
            }
            Ok(())
        }
        _ => Err(invalid("only outstanding obligations require a question")),
    }
}

pub(super) fn validate_response(
    request: &ReviewRequestV1, response: &ReviewResponseV1, attribution: ModelAttribution,
) -> Result<ReviewSummary> {
    if response.schema != RESPONSE_SCHEMA {
        return Err(Error::unsupported("review response schema", &response.schema));
    }
    if response.request_id != request.request_id || response.basis_digest != request.basis_digest
        || response.payload_digest != request.payload_digest
    {
        return Err(invalid("review response does not bind to the request ID and digests"));
    }
    if canonical_json(response)?.len() > MAX_RESPONSE_BYTES
        || response.obligations.keys().ne(request.obligations.keys())
    {
        return Err(invalid("review response must cover exactly the requested obligations within the byte limit"));
    }
    let mut obligations = BTreeMap::new();
    let mut quote_bytes = 0usize;
    for (id, result) in &response.obligations {
        let obligation = &request.obligations[id];
        if result.covered_members != obligation.members {
            return Err(invalid(format!("incorrect member coverage for obligation {id}")));
        }
        validate_result(result.verdict, &result.reason_code, &result.rationale, result.question.as_ref())?;
        let distinct: BTreeSet<_> = result.evidence.iter().collect();
        if distinct.is_empty() || distinct.len() != result.evidence.len() || distinct.len() > 32 {
            return Err(invalid(format!("invalid evidence count for obligation {id}")));
        }
        let mut evidence = Vec::new();
        for citation in &result.evidence {
            let excerpt = request.excerpts.get(&citation.excerpt).filter(|_| obligation.excerpts.contains(&citation.excerpt))
                .ok_or_else(|| invalid(format!("unrelated evidence for obligation {id}")))?;
            let (start, end) = citation.relative_byte_range.unwrap_or((0, excerpt.text.len()));
            let text = excerpt.text.get(start..end).filter(|text| !text.is_empty())
                .ok_or_else(|| invalid(format!("invalid UTF-8 evidence range for obligation {id}")))?;
            quote_bytes = quote_bytes.saturating_add(text.len());
            if quote_bytes > MAX_REQUEST_BYTES {
                return Err(invalid("rendered review evidence exceeds the byte limit"));
            }
            let mut source = excerpt.source.clone();
            source.end = source.start.checked_add(end as u64)
                .filter(|&offset| offset <= excerpt.source.end)
                .ok_or_else(|| invalid(format!("evidence exceeds source span for obligation {id}")))?;
            source.start += start as u64;
            evidence.push(Quotation { snapshot: excerpt.snapshot, source, text: text.into() });
        }
        obligations.insert(id.clone(), ReviewedObligation {
            members: result.covered_members.clone(),
            verdict: result.verdict,
            reason_code: result.reason_code.clone(),
            rationale: result.rationale.clone(),
            evidence,
            query: result.question.clone(),
        });
    }
    let summary = ReviewSummary {
        request_id: request.request_id,
        basis_digest: request.basis_digest,
        payload_digest: request.payload_digest,
        response_digest: digest(response)?,
        task_policy: request.task_policy.clone(),
        attribution,
        verdict: response.verdict,
        obligations,
    };
    summary.validate()?;
    Ok(summary)
}

pub(super) fn validate_answers(
    questions: &[AuthorQuestionV1], author: &str, answers: &[AuthorAnswerV1],
) -> Result<Option<AuthorAction>> {
    validate_text("author", author, 256)?;
    if answers.is_empty() || answers.len() > questions.len() || canonical_json(&answers)?.len() > MAX_RESPONSE_BYTES {
        return Err(invalid("provide between one and all outstanding author answers"));
    }
    let mut seen = BTreeSet::new();
    let mut restart = None;
    for answer in answers {
        if answer.schema != ANSWER_SCHEMA {
            return Err(Error::unsupported("author answer schema", &answer.schema));
        }
        validate_text("answer rationale", &answer.rationale, 4096)?;
        let expected = &questions[0];
        if answer.request_id != expected.request_id || answer.basis_digest != expected.basis_digest {
            return Err(Error::StaleBasis(expected.group.clone()));
        }
        let question = questions.iter().find(|question| question.question_id == answer.question_id)
            .ok_or_else(|| invalid("author answer refers to an unknown question"))?;
        if !seen.insert(answer.question_id)
            || !question.query.choices.iter().any(|choice| choice.action == answer.chosen_action)
        {
            return Err(invalid("duplicate answer or action was not offered"));
        }
        if answer.chosen_action != AuthorAction::ConfirmCorrespondence {
            restart.get_or_insert(answer.chosen_action);
        }
    }
    if restart.is_none() && answers.len() != questions.len() {
        return Err(invalid("confirmation requires an author answer for every outstanding question"));
    }
    Ok(restart)
}
