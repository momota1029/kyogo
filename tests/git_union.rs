use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use kyogo::{Blob, Body, BodyKind, Error, Event, EventKind, ObjectId, Record, Store, StoreLimits};
use kyogo::migration::{import_v3, read_v3};

#[path = "support/migration.rs"]
mod migration_fixture;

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
            let hex = id.to_string();
            let objects = repo.join(".kyogo/objects");
            let path = ["v1", "v2", "v3"].into_iter()
                .map(|version| objects.join(version).join(&hex[..2]).join(format!("{}.kyo", &hex[2..])))
                .find(|path| path.is_file())
                .unwrap();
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

#[test]
fn merged_byte_capacity_counts_a_shared_unpublished_blob_once() {
    let scratch = tempfile::tempdir().unwrap();
    let left = scratch.path().join("left");
    let right = scratch.path().join("right");
    fs::create_dir(&left).unwrap();
    git(&left, &["init", "-q", "-b", "left"]);

    let shared = Blob("共有\r\n".into());
    let store = Store::new(&left);
    let shared_id = store.put_blob(&shared).unwrap();
    let shared_bytes = store.verify().unwrap().total_bytes();
    git(&left, &["add", "--", ".kyogo"]);
    git(&left, &["commit", "-qm", "shared blob"]);
    git(&left, &["worktree", "add", "-qb", "right", right.to_str().unwrap()]);

    let mut sizes = Vec::new();
    for (repo, text) in [(&left, "左側"), (&right, "右側の別の本文")] {
        let branch = Store::new(repo);
        branch.put_blob(&Blob(text.into())).unwrap();
        sizes.push(branch.verify().unwrap().total_bytes());
        git(repo, &["add", "--", ".kyogo"]);
        git(repo, &["commit", "-qm", "branch blob"]);
    }
    let branch_limit = StoreLimits { max_records: 3, max_bytes: *sizes.iter().max().unwrap() };
    for repo in [&left, &right] {
        assert_eq!(Store::new(repo).verify_with_limits(branch_limit).unwrap().objects().len(), 2);
    }

    git(&left, &["merge", "--no-ff", "right", "-m", "union"]);
    let union_bytes = sizes.iter().sum::<u64>() - shared_bytes;
    assert!(matches!(
        store.verify_with_limits(branch_limit),
        Err(Error::CapacityExceeded { operation: "verify", records: 3, bytes, .. }) if bytes == union_bytes
    ));
    let exact = StoreLimits { max_bytes: union_bytes, ..branch_limit };
    let verified = store.verify_with_limits(exact).unwrap();
    assert_eq!(verified.total_bytes(), exact.max_bytes);
    assert!(verified.reachable_blobs().is_empty());
    assert_eq!(store.with_write_limits(branch_limit).put_blob(&shared).unwrap(), shared_id);
    assert!(git(&left, &["status", "--porcelain"]).is_empty());
}

