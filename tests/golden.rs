use std::fs;

use kyogo::{Blob, Body, BodyKind, Event, EventKind, ObjectId, Record, Store};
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

#[test]
fn replays_frozen_mixed_generations_and_appends_to_the_same_history() {
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::new(fixture.path());
    let legacy = [BLOB_ID, BODY_ID, EVENT_ID].map(|id| id.parse::<ObjectId>().unwrap());
    let later = [
        "d86cd1a8c3c155cff1ea729d9ec1dbb73eb9cb206b44ecec33b00f695f1316e3",
        "d0cd950692e5213898438ab3b6408e90fda8382704f16cdbba045ca421196b9f",
        "93b8b2fa4f94a9f5b0d51ab44ab18a3c4844403bb506281f98f95fd617230827",
    ]
    .map(|id| id.parse::<ObjectId>().unwrap());
    let later_bytes = [
        include_bytes!("fixtures/experimental-v2/blob.kyo").as_slice(),
        include_bytes!("fixtures/experimental-v2/body.kyo").as_slice(),
        include_bytes!("fixtures/experimental-v2/event.kyo").as_slice(),
    ];
    for (generation, ids, records) in [
        ("v1", legacy, [BLOB_BYTES, BODY_BYTES, EVENT_BYTES]),
        ("v2", later, later_bytes),
    ] {
        for (id, bytes) in ids.into_iter().zip(records) {
            let name = id.to_string();
            let path = fixture.path().join(format!(
                ".kyogo/objects/{generation}/{}/{}.kyo",
                &name[..2],
                &name[2..]
            ));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }

    let snapshot = store.verify().unwrap();
    assert_eq!(snapshot.heads("synthetic-group"), [later[2]].into());
    assert_eq!(snapshot.reachable_bodies(), [legacy[1], later[1]].into());
    assert_eq!(snapshot.reachable_blobs(), [legacy[0], later[0]].into());
    assert_eq!(store.read(legacy[0]).unwrap(), Record::Blob(specimen().0));
    assert_eq!(
        store.read(later[0]).unwrap(),
        Record::Blob(Blob("synthetic v2 blob\n".into()))
    );
    assert_eq!(
        store.read(later[1]).unwrap(),
        Record::Body(Body {
            kind: BodyKind::Snapshot,
            fields: [("c".into(), "synthetic v2 snapshot".into())].into(),
            blobs: [legacy[0], later[0]].into(),
        })
    );
    let Record::Event(retry) = store.read(later[2]).unwrap() else {
        panic!("expected the v2 update event");
    };
    assert_eq!(store.commit(&retry, &[]).unwrap(), later[2]);

    let revision = serde_json::from_str(include_str!("fixtures/k02/group.json")).unwrap();
    let correspondence = kyogo::correspondence::Correspondence::new(&store);
    let group = correspondence.revise("register-bounds", &Default::default(), &revision).unwrap();
    assert_eq!(correspondence.replay().unwrap()[&group].revision, revision);
    assert_eq!(store.verify().unwrap().heads("synthetic-group"), [later[2]].into());

    let next = Event {
        operation_id: "synthetic-review-3".into(),
        parents: [later[2]].into(),
        bodies: [later[1]].into(),
        ..retry
    };
    let id = store.commit(&next, &[]).unwrap();
    assert!(fs::read(store.object_path(id)).unwrap().starts_with(b"k1\t"));
    assert_eq!(store.verify().unwrap().heads(&next.target), [id].into());
}
