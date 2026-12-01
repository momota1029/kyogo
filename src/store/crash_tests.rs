use std::{
    cell::RefCell,
    io::{self, Read, Write},
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    process::{Child, Command, ExitStatus, Stdio},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    BodyKind, EventKind,
    correspondence::{Correspondence, GroupRevision},
    layout::failpoint::{self, Step},
};

const TIMEOUT: Duration = Duration::from_secs(15);
const SIGKILL: i32 = 9;
const EIO: i32 = 5;

fn wait_for<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "worker timed out");
        thread::sleep(Duration::from_millis(2));
    }
}

// A blocked child either gets one byte to continue or is killed by the parent.
// The guard also reaps it if an assertion fails.
struct Worker {
    child: Child,
    ready: PathBuf,
}

impl Worker {
    fn spawn(repo: &Path, ready: PathBuf, mode: &str, args: &[&str]) -> Self {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "store::crash_tests::worker", "--nocapture"])
            .env("KYOGO_CRASH_REPO", repo)
            .env("KYOGO_CRASH_READY", &ready)
            .env("KYOGO_CRASH_MODE", mode)
            .env("KYOGO_CRASH_ARGS", args.join("\n"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        Self { child, ready }
    }

    fn wait_ready(&mut self) {
        wait_for(|| {
            assert_eq!(self.child.try_wait().unwrap(), None, "worker exited before checkpoint");
            self.ready.is_dir().then_some(())
        });
    }

    fn resume(&mut self) {
        self.child.stdin.take().unwrap().write_all(b"r").unwrap();
    }

    fn finish(&mut self) -> ExitStatus {
        wait_for(|| self.child.try_wait().unwrap())
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        assert_eq!(self.finish().signal(), Some(SIGKILL));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pause(ready: &Path) {
    fs::create_dir(ready).unwrap();
    let mut resume = [0];
    io::stdin().read_exact(&mut resume).unwrap();
    assert_eq!(&resume, b"r");
}

fn write_case(repo: &Path, case: &str, parent: Option<ObjectId>) -> Result<ObjectId> {
    let store = Store::new(repo);
    let parents = parent.into_iter().collect();
    match case {
        "blob" => store.put_blob(&Blob("合成テキスト\r\nsecond\tline\n".into())),
        "raw" => {
            let blob = Blob("raw synthetic source\r\n".into());
            let blob_id = Record::Blob(blob.clone()).id()?;
            let bodies = [BodyKind::Snapshot, BodyKind::Confirmation].map(|kind| Body {
                kind,
                fields: [("c".into(), format!("Synthetic {kind:?}\n"))].into(),
                blobs: [blob_id].into(),
            });
            let event = Event {
                kind: EventKind::Confirmation,
                operation_id: "raw-update".into(),
                target: "raw-target".into(),
                parents,
                bodies: bodies.iter().map(|body| Record::Body(body.clone()).id().unwrap()).collect(),
            };
            store.commit_batch(&event, &CommitBatch {
                blobs: &[blob], bodies: &bodies, ..CommitBatch::default()
            })
        }
        "typed" | "typed-fresh" => revise_group(&store, "retire-group", &parents, true),
        _ => panic!("unknown case {case}"),
    }
}

fn revise_group(store: &Store, operation: &str, parents: &BTreeSet<ObjectId>, retired: bool)
    -> Result<ObjectId>
{
    let mut revision: GroupRevision = serde_json::from_str(include_str!(
        "../../tests/fixtures/k02/group.json"
    )).unwrap();
    revision.retired = retired;
    Correspondence::new(store).revise(operation, parents, &revision)
}

fn seed(repo: &Path, case: &str) -> Option<ObjectId> {
    (case == "typed").then(|| {
        revise_group(&Store::new(repo), "initial-group", &BTreeSet::new(), false).unwrap()
    })
}

#[derive(Debug)]
struct Checkpoint {
    step: Step,
    path: PathBuf,
}

impl Checkpoint {
    fn name(&self) -> String {
        format!("{:?}\t{}", self.step, self.path.display())
    }
}

#[test]
fn worker() {
    let Some(repo) = std::env::var_os("KYOGO_CRASH_REPO").map(PathBuf::from) else {
        return;
    };
    let ready = PathBuf::from(std::env::var_os("KYOGO_CRASH_READY").unwrap());
    let mode = std::env::var("KYOGO_CRASH_MODE").unwrap();
    let args = std::env::var("KYOGO_CRASH_ARGS").unwrap();
    let args: Vec<_> = args.split('\n').collect();

    match mode.as_str() {
        "crash" => {
            let cutoff = args[2].parse::<usize>().unwrap();
            let checkpoint = args[3].to_owned();
            let trace_root = repo.clone();
            let mut index = 0;
            failpoint::set(move |step, path| {
                if index == cutoff {
                    let point = Checkpoint { step, path: path.strip_prefix(&trace_root).unwrap().into() };
                    assert_eq!(point.name(), checkpoint);
                    pause(&ready);
                }
                index += 1;
                Ok(())
            });
            let parent = (!args[1].is_empty()).then(|| args[1].parse().unwrap());
            write_case(&repo, args[0], parent).unwrap();
            panic!("writer completed without being killed");
        }
        "writer" => {
            let (body, event) = competing_event(args[0]);
            let store = Store::new(&repo);
            let event_path = store.object_path(Record::Event(event.clone()).id().unwrap());
            let gate = args[1].to_owned();
            failpoint::set(move |step, path| {
                if (gate == "link" && step == Step::BeforeLink && path == event_path)
                    || (gate == "lock" && step == Step::BeforeExclusiveLock)
                {
                    pause(&ready);
                }
                Ok(())
            });
            let result = store.commit(&event, &[body]);
            if args[2] == "stale" {
                assert!(matches!(result, Err(Error::StaleParents { .. })), "{result:?}");
            } else {
                assert_eq!(result.unwrap(), Record::Event(event).id().unwrap());
            }
        }
        "link" => {
            let dest = repo.join("object.kyo");
            failpoint::set(move |step, _| {
                if step == Step::BeforeLink {
                    pause(&ready);
                }
                Ok(())
            });
            let bytes = format!("k1\tb\n{}\r\n", args[0]);
            let published = layout::publish_file(&dest, &repo.join("work"), bytes.as_bytes()).unwrap();
            assert_eq!(published, args[1] == "wins");
        }
        _ => panic!("unknown mode {mode}"),
    }
}

struct ObjectFile {
    path: PathBuf,
    bytes: Vec<u8>,
}

fn manifest(repo: &Path, inventory: &Inventory) -> BTreeMap<ObjectId, ObjectFile> {
    let store = Store::new(repo);
    inventory.objects().iter().map(|&id| {
        let generation = if inventory.is_schema(id) { Generation::SCHEMA } else { Generation::WRITE };
        let path = path_in_generation(&store.version_path(generation), id);
        let bytes = fs::read(&path).unwrap();
        (id, ObjectFile { path: path.strip_prefix(repo).unwrap().into(), bytes })
    }).collect()
}

fn assert_state(
    repo: &Path,
    expected: &BTreeSet<ObjectId>,
    files: &BTreeMap<ObjectId, ObjectFile>,
    committed: &Inventory,
    case: &str,
) {
    let store = Store::new(repo);
    let actual = store.verify().unwrap();
    assert_eq!(actual.objects(), expected);
    for id in expected {
        let file = &files[id];
        assert_eq!(fs::read(repo.join(&file.path)).unwrap(), file.bytes, "{id}");
        store.read(*id).unwrap();
    }
    let mut events = Inventory {
        events: committed.events().iter()
            .filter(|(id, _)| expected.contains(id))
            .map(|(&id, event)| (id, event.clone()))
            .collect(),
        bodies: committed.bodies.clone(),
        blobs: committed.blobs.clone(),
        ..Inventory::default()
    };
    events.replay().unwrap();
    assert_eq!(actual.events(), events.events());
    assert_eq!(actual.heads, events.heads);
    assert_eq!(actual.reachable_bodies(), events.reachable_bodies());
    assert_eq!(actual.reachable_blobs(), events.reachable_blobs());
    if matches!(case, "typed" | "typed-fresh") {
        let heads = Correspondence::new(&store).heads("bounds").unwrap();
        assert_eq!(heads, events.heads("group/bounds"));
    }
}

fn staging_files(repo: &Path) -> Vec<PathBuf> {
    let work = repo.join(".kyogo/.work");
    match fs::read_dir(&work) {
        Ok(entries) => entries.map(|entry| entry.unwrap().path()).filter(|path| {
            path.file_name().unwrap().as_encoded_bytes().starts_with(b"publish-")
        }).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("{}: {e}", work.display()),
    }
}

fn trace_write(repo: &Path, case: &str, parent: Option<ObjectId>) -> (ObjectId, Vec<Checkpoint>) {
    let points = Rc::new(RefCell::new(Vec::new()));
    let trace = Rc::clone(&points);
    let root = repo.to_path_buf();
    failpoint::set(move |step, path| {
        trace.borrow_mut().push(Checkpoint { step, path: path.strip_prefix(&root).unwrap().into() });
        Ok(())
    });
    let id = write_case(repo, case, parent);
    failpoint::clear();
    (id.unwrap(), Rc::try_unwrap(points).unwrap().into_inner())
}

// A file link needs a sync of its containing directory. Every ancestor created
// during the write also needs a sync of its parent after its own creation.
fn link_synced(path: &Path, linked_at: usize, trace: &[Checkpoint]) -> bool {
    let synced_after = |directory: &Path, index| {
        trace[index + 1..].iter().any(|point| {
            point.step == Step::DirectorySynced && point.path == directory
        })
    };
    synced_after(path.parent().unwrap(), linked_at)
        && path.ancestors().skip(1).filter_map(|directory| {
            trace.iter().position(|point| {
                point.step == Step::DirectoryCreated && point.path == directory
            }).map(|created_at| (directory, created_at))
        }).all(|(directory, created_at)| synced_after(directory.parent().unwrap(), created_at))
}

#[test]
fn sigkill_and_loss_of_unsynced_object_links_at_every_publication_step() {
    for case in ["blob", "raw", "typed-fresh", "typed"] {
        let reference = tempfile::tempdir().unwrap();
        let parent = seed(reference.path(), case);
        let base = Store::new(reference.path()).verify().unwrap();
        let (receipt, trace) = trace_write(reference.path(), case, parent);
        let committed = Store::new(reference.path()).verify().unwrap();
        let files = manifest(reference.path(), &committed);
        assert!(trace.iter().any(|point| point.step == Step::TempPartiallyWritten));
        assert!(trace.iter().any(|point| point.step == Step::DirectorySynced && point.path.as_os_str().is_empty()));

        let mut visible = base.objects().clone();
        let mut staged = false;
        for (index, point) in trace.iter().enumerate() {
            let sandbox = tempfile::tempdir().unwrap();
            let repo = sandbox.path().join("repo");
            fs::create_dir(&repo).unwrap();
            assert_eq!(seed(&repo, case), parent);
            let parent_arg = parent.map(|id| id.to_string()).unwrap_or_default();
            let mut child = Worker::spawn(&repo, sandbox.path().join("ready"), "crash", &[
                case, &parent_arg, &index.to_string(), &point.name(),
            ]);
            child.wait_ready();
            child.kill();

            if point.step == Step::Linked {
                if let Some((&id, _)) = files.iter().find(|(_, file)| file.path == point.path) {
                    visible.insert(id);
                }
            }
            match point.step {
                Step::TempCreated => staged = true,
                Step::TempRemoved => staged = false,
                _ => {}
            }
            assert_state(&repo, &visible, &files, &committed, case);
            let staging = staging_files(&repo);
            assert_eq!(staging.len(), usize::from(staged), "{case}: {point:?}");
            if matches!(point.step, Step::TempCreated | Step::TempPartiallyWritten) {
                let total = match point.path.file_name().unwrap().to_str().unwrap() {
                    ".gitignore" => WORK_IGNORE.len(),
                    ".gitattributes" => GIT_ATTRIBUTES.len(),
                    _ => files.values().find(|file| file.path == point.path).unwrap().bytes.len(),
                };
                let written = if point.step == Step::TempCreated { 0 } else { total / 2 };
                assert_eq!(fs::metadata(&staging[0]).unwrap().len(), written as u64);
                assert!(!repo.join(&point.path).exists());
            }

            // Model loss of unflushed directory entries with reversible renames.
            // Completed links and the initial store are kept intact.
            let prefix = &trace[..=index];
            let unsynced: Vec<_> = visible.difference(base.objects()).copied().filter(|id| {
                let path = &files[id].path;
                let linked_at = prefix.iter().position(|p| p.step == Step::Linked && p.path == *path).unwrap();
                !link_synced(path, linked_at, prefix)
            }).collect();
            for mask in 1..(1usize << unsynced.len()) {
                let mut surviving = visible.clone();
                let dropped: Vec<_> = unsynced.iter().enumerate().filter(|(bit, _)| mask & (1 << bit) != 0)
                    .map(|(_, &id)| {
                        let original = repo.join(&files[&id].path);
                        let held = sandbox.path().join(id.to_string());
                        fs::rename(&original, &held).unwrap();
                        surviving.remove(&id);
                        (held, original)
                    }).collect();
                assert_state(&repo, &surviving, &files, &committed, case);
                if mask + 1 < (1usize << unsynced.len()) {
                    for (held, original) in dropped {
                        fs::rename(held, original).unwrap();
                    }
                }
            }

            assert_eq!(write_case(&repo, case, parent).unwrap(), receipt, "{case}: {point:?}");
            assert_state(&repo, committed.objects(), &files, &committed, case);
            assert!(staging_files(&repo).is_empty());
            for file in files.values() {
                assert_eq!(fs::metadata(repo.join(&file.path)).unwrap().nlink(), 1);
            }
            assert_eq!(fs::read(repo.join(".kyogo/.work/.gitignore")).unwrap(), WORK_IGNORE);
            assert_eq!(fs::read(repo.join(".kyogo/.gitattributes")).unwrap(), GIT_ATTRIBUTES);
        }
        assert_eq!(&visible, committed.objects());
        eprintln!("{case}: {} SIGKILL checkpoints", trace.len());
    }
}

#[test]
fn sync_errors_leave_valid_state_and_allow_identical_retry() {
    for case in ["blob", "raw", "typed-fresh", "typed"] {
        let reference = tempfile::tempdir().unwrap();
        let parent = seed(reference.path(), case);
        let base = Store::new(reference.path()).verify().unwrap();
        let (receipt, trace) = trace_write(reference.path(), case, parent);
        let committed = Store::new(reference.path()).verify().unwrap();
        let files = manifest(reference.path(), &committed);
        let mut visible = base.objects().clone();
        let mut errors = 0;
        for (cutoff, point) in trace.iter().enumerate() {
            if point.step == Step::Linked {
                if let Some((&id, _)) = files.iter().find(|(_, file)| file.path == point.path) {
                    visible.insert(id);
                }
            }
            if !matches!(point.step, Step::BeforeFileSync | Step::BeforeDirectorySync) {
                continue;
            }
            errors += 1;
            let repo = tempfile::tempdir().unwrap();
            assert_eq!(seed(repo.path(), case), parent);
            let mut index = 0;
            failpoint::set(move |step, path| {
                if index == cutoff {
                    assert!(matches!(step, Step::BeforeFileSync | Step::BeforeDirectorySync));
                    return Err(Error::io(path, io::Error::from_raw_os_error(EIO)));
                }
                index += 1;
                Ok(())
            });
            let error = write_case(repo.path(), case, parent).unwrap_err();
            failpoint::clear();
            assert!(matches!(error, Error::Io { path, source }
                if path == repo.path().join(&point.path) && source.raw_os_error() == Some(EIO)));
            assert_state(repo.path(), &visible, &files, &committed, case);
            assert!(staging_files(repo.path()).is_empty());
            assert_eq!(write_case(repo.path(), case, parent).unwrap(), receipt);
            assert_state(repo.path(), committed.objects(), &files, &committed, case);
        }
        eprintln!("{case}: {errors} injected sync errors");
    }
}

fn competing_event(operation: &str) -> (Body, Event) {
    let body = Body {
        kind: BodyKind::Confirmation,
        fields: [("c".into(), format!("synthetic evidence by {operation}"))].into(),
        blobs: BTreeSet::new(),
    };
    let event = Event {
        kind: EventKind::Confirmation,
        operation_id: operation.into(),
        target: "competing-target".into(),
        parents: BTreeSet::new(),
        bodies: [Record::Body(body.clone()).id().unwrap()].into(),
    };
    (body, event)
}

#[test]
fn separate_writers_serialize_and_kernel_releases_lock_after_sigkill() {
    use std::fs::TryLockError;

    for kill_first in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();

        let mut first = Worker::spawn(&repo, root.path().join("first-ready"), "writer", &[
            "first", "link", "ok",
        ]);
        first.wait_ready();
        let store = Store::new(&repo);
        let lock = fs::File::open(store.work_path().join("lock")).unwrap();
        assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
        assert!(matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)));

        let (_, a) = competing_event("first");
        let (_, b) = competing_event("second");
        let a_id = Record::Event(a.clone()).id().unwrap();
        let b_id = Record::Event(b.clone()).id().unwrap();
        assert!(!store.object_path(a_id).exists());
        assert!(store.object_path(*a.bodies.first().unwrap()).is_file());
        assert!(!store.object_path(*b.bodies.first().unwrap()).exists());
        assert_eq!(staging_files(&repo).len(), 1);

        let second_result = if kill_first { "ok" } else { "stale" };
        let mut second = Worker::spawn(&repo, root.path().join("second-ready"), "writer", &[
            "second", "lock", second_result,
        ]);
        second.wait_ready();
        second.resume();
        if kill_first {
            first.kill();
        } else {
            first.resume();
            assert!(first.finish().success());
        }
        assert!(second.finish().success());

        let inventory = store.verify().unwrap();
        let mut objects = a.bodies.clone();
        let (winner, winner_id) = if kill_first {
            objects.extend(&b.bodies);
            (b, b_id)
        } else {
            (a, a_id)
        };
        objects.insert(winner_id);
        assert_eq!(inventory.objects(), &objects);
        assert_eq!(inventory.heads(&winner.target), [winner_id].into());
        assert_eq!(inventory.events(), &[(winner_id, winner)].into());
        assert!(staging_files(&repo).is_empty());
    }
}

