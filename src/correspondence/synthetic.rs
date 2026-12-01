use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{Blob, ObjectId, Record, Result, schema::{canonical_json, invalid}};
use super::model::{
    AdapterProfile, ArtifactKind, GroupRevision, ProofCheck, SourceBasis, SourceSpan,
    StatementSnapshot, UnitKey, validate_id, validate_path,
};

/// Synthetic source texts and supplied observations by artifact ID.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyntheticInput {
    pub artifacts: BTreeMap<String, SyntheticArtifact>,
}

/// One synthetic adapter result, including its full source manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyntheticArtifact {
    pub kind: ArtifactKind,
    pub profile: AdapterProfile,
    pub git: Option<String>,
    pub complete: bool,
    pub files: BTreeMap<String, String>,
    pub observations: BTreeMap<String, SyntheticObservation>,
}

/// Outcome for one unit. Units omitted from the map are unobserved.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum SyntheticObservation {
    Found(Box<SyntheticStatement>),
    Missing,
    Ambiguous { diagnostic: String },
    Unsupported { diagnostic: String },
    Failed { diagnostic: String },
}

/// Synthetic statement metadata. The raw statement is taken from the specified byte slice.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyntheticStatement {
    pub locator: String,
    pub path: String,
    pub start: u64,
    pub end: u64,
    pub excerpt: String,
    pub normalized: String,
    pub references: BTreeMap<String, UnitKey>,
    pub dependencies: BTreeSet<UnitKey>,
    pub proof_fingerprint: Option<String>,
    pub proof_check: Option<ProofCheck>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum UnknownReason {
    Unobserved,
    Ambiguous { diagnostic: String },
    Unsupported { diagnostic: String },
    Failed { diagnostic: String },
    Dependency { unit: UnitKey },
    ReviewInputsChanged,
}

pub(crate) enum Observation {
    Found(Box<ObservedStatement>),
    Missing,
    Unknown(UnknownReason),
}

pub(crate) struct ObservedStatement {
    pub snapshot: StatementSnapshot,
    pub raw: Blob,
}

pub(crate) struct Capture {
    pub sources: BTreeMap<String, SourceBasis>,
    pub observations: BTreeMap<UnitKey, Observation>,
    pub digest: ObjectId,
}

impl Capture {
    pub fn new(group: &GroupRevision, input: &SyntheticInput) -> Result<Self> {
        let incompatible: BTreeSet<_> = group.sides.values().filter_map(|side| {
            let artifact = input.artifacts.get(&side.artifact)?;
            (artifact.kind != side.kind).then_some(&side.artifact)
        }).collect();
        let mut capture = Self {
            sources: BTreeMap::new(),
            observations: BTreeMap::new(),
            digest: ObjectId::digest(canonical_json(input)?.as_bytes()),
        };
        for (id, artifact) in &input.artifacts {
            if incompatible.contains(id) {
                continue;
            }
            validate_id("artifact", id)?;
            let mut files = BTreeMap::new();
            for (path, text) in &artifact.files {
                validate_path(path)?;
                files.insert(path.clone(), ObjectId::digest(text.as_bytes()));
            }
            let basis = SourceBasis { files, git: artifact.git.clone(), profile: artifact.profile.clone() };
            basis.validate()?;
            for (unit, supplied) in &artifact.observations {
                let unit = UnitKey { artifact: id.clone(), unit: unit.clone() };
                unit.validate()?;
                let observation = match supplied {
                    SyntheticObservation::Found(statement) => {
                        let raw = statement.raw(&artifact.files)?;
                        let snapshot = StatementSnapshot {
                            unit: unit.clone(),
                            locator: statement.locator.clone(),
                            source: Record::Blob(raw.clone()).id()?,
                            excerpt: statement.excerpt.clone(),
                            span: SourceSpan {
                                path: statement.path.clone(),
                                file_hash: basis.files[&statement.path],
                                start: statement.start,
                                end: statement.end,
                            },
                            fragments: Vec::new(),
                            normalized: statement.normalized.clone(),
                            resolved_claim: None,
                            references: statement.references.clone(),
                            dependencies: statement.dependencies.clone(),
                            proof_fingerprint: statement.proof_fingerprint.clone(),
                            proof_check: statement.proof_check,
                        };
                        snapshot.validate(&basis, &raw.0)?;
                        Observation::Found(Box::new(ObservedStatement { snapshot, raw }))
                    }
                    SyntheticObservation::Missing if artifact.complete => Observation::Missing,
                    SyntheticObservation::Missing => {
                        return Err(invalid(format!("cannot report missing {unit:?} after an incomplete scan")));
                    }
                    SyntheticObservation::Ambiguous { diagnostic } => {
                        Observation::Unknown(UnknownReason::Ambiguous { diagnostic: diagnostic.clone() })
                    }
                    SyntheticObservation::Unsupported { diagnostic } => {
                        Observation::Unknown(UnknownReason::Unsupported { diagnostic: diagnostic.clone() })
                    }
                    SyntheticObservation::Failed { diagnostic } => {
                        Observation::Unknown(UnknownReason::Failed { diagnostic: diagnostic.clone() })
                    }
                };
                capture.observations.insert(unit, observation);
            }
            capture.sources.insert(id.clone(), basis);
        }
        for (_, _, member) in group.members() {
            if incompatible.contains(&member.unit.artifact) {
                let diagnostic = format!("adapter kind does not match {}", member.unit.artifact);
                capture.observations.insert(
                    member.unit.clone(), Observation::Unknown(UnknownReason::Unsupported { diagnostic }),
                );
            }
        }
        Ok(capture)
    }

    pub fn group_closure(&self, group: &GroupRevision) -> std::result::Result<BTreeSet<UnitKey>, UnitKey> {
        let mut units = BTreeSet::new();
        for (_, _, member) in group.members() {
            units.extend(self.closure(&member.unit)?);
        }
        Ok(units)
    }

    pub fn closure(&self, root: &UnitKey) -> std::result::Result<BTreeSet<UnitKey>, UnitKey> {
        closure(root, |unit| match self.observations.get(unit) {
            Some(Observation::Found(found)) => Some(&found.snapshot),
            _ => None,
        })
    }
}

impl SyntheticStatement {
    fn raw(&self, files: &BTreeMap<String, String>) -> Result<Blob> {
        let raw = files.get(&self.path).and_then(|text| {
            let start = usize::try_from(self.start).ok()?;
            let end = usize::try_from(self.end).ok()?;
            text.get(start..end)
        }).ok_or_else(|| invalid(format!("invalid UTF-8 byte range for {}", self.path)))?;
        Ok(Blob(raw.into()))
    }
}

pub(crate) fn closure<'a>(
    root: &UnitKey,
    snapshot: impl Fn(&UnitKey) -> Option<&'a StatementSnapshot>,
) -> std::result::Result<BTreeSet<UnitKey>, UnitKey> {
    let mut units = BTreeSet::new();
    let mut pending = vec![root.clone()];
    while let Some(unit) = pending.pop() {
        if !units.insert(unit.clone()) {
            continue;
        }
        let record = snapshot(&unit).ok_or(unit)?;
        pending.extend(record.edges().cloned());
    }
    Ok(units)
}
