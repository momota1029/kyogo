//! Experimental import of a tojihimo v3 confirmed map and pending patch.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tojihimo::v3::{ConfirmedMap, Patch};

use crate::correspondence::validate_id;
use crate::{Blob, BodyKind, CommitBatch, Event, EventKind, Inventory, ObjectId, Record, Result, Store, schema};

pub(crate) const PREFIX: &str = "migration/tojihimo/";

/// The v3 source pair. Import checks validity and preserves tojihimo IDs and order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct V3State {
    pub map: ConfirmedMap,
    pub patch: Patch,
}

impl V3State {
    fn validate(&self) -> Result<()> {
        // The pinned validator checks the map, patch, and their shared base.
        self.patch.validate(&self.map).map_err(schema::invalid)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    map: ObjectId,
    patch: ObjectId,
}

impl schema::Payload for Import {
    const KIND: BodyKind = BodyKind::TrackingBase;

    fn blobs(&self) -> BTreeSet<ObjectId> {
        [self.map, self.patch].into()
    }
}

/// Publishes one source state under the artifact's migration target.
///
/// The expected parents must be all current heads. A call covering multiple
/// heads explicitly resolves them to the supplied source state. An identical
/// retry returns the original receipt. Both inputs must describe the same
/// recovered base. The operation does not alter source files or group history.
pub fn import_v3(
    store: &Store,
    artifact: &str,
    operation_id: &str,
    parents: &BTreeSet<ObjectId>,
    source: &V3State,
) -> Result<ObjectId> {
    validate_id("artifact", artifact)?;
    validate_id("operation", operation_id)?;
    source.validate()?;

    // Keep legacy JSON in separate blobs. Annotations can contain JSON
    // numbers outside the integer-only Kyogo logical envelope.
    let map = source_blob(&source.map)?;
    let patch = source_blob(&source.patch)?;
    let manifest = Import {
        map: Record::Blob(map.clone()).id()?,
        patch: Record::Blob(patch.clone()).id()?,
    };
    let (body_id, body, payload) = schema::encode(&manifest)?;
    let event = Event {
        kind: event_kind(parents),
        target: format!("{PREFIX}{artifact}"),
        operation_id: operation_id.into(),
        parents: parents.clone(),
        bodies: [body_id].into(),
    };
    store.commit_schema(&event, &CommitBatch {
        bodies: &[body], blobs: &[map, patch, payload], ..CommitBatch::default()
    })
}

/// Reads the source state at an explicit imported receipt, including pending diffs.
pub fn read_v3(store: &Store, receipt: ObjectId) -> Result<V3State> {
    let inventory = store.verify()?;
    let event = inventory.events().get(&receipt)
        .ok_or_else(|| schema::invalid(format!("missing tojihimo import event {receipt}")))?;
    decode(store, &inventory, receipt, event)
}

pub(crate) fn decode(
    store: &Store, inventory: &Inventory, receipt: ObjectId, event: &Event,
) -> Result<V3State> {
    let artifact = event.target.strip_prefix(PREFIX)
        .ok_or_else(|| schema::invalid(format!("{receipt} is outside the tojihimo migration target")))?;
    validate_id("artifact", artifact)?;
    validate_id("operation", &event.operation_id)?;
    if !inventory.is_schema(receipt) || event.kind != event_kind(&event.parents) || event.bodies.len() != 1 {
        return Err(schema::invalid(format!("invalid tojihimo import event {receipt}")));
    }
    let &id = event.bodies.first().expect("checked body count");
    if !inventory.is_schema(id) {
        return Err(schema::invalid(format!("expected typed import body {id}")));
    }
    let Record::Body(body) = store.read(id)? else {
        return Err(schema::invalid(format!("expected import body {id}")));
    };
    let manifest: Import = schema::decode(&body, |id| read_blob(store, id))?;
    let source = V3State {
        map: decode_blob(store, manifest.map)?,
        patch: decode_blob(store, manifest.patch)?,
    };
    source.validate()?;
    Ok(source)
}

fn event_kind(parents: &BTreeSet<ObjectId>) -> EventKind {
    if parents.len() <= 1 { EventKind::Update } else { EventKind::Resolution }
}

fn source_blob(source: &impl Serialize) -> Result<Blob> {
    serde_json::to_string(source).map(Blob).map_err(|error| schema::invalid(error.to_string()))
}

fn decode_blob<T: DeserializeOwned + Serialize>(store: &Store, id: ObjectId) -> Result<T> {
    let blob = read_blob(store, id)?;
    let value = serde_json::from_str(&blob.0).map_err(|error| schema::invalid(error.to_string()))?;
    if source_blob(&value)? != blob {
        return Err(schema::invalid(format!("noncanonical tojihimo source blob {id}")));
    }
    Ok(value)
}

fn read_blob(store: &Store, id: ObjectId) -> Result<Blob> {
    match store.read(id)? {
        Record::Blob(blob) => Ok(blob),
        _ => Err(schema::invalid(format!("expected import blob {id}"))),
    }
}