#[test]
fn racing_hard_links_publish_only_one_byte_sequence() {
    // Bypass the store lock here to exercise AlreadyExists from hard_link,
    // since both processes have already checked that the destination is absent.
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    let work = repo.join("work");
    fs::create_dir_all(&work).unwrap();
    let dest = repo.join("object.kyo");
    let first = "k1\tb\nλ first\r\n";
    let second = "k1\tb\nλ second\r\n";
    let first_payload = "λ first";
    let second_payload = "λ second";
    let mut a = Worker::spawn(&repo, root.path().join("a-ready"), "link", &[first_payload, "wins"]);
    let mut b = Worker::spawn(&repo, root.path().join("b-ready"), "link", &[second_payload, "loses"]);
    a.wait_ready();
    b.wait_ready();
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(&work).unwrap().count(), 2);
    a.resume();
    assert!(a.finish().success());
    assert_eq!(fs::read(&dest).unwrap(), first.as_bytes());
    let winner = fs::metadata(&dest).unwrap();
    b.resume();
    assert!(b.finish().success());
    assert_eq!(fs::read(&dest).unwrap(), first.as_bytes());
    assert_ne!(fs::read(&dest).unwrap(), second.as_bytes());
    let final_file = fs::metadata(&dest).unwrap();
    assert_eq!(final_file.ino(), winner.ino());
    assert_eq!(final_file.nlink(), 1);
    assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
}

