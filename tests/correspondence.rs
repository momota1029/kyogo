use std::{collections::BTreeSet, path::Path, process::Command};

use kyogo::{Error, Event, EventKind, Store};
use kyogo::correspondence::{
    Correspondence, Evidence, GroupRevision, ProofCheck, ReviewContext, StatusKind,
    SyntheticInput, SyntheticObservation, SyntheticStatement, UnknownReason,
};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
struct Review {
    input: SyntheticInput,
    context: ReviewContext,
}

fn fixture() -> (GroupRevision, Review, Evidence) {
    (
        serde_json::from_str(include_str!("fixtures/k02/group.json")).unwrap(),
        serde_json::from_str(include_str!("fixtures/k02/review.json")).unwrap(),
        serde_json::from_str(include_str!("fixtures/k02/evidence.json")).unwrap(),
    )
}

fn found<'a>(review: &'a mut Review, artifact: &str, unit: &str) -> &'a mut SyntheticStatement {
    let observations = &mut review.input.artifacts.get_mut(artifact).unwrap().observations;
    let SyntheticObservation::Found(statement) = observations.get_mut(unit).unwrap() else {
        panic!("expected synthetic statement");
    };
    statement
}

#[test]
fn confirms_three_sides_and_shares_snapshots_across_independent_groups() {
    let (revision, review, evidence) = fixture();
    let repo = tempfile::tempdir().unwrap();
    let store = Store::new(repo.path());
    let domain = Correspondence::new(&store);
    let initial = domain.revise("register-main", &BTreeSet::new(), &revision).unwrap();
    let mut shared = revision.clone();
    shared.group_id = "other".into();
    domain.revise("register-other", &BTreeSet::new(), &shared).unwrap();

    let basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
    assert_eq!(basis.heads, [initial].into());
    assert_eq!(basis.source_bases.len(), 3);
    let receipt = domain.confirm("bounds", "confirm-main", &basis, &review.input, &review.context, &evidence).unwrap();
    let history = domain.replay().unwrap();
    let confirmation = history[&receipt].confirmation.as_ref().unwrap();
    assert_eq!(confirmation.members.len(), 4);
    assert_eq!(confirmation.snapshots["proofs"].len(), 4);
    let (snapshot, raw) = domain.snapshot(confirmation.members["ja"]).unwrap();
    assert_eq!(raw, "すべての n に対して n ≤ b ならば二つの上界が成り立つ");
    assert_eq!(snapshot.span.start, 14);
    assert_eq!(snapshot.span.end - snapshot.span.start, raw.len() as u64);
    assert_eq!(snapshot.locator, "thm:bounds");

    assert_eq!(domain.status("bounds", &review.input, &review.context).unwrap().kind, StatusKind::Confirmed);
    assert_eq!(domain.status("other", &review.input, &review.context).unwrap().kind, StatusKind::Unconfirmed);
    let basis = domain.prepare("other", &review.input, &review.context).unwrap();
    let second = domain.confirm("other", "confirm-other", &basis, &review.input, &review.context, &evidence).unwrap();
    let history = domain.replay().unwrap();
    assert_eq!(history[&second].confirmation.as_ref().unwrap().snapshots, confirmation.snapshots);
}

