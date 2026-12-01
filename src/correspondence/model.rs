use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{BodyKind, ObjectId, Result, schema::{Payload, invalid}};
use super::rename::{MechanicalEvidence, ResolvedClaim};

/// Stable source identity within an artifact. Locators are observation attributes.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UnitKey {
    pub artifact: String,
    pub unit: String,
}

impl UnitKey {
    pub(crate) fn validate(&self) -> Result<()> {
        validate_id("artifact", &self.artifact)?;
        validate_id("unit", &self.unit)
    }
}

/// The role a source unit plays in one group.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub unit: UnitKey,
    pub role: String,
    pub scope: String,
    pub ordinal: Option<u32>,
}

/// Artifact family, even when the observations came from a synthetic adapter.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Tex,
    Lean,
}

/// A document or package and its members in a correspondence group.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Side {
    pub artifact: String,
    pub kind: ArtifactKind,
    pub language: Option<String>,
    pub members: BTreeMap<String, Member>,
}

/// Complete membership at one revision. No side has precedence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRevision {
    pub group_id: String,
    pub retired: bool,
    pub sides: BTreeMap<String, Side>,
}

impl Payload for GroupRevision {
    const KIND: BodyKind = BodyKind::Group;
}

impl GroupRevision {
    pub(crate) fn validate(&self) -> Result<()> {
        validate_id("group", &self.group_id)?;
        if self.sides.len() < 2 {
            return Err(invalid("a group must have at least two sides"));
        }
        let mut artifacts = BTreeSet::new();
        let mut member_ids = BTreeSet::new();
        for (side_id, side) in &self.sides {
            validate_id("side", side_id)?;
            validate_id("artifact", &side.artifact)?;
            if side.members.is_empty() || !artifacts.insert(&side.artifact) {
                return Err(invalid(format!("empty side or repeated artifact at {side_id}")));
            }
            if let Some(language) = &side.language {
                validate_id("language", language)?;
            }
            let mut scopes = BTreeSet::new();
            let mut ordinals = BTreeSet::new();
            for (id, member) in &side.members {
                validate_id("member", id)?;
                member.unit.validate()?;
                if member.unit.artifact != side.artifact
                    || member.role.is_empty()
                    || member.scope.is_empty()
                    || !member_ids.insert(id)
                    || !scopes.insert((&member.unit, &member.scope))
                    || member.ordinal.is_some_and(|ordinal| !ordinals.insert(ordinal))
                {
                    return Err(invalid(format!("invalid or duplicate member {id} on side {side_id}")));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn members(&self) -> impl Iterator<Item = (&String, &String, &Member)> {
        self.sides.iter().flat_map(|(side, content)| {
            content.members.iter().map(move |(id, member)| (side, id, member))
        })
    }
}

pub(crate) fn validate_id(kind: &str, value: &str) -> Result<()> {
    if !value.is_empty() && value.len() <= 128
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && value != "." && value != ".."
    {
        Ok(())
    } else {
        Err(invalid(format!("invalid {kind} ID: {value:?}")))
    }
}

pub(crate) fn validate_path(path: &str) -> Result<()> {
    if !path.contains(['\\', ':', '\0']) && path.split('/').all(|part| {
        !part.is_empty() && part != "." && part != ".."
    }) {
        Ok(())
    } else {
        Err(invalid(format!("invalid repository-relative source path: {path:?}")))
    }
}

/// Versions that determine synthetic observation and normalization behavior.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterProfile {
    pub extractor: String,
    pub normalizer: String,
    pub configuration: String,
    pub toolchain: String,
}

impl AdapterProfile {
    pub(crate) fn validate(&self) -> Result<()> {
        if [&self.extractor, &self.normalizer, &self.configuration, &self.toolchain]
            .into_iter().any(String::is_empty)
        {
            return Err(invalid("adapter profile versions must be nonempty"));
        }
        Ok(())
    }
}

/// Captured source contents by repository-relative path, with optional Git provenance.
/// File hashes are SHA-256 of the raw file bytes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBasis {
    pub files: BTreeMap<String, ObjectId>,
    pub git: Option<String>,
    pub profile: AdapterProfile,
}

impl SourceBasis {
    pub(crate) fn validate(&self) -> Result<()> {
        self.profile.validate()?;
        self.files.keys().try_for_each(|path| validate_path(path))
    }
}

/// Half-open UTF-8 byte range in a file in the source basis.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSpan {
    pub path: String,
    pub file_hash: ObjectId,
    pub start: u64,
    pub end: u64,
}

/// Independent proof observation supplied by the fixture.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofCheck {
    Passed,
    Failed,
    Unknown,
}

