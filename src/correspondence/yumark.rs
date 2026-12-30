//! Read-only review of a Yumark draft against its immutable TeX import.
//! Paths and prior group IDs are provenance, never commands or approvals.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tojihimo::{Snapshot, publication::PublishedPair};

use super::model::{validate_id, validate_path};
use crate::{Error, Result, schema::invalid};

mod changes;
mod math;

pub use math::Recheck;

/// The subset of the editor's versioned map used for collation.
#[derive(Deserialize)]
pub struct Map {
    format: String,
    version: u32,
    offsets: String,
    hash: String,
    spans_revision: String,
    origin: Origin,
    draft: Draft,
    section: Section,
    items: Vec<Item>,
    #[serde(default, deserialize_with = "math::read_index")]
    math: Option<math::Index>,
}

#[derive(Deserialize, Serialize)]
pub struct Origin {
    pub path: String,
    pub revision: String,
    pub section_start: usize,
}

#[derive(Deserialize)]
struct Draft {
    path: String,
    revision: String,
    review: String,
    source: String,
}

#[derive(Deserialize, Serialize)]
pub struct Section {
    pub start: usize,
    pub end: usize,
    pub title: String,
    pub level: usize,
}

/// A reference to a TeX unit, not an assignment of its ID to a new unit.
#[derive(Deserialize, Serialize)]
pub struct Tracked {
    pub start: usize,
    pub end: usize,
    pub artifact: String,
    pub unit: String,
    pub groups: Vec<String>,
}

// A pending Fuzukue draft can encode a warning-free item as "review": null.
// This does not change the required review status on the draft itself.
fn read_warnings<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<String>, D::Error> {
    Option::<Vec<String>>::deserialize(d).map(Option::unwrap_or_default)
}

#[derive(Deserialize, Serialize)]
pub struct Item {
    pub start: usize,
    pub end: usize,
    pub yu_start: usize,
    pub yu_end: usize,
    pub kind: String,
    pub original: String,
    pub label: Option<String>,
    pub target: Option<String>,
    #[serde(
        default,
        deserialize_with = "read_warnings",
        rename(deserialize = "review", serialize = "warnings")
    )]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub tojihimo: Vec<Tracked>,
}

#[derive(Serialize)]
pub struct Candidate<'a> {
    #[serde(flatten)]
    pub item: &'a Item,
    pub draft_text: &'a str,
    /// Optional identities from the Yumark side's matching snapshot.
    pub draft_units: BTreeSet<String>,
}

/// Replacing these half-open ranges in the draft with `after` gives the edit.
/// Candidate indices refer to the *original* draft, even after a split/merge.
#[derive(Serialize)]
pub struct Change<'a> {
    pub yu_start: usize,
    pub yu_end: usize,
    pub edited_start: usize,
    pub edited_end: usize,
    pub before: &'a str,
    pub after: &'a str,
    pub candidates: Vec<usize>,
    pub edited_units: BTreeSet<String>,
}

#[derive(Serialize)]
pub struct Report<'a> {
    pub origin: &'a Origin,
    pub section: &'a Section,
    pub draft_path: &'a str,
    pub draft_revision: &'a str,
    pub current_revision: String,
    pub review: &'static str,
    pub candidates: Vec<Candidate<'a>>,
    pub changes: Vec<Change<'a>>,
    /// Formulas touched directly or via a migrated macro.
    pub recheck: Vec<Recheck<'a>>,
}

/// Require the first draft exactly, before inspecting the conversion.
pub fn scan<'a>(tex: &str, draft: &'a str, map: &'a Map) -> Result<Report<'a>> {
    if draft != map.draft.source {
        return Err(Error::StaleBasis(
            "Yumark draft changed, use yumark-diff".into(),
        ));
    }
    diff(tex, draft, map)
}

/// Compare an edited document against the draft snapshot in the sidecar.
pub fn diff<'a>(tex: &str, edited: &'a str, map: &'a Map) -> Result<Report<'a>> {
    map.validate(tex)?;
    let original = &map.draft.source;
    let candidates = map
        .items
        .iter()
        .map(|item| Candidate {
            item,
            draft_text: &original[item.yu_start..item.yu_end],
            draft_units: BTreeSet::new(),
        })
        .collect();
    let delta = changes::between(original, edited, &map.items);
    let recheck = map
        .math
        .as_ref()
        .map_or_else(Vec::new, |m| m.recheck(edited, &delta));
    Ok(Report {
        origin: &map.origin,
        section: &map.section,
        draft_path: &map.draft.path,
        draft_revision: &map.draft.revision,
        current_revision: revision(edited),
        review: "pending",
        candidates,
        changes: delta.changes,
        recheck,
    })
}

