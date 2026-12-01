use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, ReadDir},
    path::{Path, PathBuf},
};

use crate::{
    Blob, Body, Error, Event, MAX_RECORD_BYTES, ObjectId, Record, Result,
    format::{self, Encoded, Generation},
    layout,
};

const WORK_IGNORE: &[u8] = b"*\n";
const GIT_ATTRIBUTES: &[u8] = b".gitattributes -text -ident !filter !working-tree-encoding\n\
objects/** -text diff -merge -ident !filter !working-tree-encoding\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Publication {
    Bodies,
    Event,
}

/// Limits on the number and canonical byte total of unique stored objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreLimits {
    /// Maximum number of objects, including unpublished ones.
    pub max_records: usize,
    /// Maximum sum of all object file lengths, including headers.
    pub max_bytes: u64,
}

impl Default for StoreLimits {
    fn default() -> Self {
        Self {
            max_records: 10_000,
            max_bytes: 128 * 1024 * 1024,
        }
    }
}

/// Verified objects and the history reconstructed from their published events.
#[derive(Debug, Default)]
pub struct Inventory {
    objects: BTreeSet<ObjectId>,
    blobs: BTreeSet<ObjectId>,
    bodies: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
    events: BTreeMap<ObjectId, Event>,
    schema_objects: BTreeSet<ObjectId>,
    operations: BTreeMap<String, ObjectId>,
    heads: BTreeMap<String, BTreeSet<ObjectId>>,
    size: u64,
}

impl Inventory {
    /// Lists all verified IDs, including bodies that have yet to be published by an event.
    pub fn objects(&self) -> &BTreeSet<ObjectId> {
        &self.objects
    }