#[test]
fn next_writer_cleans_owned_temps_and_preserves_unrelated_work_entries() {
    let repo = tempfile::tempdir().unwrap();
    let store = Store::new(repo.path());
    let blob = Blob("stable synthetic text".into());
    let id = store.put_blob(&blob).unwrap();
    let work = store.work_path();
    let orphan = work.join("publish-a1B2c3");
    let unrelated = work.join("publish-user-data");
    let legacy = work.join(".tmpa1B2c3");
    let symlink = work.join("publish-A12345");
    fs::write(&orphan, b"partial").unwrap();
    fs::write(&unrelated, b"keep").unwrap();
    fs::write(&legacy, b"old writer staging").unwrap();
    std::os::unix::fs::symlink(&unrelated, &symlink).unwrap();
    let lock_inode = fs::metadata(work.join("lock")).unwrap().ino();

    assert_eq!(store.verify().unwrap().objects(), &[id].into());
    assert!(orphan.exists());
    assert_eq!(store.put_blob(&blob).unwrap(), id);
    assert!(!orphan.exists());
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    assert_eq!(fs::read(&legacy).unwrap(), b"old writer staging");
    assert!(fs::symlink_metadata(&symlink).unwrap().file_type().is_symlink());
    assert_eq!(fs::metadata(work.join("lock")).unwrap().ino(), lock_inode);
}