#[test]
fn derives_claim_dependency_locator_missing_unknown_and_proof_differences() {
    let (revision, review, evidence) = fixture();
    let repo = tempfile::tempdir().unwrap();
    let store = Store::new(repo.path());
    let domain = Correspondence::new(&store);
    domain.revise("register-main", &BTreeSet::new(), &revision).unwrap();
    let basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
    let receipt = domain.confirm("bounds", "confirm-main", &basis, &review.input, &review.context, &evidence).unwrap();

    let mut variant = review.clone();
    let proof = found(&mut variant, "proofs", "upper");
    proof.proof_fingerprint = Some("proof-upper-2".into());
    proof.proof_check = Some(ProofCheck::Failed);
    let status = domain.status("bounds", &variant.input, &variant.context).unwrap();
    let diff = &status.heads[&receipt].diff;
    assert_eq!(status.kind, StatusKind::Confirmed);
    assert_eq!(diff.proof_changes, ["upper".into()].into());
    assert_eq!(diff.proof_checks["upper"], ProofCheck::Failed);

    found(&mut variant, "paper-ja", "bounds").normalized = "new hypotheses".into();
    found(&mut variant, "proofs", "aux-b").normalized = "new dependency assertion".into();
    found(&mut variant, "proofs", "lower").locator = "Fixture.renamed".into();
    let diff = domain.status("bounds", &variant.input, &variant.context).unwrap().heads.remove(&receipt).unwrap().diff;
    assert_eq!(diff.kind, StatusKind::Unknown);
    assert_eq!(diff.changed_sides, ["ja".into(), "formal".into()].into());
    assert_eq!(diff.pending_renames, ["lower".into()].into());

    let artifact = variant.input.artifacts.get_mut("proofs").unwrap();
    artifact.observations.insert("upper".into(), SyntheticObservation::Missing);
    let artifact = variant.input.artifacts.get_mut("paper-en").unwrap();
    artifact.complete = false;
    artifact.observations.insert("bounds".into(), SyntheticObservation::Failed { diagnostic: "fixture read failed".into() });
    let diff = domain.status("bounds", &variant.input, &variant.context).unwrap().heads.remove(&receipt).unwrap().diff;
    assert!(diff.missing_members.contains("upper"));
    assert!(matches!(&diff.unknown_members["en"], UnknownReason::Failed { .. }));
    assert_eq!(diff.changed_sides, ["ja".into(), "formal".into()].into());

    let current = domain.prepare("bounds", &review.input, &review.context).unwrap();
    assert!(matches!(
        domain.confirm("bounds", "stale", &current, &variant.input, &variant.context, &evidence),
        Err(Error::StaleBasis(group)) if group == "bounds"
    ));
    let incomplete = domain.prepare("bounds", &variant.input, &variant.context).unwrap();
    assert!(matches!(
        domain.confirm("bounds", "incomplete", &incomplete, &variant.input, &variant.context, &evidence),
        Err(Error::IncompleteObservation { .. })
    ));
    assert_eq!(domain.heads("bounds").unwrap(), [receipt].into());
}

#[test]
fn confirmation_rechecks_shared_heads_and_remains_idempotent() {
    let (revision, mut review, evidence) = fixture();
    let repo = tempfile::tempdir().unwrap();
    let store = Store::new(repo.path());
    let domain = Correspondence::new(&store);
    domain.revise("register-main", &BTreeSet::new(), &revision).unwrap();
    let mut table = Event {
        kind: EventKind::Update,
        target: "symbols".into(),
        operation_id: "symbols-1".into(),
        parents: BTreeSet::new(),
        bodies: BTreeSet::new(),
    };
    let symbols = store.commit(&table, &[]).unwrap();
    review.context.shared_heads.insert("symbols".into(), [symbols].into());
    let basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
    let receipt = domain.confirm("bounds", "confirm-main", &basis, &review.input, &review.context, &evidence).unwrap();
    let next_basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
    table.operation_id = "symbols-2".into();
    table.parents = [symbols].into();
    let moved = store.commit(&table, &[]).unwrap();
    let status = domain.status("bounds", &review.input, &review.context).unwrap();
    assert_eq!(status.kind, StatusKind::Unknown);
    assert!(matches!(status.heads[&receipt].diff.unknown_members["ja"], UnknownReason::ReviewInputsChanged));
    let count = store.verify().unwrap().objects().len();
    assert!(matches!(
        domain.confirm("bounds", "stale", &next_basis, &review.input, &review.context, &evidence),
        Err(Error::StaleParents { target, actual, .. }) if target == "symbols" && actual == [moved].into()
    ));
    assert_eq!(store.verify().unwrap().objects().len(), count);
    assert_eq!(
        domain.confirm("bounds", "confirm-main", &basis, &review.input, &review.context, &evidence).unwrap(),
        receipt
    );
}

