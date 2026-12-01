use std::fs;

use kyogo::{Blob, Body, BodyKind, Event, EventKind, Record, Store};
use sha2::{Digest, Sha256};

const BLOB_ID: &str = "0bd691233e0266cce4f5ed9881da58d3f5f27bd05baa5627404e5e430d2fc9c8";
const BODY_ID: &str = "4efb7def5850539c0fde04a148cfada489ea003e770b2bb501470a9b9d7a5c0a";
const EVENT_ID: &str = "6246ff578f92da553659ae2d7b6e144bebb59335981dff169a9ff2201169d763";
const BLOB_BYTES: &[u8] = include_bytes!("fixtures/experimental-v1/blob.kyo");
const BODY_BYTES: &[u8] = include_bytes!("fixtures/experimental-v1/body.kyo");
const EVENT_BYTES: &[u8] = include_bytes!("fixtures/experimental-v1/event.kyo");

fn specimen() -> (Blob, Body, Event) {
    let blob = Blob("すべての x\n∀ x, x = x\n".into());
    let body = Body {
        kind: BodyKind::Snapshot,
        fields: [
            ("n".into(), "first\nsecond\t\\\u{000f}".into()),
            ("l".into(), "lemma:toy".into()),
        ]
        .into(),
        blobs: [BLOB_ID.parse().unwrap()].into(),
    };
    let event = Event {
        kind: EventKind::Confirmation,
        operation_id: "synthetic-review-1".into(),
        target: "synthetic-group".into(),
        parents: Default::default(),
        bodies: [BODY_ID.parse().unwrap()].into(),
    };
    (blob, body, event)
}

#[test]
fn writer_matches_exact_files_and_content_hash_paths() {
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::new(fixture.path());
    let (blob, body, event) = specimen();
    let blob_id = store.put_blob(&blob).unwrap();
    let body_id = store.put_body(&body).unwrap();
    let event_id = store.commit(&event, &[]).unwrap();
    for (record, id, expected_id, expected_bytes) in [
        (Record::Blob(blob), blob_id, BLOB_ID, BLOB_BYTES),
        (Record::Body(body), body_id, BODY_ID, BODY_BYTES),
        (Record::Event(event), event_id, EVENT_ID, EVENT_BYTES),
    ] {
        let path = store.object_path(id);
        let relative = format!(
            ".kyogo/objects/v1/{}/{}.kyo",
            &expected_id[..2],
            &expected_id[2..]
        );
        assert_eq!(path, fixture.path().join(relative));
        assert_eq!(id.to_string(), expected_id);
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes, expected_bytes);
        assert_eq!(bytes, record.canonical_bytes().unwrap());
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), expected_id);
        println!("{id}: {} bytes", bytes.len());
    }
}

#[test]
fn replays_a_frozen_fixture_without_using_the_writer() {
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::new(fixture.path());
    let blob_id = BLOB_ID.parse().unwrap();
    let body_id = BODY_ID.parse().unwrap();
    let event_id = EVENT_ID.parse().unwrap();
    for (id, bytes) in [
        (blob_id, BLOB_BYTES),
        (body_id, BODY_BYTES),
        (event_id, EVENT_BYTES),
    ] {
        let path = store.object_path(id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    let (blob, body, event) = specimen();
    let inventory = store.verify().unwrap();
    assert_eq!(inventory.events(), &[(event_id, event.clone())].into());
    assert_eq!(inventory.heads(&event.target), [event_id].into());
    assert_eq!(inventory.reachable_bodies(), [body_id].into());
    assert_eq!(inventory.reachable_blobs(), [blob_id].into());
    assert_eq!(store.read(blob_id).unwrap(), Record::Blob(blob));
    assert_eq!(store.read(body_id).unwrap(), Record::Body(body));
    assert!(!fixture.path().join(".kyogo/.work").exists());
}
