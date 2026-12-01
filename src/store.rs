use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, ReadDir},
    path::{Path, PathBuf},
};

use crate::{
    Blob, Body, Error, Event, FORMAT_VERSION, MAX_RECORD_BYTES, ObjectId, Record, Result,
    format::{self, Encoded},
    layout,
};

const MAX_RECORDS: usize = 10_000;
const MAX_STORE_BYTES: usize = 128 * 1024 * 1024;
const WORK_IGNORE: &[u8] = b"*\n";
const GIT_ATTRIBUTES: &[u8] = b".gitattributes -text -ident !filter !working-tree-encoding\n\
objects/** -text diff -merge -ident !filter !working-tree-encoding\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Publication {
    Bodies,
    Event,
}

/// Verified objects and the history reconstructed from their published events.
#[derive(Debug, Default)]
pub struct Inventory {
    objects: BTreeSet<ObjectId>,
    blobs: BTreeSet<ObjectId>,
    bodies: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    events: BTreeMap<ObjectId, Event>,
    operations: BTreeMap<String, ObjectId>,
    heads: BTreeMap<String, BTreeSet<ObjectId>>,
    size: usize,
}

impl Inventory {
    /// Lists all verified IDs, including bodies that have yet to be published by an event.
    pub fn objects(&self) -> &BTreeSet<ObjectId> {
        &self.objects
    }

    /// Lists all published events, indexed by their content address.
    pub fn events(&self) -> &BTreeMap<ObjectId, Event> {
        &self.events
    }

    /// Returns the event tips for this target, retaining concurrent tips after a Git merge.
    pub fn heads(&self, target: &str) -> BTreeSet<ObjectId> {
        self.heads.get(target).cloned().unwrap_or_default()
    }

    /// Returns bodies referenced by published events.
    pub fn reachable_bodies(&self) -> BTreeSet<ObjectId> {
        self.events
            .values()
            .flat_map(|event| event.bodies.iter().copied())
            .collect()
    }

    /// Returns blobs used by bodies referenced from published events.
    pub fn reachable_blobs(&self) -> BTreeSet<ObjectId> {
        self.reachable_bodies()
            .into_iter()
            .flat_map(|id| self.bodies[&id].iter().copied())
            .collect()
    }

    fn replay(&mut self) -> Result<()> {
        for blobs in self.bodies.values() {
            for &blob in blobs {
                self.require_blob(blob)?;
            }
        }
        for (&id, event) in &self.events {
            if self
                .operations
                .insert(event.operation_id.clone(), id)
                .is_some()
            {
                return Err(Error::OperationReuse(event.operation_id.clone()));
            }
            self.heads
                .entry(event.target.clone())
                .or_default()
                .insert(id);
        }
        for event in self.events.values() {
            for parent in &event.parents {
                let prior = self
                    .events
                    .get(parent)
                    .ok_or(Error::MissingObject(*parent))?;
                if prior.target != event.target {
                    return Err(Error::invalid(format!(
                        "parent {parent} has a different target"
                    )));
                }
                self.heads.get_mut(&event.target).unwrap().remove(parent);
            }
            for body in &event.bodies {
                self.require_body(*body)?;
            }
        }
        Ok(())
    }

    fn require_body(&self, id: ObjectId) -> Result<()> {
        self.require_kind(id, self.bodies.contains_key(&id), "body")
    }

    fn require_blob(&self, id: ObjectId) -> Result<()> {
        self.require_kind(id, self.blobs.contains(&id), "blob")
    }

    fn require_kind(&self, id: ObjectId, found: bool, kind: &str) -> Result<()> {
        if found {
            Ok(())
        } else if self.objects.contains(&id) {
            Err(Error::invalid(format!("expected {kind} at {id}")))
        } else {
            Err(Error::MissingObject(id))
        }
    }

    fn check_capacity(&self, added_count: usize, added_bytes: usize) -> Result<()> {
        if self.objects.len() + added_count > MAX_RECORDS
            || self.size + added_bytes > MAX_STORE_BYTES
        {
            return Err(Error::invalid(
                "store exceeds the record count or total size limit",
            ));
        }
        Ok(())
    }
}

