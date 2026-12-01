//! Compare two encodings of the same synthetic history before and after Git packing.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use kyogo::{Blob, Body, BodyKind, Event, EventKind, ObjectId, Record, Store};
use sha2::{Digest, Sha256};

const GROUPS: usize = 12;
const REVISIONS: usize = 32;

fn main() {
    let scratch = tempfile::tempdir().unwrap();
    for (dataset, lines) in [("metadata-heavy", 1), ("snapshot-heavy", 192)] {
        for (label, binary) in [("text", false), ("binary", true)] {
            let root = scratch.path().join(format!("{dataset}-{label}"));
            let store = Store::new(&root);
            fs::create_dir_all(root.join(".kyogo")).unwrap();
            fs::write(root.join(".kyogo/.gitattributes"), b"objects/** -text\n").unwrap();
            let mut objects = Objects {
                root,
                store,
                binary,
                ids: BTreeSet::new(),
                bytes: 0,
            };
            populate(&mut objects, lines);
            if !binary {
                let inventory = objects.store.verify().unwrap();
                assert_eq!(inventory.events().len(), GROUPS * REVISIONS);
                assert_eq!(inventory.reachable_bodies().len(), GROUPS * REVISIONS);
                assert_eq!(inventory.reachable_blobs().len(), 4 * GROUPS);
            }
            let (pack, index) = pack(&objects.root);
            println!(
                "{dataset} {label}: {} records, {} raw bytes, {pack} pack bytes, {index} index bytes",
                objects.ids.len(),
                objects.bytes,
            );
        }
    }
}

struct Objects {
    root: PathBuf,
    store: Store,
    binary: bool,
    ids: BTreeSet<ObjectId>,
    bytes: usize,
}

impl Objects {
    fn write(&mut self, record: Record) -> ObjectId {
        let bytes = if self.binary {
            compact(&record)
        } else {
            record.canonical_bytes().unwrap()
        };
        let id: ObjectId = format!("{:x}", Sha256::digest(&bytes)).parse().unwrap();
        if self.ids.insert(id) {
            let path = self.store.object_path(id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, &bytes).unwrap();
            self.bytes += bytes.len();
        }
        id
    }
}

fn populate(objects: &mut Objects, lines: usize) {
    for group in 0..GROUPS {
        let target = format!("fixture-{group:02}");
        let snapshots: Vec<_> =
            (0..4)
                .map(|version| {
                    let text: String = (0..lines)
                    .map(|line| format!(
                        "theorem fixture_{group:02}_{line:03} (x : Nat) : x + {} = {} + x\n",
                        version + line, version + line,
                    ))
                    .collect();
                    objects.write(Record::Blob(Blob(text)))
                })
                .collect();
        let mut parents = BTreeSet::new();
        for revision in 0..REVISIONS {
            let body = objects.write(Record::Body(Body {
                kind: BodyKind::Snapshot,
                fields: [
                    ("l".into(), format!("statement-{group:02}")),
                    ("r".into(), format!("r{revision:02}")),
                ]
                .into(),
                blobs: [snapshots[revision % snapshots.len()]].into(),
            }));
            let event = objects.write(Record::Event(Event {
                kind: EventKind::Update,
                operation_id: format!("op-{group:02}-{revision:02}"),
                target: target.clone(),
                parents,
                bodies: [body].into(),
            }));
            parents = [event].into();
        }
    }
}

fn compact(record: &Record) -> Vec<u8> {
    // One version byte, a record-kind byte, and a subtype byte where needed.
    // The corpus uses only one body kind and one event kind.
    let mut bytes = vec![1];
    match record {
        Record::Blob(Blob(text)) => {
            bytes.push(0);
            bytes.extend_from_slice(text.as_bytes());
        }
        Record::Body(body) => {
            assert_eq!(body.kind, BodyKind::Snapshot);
            bytes.extend_from_slice(&[1, 0]);
            addresses(&mut bytes, &body.blobs);
            count(&mut bytes, body.fields.len());
            for (key, value) in &body.fields {
                string(&mut bytes, key);
                string(&mut bytes, value);
            }
        }
        Record::Event(event) => {
            assert_eq!(event.kind, EventKind::Update);
            bytes.extend_from_slice(&[2, 0]);
            string(&mut bytes, &event.operation_id);
            string(&mut bytes, &event.target);
            addresses(&mut bytes, &event.parents);
            addresses(&mut bytes, &event.bodies);
        }
    }
    bytes
}

fn addresses(bytes: &mut Vec<u8>, addresses: &BTreeSet<ObjectId>) {
    count(bytes, addresses.len());
    for address in addresses {
        bytes.extend(hex::decode(address.to_string()).unwrap());
    }
}

fn string(bytes: &mut Vec<u8>, value: &str) {
    count(bytes, value.len());
    bytes.extend_from_slice(value.as_bytes());
}

fn count(bytes: &mut Vec<u8>, mut value: usize) {
    while value >= 128 {
        bytes.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn pack(root: &Path) -> (u64, u64) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["add", "--", ".kyogo"]);
    git(root, &["commit", "-qm", "synthetic corpus"]);
    git(
        root,
        &[
            "-c",
            "pack.window=10",
            "-c",
            "pack.depth=50",
            "-c",
            "pack.threads=1",
            "gc",
            "--prune=now",
            "--quiet",
        ],
    );
    let mut sizes = (0, 0);
    for entry in fs::read_dir(root.join(".git/objects/pack")).unwrap() {
        let entry = entry.unwrap();
        let length = entry.metadata().unwrap().len();
        match entry.path().extension().and_then(|suffix| suffix.to_str()) {
            Some("pack") => sizes.0 += length,
            Some("idx") => sizes.1 += length,
            _ => {}
        }
    }
    assert!(sizes.0 > 0 && sizes.1 > 0);
    sizes
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("unused-git-config"))
        .env("GIT_AUTHOR_NAME", "Kyogo Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "Kyogo Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
