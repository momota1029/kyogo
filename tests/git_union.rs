use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use kyogo::{Blob, Body, BodyKind, Error, Event, EventKind, ObjectId, Record, Store, StoreLimits};

fn git_output(repo: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", repo.join("unused-git-config"))
        .env("GIT_AUTHOR_NAME", "Kyogo Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Kyogo Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(args)
        .output()
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_output(repo, args);
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn body(kind: BodyKind, claim: &str) -> Body {
    Body {
        kind,
        fields: [("c".into(), claim.into())].into(),
        blobs: BTreeSet::new(),
    }
}

fn event(
    operation: &str,
    target: &str,
    kind: EventKind,
    parents: BTreeSet<ObjectId>,
    bodies: &[Body],
) -> Event {
    Event {
        kind,
        operation_id: operation.into(),
        target: target.into(),
        parents,
        bodies: bodies
            .iter()
            .map(|body| Record::Body(body.clone()).id().unwrap())
            .collect(),
    }
}

fn all_objects(repo: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let store = Store::new(repo);
    store
        .verify()
        .unwrap()
        .objects()
        .iter()
        .map(|&id| {
            let path = store.object_path(id);
            (
                path.strip_prefix(repo).unwrap().to_path_buf(),
                fs::read(&path).unwrap(),
            )
        })
        .collect()
}

#[test]
fn git_merge_is_the_byte_exact_union_of_independent_writes() {
    let scratch = tempfile::tempdir().unwrap();
    let left = scratch.path().join("left");
    let right = scratch.path().join("right");
    fs::create_dir(&left).unwrap();
    git(&left, &["init", "-q", "-b", "left"]);

    git(&left, &["config", "core.autocrlf", "true"]);
    let left_store = Store::new(&left);
    let baseline = event("base", "group", EventKind::Update, BTreeSet::new(), &[]);
    let base = left_store.commit(&baseline, &[]).unwrap();
    git(&left, &["add", "--", ".kyogo"]);
    git(&left, &["commit", "-qm", "baseline"]);
    git(
        &left,
        &["worktree", "add", "-qb", "right", right.to_str().unwrap()],
    );
    let right_store = Store::new(&right);

    let blob = Blob("common synthetic snapshot\r\none line of source\n".into());
    let shared_blob = left_store.put_blob(&blob).unwrap();
    assert_eq!(right_store.put_blob(&blob).unwrap(), shared_blob);
    let mut common = [
        body(BodyKind::Snapshot, "common synthetic snapshot"),
        body(BodyKind::Confirmation, "common synthetic evidence"),
    ];
    for body in &mut common {
        body.blobs.insert(shared_blob);
    }
    let shared = event(
        "independent-same-request",
        "another-group",
        EventKind::Confirmation,
        BTreeSet::new(),
        &common,
    );
    let shared_id = left_store.commit(&shared, &common).unwrap();
    common.reverse();
    let shared_again = event(
        "independent-same-request",
        "another-group",
        EventKind::Confirmation,
        BTreeSet::new(),
        &common,
    );
    assert_eq!(
        right_store.commit(&shared_again, &common).unwrap(),
        shared_id
    );

    let left_bodies = [body(BodyKind::Confirmation, "left evidence")];
    let right_bodies = [body(BodyKind::Confirmation, "right evidence")];
    let a = event(
        "left",
        "group",
        EventKind::Confirmation,
        [base].into(),
        &left_bodies,
    );
    let b = event(
        "right",
        "group",
        EventKind::Confirmation,
        [base].into(),
        &right_bodies,
    );
    let a = left_store.commit(&a, &left_bodies).unwrap();
    let b = right_store.commit(&b, &right_bodies).unwrap();

    let mut union = all_objects(&left);
    for (path, bytes) in all_objects(&right) {
        if let Some(previous) = union.insert(path, bytes.clone()) {
            assert_eq!(previous, bytes);
        }
    }
    for (repo, message) in [(&left, "left updates"), (&right, "right updates")] {
        git(repo, &["add", "--", ".kyogo"]);
        let diff = git(
            repo,
            &["diff", "--no-ext-diff", "--cached", "--", ".kyogo/objects"],
        );
        assert!(diff.contains("+one line of source"), "{diff}");
        git(repo, &["commit", "-qm", message]);
        assert!(git(repo, &["status", "--porcelain"]).is_empty());
    }
    git(&left, &["merge", "--no-ff", "right", "-m", "union"]);
    assert_eq!(all_objects(&left), union);
    let tracked = git(&left, &["ls-files", "-z"]);
    assert_eq!(
        tracked
            .split_terminator('\0')
            .map(PathBuf::from)
            .collect::<BTreeSet<_>>(),
        union
            .keys()
            .cloned()
            .chain([PathBuf::from(".kyogo/.gitattributes")])
            .collect()
    );

    let merged = left_store.verify().unwrap();
    assert_eq!(merged.heads("group"), [a, b].into());
    assert_eq!(merged.heads("another-group"), [shared_id].into());
    assert_eq!(merged.events().len(), 4);
    assert_eq!(merged.reachable_bodies().len(), 4);
    assert_eq!(merged.reachable_blobs(), [shared_blob].into());
    let blob_path = left_store.object_path(shared_blob);
    let tracked_blob_path = blob_path
        .strip_prefix(&left)
        .unwrap()
        .to_str()
        .unwrap()
        .replace('\\', "/");
    let tracked_body = git(&left, &["show", &format!("HEAD:{tracked_blob_path}")]);
    assert_eq!(
        tracked_body.as_bytes(),
        Record::Blob(blob).canonical_bytes().unwrap()
    );

    let resolution = event(
        "resolve",
        "group",
        EventKind::Resolution,
        [a, b].into(),
        &[],
    );
    let resolved = left_store.commit(&resolution, &[]).unwrap();
    git(&left, &["add", "--", ".kyogo"]);
    git(&left, &["commit", "-qm", "resolve both tips"]);
    git(&left, &["merge", "right"]);
    assert_eq!(
        left_store.verify().unwrap().heads("group"),
        [resolved].into()
    );
}

#[test]
fn git_reports_add_add_for_the_legacy_same_name_different_bytes_case() {
    // Both files decode to the same old canonical JSON. They use different Zstandard
    // encoder options and therefore used the same old name but different file bytes.
    const OLD_ID: &str = "637eb4690cde6ba2ab16238a9f3b8fa759fd85bb2922287686957db48553fdb6";
    const A: &str = include_str!("fixtures/legacy-add-add/first.hex");
    const B: &str = include_str!("fixtures/legacy-add-add/second.hex");
    let variants = [
        hex::decode(A.trim_end()).unwrap(),
        hex::decode(B.trim_end()).unwrap(),
    ];
    assert_ne!(variants[0], variants[1]);

    let scratch = tempfile::tempdir().unwrap();
    let left = scratch.path().join("left");
    let right = scratch.path().join("right");
    fs::create_dir(&left).unwrap();
    git(&left, &["init", "-q", "-b", "left"]);
    git(&left, &["commit", "--allow-empty", "-qm", "baseline"]);
    git(
        &left,
        &["worktree", "add", "-qb", "right", right.to_str().unwrap()],
    );

    let name = format!(".kyogo/objects/v1/{}/{}.kyo", &OLD_ID[..2], &OLD_ID[2..]);
    for (repo, bytes) in [(&left, &variants[0]), (&right, &variants[1])] {
        let file = repo.join(&name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
        git(repo, &["add", "--", &name]);
        git(repo, &["commit", "-qm", "write legacy record"]);
    }
    let merge = git_output(&left, &["merge", "right", "-m", "legacy collision"]);
    assert_eq!(merge.status.code(), Some(1));
    assert_eq!(
        git(&left, &["status", "--porcelain"]),
        format!("AA {name}\n")
    );
}

#[test]
fn git_union_above_the_default_limit_remains_readable_and_resolvable() {
    let scratch = tempfile::tempdir().unwrap();
    let left = scratch.path().join("left");
    let right = scratch.path().join("right");
    fs::create_dir(&left).unwrap();
    git(&left, &["init", "-q", "-b", "left"]);

    let store = Store::new(&left);
    let baseline = event("base", "group", EventKind::Update, BTreeSet::new(), &[]);
    let base = store.commit(&baseline, &[]).unwrap();
    let baseline_bytes = store.verify().unwrap().total_bytes();
    git(&left, &["add", "--", ".kyogo"]);
    git(&left, &["commit", "-qm", "baseline"]);
    git(
        &left,
        &["worktree", "add", "-qb", "right", right.to_str().unwrap()],
    );

    let limits = StoreLimits::default();
    let left_blobs = limits.max_records / 2;
    // The baseline and both new events also count toward the union.
    let right_blobs = limits.max_records - left_blobs - 2;
    let mut updates = BTreeSet::new();
    let mut samples = Vec::new();
    let mut union_bytes = 0;
    for (repo, branch, count) in [(&left, "left", left_blobs), (&right, "right", right_blobs)] {
        let branch_store = Store::new(repo);
        for index in 0..count {
            let blob = Record::Blob(Blob(format!("synthetic {branch} blob {index}\n")));
            let id = blob.id().unwrap();
            // Seed files in a batch to avoid a full store scan per fixture.
            let path = branch_store.object_path(id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, blob.canonical_bytes().unwrap()).unwrap();
            if index == 0 {
                samples.push((id, blob));
            }
        }
        let update = event(branch, "group", EventKind::Update, [base].into(), &[]);
        updates.insert(branch_store.commit(&update, &[]).unwrap());
        let verified = branch_store.verify_with_limits(limits).unwrap();
        assert_eq!(verified.objects().len(), count + 2);
        union_bytes += verified.total_bytes() - baseline_bytes;

        git(repo, &["add", "--", ".kyogo"]);
        git(repo, &["commit", "-qm", "branch update"]);
    }

    git(&left, &["merge", "--no-ff", "right", "-m", "union"]);
    let merged = store.verify().unwrap();
    assert_eq!(merged.objects().len(), limits.max_records + 1);
    assert_eq!(merged.total_bytes(), baseline_bytes + union_bytes);
    assert_eq!(merged.heads("group"), updates);
    for (id, expected) in samples {
        assert_eq!(store.read(id).unwrap(), expected);
    }
    assert!(matches!(
        store.verify_with_limits(limits),
        Err(Error::CapacityExceeded { operation: "verify", records, .. })
            if records == limits.max_records + 1
    ));
    assert_eq!(store.commit(&baseline, &[]).unwrap(), base);

    let resolution = event("resolve", "group", EventKind::Resolution, updates, &[]);
    let resolution_id = Record::Event(resolution.clone()).id().unwrap();
    assert!(matches!(
        store.commit(&resolution, &[]),
        Err(Error::CapacityExceeded { operation: "write", records, .. })
            if records == limits.max_records + 2
    ));
    assert!(!store.object_path(resolution_id).exists());
    assert!(git(&left, &["status", "--porcelain"]).is_empty());

    let expanded = StoreLimits {
        max_records: limits.max_records + 2,
        ..limits
    };
    assert_eq!(
        store
            .with_write_limits(expanded)
            .commit(&resolution, &[])
            .unwrap(),
        resolution_id
    );
    let verified = Store::new(&left).verify_with_limits(expanded).unwrap();
    assert_eq!(verified.heads("group"), [resolution_id].into());
    assert_eq!(verified.objects().len(), expanded.max_records);
}
