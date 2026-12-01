use std::collections::{BTreeMap, BTreeSet};

use tojihimo::{
    PermanentId, Snapshot, UnitKind,
    v3::{ConfirmedMap, CurrentView, EntryKind, Patch, PatchEntry, UnitStatus},
};

pub(super) struct Continuity {
    pub confirmed: BTreeMap<usize, String>,
    pub uncertain: BTreeSet<String>,
    pub deleted: BTreeSet<String>,
}

pub(super) fn same_scan(raw: &Snapshot, current: &Snapshot) -> bool {
    raw.path_prefix == current.path_prefix
        && raw.traversal == current.traversal
        && raw.sources.iter().map(|source| (&source.path, &source.original_text))
            .eq(current.sources.iter().map(|source| (&source.path, &source.original_text)))
        && raw.units.iter().map(|unit| (unit.kind, &unit.spans, &unit.content_hash))
            .eq(current.units.iter().map(|unit| (unit.kind, &unit.spans, &unit.content_hash)))
}

pub(super) fn continuity(map: &ConfirmedMap, saved: &Patch, current: &CurrentView) -> Continuity {
    let mut result = Continuity {
        confirmed: BTreeMap::new(), uncertain: BTreeSet::new(), deleted: BTreeSet::new(),
    };
    let known: BTreeSet<_> = map.units.iter().filter(|unit| unit.kind == UnitKind::Theorem)
        .map(|unit| &unit.id).collect();
    let saved_entries = entries(saved);
    let current_entries = entries(&current.patch);
    let mut occurrences = BTreeMap::<_, Vec<_>>::new();
    let mut content_counts = BTreeMap::new();
    for unit in current.snapshot.units.iter().filter(|unit| unit.kind == UnitKind::Theorem) {
        *content_counts.entry(unit.content_hash.as_str()).or_insert(0) += 1;
    }
    for unit in &current.units {
        if let Some(id) = &unit.id {
            if known.contains(id) {
                occurrences.entry(id).or_default().push(unit);
            }
        }
    }
    let deletions: BTreeSet<_> = current.missing.iter().filter(|unit| {
        unit.status == UnitStatus::Deleted && unit.successor.is_none() && unit.blocks.is_empty()
    }).map(|unit| &unit.unit.id).collect();
    for id in known {
        let saved_entry = saved_entries.get(id).copied();
        let current_entry = current_entries.get(id).copied();
        if current.diagnostics.is_empty() && preserves(saved_entry, id) {
            if let Some([unit]) = occurrences.get(id).map(Vec::as_slice) {
                let scanned = &current.snapshot.units[unit.unit_index];
                if scanned.kind == UnitKind::Theorem && !scanned.is_damaged()
                    && content_counts[scanned.content_hash.as_str()] == 1
                    && unit.blocks.is_empty()
                    && unit.statuses.iter().all(|status| {
                        matches!(status, UnitStatus::Confirmed | UnitStatus::Changed | UnitStatus::Moved)
                    })
                    && preserves(current_entry, id)
                {
                    result.confirmed.insert(unit.unit_index, id.as_str().into());
                    continue;
                }
            } else if !occurrences.contains_key(id) && deletions.contains(id)
                && current_entry.is_some_and(|entry| {
                    entry.kind == EntryKind::Delete
                        && entry.blocks.is_empty()
                        && entry.before.len() == 1
                        && entry.before[0].id == *id
                        && entry.after.is_empty()
                        && entry.merged_into.is_empty()
                })
            {
                result.deleted.insert(id.as_str().into());
                continue;
            }
        }
        result.uncertain.insert(id.as_str().into());
    }
    result
}

fn entries(patch: &Patch) -> BTreeMap<&PermanentId, &PatchEntry> {
    patch.entries.values().flat_map(|entry| entry.ids().into_iter().map(move |id| (id, entry))).collect()
}

fn preserves(entry: Option<&PatchEntry>, id: &PermanentId) -> bool {
    entry.is_none_or(|entry| {
        entry.kind == EntryKind::Change
            && entry.blocks.is_empty()
            && entry.merged_into.is_empty()
            && entry.before.len() == 1
            && entry.before[0].id == *id
            && entry.after.len() == 1
            && entry.after[0].id == *id
    })
}