fn install_frozen_records(repo: &Path) {
    use sha2::{Digest, Sha256};

    for (version, records) in [
        ("v1", [
            include_bytes!("fixtures/experimental-v1/blob.kyo").as_slice(),
            include_bytes!("fixtures/experimental-v1/body.kyo").as_slice(),
            include_bytes!("fixtures/experimental-v1/event.kyo").as_slice(),
        ]),
        ("v2", [
            include_bytes!("fixtures/experimental-v2/blob.kyo").as_slice(),
            include_bytes!("fixtures/experimental-v2/body.kyo").as_slice(),
            include_bytes!("fixtures/experimental-v2/event.kyo").as_slice(),
        ]),
    ] {
        for bytes in records {
            let id = format!("{:x}", Sha256::digest(bytes));
            let path = repo.join(format!(".kyogo/objects/{version}/{}/{}.kyo", &id[..2], &id[2..]));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }
}

fn assert_frozen_reader(repo: &Path, mixed: bool) {
    let Some(probe) = std::env::var_os("KYOGO_FROZEN_READER") else {
        assert!(std::env::var_os("KYOGO_REQUIRE_FROZEN_READER").is_none(),
            "build the e4e8349 probe and set KYOGO_FROZEN_READER");
        return;
    };
    for action in ["verify", "read", "blob", "commit"] {
        let output = Command::new(&probe).arg(repo).arg(action).output().unwrap();
        if mixed {
            assert_eq!(output.status.code(), Some(4), "{action}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("v3"), "{output:?}");
        } else {
            assert!(output.status.success(), "{action}: {output:?}");
            if action == "verify" {
                assert_eq!(String::from_utf8_lossy(&output.stdout).trim(),
                    "93b8b2fa4f94a9f5b0d51ab44ab18a3c4844403bb506281f98f95fd617230827");
            }
        }
    }
}

fn assert_preimport_cli(repo: &Path) {
    let Some(cli) = std::env::var_os("KYOGO_PREIMPORT_CLI") else {
        assert!(std::env::var_os("KYOGO_REQUIRE_FROZEN_READER").is_none(),
            "build the bdfa434 CLI and set KYOGO_PREIMPORT_CLI");
        return;
    };
    let physical = Command::new(&cli).arg("--root").arg(repo).arg("verify").output().unwrap();
    assert!(physical.status.success(), "{physical:?}");
    let semantic = Command::new(&cli).arg("--root").arg(repo)
        .args(["verify", "--domain"]).output().unwrap();
    assert_eq!(semantic.status.code(), Some(2), "{semantic:?}");
    assert!(String::from_utf8_lossy(&semantic.stderr).contains("TrackingBase"), "{semantic:?}");
}

fn schema_object_path(id: ObjectId) -> String {
    let id = id.to_string();
    format!(".kyogo/objects/v3/{}/{}.kyo", &id[..2], &id[2..])
}

fn stage_store(repo: &Path) {
    git(repo, &["add", "--", ".kyogo/.gitattributes", ".kyogo/objects"]);
}

fn copy_index(repo: &Path, destination: &Path) {
    let prefix = format!("--prefix={}/", destination.display());
    git(repo, &["checkout-index", "--all", &prefix]);
}

#[test]
fn migrated_states_survive_git_merge_rebase_and_a_fresh_checkout() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "--initial-branch=main"]);
    git(root, &["config", "core.autocrlf", "true"]);
    install_frozen_records(root);
    assert_frozen_reader(root, false);
    let store = Store::new(root);
    let (clean, left) = migration_fixture::states(root, "left-side value");
    let (_, right) = migration_fixture::states(root, "right-side value");
    assert_ne!(left.patch, right.patch);

    let initial = import_v3(&store, "synthetic", "migrate-base", &BTreeSet::new(), &clean).unwrap();
    let before_old_attempt = store.verify().unwrap();
    assert_frozen_reader(root, true);
    assert_eq!(store.verify().unwrap().objects(), before_old_attempt.objects());

    stage_store(root);
    git(root, &["commit", "-m", "mixed generations"]);
    git(root, &["branch", "alternate"]);

    let left_id = import_v3(&store, "synthetic", "migrate-left", &[initial].into(), &left).unwrap();
    git(root, &["add", "--", &schema_object_path(left_id)]);
    let partial = tempfile::tempdir().unwrap();
    copy_index(root, partial.path());
    let partial_store = Store::new(partial.path());
    let inventory = store.verify().unwrap();
    let left_event = &inventory.events()[&left_id];
    assert!(matches!(partial_store.verify(), Err(Error::MissingObject(id)) if left_event.bodies.contains(&id)));

    stage_store(root);
    let complete = tempfile::tempdir().unwrap();
    copy_index(root, complete.path());
    assert_eq!(read_v3(&Store::new(complete.path()), left_id).unwrap(), left);
    git(root, &["commit", "-m", "left pending changes"]);
    let left_commit = git(root, &["rev-parse", "HEAD"]);

    git(root, &["switch", "alternate"]);
    let right_id = import_v3(&store, "synthetic", "migrate-right", &[initial].into(), &right).unwrap();
    stage_store(root);
    git(root, &["commit", "-m", "right pending changes"]);
    let right_commit = git(root, &["rev-parse", "HEAD"]);

    git(root, &["switch", "main"]);
    git(root, &["merge", "--no-ff", "--no-edit", "alternate"]);
    let merge_tree = git(root, &["rev-parse", "HEAD^{tree}"]);
    let check_mixed_history = |store: &Store| {
        let inventory = store.verify().unwrap();
        assert_eq!(inventory.heads("migration/tojihimo/synthetic"), [left_id, right_id].into());
        assert_eq!(*inventory.heads("synthetic-group").first().unwrap(),
            "93b8b2fa4f94a9f5b0d51ab44ab18a3c4844403bb506281f98f95fd617230827".parse().unwrap());
        assert_eq!(read_v3(store, initial).unwrap(), clean);
        assert_eq!(read_v3(store, left_id).unwrap(), left);
        assert_eq!(read_v3(store, right_id).unwrap(), right);
        inventory.objects().clone()
    };
    let merged = check_mixed_history(&store);

    git(root, &["switch", "alternate"]);
    git(root, &["rebase", left_commit.trim()]);
    assert_ne!(git(root, &["rev-parse", "HEAD"]), right_commit);
    assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"]), merge_tree);
    assert_eq!(check_mixed_history(&store), merged);

    let clone = tempfile::tempdir().unwrap();
    git(root, &["clone", "--no-local", "--no-checkout", ".", clone.path().to_str().unwrap()]);
    git(clone.path(), &["config", "core.autocrlf", "true"]);
    git(clone.path(), &["checkout", "alternate"]);
    let clone_store = Store::new(clone.path());
    assert_eq!(check_mixed_history(&clone_store), merged);
    assert_frozen_reader(clone.path(), true);
    assert_preimport_cli(clone.path());
    assert_eq!(clone_store.verify().unwrap().objects(), &merged);

    let paths = git(clone.path(), &["ls-files", "--", ".kyogo"]);
    assert!(!paths.contains(".work"));
    for path in paths.lines() {
        assert_eq!(fs::read(root.join(path)).unwrap(), fs::read(clone.path().join(path)).unwrap(), "{path}");
    }
    let checked_path = schema_object_path(left_id);
    let attrs = git(clone.path(), &["check-attr", "text", "ident", "filter", "working-tree-encoding", "--", &checked_path]);
    assert!(attrs.contains("text: unset"), "{attrs}");
    assert!(attrs.contains("ident: unset"), "{attrs}");
    assert!(attrs.contains("filter: unspecified"), "{attrs}");
    assert!(attrs.contains("working-tree-encoding: unspecified"), "{attrs}");

    // An overriding local Git attribute is invisible to physical verification
    // until Git actually rewrites a file. Recover by restoring the checkout.
    let override_path = clone.path().join(".git/info/attributes");
    fs::write(&override_path, format!("{checked_path} text eol=crlf\n")).unwrap();
    assert_eq!(clone_store.verify().unwrap().objects(), &merged);
    let attrs = git(clone.path(), &["check-attr", "eol", "--", &checked_path]);
    assert!(attrs.contains("eol: crlf"), "{attrs}");
    let converted = tempfile::tempdir().unwrap();
    copy_index(clone.path(), converted.path());
    let converted_bytes = fs::read(converted.path().join(&checked_path)).unwrap();
    assert!(converted_bytes.windows(2).any(|pair| pair == b"\r\n"));
    assert!(Store::new(converted.path()).verify().is_err());
    fs::remove_file(&override_path).unwrap();
    let restored = tempfile::tempdir().unwrap();
    copy_index(clone.path(), restored.path());
    assert_eq!(check_mixed_history(&Store::new(restored.path())), merged);

    assert!(matches!(import_v3(&clone_store, "synthetic", "migrate-stale", &[left_id].into(), &left),
        Err(Error::StaleParents { .. })));
    let both = [left_id, right_id].into();
    let resolved = import_v3(&clone_store, "synthetic", "migrate-resolve", &both, &left).unwrap();
    assert_eq!(clone_store.verify().unwrap().heads("migration/tojihimo/synthetic"), [resolved].into());
    assert_eq!(read_v3(&clone_store, resolved).unwrap(), left);
    assert_eq!(import_v3(&clone_store, "synthetic", "migrate-resolve", &both, &left).unwrap(), resolved);
    let verification = Command::new(env!("CARGO_BIN_EXE_kyogo"))
        .arg("--root").arg(clone.path()).args(["verify", "--domain"]).output().unwrap();
    assert!(verification.status.success(), "{verification:?}");
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BranchState {
    objects: BTreeMap<PathBuf, Vec<u8>>,
    events: BTreeMap<ObjectId, Event>,
}

