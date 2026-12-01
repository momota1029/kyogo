use std::{collections::BTreeMap, fs, process::Command};

use kyogo::{Error, ObjectId, Store, migration::{self, V3State}};
use kyogo::correspondence::tex::{TexRegistration, observe};
use tojihimo::{PermanentId, tex::ScanOptions, v3::{self, EntryDiff, EntryKind}};

#[path = "support/migration.rs"]
mod fixture;

fn pending_diffs(state: &V3State) -> BTreeMap<PermanentId, EntryDiff> {
    state.patch.entries.values()
        .flat_map(|entry| entry.ids())
        .map(|id| (id.clone(), v3::show(&state.map, &state.patch, id).unwrap()))
        .collect()
}

#[test]
fn preserves_confirmed_identity_and_legacy_pending_behavior_through_cli_and_library() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let (_, original) = fixture::states(root, "revised value");
    // Start from legacy-formatted JSON, with insignificant whitespace.
    let map_path = root.join("map.json");
    let patch_path = root.join("patch.json");
    let map_bytes = serde_json::to_vec_pretty(&original.map).unwrap();
    let patch_bytes = serde_json::to_vec_pretty(&original.patch).unwrap();
    fs::write(&map_path, &map_bytes).unwrap();
    fs::write(&patch_path, &patch_bytes).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_kyogo"))
        .arg("--root").arg(root)
        .args(["import-tojihimo-v3", "synthetic", "import-1"])
        .arg(&map_path).arg(&patch_path).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let receipt: ObjectId = serde_json::from_slice(&output.stdout).unwrap();

    let store = Store::new(root);
    let reopened = migration::read_v3(&store, receipt).unwrap();
    assert_eq!(reopened, original);
    assert_eq!(reopened.map.canonical_hash(), original.map.canonical_hash());
    assert_eq!(pending_diffs(&reopened), pending_diffs(&original));
    assert_eq!(v3::compose(&reopened.map, &reopened.patch), v3::compose(&original.map, &original.patch));
    for (id, diff) in pending_diffs(&original) {
        let old_apply = v3::apply(&original.map, &original.patch, &id);
        let new_apply = v3::apply(&reopened.map, &reopened.patch, &id);
        assert_eq!(new_apply, old_apply);
        if diff.kind == EntryKind::Blocked {
            assert!(!diff.blocks[0].candidates.is_empty());
            assert!(new_apply.unwrap_err().contains("blocked"));
        } else {
            let (updated, remaining) = new_apply.unwrap();
            assert!(remaining.entries.values().any(|entry| entry.kind == EntryKind::Blocked));
            assert!(remaining.in_flight.is_some());
            let applied = V3State { map: updated, patch: remaining };
            let applied_receipt = migration::import_v3(
                &store, "synthetic", "import-after-apply", &[receipt].into(), &applied,
            ).unwrap();
            let reopened_applied = migration::read_v3(&store, applied_receipt).unwrap();
            assert_eq!(reopened_applied, applied);
            assert_eq!(
                v3::recover(&original.map, &reopened_applied.patch).unwrap(),
                v3::recover(&original.map, &applied.patch).unwrap(),
            );
        }
    }

    let manuscript = root.join("synthetic.tex");
    let scan_options = ScanOptions { base: Some(root.into()) };
    let current = |state: &V3State| {
        let view = v3::current_with_options(&state.map, &state.patch, &manuscript, &scan_options).unwrap();
        assert!(view.matches_saved_patch);
        serde_json::to_value(view).unwrap()
    };
    assert_eq!(current(&reopened), current(&original));
    let observe_registration = |state: &V3State| {
        observe(root, &TexRegistration {
            artifact: "synthetic".into(),
            root: "synthetic.tex".into(),
            confirmed: state.map.clone(),
            patch: Some(state.patch.clone()),
            equation_ids: BTreeMap::new(),
            citation_ids: BTreeMap::new(),
        }).unwrap()
    };
    let observation = observe_registration(&reopened);
    assert!(observation.candidates.iter().any(|candidate| {
        candidate.unit.as_ref().is_some_and(|key| key.unit == "p-000000000071")
    }));
    assert_eq!(
        serde_json::to_value(observation).unwrap(),
        serde_json::to_value(observe_registration(&original)).unwrap(),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_kyogo"))
        .arg("--root").arg(root).arg("read-tojihimo-v3").arg(receipt.to_string())
        .output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(serde_json::from_slice::<V3State>(&output.stdout).unwrap(), original);
    assert_eq!(migration::import_v3(&store, "synthetic", "import-1", &Default::default(), &original).unwrap(), receipt);
    assert_eq!(fs::read(map_path).unwrap(), map_bytes);
    assert_eq!(fs::read(patch_path).unwrap(), patch_bytes);
}

#[test]
fn rejects_invalid_bases_before_publication() {
    let repo = tempfile::tempdir().unwrap();
    let store = Store::new(repo.path());
    let (mut clean, pending) = fixture::states(repo.path(), "revised value");
    clean.map.units.reverse();
    let wrong_pair = V3State { map: clean.map, patch: pending.patch };
    assert!(matches!(
        migration::import_v3(&store, "synthetic", "bad", &Default::default(), &wrong_pair),
        Err(Error::InvalidSchema(message)) if message.contains("patch base hash")
    ));
    assert!(!repo.path().join(".kyogo").exists());
}