#[test]
fn logically_equivalent_json_replays_to_the_same_addresses() {
    let (revision, review, evidence) = fixture();
    let one = tempfile::tempdir().unwrap();
    let two = tempfile::tempdir().unwrap();
    let stores = [Store::new(one.path()), Store::new(two.path())];
    let original = include_str!("fixtures/k02/review.json");
    let mut reordered: serde_json::Value = serde_json::from_str(original).unwrap();
    reordered.sort_all_objects();
    let reordered = serde_json::to_string(&reordered).unwrap();
    assert_ne!(original, reordered);
    let reordered: Review = serde_json::from_str(&reordered).unwrap();

    let mut receipts = Vec::new();
    let mut histories = Vec::new();
    for (store, review) in stores.iter().zip([review, reordered]) {
        let domain = Correspondence::new(store);
        let initial = domain.revise("register-main", &BTreeSet::new(), &revision).unwrap();
        let basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
        let confirm = domain.confirm("bounds", "confirm-main", &basis, &review.input, &review.context, &evidence).unwrap();
        receipts.push((initial, confirm));
        histories.push(domain.replay().unwrap());
    }
    assert_eq!(receipts[0], receipts[1]);
    assert_eq!(receipts[0].0.to_string(), "366773613172ec180a140b4288bcfd89fded399a94f86da3fcda2a7c8bfe55a8");
    assert_eq!(receipts[0].1.to_string(), "76c73e368ddd45d2a9ca781e7d291b8a2bd584b87a25548bdd08e76918154ed9");
    assert_eq!(histories[0], histories[1]);
    assert_eq!(stores[0].verify().unwrap().objects(), stores[1].verify().unwrap().objects());
}