impl BranchState {
    fn include(&mut self, other: &Self) {
        for (path, bytes) in &other.objects {
            if let Some(previous) = self.objects.insert(path.clone(), bytes.clone()) {
                assert_eq!(&previous, bytes, "changed bytes at {}", path.display());
            }
        }
        for (&id, event) in &other.events {
            if let Some(previous) = self.events.insert(id, event.clone()) {
                assert_eq!(&previous, event, "changed event at {id}");
            }
        }
    }

    fn record_write(&mut self, repo: &Path, id: ObjectId) {
        let Record::Event(event) = Store::new(repo).read(id).unwrap() else {
            panic!("receipt {id} is not an event");
        };
        self.include(&Self {
            objects: all_objects(repo),
            events: [(id, event)].into(),
        });
    }

    fn heads(&self, target: &str) -> BTreeSet<ObjectId> {
        let mut heads = BTreeSet::new();
        let mut parents = BTreeSet::new();
        for (&id, event) in &self.events {
            if event.target == target {
                heads.insert(id);
                parents.extend(event.parents.iter().copied());
            }
        }
        heads.difference(&parents).copied().collect()
    }

    fn check(&self, repo: &Path) {
        let store = Store::new(repo);
        let actual = store.verify().unwrap();
        assert_eq!(actual.events(), &self.events);
        assert_eq!(all_objects(repo), self.objects);
        assert_eq!(actual.heads("raw"), self.heads("raw"));
        assert_eq!(
            kyogo::correspondence::Correspondence::new(&store).heads("bounds").unwrap(),
            self.heads("group/bounds")
        );
        assert!(git(repo, &["status", "--porcelain", "--untracked-files=all"]).is_empty());
    }
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Raw(usize),
    Typed(usize),
    MergeInto(usize),
}

