use kyogo::{Blob, Body, BodyKind, CommitBatch, Error, Event, EventKind, Record, Store, StoreLimits};

#[test]
fn guards_all_targets_and_reserves_the_combined_unique_capacity() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path());
    let shared = Event {
        kind: EventKind::Update,
        operation_id: "symbols-1".into(),
        target: "symbols".into(),
        parents: Default::default(),
        bodies: Default::default(),
    };
    let shared_id = store.commit(&shared, &[]).unwrap();
    let blob = Blob("共有\r\nλ".into());
    let blob_record = Record::Blob(blob.clone());
    let body = Body {
        kind: BodyKind::Snapshot,
        fields: Default::default(),
        blobs: [blob_record.id().unwrap()].into(),
    };
    let body_record = Record::Body(body.clone());
    let event = Event {
        kind: EventKind::Update,
        operation_id: "group-1".into(),
        target: "group".into(),
        parents: Default::default(),
        bodies: [body_record.id().unwrap()].into(),
    };
    let starting = store.verify().unwrap();
    let total = starting.total_bytes()
        + [blob_record, body_record, Record::Event(event.clone())]
            .iter()
            .map(|record| record.canonical_bytes().unwrap().len() as u64)
            .sum::<u64>();
    let blobs = [blob.clone(), blob];
    let bodies = [body.clone(), body];
    let mut batch = CommitBatch {
        blobs: &blobs,
        bodies: &bodies,
        expected_heads: [("rules".into(), Default::default()), ("symbols".into(), Default::default())]
            .into(),
    };
    assert!(matches!(
        store.commit_batch(&event, &batch),
        Err(Error::StaleParents { target, actual, .. }) if target == "symbols" && actual.contains(&shared_id)
    ));
    assert_eq!(store.verify().unwrap().objects(), starting.objects());

    batch.expected_heads.insert("symbols".into(), [shared_id].into());
    for (max_records, max_bytes) in [(3, total), (4, total - 1)] {
        let limited = store.clone().with_write_limits(StoreLimits { max_records, max_bytes });
        assert!(matches!(
            limited.commit_batch(&event, &batch),
            Err(Error::CapacityExceeded { records: 4, bytes, .. }) if bytes == total
        ));
        assert_eq!(store.verify().unwrap().objects(), starting.objects());
    }
    let limited = store.clone().with_write_limits(StoreLimits { max_records: 4, max_bytes: total });
    let receipt = limited.commit_batch(&event, &batch).unwrap();
    assert_eq!(store.verify().unwrap().total_bytes(), total);
    assert_eq!(store.verify().unwrap().reachable_blobs().len(), 1);

    let new_shared = Event {
        operation_id: "symbols-2".into(),
        parents: [shared_id].into(),
        ..shared
    };
    store.commit(&new_shared, &[]).unwrap();
    assert_eq!(limited.commit_batch(&event, &batch).unwrap(), receipt);
}