/// Immutable statement and proof observation, with raw text in a shared blob.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StatementSnapshot {
    pub unit: UnitKey,
    pub locator: String,
    pub source: ObjectId,
    pub excerpt: String,
    /// The first range for a fragmented claim, or the full range for a single slice.
    pub span: SourceSpan,
    /// All ranges in original traversal order when the claim has more than one slice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fragments: Vec<SourceSpan>,
    pub normalized: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_claim: Option<ResolvedClaim>,
    pub references: BTreeMap<String, UnitKey>,
    pub dependencies: BTreeSet<UnitKey>,
    pub proof_fingerprint: Option<String>,
    pub proof_check: Option<ProofCheck>,
}

impl Payload for StatementSnapshot {
    const KIND: BodyKind = BodyKind::Snapshot;

    fn blobs(&self) -> BTreeSet<ObjectId> {
        [self.source].into()
    }
}

impl StatementSnapshot {
    pub(crate) fn edges(&self) -> impl Iterator<Item = &UnitKey> {
        self.dependencies.iter().chain(self.references.values())
    }

    pub(crate) fn validate(&self, basis: &SourceBasis, raw: &str) -> Result<()> {
        self.unit.validate()?;
        let spans = if self.fragments.is_empty() {
            std::slice::from_ref(&self.span)
        } else {
            if self.fragments.len() < 2 || self.fragments.first() != Some(&self.span) {
                return Err(invalid(format!("invalid fragments for {:?}", self.unit)));
            }
            &self.fragments
        };
        let mut remainder = raw;
        for span in spans {
            validate_path(&span.path)?;
            let length = span.end.checked_sub(span.start).and_then(|length| usize::try_from(length).ok());
            let Some((slice, rest)) = length.and_then(|length| remainder.split_at_checked(length)) else {
                return Err(invalid(format!("invalid source range for {:?}", self.unit)));
            };
            if slice.is_empty() || basis.files.get(&span.path) != Some(&span.file_hash) {
                return Err(invalid(format!("invalid source range for {:?}", self.unit)));
            }
            remainder = rest;
        }
        if !remainder.is_empty()
            || self.locator.is_empty()
            || self.normalized.is_empty()
            || self.references.keys().any(String::is_empty)
        {
            return Err(invalid(format!("invalid snapshot for {:?}", self.unit)));
        }
        if let Some(claim) = &self.resolved_claim {
            claim.validate(raw)?;
        }
        self.edges().try_for_each(UnitKey::validate)
    }
}

/// Versioned rules and shared targets to check when confirming a captured observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewContext {
    pub ruleset: String,
    pub symbol_table_revision: Option<ObjectId>,
    pub glossary_revision: Option<ObjectId>,
    pub shared_heads: BTreeMap<String, BTreeSet<ObjectId>>,
}

impl ReviewContext {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.ruleset.is_empty() || self.shared_heads.keys().any(String::is_empty) {
            return Err(invalid("review ruleset and shared targets must be nonempty"));
        }
        Ok(())
    }
}

/// Exact group history, source manifests, and shared inputs captured for a review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewBasis {
    pub heads: BTreeSet<ObjectId>,
    pub group_revision: ObjectId,
    pub last_confirmation: Option<ObjectId>,
    pub source_bases: BTreeMap<String, SourceBasis>,
    pub observation_digest: ObjectId,
    pub context: ReviewContext,
}

/// Who confirmed the group, by what method, and with what evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub method: String,
    pub actor: String,
    pub note: String,
}

/// The origin of a confirmation. Older free-form methods remain readable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationOrigin {
    Human,
    Model,
    Mechanical,
    Other,
}

impl Evidence {
    pub fn origin(&self) -> ConfirmationOrigin {
        match self.method.as_str() {
            "human" | "manual" => ConfirmationOrigin::Human,
            "model" => ConfirmationOrigin::Model,
            "mechanical" => ConfirmationOrigin::Mechanical,
            _ => ConfirmationOrigin::Other,
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.method.is_empty() || self.actor.is_empty() || self.note.is_empty() {
            return Err(invalid("confirmation requires a method, actor, and evidence"));
        }
        Ok(())
    }
}

/// Published confirmation with indexes for members and their full dependency closure.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
    pub basis: ReviewBasis,
    pub evidence: Evidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanical: Option<MechanicalEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<super::review::ReviewEvidence>,
    pub members: BTreeMap<String, ObjectId>,
    pub snapshots: BTreeMap<String, BTreeMap<String, ObjectId>>,
}

impl Payload for Confirmation {
    const KIND: BodyKind = BodyKind::Confirmation;
}

/// Published choice of a revision from the full concurrent parent set.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    pub selected_head: ObjectId,
}

impl Payload for Resolution {
    const KIND: BodyKind = BodyKind::Resolution;
}
