use std::{fs, path::Path};

use kyogo::migration::V3State;
use tojihimo::{PermanentId, UnitKind, tex::ScanOptions, v3::{self, ConfirmedMap, EntryKind, Patch}};

const ORIGINAL: &str = r"\begin{theorem}\label{thm:fixed}
For every $x$, $x = x$.
\end{theorem}

This paragraph records the original value of the synthetic invariant.

This separate paragraph has a unique correspondence before the edit.
";

/// Generates confirmed IDs and pending changes through the pinned tojihimo implementation.
pub fn states(repo: &Path, pending_value: &str) -> (V3State, V3State) {
    let root = repo.join("synthetic.tex");
    let options = ScanOptions { base: Some(repo.into()) };
    fs::write(&root, ORIGINAL).unwrap();
    let unregistered = ConfirmedMap::default();
    let initial = v3::current_with_options(
        &unregistered, &Patch::empty(&unregistered).unwrap(), &root, &options,
    ).unwrap();
    let (mut map, _, _) = v3::apply_all(&unregistered, &initial.patch, &[EntryKind::Add]).unwrap();

    for (index, unit) in map.units.iter_mut().enumerate() {
        unit.id = PermanentId::new(format!("p-{index:012x}")).unwrap();
    }
    let theorem = map.units.iter_mut().find(|unit| unit.kind == UnitKind::Theorem).unwrap();
    let fixed = PermanentId::new("p-000000000071").unwrap();
    theorem.id = fixed.clone();
    theorem.annotations.insert("synthetic_weight".into(), serde_json::json!(0.25));
    let retired = PermanentId::new("p-000000000070").unwrap();
    map.retired.insert(retired.clone());
    map.merged_into.insert(retired, fixed);
    let clean = V3State { patch: Patch::empty(&map).unwrap(), map: map.clone() };

    let duplicate = "This separate paragraph has a unique correspondence before the edit.";
    let revised = ORIGINAL.replace("original value", pending_value) + "\n" + duplicate + "\n";
    fs::write(&root, revised).unwrap();
    let (_, patch) = v3::refresh_with_options(&map, &clean.patch, &root, &options).unwrap();
    assert!(patch.entries.values().any(|entry| entry.kind == EntryKind::Change), "{patch:#?}");
    assert!(patch.entries.values().any(|entry| entry.kind == EntryKind::Blocked), "{patch:#?}");
    (clean, V3State { map, patch })
}