/// Append-only object store in a repository's `.kyogo` directory.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Points to a repository root without creating or changing files.
    pub fn new(repository_root: impl AsRef<Path>) -> Self {
        let repository_root = repository_root.as_ref();
        let repository_root = if repository_root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            repository_root
        };
        Self {
            root: repository_root.join(".kyogo"),
        }
    }

    /// Returns the on-disk location for an experimental-format object.
    pub fn object_path(&self, id: ObjectId) -> PathBuf {
        let name = id.to_string();
        self.version_path()
            .join(&name[..2])
            .join(format!("{}.kyo", &name[2..]))
    }

    /// Reads and verifies one object by address.
    pub fn read(&self, id: ObjectId) -> Result<Record> {
        let path = self.object_path(id);
        for parent in [
            self.root.clone(),
            self.objects_path(),
            self.version_path(),
            path.parent().unwrap().to_path_buf(),
        ] {
            if !layout::directory(&parent)? {
                return Err(Error::MissingObject(id));
            }
        }
        if !layout::regular_file(&path)? {
            return Err(Error::MissingObject(id));
        }
        Ok(read_object(&path, id)?.0)
    }

    /// Verifies every object and reconstructs the history without creating files.
    pub fn verify(&self) -> Result<Inventory> {
        if let Some(_lock) = self.shared_lock()? {
            return self.scan();
        }
        let scanned = self.scan();
        // A fresh checkout can acquire its first writer while an unlocked scan is in progress.
        if let Some(_lock) = self.shared_lock()? {
            return self.scan();
        }
        scanned
    }

    /// Stores large text once for use by multiple bodies.
    pub fn put_blob(&self, blob: &Blob) -> Result<ObjectId> {
        self.put_data(Record::Blob(blob.clone()))
    }

    /// Stores an immutable body with references to previously published blobs.
    pub fn put_body(&self, body: &Body) -> Result<ObjectId> {
        self.put_data(Record::Body(body.clone()))
    }

    fn put_data(&self, record: Record) -> Result<ObjectId> {
        let _lock = self.exclusive_lock()?;
        let inventory = self.scan()?;
        if let Record::Body(body) = &record {
            for &id in &body.blobs {
                inventory.require_blob(id)?;
            }
        }
        let encoded = format::encode(&record)?;
        if !inventory.objects.contains(&encoded.id) {
            inventory.check_capacity(1, encoded.bytes.len())?;
        }
        self.publish(&encoded)?;
        Ok(encoded.id)
    }

    /// Validates an operation and its expected tips, then publishes its event after all bodies.
    /// Resending an identical event returns the original address, even if its target advanced.
    pub fn commit(&self, event: &Event, bodies: &[Body]) -> Result<ObjectId> {
        self.commit_with(event, bodies, |_| {})
    }

    fn commit_with(
        &self,
        event: &Event,
        bodies: &[Body],
        after_publish: impl Fn(Publication),
    ) -> Result<ObjectId> {
        let _lock = self.exclusive_lock()?;
        let inventory = self.scan()?;
        let encoded = format::encode(&Record::Event(event.clone()))?;
        let retry = match inventory.operations.get(&event.operation_id) {
            Some(&prior) if prior == encoded.id => true,
            Some(_) => return Err(Error::OperationReuse(event.operation_id.clone())),
            None => false,
        };
        if !retry {
            let actual = inventory.heads(&event.target);
            if event.parents != actual {
                return Err(Error::StaleParents {
                    target: event.target.clone(),
                    expected: event.parents.clone(),
                    actual,
                });
            }
        }

        let mut staged = BTreeMap::new();
        let mut added_count = usize::from(!retry);
        let mut added_bytes = encoded.bytes.len() * added_count;
        inventory.check_capacity(added_count, added_bytes)?;
        for body in bodies {
            for &id in &body.blobs {
                inventory.require_blob(id)?;
            }
            let body = format::encode(&Record::Body(body.clone()))?;
            if !event.bodies.contains(&body.id) {
                return Err(Error::invalid(format!(
                    "operation does not reference body {}",
                    body.id
                )));
            }
            if !inventory.objects.contains(&body.id) && !staged.contains_key(&body.id) {
                added_count += 1;
                added_bytes += body.bytes.len();
                inventory.check_capacity(added_count, added_bytes)?;
            }
            staged.insert(body.id, body);
        }
        for &body in &event.bodies {
            if !staged.contains_key(&body) {
                inventory.require_body(body)?;
            }
        }

        for body in staged.values() {
            self.publish(body)?;
        }
        after_publish(Publication::Bodies);
        self.publish(&encoded)?;
        after_publish(Publication::Event);
        Ok(encoded.id)
    }

    fn objects_path(&self) -> PathBuf {
        self.root.join("objects")
    }

    fn version_path(&self) -> PathBuf {
        self.objects_path().join(format!("v{FORMAT_VERSION}"))
    }

    fn work_path(&self) -> PathBuf {
        self.root.join(".work")
    }

    fn shared_lock(&self) -> Result<Option<File>> {
        let work = self.work_path();
        if layout::directory(&self.root)? && layout::directory(&work)? {
            return layout::lock(&work.join("lock"), false);
        }
        Ok(None)
    }

    fn exclusive_lock(&self) -> Result<File> {
        layout::ensure_directory(&self.root)?;
        let work = self.work_path();
        layout::ensure_directory(&work)?;
        let ignore = work.join(".gitignore");
        if !layout::publish_file(&ignore, &work, WORK_IGNORE)?
            && layout::read_file(&ignore, WORK_IGNORE.len())? != WORK_IGNORE
        {
            return Err(Error::invalid(format!(
                "invalid work-directory ignore file: {}",
                ignore.display()
            )));
        }
        layout::sync_directory(&work)?;
        Ok(layout::lock(&work.join("lock"), true)?.unwrap())
    }

    fn publish(&self, encoded: &Encoded) -> Result<()> {
        let attributes = self.root.join(".gitattributes");
        if !layout::publish_file(&attributes, &self.work_path(), GIT_ATTRIBUTES)?
            && layout::read_file(&attributes, GIT_ATTRIBUTES.len())? != GIT_ATTRIBUTES
        {
            return Err(Error::invalid(
                "unexpected store attributes; preserve byte-exact text",
            ));
        }
        let objects = self.objects_path();
        let version = self.version_path();
        let path = self.object_path(encoded.id);
        let shard = path.parent().unwrap();
        for directory in [&objects, &version, shard] {
            layout::ensure_directory(directory)?;
        }
        if !layout::publish_file(&path, &self.work_path(), &encoded.bytes)?
            && layout::read_file(&path, MAX_RECORD_BYTES)? != encoded.bytes
        {
            return Err(Error::AddressConflict(encoded.id));
        }
        for directory in [
            shard,
            &version,
            &objects,
            &self.root,
            self.root.parent().unwrap(),
        ] {
            layout::sync_directory(directory)?;
        }
        Ok(())
    }

    fn scan(&self) -> Result<Inventory> {
        let mut inventory = Inventory::default();
        if !layout::directory(&self.root)? {
            return Ok(inventory);
        }
        let objects = self.objects_path();
        if !layout::directory(&objects)? {
            return Ok(inventory);
        }
        let version = self.version_path();
        for entry in entries(&objects)? {
            let entry = entry.map_err(|error| Error::io(&objects, error))?;
            if entry.path() != version {
                return Err(Error::unsupported(
                    "object directory version",
                    entry.file_name().to_string_lossy(),
                ));
            }
        }
        if !layout::directory(&version)? {
            return Ok(inventory);
        }
        for shard in entries(&version)? {
            let shard = shard.map_err(|error| Error::io(&version, error))?;
            let prefix = shard.file_name();
            let prefix = prefix.to_str().unwrap_or_default();
            let shard = shard.path();
            if prefix.len() != 2
                || !prefix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(Error::invalid(format!(
                    "invalid object shard: {}",
                    shard.display()
                )));
            }
            layout::directory(&shard)?;
            for file in entries(&shard)? {
                let file = file.map_err(|error| Error::io(&shard, error))?;
                let name = file.file_name();
                let path = file.path();
                let id = name
                    .to_str()
                    .and_then(|name| name.strip_suffix(".kyo"))
                    .ok_or_else(|| {
                        Error::invalid(format!("invalid object filename: {}", path.display()))
                    })
                    .and_then(|suffix| {
                        format!("{prefix}{suffix}")
                            .parse()
                            .map_err(|e: Error| e.at_object(path.clone()))
                    })?;
                inventory.check_capacity(1, 0)?;
                let (record, length) = read_object(&path, id)?;
                inventory.check_capacity(1, length)?;
                inventory.objects.insert(id);
                inventory.size += length;
                match record {
                    Record::Blob(_) => {
                        inventory.blobs.insert(id);
                    }
                    Record::Body(body) => {
                        inventory.bodies.insert(id, body.blobs);
                    }
                    Record::Event(event) => {
                        inventory.events.insert(id, event);
                    }
                }
            }
        }
        inventory.replay()?;
        Ok(inventory)
    }
}