fn next_random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn seeded_interleavings_merge_raw_and_typed_history_as_a_byte_exact_union() {
    use kyogo::correspondence::{Correspondence, GroupRevision};

    const SEEDS: [u64; 8] = [
        0x0871, 0x1962, 0x2ab3, 0x3bc4, 0x4cd5, 0x5de6, 0x6ef7, 0x7f08,
    ];
    let branches = ["left", "right"];
    for seed in SEEDS {
        let root = tempfile::tempdir().unwrap();
        let repos = branches.map(|branch| root.path().join(branch));
        fs::create_dir(&repos[0]).unwrap();
        git(&repos[0], &["init", "-q", "-b", branches[0]]);
        git(&repos[0], &["config", "core.autocrlf", "true"]);

        let mut revision: GroupRevision =
            serde_json::from_str(include_str!("fixtures/k02/group.json")).unwrap();
        let base = Correspondence::new(&Store::new(&repos[0]))
            .revise("seed-group", &BTreeSet::new(), &revision)
            .unwrap();
        let mut baseline = BranchState::default();
        baseline.record_write(&repos[0], base);
        stage_store(&repos[0]);
        git(&repos[0], &["commit", "-qm", "baseline"]);
        git(&repos[0], &["worktree", "add", "-qb", branches[1], repos[1].to_str().unwrap()]);
        let mut states = [baseline.clone(), baseline];

        // Force divergence on both targets before the first merge. Vary
        // both the operation order and the merge direction across seeds.
        let mut random = seed;
        let first = (next_random(&mut random) % 2) as usize;
        let mut actions = vec![
            Action::Raw(first), Action::Typed(1 - first),
            Action::Typed(first), Action::Raw(1 - first), Action::MergeInto(first),
        ];
        actions.extend((0..14).map(|_| {
            let choice = next_random(&mut random);
            let branch = (choice & 1) as usize;
            match (choice >> 1) % 3 {
                0 => Action::Raw(branch),
                1 => Action::Typed(branch),
                _ => Action::MergeInto(branch),
            }
        }));
        actions.extend([Action::MergeInto(1 - first), Action::MergeInto(first)]);

        for (step, action) in actions.into_iter().enumerate() {
            eprintln!("seed {seed:#06x}, step {step}: {action:?}");
            let operation = format!("synthetic-{seed:x}-{step}");
            let branch = match action {
                Action::MergeInto(branch) => {
                    let source = states[1 - branch].clone();
                    states[branch].include(&source);
                    git(&repos[branch], &["merge", "-q", "--no-edit", branches[1 - branch]]);
                    if step == 4 {
                        assert_eq!(states[branch].heads("raw").len(), 2);
                        assert_eq!(states[branch].heads("group/bounds").len(), 2);
                    }
                    states[branch].check(&repos[branch]);
                    continue;
                }
                Action::Raw(branch) | Action::Typed(branch) => branch,
            };
            let repo = &repos[branch];
            let store = Store::new(repo);
            let state = &mut states[branch];
            let id = match action {
                Action::Raw(_) => {
                    let blob = Blob(format!("shared synthetic text {}\r\nλ\ttext\n", step % 3));
                    let blob_id = store.put_blob(&blob).unwrap();
                    let mut evidence = body(BodyKind::Confirmation, &operation);
                    evidence.blobs.insert(blob_id);
                    let bodies = [evidence];
                    let request = event(
                        &operation, "raw", EventKind::Confirmation, state.heads("raw"), &bodies,
                    );
                    let id = store.commit(&request, &bodies).unwrap();
                    assert_eq!(id, Record::Event(request).id().unwrap());
                    id
                }
                Action::Typed(_) => {
                    let domain = Correspondence::new(&store);
                    let parents = state.heads("group/bounds");
                    if parents.len() > 1 {
                        let selected = parents.iter().nth(step % parents.len()).copied().unwrap();
                        domain.resolve("bounds", &operation, &parents, selected).unwrap()
                    } else {
                        revision.retired = step % 2 == 0;
                        domain.revise(&operation, &parents, &revision).unwrap()
                    }
                }
                Action::MergeInto(_) => unreachable!(),
            };
            state.record_write(repo, id);
            stage_store(repo);
            git(repo, &["commit", "-qm", &operation]);
            state.check(repo);
        }
        assert_eq!(states[0], states[1], "seed {seed:#06x} did not converge");
    }
}
