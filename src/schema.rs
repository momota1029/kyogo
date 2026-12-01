use std::collections::BTreeSet;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{Blob, Body, BodyKind, Error, ObjectId, Record, Result, format::{self, Generation}};

/// One versioned payload in the logical schema. Extra blob references are declared
/// both in the payload and in the store envelope for physical reachability.
pub(crate) trait Payload: Serialize + DeserializeOwned {
    const KIND: BodyKind;
    const VERSION: &'static str = "1";

    fn blobs(&self) -> BTreeSet<ObjectId> {
        BTreeSet::new()
    }
}

pub(crate) fn encode<T: Payload>(payload: &T) -> Result<(ObjectId, Body, Blob)> {
    let blob = Blob(canonical_json(payload)?);
    let payload_id = Record::Blob(blob.clone()).id()?;
    let mut blobs = payload.blobs();
    blobs.insert(payload_id);
    let body = Body {
        kind: T::KIND,
        fields: [
            ("schema".into(), T::VERSION.into()),
            ("payload".into(), payload_id.to_string()),
        ].into(),
        blobs,
    };
    let id = format::encode_for(&Record::Body(body.clone()), Generation::SCHEMA)?.id;
    Ok((id, body, blob))
}

pub(crate) fn decode<T: Payload>(
    body: &Body,
    read_blob: impl FnOnce(ObjectId) -> Result<Blob>,
) -> Result<T> {
    if body.kind != T::KIND {
        return Err(invalid(format!("expected {:?}, got {:?}", T::KIND, body.kind)));
    }
    let version = body.fields.get("schema").ok_or_else(|| invalid("missing schema version"))?;
    if version != T::VERSION {
        return Err(Error::unsupported("logical body schema", version));
    }
    if body.fields.len() != 2 {
        return Err(invalid("unexpected fields in typed body"));
    }
    let payload_id: ObjectId = body.fields.get("payload")
        .ok_or_else(|| invalid("missing payload address"))?.parse()?;
    if !body.blobs.contains(&payload_id) {
        return Err(invalid("payload address is missing from the blob references"));
    }
    let blob = read_blob(payload_id)?;
    let payload: T = serde_json::from_str(&blob.0).map_err(json_error)?;
    if canonical_json(&payload)? != blob.0 {
        return Err(invalid("typed payload is not canonical JSON"));
    }
    let mut expected = payload.blobs();
    expected.insert(payload_id);
    if body.blobs != expected {
        return Err(invalid("typed payload and envelope have different blob references"));
    }
    Ok(payload)
}

pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidSchema(message.into())
}

fn json_error(error: serde_json::Error) -> Error {
    invalid(error.to_string())
}

pub(crate) fn canonical_json<T: Serialize>(payload: &T) -> Result<String> {
    let mut value = serde_json::to_value(payload).map_err(json_error)?;
    check_numbers(&value)?;
    value.sort_all_objects();
    serde_json::to_string(&value).map_err(json_error)
}

fn check_numbers(value: &Value) -> Result<()> {
    match value {
        Value::Number(number) if number.is_f64() => Err(invalid("fractional JSON numbers are forbidden")),
        Value::Array(values) => values.iter().try_for_each(check_numbers),
        Value::Object(values) => values.values().try_for_each(check_numbers),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommitBatch, Event, EventKind, Store};
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Example {
        tags: BTreeSet<String>,
        label: String,
        count: u64,
    }

    impl Payload for Example {
        const KIND: BodyKind = BodyKind::Group;
    }

    const JSON: &str = r#"{"count":18446744073709551615,"label":"λ\n\t\"\\\u0000","tags":["a","z"]}"#;
    const BLOB_ID: &str = "c1e2da361b0db146e6699c07047a036109c99dcb51e4874c69f687487db800bf";
    const BODY_ID: &str = "49faa96d27b047d1adc5df2c9efa7e6325e3175eba95687631639335d5b9c4c6";
    const BODY: &str = "k3\td\tg\nb\tc1e2da361b0db146e6699c07047a036109c99dcb51e4874c69f687487db800bf\nf\tpayload\tc1e2da361b0db146e6699c07047a036109c99dcb51e4874c69f687487db800bf\nf\tschema\t1\n";

    #[test]
    fn frozen_schema_vector_round_trips_through_the_store() {
        let fixture = Example {
            tags: ["z".into(), "a".into()].into(),
            label: "λ\n\t\"\\\0".into(),
            count: u64::MAX,
        };
        let (id, body, blob) = encode(&fixture).unwrap();
        assert_eq!(id.to_string(), BODY_ID);
        assert_eq!(blob.0, JSON);
        assert_eq!(Record::Blob(blob.clone()).id().unwrap().to_string(), BLOB_ID);
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let event = Event {
            kind: EventKind::Update,
            target: "group/example".into(),
            operation_id: "fixture".into(),
            parents: Default::default(),
            bodies: [id].into(),
        };
        assert!(matches!(store.commit(&event, &[]), Err(Error::SchemaRequired(_))));
        let receipt = store.commit_schema(&event, &CommitBatch {
            bodies: &[body], blobs: &[blob], ..CommitBatch::default()
        }).unwrap();
        let hex = id.to_string();
        let path = root.path().join(".kyogo/objects/v3").join(&hex[..2])
            .join(format!("{}.kyo", &hex[2..]));
        assert_eq!(std::fs::read(path).unwrap(), BODY.as_bytes());
        let inventory = store.verify().unwrap();
        assert!(inventory.is_schema(id));
        assert!(inventory.is_schema(receipt));
        let Record::Body(body) = store.read(id).unwrap() else { panic!("expected body") };
        let found: Example = decode(&body, |id| match store.read(id)? {
            Record::Blob(blob) => Ok(blob),
            _ => panic!("expected blob"),
        }).unwrap();
        assert_eq!(found, fixture);
    }

    #[test]
    fn rejects_unsupported_versions_and_noncanonical_or_inconsistent_payloads() {
        let fixture = Example { tags: ["a".into()].into(), label: "λ".into(), count: 1 };
        let (_, mut body, blob) = encode(&fixture).unwrap();
        body.fields.insert("schema".into(), "99".into());
        assert!(matches!(decode::<Example>(&body, |_| unreachable!()),
            Err(Error::Unsupported { component: "logical body schema", .. })));
        body.fields.insert("schema".into(), Example::VERSION.into());
        body.blobs.insert("00".repeat(32).parse().unwrap());
        assert!(matches!(decode::<Example>(&body, |_| Ok(blob)), Err(Error::InvalidSchema(_))));
        for json in [
            r#"{"label":"λ","count":1,"tags":["a"]}"#,
            r#"{"count":1,"label":"λ","tags":["a","a"]}"#,
            r#"{"count":1,"label":"λ","tags":["a"],"extra":0}"#,
            r#"{"count":1,"count":1,"label":"λ","tags":["a"]}"#,
            r#"{"count":1.0,"label":"λ","tags":["a"]}"#,
            r#"{"count":18446744073709551616,"label":"λ","tags":["a"]}"#,
        ] {
            let blob = Blob(json.into());
            let id = Record::Blob(blob.clone()).id().unwrap();
            body.fields.insert("payload".into(), id.to_string());
            body.blobs = [id].into();
            assert!(matches!(decode::<Example>(&body, |_| Ok(blob)), Err(Error::InvalidSchema(_))));
        }
    }
}
