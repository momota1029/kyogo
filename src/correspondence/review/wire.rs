use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{ObjectId, Result, schema::{canonical_json, invalid}};
use super::super::{ArtifactKind, ProofCheck, ReviewBasis, SourceSpan, UnitKey};

pub const MAX_REQUEST_BYTES: usize = 512 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024;
pub const MAX_RESULTS: usize = 256;
pub const REQUEST_SCHEMA: &str = "kyogo.review.request.v1";
pub const RESPONSE_SCHEMA: &str = "kyogo.review.response.v1";
pub const QUESTION_SCHEMA: &str = "kyogo.review.question.v1";
pub const ANSWER_SCHEMA: &str = "kyogo.review.answer.v1";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPolicy {
    pub ruleset: String,
    pub prompt_revision: String,
    pub comparison_language: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewReason {
    FirstReview,
    StatementChange,
    MembershipChange,
    TranslationChange,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRequestV1 {
    pub schema: String,
    pub request_id: ObjectId,
    pub basis: ReviewBasis,
    pub basis_digest: ObjectId,
    pub payload_digest: ObjectId,
    pub reason: ReviewReason,
    pub task_policy: TaskPolicy,
    #[serde(deserialize_with = "unique_map")]
    pub sides: BTreeMap<String, SideInput>,
    #[serde(deserialize_with = "unique_map")]
    pub removed_members: BTreeMap<String, RemovedMember>,
    #[serde(deserialize_with = "unique_map")]
    pub excerpts: BTreeMap<String, Excerpt>,
    #[serde(deserialize_with = "unique_map")]
    pub diffs: BTreeMap<String, ClaimDiff>,
    pub symbols: Vec<ScopedSymbolEntry>,
    pub glossary: Vec<ScopedGlossaryEntry>,
    #[serde(deserialize_with = "unique_map")]
    pub mechanical_checks: BTreeMap<String, MechanicalCheck>,
    #[serde(deserialize_with = "unique_map")]
    pub obligations: BTreeMap<String, Obligation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SideInput {
    pub kind: ArtifactKind,
    pub language: Option<String>,
    #[serde(deserialize_with = "unique_map")]
    pub members: BTreeMap<String, MemberInput>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemovedMember {
    pub side: String,
    pub identity: UnitKey,
    pub previous: SnapshotRef,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemberInput {
    pub role: String,
    pub scope: String,
    pub identity: UnitKey,
    pub previous: Option<SnapshotRef>,
    pub current: SnapshotRef,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRef {
    pub id: ObjectId,
    pub statement: Vec<String>,
    pub normalized_type: Option<String>,
    pub dependencies: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Excerpt {
    pub snapshot: ObjectId,
    pub source: SourceSpan,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    Added,
    Removed,
    StatementChanged,
    DependenciesChanged,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimDiff {
    pub member: String,
    pub old: Vec<String>,
    pub new: Vec<String>,
    pub kind: DiffKind,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedSymbolEntry {
    pub side: String,
    pub namespace: super::super::RenameNamespace,
    pub scope: String,
    pub identity: String,
    pub spelling: String,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedGlossaryEntry {
    pub side: String,
    pub scope: String,
    pub concept: String,
    pub spelling: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MechanicalCheck {
    pub affected: BTreeSet<String>,
    pub evidence: Vec<String>,
    pub outcome: CheckOutcome,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CheckOutcome {
    DependencyClosureComplete,
    RenameNeedsReview { reason: super::super::RenameReviewReason },
    ProofCheck { result: ProofCheck },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Obligation {
    pub members: BTreeSet<String>,
    pub question: String,
    pub excerpts: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Match,
    Uncertain,
    Mismatch,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewResponseV1 {
    pub schema: String,
    pub request_id: ObjectId,
    pub basis_digest: ObjectId,
    pub payload_digest: ObjectId,
    pub verdict: Verdict,
    #[serde(deserialize_with = "unique_map")]
    pub obligations: BTreeMap<String, ObligationResult>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ObligationResult {
    pub verdict: Verdict,
    #[serde(deserialize_with = "unique_set")]
    pub covered_members: BTreeSet<String>,
    pub evidence: Vec<Citation>,
    pub reason_code: String,
    pub rationale: String,
    pub question: Option<Query>,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    pub excerpt: String,
    pub relative_byte_range: Option<(usize, usize)>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub prompt: String,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub action: AuthorAction,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorAction {
    ConfirmCorrespondence,
    ChangeStructure,
    ChangeTable,
    ChangeSource,
}

/// A locally rendered citation with an absolute source range.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Quotation {
    pub snapshot: ObjectId,
    pub source: SourceSpan,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorQuestionV1 {
    pub schema: String,
    pub question_id: ObjectId,
    pub group: String,
    pub request_id: ObjectId,
    pub basis_digest: ObjectId,
    pub obligation: String,
    pub members: BTreeSet<String>,
    pub verdict: Verdict,
    pub reason_code: String,
    pub rationale: String,
    pub evidence: Vec<Quotation>,
    pub query: Query,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorAnswerV1 {
    pub schema: String,
    pub question_id: ObjectId,
    pub request_id: ObjectId,
    pub basis_digest: ObjectId,
    pub chosen_action: AuthorAction,
    pub rationale: String,
}

pub(super) fn digest(value: &impl Serialize) -> Result<ObjectId> {
    Ok(ObjectId::digest(canonical_json(value)?.as_bytes()))
}

pub(super) fn validate_text(label: &str, value: &str, max: usize) -> Result<()> {
    if value.trim().is_empty() || value.len() > max {
        return Err(invalid(format!("{label} must contain 1–{max} bytes of text")));
    }
    Ok(())
}

impl ReviewRequestV1 {
    pub(super) fn compute_payload_digest(&self) -> Result<ObjectId> {
        let mut value = serde_json::to_value(self).map_err(|error| invalid(error.to_string()))?;
        value.as_object_mut().expect("a request is a JSON object").remove("payload_digest");
        digest(&value)
    }
}

impl ReviewResponseV1 {
    /// Decode a bounded response. Duplicate obligation and member IDs are errors.
    pub fn from_json(json: &[u8]) -> Result<Self> {
        if json.len() > MAX_RESPONSE_BYTES {
            return Err(invalid("review response exceeds the byte limit"));
        }
        serde_json::from_slice(json).map_err(|error| invalid(error.to_string()))
    }
}

pub(super) fn unique_map<'de, D, V>(deserializer: D) -> std::result::Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Visitor<V>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map with unique keys")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut entries: A) -> std::result::Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = entries.next_entry::<String, V>()? {
                if map.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate map key"));
                }
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(Visitor(std::marker::PhantomData))
}

pub(super) fn unique_set<'de, D>(deserializer: D) -> std::result::Result<BTreeSet<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let items = Vec::<String>::deserialize(deserializer)?;
    let count = items.len();
    let set: BTreeSet<_> = items.into_iter().collect();
    if set.len() != count {
        return Err(serde::de::Error::custom("duplicate member ID"));
    }
    Ok(set)
}