fn entries(directory: &Path) -> Result<ReadDir> {
    fs::read_dir(directory).map_err(|error| Error::io(directory, error))
}

fn read_object(path: &Path, id: ObjectId) -> Result<(Record, usize)> {
    layout::read_file(path, MAX_RECORD_BYTES)
        .and_then(|bytes| Ok((format::decode(id, &bytes)?, bytes.len())))
        .map_err(|error| error.at_object(path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use std::process::{Command, exit};

    use super::*;
    use crate::{BodyKind, EventKind};

    fn request() -> (Body, Event) {
        let body = Body {
            kind: BodyKind::Confirmation,
            fields: [
                ("n".into(), "synthetic-reviewer".into()),
                ("c".into(), "x = x".into()),
            ]
            .into(),
            blobs: BTreeSet::new(),
        };
        let event = Event {
            kind: EventKind::Confirmation,
            operation_id: "synthetic-operation".into(),
            target: "synthetic-group".into(),
            parents: BTreeSet::new(),
            bodies: [Record::Body(body.clone()).id().unwrap()].into(),
        };
        (body, event)
    }

    #[test]
    fn publication_child() {
        let Some(path) = std::env::var_os("KYOGO_TEST_REPO") else {
            return;
        };
        let stop_at = match std::env::var("KYOGO_TEST_STOP").unwrap().as_str() {
            "bodies" => Publication::Bodies,
            "event" => Publication::Event,
            _ => panic!("unknown publication point"),
        };
        let (body, event) = request();
        Store::new(path)
            .commit_with(&event, &[body], |point| {
                if point == stop_at {
                    exit(71);
                }
            })
            .unwrap();
        panic!("process did not stop");
    }

    #[test]
    fn recovers_after_process_exit_at_both_publication_points() {
        let (body, event) = request();
        let id = Record::Event(event.clone()).id().unwrap();
        let body_id = *event.bodies.first().unwrap();

        for point in ["bodies", "event"] {
            let repo = tempfile::tempdir().unwrap();
            let store = Store::new(repo.path());
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "store::tests::publication_child"])
                .env("KYOGO_TEST_REPO", repo.path())
                .env("KYOGO_TEST_STOP", point)
                .output()
                .unwrap();
            assert_eq!(child.status.code(), Some(71), "{child:?}");

            let interrupted = store.verify().unwrap();
            assert!(interrupted.objects().contains(&body_id));
            if point == "bodies" {
                assert!(interrupted.events().is_empty());
                assert!(interrupted.reachable_bodies().is_empty());
            } else {
                assert_eq!(interrupted.heads(&event.target), [id].into());
                assert_eq!(interrupted.reachable_bodies(), [body_id].into());
            }

            assert_eq!(
                store.commit(&event, std::slice::from_ref(&body)).unwrap(),
                id
            );
            let replayed = store.verify().unwrap();
            assert_eq!(replayed.events(), &[(id, event.clone())].into());
            assert_eq!(replayed.objects(), &[body_id, id].into());
        }
    }

    #[test]
    fn parallel_writers_check_parent_tips_before_publishing() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let (body, first) = request();
        let mut second = first.clone();
        second.operation_id = "independent-operation".into();
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| store.commit(&first, std::slice::from_ref(&body)));
            let b = scope.spawn(|| store.commit(&second, std::slice::from_ref(&body)));
            (a.join().unwrap(), b.join().unwrap())
        });
        let first_id = match (a, b) {
            (Ok(id), Err(Error::StaleParents { .. }))
            | (Err(Error::StaleParents { .. }), Ok(id)) => id,
            pair => panic!("expected one winner and one stale operation, got {pair:?}"),
        };
        assert_eq!(
            store.verify().unwrap().heads(&first.target),
            [first_id].into()
        );
    }

    #[test]
    fn refuses_updates_when_an_unknown_required_format_is_present() {
        let (body, event) = request();
        for (component, bytes) in [
            ("record version", b"k2\tb\n".as_slice()),
            ("body row", b"k1\td\ts\nz\tnew\n".as_slice()),
        ] {
            let repo = tempfile::tempdir().unwrap();
            let store = Store::new(repo.path());
            let path = store.object_path(ObjectId::digest(bytes));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();

            assert!(matches!(
                store.commit(&event, &[]),
                Err(Error::Object { source, .. })
                    if matches!(*source, Error::Unsupported { component: actual, .. } if actual == component)
            ));
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert!(
                !store
                    .object_path(Record::Event(event.clone()).id().unwrap())
                    .exists()
            );
        }

        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let future = repo.path().join(".kyogo/objects/v2");
        fs::create_dir_all(&future).unwrap();
        assert!(matches!(
            store.put_body(&body),
            Err(Error::Unsupported {
                component: "object directory version",
                ..
            })
        ));
        assert!(!future.with_file_name("v1").exists());
    }

    #[test]
    fn verifies_references_and_returns_original_receipt_after_advancement() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let (body, event) = request();
        assert!(matches!(
            store.commit(&event, &[]),
            Err(Error::MissingObject(_))
        ));
        let first = store.commit(&event, std::slice::from_ref(&body)).unwrap();

        let mut newer = event.clone();
        newer.parents.insert(first);
        assert!(matches!(
            store.commit(&newer, &[]),
            Err(Error::OperationReuse(_))
        ));
        newer.operation_id = "next-operation".into();
        let second = store.commit(&newer, &[]).unwrap();
        assert_eq!(store.commit(&event, &[]).unwrap(), first);
        assert_eq!(
            store.verify().unwrap().heads(&event.target),
            [second].into()
        );

        let body_path = store.object_path(*event.bodies.first().unwrap());
        fs::remove_file(body_path).unwrap();
        assert!(matches!(store.verify(), Err(Error::MissingObject(_))));
    }

    #[test]
    fn rejects_mismatched_file_bytes_before_accepting_an_update() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let (body, _) = request();
        let id = store.put_body(&body).unwrap();
        let path = store.object_path(id);
        let different = b"k1\tb\nwrong bytes";
        fs::write(&path, different).unwrap();

        assert!(matches!(store.read(id), Err(Error::Object { .. })));
        assert!(matches!(store.put_body(&body), Err(Error::Object { .. })));
        assert_eq!(fs::read(path).unwrap(), different);
    }

    #[test]
    fn multiple_bodies_share_one_blob_and_replay_checks_its_reference() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let blob = Blob("reused assertion\n".repeat(64));
        let blob_id = Record::Blob(blob.clone()).id().unwrap();
        let (mut first, mut event) = request();
        first.blobs.insert(blob_id);
        assert!(matches!(store.put_body(&first), Err(Error::MissingObject(id)) if id == blob_id));

        assert_eq!(store.put_blob(&blob).unwrap(), blob_id);
        assert_eq!(store.put_blob(&blob).unwrap(), blob_id);
        let mut second = first.clone();
        second.kind = BodyKind::Snapshot;
        let first_id = Record::Body(first.clone()).id().unwrap();
        let second_id = Record::Body(second.clone()).id().unwrap();
        assert_ne!(first_id, second_id);
        event.bodies = [first_id, second_id].into();
        let event_id = store.commit(&event, &[second, first]).unwrap();
        let inventory = store.verify().unwrap();
        assert_eq!(
            inventory.objects(),
            &[blob_id, first_id, second_id, event_id].into()
        );
        assert_eq!(inventory.reachable_blobs(), [blob_id].into());

        fs::remove_file(store.object_path(blob_id)).unwrap();
        assert!(matches!(store.verify(), Err(Error::MissingObject(id)) if id == blob_id));
    }
}