    /// Returns the canonical byte total of all verified objects.
    pub fn total_bytes(&self) -> u64 {
        self.size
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

    pub(crate) fn operation(&self, id: &str) -> Option<ObjectId> {
        self.operations.get(id).copied()
    }

    pub(crate) fn is_schema(&self, id: ObjectId) -> bool {
        self.schema_objects.contains(&id)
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

    fn check_capacity(
        &self,
        operation: &'static str,
        limits: StoreLimits,
        added_count: usize,
        added_bytes: u64,
    ) -> Result<()> {
        let records = self.objects.len() + added_count;
        let bytes = self.size + added_bytes;
        if records > limits.max_records || bytes > limits.max_bytes {
            return Err(Error::CapacityExceeded {
                operation,
                records,
                bytes,
                max_records: limits.max_records,
                max_bytes: limits.max_bytes,
            });
        }
        Ok(())
    }
}

fn check_heads(inventory: &Inventory, target: &str, expected: &BTreeSet<ObjectId>) -> Result<()> {
    let actual = inventory.heads(target);
    if actual != *expected {
        return Err(Error::StaleParents {
            target: target.into(),
            expected: expected.clone(),
            actual,
        });
    }
    Ok(())
}

/// Objects to publish and additional targets to check against the same store inventory.
///
/// The event's target is checked against its own parents. Each entry in
/// `expected_heads` is a read-only guard, including an empty set for a new target.
#[derive(Debug, Default)]
pub struct CommitBatch<'a> {
    pub blobs: &'a [Blob],
    pub bodies: &'a [Body],
    pub expected_heads: BTreeMap<String, BTreeSet<ObjectId>>,
}

/// Append-only object store in a repository's `.kyogo` directory.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    write_limits: StoreLimits,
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
            write_limits: StoreLimits::default(),
        }
    }

    /// Sets the aggregate limits applied before publishing new objects.
    pub fn with_write_limits(mut self, limits: StoreLimits) -> Self {
        self.write_limits = limits;
        self
    }

    /// Returns the raw writer's location for this address, in `objects/v1`.
    pub fn object_path(&self, id: ObjectId) -> PathBuf {
        path_in_generation(&self.version_path(Generation::WRITE), id)
    }

    /// Reads and verifies one object by address across all supported generations.
    pub fn read(&self, id: ObjectId) -> Result<Record> {
        self.check_generation_directories()?;
        let mut found = None;
        for generation in Generation::READABLE {
            let version = self.version_path(generation);
            let path = path_in_generation(&version, id);
            if layout::directory(&version)?
                && layout::directory(path.parent().unwrap())?
                && layout::regular_file(&path)?
            {
                if found.is_some() {
                    return Err(Error::AddressConflict(id));
                }
                found = Some(read_object(&path, generation, id)?.0);
            }
        }
        found.ok_or(Error::MissingObject(id))
    }

    /// Verifies every object and reconstructs history without an aggregate scan limit.
    pub fn verify(&self) -> Result<Inventory> {
        self.verify_inner(None)
    }

    /// Verifies the store with caller-supplied aggregate limits for this scan.
    pub fn verify_with_limits(&self, limits: StoreLimits) -> Result<Inventory> {
        self.verify_inner(Some(limits))
    }

    fn verify_inner(&self, limits: Option<StoreLimits>) -> Result<Inventory> {
        if let Some(_lock) = self.shared_lock()? {
            return self.scan(limits);
        }
        let scanned = self.scan(limits);
        // A fresh checkout can acquire its first writer while an unlocked scan is in progress.
        if let Some(_lock) = self.shared_lock()? {
            return self.scan(limits);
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
        let inventory = self.scan(None)?;
        if let Record::Body(body) = &record {
            for &id in &body.blobs {
                inventory.require_blob(id)?;
            }
        }
        let encoded = format::encode(&record)?;
        if !inventory.objects.contains(&encoded.id) {
            inventory.check_capacity("write", self.write_limits, 1, encoded.bytes.len() as u64)?;
        }
        self.publish(&encoded)?;
        Ok(encoded.id)
    }

    /// Validates an operation and its expected tips, then publishes its event after all bodies.
    pub fn commit(&self, event: &Event, bodies: &[Body]) -> Result<ObjectId> {
        self.commit_batch(event, &CommitBatch { bodies, ..CommitBatch::default() })
    }

    /// Checks all target heads and the combined capacity under one lock, then publishes
    /// the blobs, bodies, and one event in that order. An identical retry returns
    /// its original receipt even if the guarded targets have since advanced.
    pub fn commit_batch(&self, event: &Event, batch: &CommitBatch<'_>) -> Result<ObjectId> {
        if event.target.starts_with("group/")
            || event.target.starts_with("review/")
            || event.target.starts_with(crate::migration::PREFIX)
        {
            return Err(Error::SchemaRequired(event.target.clone()));
        }
        self.commit_with(event, batch, Generation::WRITE, |_| {})
    }

    pub(crate) fn commit_schema(&self, event: &Event, batch: &CommitBatch<'_>) -> Result<ObjectId> {
        self.commit_with(event, batch, Generation::SCHEMA, |_| {})
    }

    fn commit_with(
        &self,
        event: &Event,
        batch: &CommitBatch<'_>,
        generation: Generation,
        after_publish: impl Fn(Publication),
    ) -> Result<ObjectId> {
        let _lock = self.exclusive_lock()?;
        let inventory = self.scan(None)?;
        let encoded = format::encode_for(&Record::Event(event.clone()), generation)?;
        let prior = match inventory.operations.get(&event.operation_id) {
            Some(&prior) if inventory.events[&prior] == *event => Some(prior),
            Some(_) => return Err(Error::OperationReuse(event.operation_id.clone())),
            None => None,
        };
        if prior.is_none() {
            check_heads(&inventory, &event.target, &event.parents)?;
            for (target, expected) in &batch.expected_heads {
                check_heads(&inventory, target, expected)?;
            }
        }

        let mut blobs = BTreeMap::new();
        for blob in batch.blobs {
            let encoded = format::encode(&Record::Blob(blob.clone()))?;
            blobs.insert(encoded.id, encoded);
        }
        let mut referenced_blobs = BTreeSet::new();
        let mut bodies = BTreeMap::new();
        for body in batch.bodies {
            for &id in &body.blobs {
                if !blobs.contains_key(&id) {
                    inventory.require_blob(id)?;
                }
                referenced_blobs.insert(id);
            }
            let encoded = format::encode_for(&Record::Body(body.clone()), generation)?;
            if !event.bodies.contains(&encoded.id) {
                return Err(Error::invalid(format!(
                    "operation does not reference body {}",
                    encoded.id
                )));
            }
            bodies.insert(encoded.id, encoded);
        }
        for &id in blobs.keys() {
            if !referenced_blobs.contains(&id) {
                return Err(Error::UnreferencedBlob(id));
            }
        }
        for &body in &event.bodies {
            if !bodies.contains_key(&body) {
                inventory.require_body(body)?;
            }
        }
        if prior.is_none() {
            let mut count = 1;
            let mut bytes = encoded.bytes.len() as u64;
            for object in blobs.values().chain(bodies.values()) {
                if !inventory.objects.contains(&object.id) {
                    count += 1;
                    bytes += object.bytes.len() as u64;
                }
            }
            inventory.check_capacity("write", self.write_limits, count, bytes)?;
        }

        for object in blobs.values().chain(bodies.values()) {
            self.publish(object)?;
        }
        after_publish(Publication::Bodies);
        // A receipt from another generation already exists at its original address.
        if prior.is_none_or(|id| id == encoded.id) {
            self.publish(&encoded)?;
            after_publish(Publication::Event);
        }
        Ok(prior.unwrap_or(encoded.id))
    }

    fn objects_path(&self) -> PathBuf {
        self.root.join("objects")
    }

    fn version_path(&self, generation: Generation) -> PathBuf {
        self.objects_path().join(generation.directory())
    }

    fn check_generation_directories(&self) -> Result<()> {
        let objects = self.objects_path();
        if !layout::directory(&self.root)? || !layout::directory(&objects)? {
            return Ok(());
        }
        for entry in entries(&objects)? {
            let entry = entry.map_err(|error| Error::io(&objects, error))?;
            let name = entry.file_name();
            if !Generation::READABLE
                .into_iter()
                .any(|generation| name == generation.directory())
            {
                return Err(Error::unsupported(
                    "object directory version",
                    name.to_string_lossy(),
                ));
            }
        }
        Ok(())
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
        let version = self.version_path(encoded.generation);
        let path = path_in_generation(&version, encoded.id);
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

    fn scan(&self, limits: Option<StoreLimits>) -> Result<Inventory> {
        self.check_generation_directories()?;
        let mut inventory = Inventory::default();
        for generation in Generation::READABLE {
            self.scan_generation(generation, limits, &mut inventory)?;
        }
        inventory.replay()?;
        Ok(inventory)
    }

    fn scan_generation(
        &self,
        generation: Generation,
        limits: Option<StoreLimits>,
        inventory: &mut Inventory,
    ) -> Result<()> {
        let version = self.version_path(generation);
        if !layout::directory(&version)? {
            return Ok(());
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
                if let Some(limits) = limits {
                    let metadata = file.metadata().map_err(|error| Error::io(&path, error))?;
                    inventory.check_capacity("verify", limits, 1, metadata.len())?;
                }
                let (record, length) = read_object(&path, generation, id)?;
                if let Some(limits) = limits {
                    inventory.check_capacity("verify", limits, 1, length)?;
                }
                if !inventory.objects.insert(id) {
                    return Err(Error::AddressConflict(id));
                }
                inventory.size += length;
                if generation == Generation::SCHEMA {
                    inventory.schema_objects.insert(id);
                }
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
        Ok(())
    }
}

fn path_in_generation(version: &Path, id: ObjectId) -> PathBuf {
    let name = id.to_string();
    version.join(&name[..2]).join(format!("{}.kyo", &name[2..]))
}

fn entries(directory: &Path) -> Result<ReadDir> {
    fs::read_dir(directory).map_err(|error| Error::io(directory, error))
}

fn read_object(path: &Path, generation: Generation, id: ObjectId) -> Result<(Record, u64)> {
    layout::read_file(path, MAX_RECORD_BYTES)
        .and_then(|bytes| Ok((format::decode(generation, id, &bytes)?, bytes.len() as u64)))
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
            .commit_with(&event, &CommitBatch { bodies: &[body], ..CommitBatch::default() }, Generation::WRITE, |point| {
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
            ("record version", b"k4\tb\n".as_slice()),
            ("body row", b"k1\td\ts\nz\tnew\n".as_slice()),
        ] {
            let repo = tempfile::tempdir().unwrap();
            let store = Store::new(repo.path());
            let id = ObjectId::digest(bytes);
            let path = store.object_path(id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();

            for error in [
                store.read(id).unwrap_err(),
                store.verify().unwrap_err(),
                store.commit(&event, &[]).unwrap_err(),
            ] {
                assert!(matches!(
                    error,
                    Error::Object { path: actual_path, source }
                        if actual_path == path
                            && matches!(*source, Error::Unsupported { component: actual, .. } if actual == component)
                ));
            }
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert!(
                !store
                    .object_path(Record::Event(event.clone()).id().unwrap())
                    .exists()
            );
        }

        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let old_id = store.put_body(&body).unwrap();
        let old_path = store.object_path(old_id);
        let old_bytes = fs::read(&old_path).unwrap();
        let bytes = b"k4\tb\nfuture synthetic text\n";
        let future_id = ObjectId::digest(bytes);
        let future_path = path_in_generation(&repo.path().join(".kyogo/objects/v4"), future_id);
        fs::create_dir_all(future_path.parent().unwrap()).unwrap();
        fs::write(&future_path, bytes).unwrap();

        for error in [
            store.read(future_id).unwrap_err(),
            store.read(old_id).unwrap_err(),
            store.verify().unwrap_err(),
            store.put_blob(&Blob("new blob".into())).unwrap_err(),
            store.put_body(&body).unwrap_err(),
            store.commit(&event, &[]).unwrap_err(),
        ] {
            assert!(matches!(
                error,
                Error::Unsupported { component: "object directory version", value } if value == "v4"
            ));
        }
        assert_eq!(fs::read(future_path).unwrap(), bytes);
        assert_eq!(fs::read(old_path).unwrap(), old_bytes);
        assert!(!store.object_path(Record::Event(event).id().unwrap()).exists());
    }

    #[test]
    fn refuses_known_headers_in_the_wrong_generation_directory() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let bytes = b"k1\tb\nmisplaced synthetic text\n";
        let id = ObjectId::digest(bytes);
        let path = path_in_generation(&store.version_path(Generation::V2), id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();

        for error in [store.read(id).unwrap_err(), store.verify().unwrap_err()] {
            assert_eq!(
                error.to_string(),
                format!(
                    "{}: invalid record: record version k1 does not match object directory v2",
                    path.display()
                )
            );
        }
    }

    #[test]
    fn checks_capacity_before_publishing_and_counts_deduplicated_bytes() {
        let repo = tempfile::tempdir().unwrap();
        let store = Store::new(repo.path());
        let blob = Blob("synthetic shared text".into());
        let blob_id = store.put_blob(&blob).unwrap();
        let (mut body, mut event) = request();
        body.blobs.insert(blob_id);
        let body_id = Record::Body(body.clone()).id().unwrap();
        event.bodies = [body_id].into();
        let event_record = Record::Event(event.clone());
        let event_id = event_record.id().unwrap();
        let total_bytes = store.verify().unwrap().total_bytes()
            + Record::Body(body.clone()).canonical_bytes().unwrap().len() as u64
            + event_record.canonical_bytes().unwrap().len() as u64;
        let exact = StoreLimits {
            max_records: 3,
            max_bytes: total_bytes,
        };
        let too_small = StoreLimits {
            max_bytes: total_bytes - 1,
            ..exact
        };

        let staged = [body.clone(), body];
        let constrained = store.clone().with_write_limits(too_small);
        assert!(matches!(
            constrained.commit(&event, &staged),
            Err(Error::CapacityExceeded { operation: "write", records: 3, bytes, .. })
                if bytes == total_bytes
        ));
        assert!(!store.object_path(body_id).exists());
        assert!(!store.object_path(event_id).exists());

        let exact_writer = store.clone().with_write_limits(exact);
        assert_eq!(exact_writer.commit(&event, &staged).unwrap(), event_id);
        let verified = store.verify_with_limits(exact).unwrap();
        assert_eq!(verified.objects().len(), exact.max_records);
        assert_eq!(verified.total_bytes(), total_bytes);
        assert!(matches!(
            store.verify_with_limits(too_small),
            Err(Error::CapacityExceeded { operation: "verify", records: 3, bytes, .. })
                if bytes == total_bytes
        ));

        assert_eq!(constrained.put_blob(&blob).unwrap(), blob_id);
        assert_eq!(constrained.commit(&event, &staged).unwrap(), event_id);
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