fn revision(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

impl Map {
    fn validate(&self, tex: &str) -> Result<()> {
        if self.format != "yumark-tex-map"
            || self.version != 1
            || self.offsets != "utf8-bytes"
            || self.hash != "sha256"
            || self.draft.review != "pending"
        {
            return Err(invalid(
                "expected a pending yumark-tex-map v1 (utf8-bytes, sha256)",
            ));
        }
        validate_path(&self.origin.path)?;
        validate_path(&self.draft.path)?;
        if revision(tex) != self.origin.revision {
            return Err(Error::StaleBasis("TeX source revision changed".into()));
        }
        let yu = &self.draft.source;
        if revision(yu) != self.draft.revision {
            return Err(Error::StaleBasis(
                "Yumark draft snapshot does not match its revision".into(),
            ));
        }
        if self.items.is_empty() || self.origin.section_start != self.section.start {
            return Err(invalid("missing or inconsistent section"));
        }
        let mut start = self.section.start;
        let mut yu_start = self.items[0].yu_start;
        let mut spans = Sha256::new();
        for item in &self.items {
            for offset in [item.start, item.end, item.yu_start, item.yu_end] {
                spans.update((offset as u64).to_be_bytes());
            }
            if start != item.start
                || item.start >= item.end
                || tex.get(item.start..item.end) != Some(&item.original)
                || yu_start != item.yu_start
                || yu_start >= item.yu_end
                || yu.get(yu_start..item.yu_end).is_none()
            {
                return Err(invalid("inconsistent TeX or Yumark item extent"));
            }
            for t in &item.tojihimo {
                if t.start >= t.end
                    || t.end <= start
                    || t.start >= item.end
                    || tex.get(t.start..t.end).is_none()
                {
                    return Err(invalid("invalid Tojihimo source span"));
                }
                validate_id("artifact", &t.artifact)?;
                validate_id("unit", &t.unit)?;
                for group in &t.groups {
                    validate_id("group", group)?;
                }
            }
            start = item.end;
            yu_start = item.yu_end;
        }
        if self.spans_revision != hex::encode(spans.finalize()) {
            return Err(invalid("map spans changed"));
        }
        if start != self.section.end {
            return Err(invalid("incomplete TeX section coverage"));
        }
        if let Some(math) = &self.math {
            math.validate(tex, yu, &self.items)?;
        }
        Ok(())
    }
}

impl Report<'_> {
    /// Optional cross-check against a single-file Tojihimo v2 publication.
    /// Refuse an ambiguous history rather than copying identities by position.
    pub fn attach_units(&mut self, pair: &PublishedPair) -> Result<()> {
        let current = &pair.source_map.snapshot;
        if single_revision(current).as_ref() != Some(&self.current_revision) {
            return Err(Error::StaleBasis(
                "expected Tojihimo snapshot of the current Yumark file".into(),
            ));
        }
        let draft = if self.current_revision == self.draft_revision {
            current
        } else {
            let mut past = pair
                .source_map
                .history
                .iter()
                .map(|h| &h.snapshot)
                .filter(|s| single_revision(s).as_deref() == Some(self.draft_revision));
            match (past.next(), past.next()) {
                (Some(s), None) => s,
                _ => {
                    return Err(Error::StaleBasis(
                        "expected exactly one matching draft in Tojihimo history".into(),
                    ));
                }
            }
        };
        let draft = index(draft)?;
        let current = index(current)?;
        for candidate in &mut self.candidates {
            candidate.draft_units = units(draft, candidate.item.yu_start, candidate.item.yu_end);
        }
        for change in &mut self.changes {
            change.edited_units = units(current, change.edited_start, change.edited_end);
        }
        Ok(())
    }
}

fn single_revision(snapshot: &Snapshot) -> Option<String> {
    let [file] = snapshot.sources.as_slice() else {
        return None;
    };
    Some(revision(&file.original_text))
}

// The pinned v2 validator parses heading metadata as TeX. Check only
// what we consume: byte ranges, content hashes and reverse identity index
// of two standalone Yumark snapshots. No lineage or proof claim is made.
fn index(snapshot: &Snapshot) -> Result<&[tojihimo::RangeIndexEntry]> {
    let [source] = snapshot.sources.as_slice() else {
        return Err(invalid("expected one Yumark file"));
    };
    validate_path(&source.path)?;
    let mut ids = BTreeSet::new();
    let mut ranges = source.range_index.iter();
    let mut end = 0;
    for unit in &snapshot.units {
        if unit.spans.is_empty() || unit.id.as_ref().is_some_and(|id| !ids.insert(id)) {
            return Err(invalid("missing span or duplicate Tojihimo ID"));
        }
        let mut hash = Sha256::new();
        for &i in &unit.spans {
            let span = snapshot
                .traversal
                .get(i)
                .ok_or_else(|| invalid("missing Tojihimo span"))?;
            let entry = ranges
                .next()
                .ok_or_else(|| invalid("missing Tojihimo index"))?;
            let r = &span.range;
            if span.source_path != source.path
                || r.start < end
                || r.start >= r.end
                || *r != entry.range
                || unit.id.iter().ne(entry.ids.iter())
            {
                return Err(invalid("mismatched Tojihimo index or overlapping spans"));
            }
            let text = source
                .original_text
                .get(r.start..r.end)
                .ok_or_else(|| invalid("invalid Tojihimo byte range"))?;
            hash.update(text);
            end = r.end;
        }
        if unit.content_hash.as_str() != format!("sha256:{:x}", hash.finalize()) {
            return Err(invalid("Tojihimo unit hash mismatch"));
        }
    }
    if ranges.next().is_some() {
        return Err(invalid("extra Tojihimo index entries"));
    }
    Ok(&source.range_index)
}

fn units(index: &[tojihimo::RangeIndexEntry], start: usize, end: usize) -> BTreeSet<String> {
    if start == end {
        return BTreeSet::new();
    }
    let first = index.partition_point(|entry| entry.range.end <= start);
    index[first..]
        .iter()
        .take_while(|entry| entry.range.start < end)
        .flat_map(|entry| &entry.ids)
        .map(|id| id.as_str().to_owned())
        .collect()
}