fn git(root: &Path, arguments: &[&str]) {
    let output = Command::new("git").current_dir(root).args(arguments).output().unwrap();
    assert!(output.status.success(), "git {arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn git_union_keeps_same_group_conflicts_and_other_group_heads_independent() {
    let (revision, review, evidence) = fixture();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q", "-b", "left"]);
    git(root, &["config", "user.email", "synthetic@example.invalid"]);
    git(root, &["config", "user.name", "Synthetic Fixture"]);
    let store = Store::new(root);
    let domain = Correspondence::new(&store);
    let initial = domain.revise("register-main", &BTreeSet::new(), &revision).unwrap();
    let basis = domain.prepare("bounds", &review.input, &review.context).unwrap();
    git(root, &["add", ".kyogo"]);
    git(root, &["commit", "-qm", "base"]);
    git(root, &["branch", "right"]);

    let left = domain.confirm("bounds", "left-confirm", &basis, &review.input, &review.context, &evidence).unwrap();
    git(root, &["add", ".kyogo"]);
    git(root, &["commit", "-qm", "left"]);
    git(root, &["switch", "right"]);

    let mut updated = revision.clone();
    updated.sides.get_mut("en").unwrap().members.get_mut("en").unwrap().role = "secondary-translation".into();
    let right = domain.revise("right-revise", &[initial].into(), &updated).unwrap();
    let mut other = revision.clone();
    other.group_id = "other".into();
    let independent = domain.revise("register-other", &BTreeSet::new(), &other).unwrap();
    git(root, &["add", ".kyogo"]);
    git(root, &["commit", "-qm", "right"]);
    git(root, &["switch", "left"]);
    git(root, &["merge", "--no-edit", "right"]);

    let heads = [left, right].into();
    let status = domain.status("bounds", &review.input, &review.context).unwrap();
    assert_eq!(status.kind, StatusKind::Conflict);
    assert_eq!(status.heads.keys().copied().collect::<BTreeSet<_>>(), heads);
    assert_eq!(status.heads[&left].diff.kind, StatusKind::Confirmed);
    assert_eq!(status.heads[&right].head.revision, updated);
    assert_eq!(domain.heads("other").unwrap(), [independent].into());
    assert!(matches!(domain.prepare("bounds", &review.input, &review.context), Err(Error::GroupConflict { .. })));
    assert!(matches!(
        domain.revise("stale-revise", &[right].into(), &revision),
        Err(Error::StaleParents { actual, .. }) if actual == heads
    ));
    let resolved = json_output(cli(root, &[
        "resolve", "bounds", "resolve-main", &right.to_string(), &left.to_string(), &right.to_string(),
    ]));
    assert_eq!(domain.heads("bounds").unwrap(), [resolved].into());
    assert_eq!(domain.heads("other").unwrap(), [independent].into());
    assert_eq!(domain.replay().unwrap()[&resolved].revision, updated);
    assert_eq!(domain.status("bounds", &review.input, &review.context).unwrap().kind, StatusKind::Unconfirmed);
    assert_eq!(domain.resolve("bounds", "resolve-main", &heads, right).unwrap(), resolved);
    assert!(domain.replay().unwrap()[&left].confirmation.is_some());
}

fn cli(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_kyogo")).arg("--root").arg(root).args(args).output().unwrap()
}

fn json_output<T: serde::de::DeserializeOwned>(output: std::process::Output) -> T {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn cli_and_library_agree_on_receipts_status_diff_and_snapshots() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/k02");
    let revision_file = fixture.join("group.json");
    let review_file = fixture.join("review.json");
    let evidence_file = fixture.join("evidence.json");
    let (revision, review, evidence) = crate::fixture();

    let root = tempfile::tempdir().unwrap();
    let initial: kyogo::ObjectId = json_output(cli(
        root.path(), &["revise", revision_file.to_str().unwrap(), "register-main"],
    ));
    let store = Store::new(root.path());
    let domain = Correspondence::new(&store);
    assert_eq!(domain.replay().unwrap()[&initial].revision, revision);
    let basis = cli(root.path(), &["prepare", "bounds", review_file.to_str().unwrap()]);
    assert!(basis.status.success());
    let basis_file = root.path().join("basis.json");
    std::fs::write(&basis_file, basis.stdout).unwrap();
    let receipt: kyogo::ObjectId = json_output(cli(root.path(), &[
        "confirm", "bounds", "confirm-main", basis_file.to_str().unwrap(),
        review_file.to_str().unwrap(), evidence_file.to_str().unwrap(),
    ]));

    let other = tempfile::tempdir().unwrap();
    let other_store = Store::new(other.path());
    let other_domain = Correspondence::new(&other_store);
    assert_eq!(other_domain.revise("register-main", &BTreeSet::new(), &revision).unwrap(), initial);
    let basis = other_domain.prepare("bounds", &review.input, &review.context).unwrap();
    assert_eq!(
        other_domain.confirm("bounds", "confirm-main", &basis, &review.input, &review.context, &evidence).unwrap(),
        receipt
    );

    let status: kyogo::correspondence::GroupStatus = json_output(cli(
        root.path(), &["status", "bounds", review_file.to_str().unwrap()],
    ));
    assert_eq!(status, domain.status("bounds", &review.input, &review.context).unwrap());
    let diffs: std::collections::BTreeMap<kyogo::ObjectId, kyogo::correspondence::HeadDiff> =
        json_output(cli(root.path(), &["diff", "bounds", review_file.to_str().unwrap()]));
    assert_eq!(diffs[&receipt], status.heads[&receipt].diff);
    let snapshot = status.heads[&receipt].head.confirmation.as_ref().unwrap().members["ja"];
    let shown: serde_json::Value = json_output(cli(root.path(), &["snapshot", &snapshot.to_string()]));
    assert_eq!(shown["raw"], domain.snapshot(snapshot).unwrap().1);
    let verified: serde_json::Value = json_output(cli(root.path(), &["verify", "--domain"]));
    assert_eq!(verified["group_events"], 2);
    let stale = cli(root.path(), &["revise", revision_file.to_str().unwrap(), "again", &initial.to_string()]);
    assert_eq!(stale.status.code(), Some(3));
}
