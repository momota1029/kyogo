use std::{fmt::Write, str};

use crate::{Blob, Body, BodyKind, Error, Event, EventKind, ObjectId, Record, Result};

/// Experimental format version used for new raw records and shared blobs.
pub const FORMAT_VERSION: u8 = Generation::WRITE as u8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Generation {
    V1 = 1,
    V2 = 2,
    V3 = 3,
}

impl Generation {
    pub(crate) const WRITE: Self = Self::V1;
    pub(crate) const SCHEMA: Self = Self::V3;
    pub(crate) const READABLE: [Self; 3] = [Self::V1, Self::V2, Self::V3];

    pub(crate) fn directory(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
            Self::V3 => "v3",
        }
    }

    fn header(self) -> &'static str {
        match self {
            Self::V1 => "k1",
            Self::V2 => "k2",
            Self::V3 => "k3",
        }
    }
}

/// Maximum length of one canonical object file.
pub const MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;

impl Record {
    /// Returns the UTF-8 bytes the current writer uses for this record.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.canonical_bytes_for(Generation::WRITE)
    }

    fn canonical_bytes_for(&self, generation: Generation) -> Result<Vec<u8>> {
        let header = generation.header();
        let mut text = String::new();
        match self {
            Self::Blob(Blob(blob)) => {
                if blob.contains('\0') {
                    return Err(Error::invalid("text blob contains a NUL byte"));
                }
                writeln!(text, "{header}\tb").unwrap();
                text.push_str(blob);
            }
            Self::Body(body) => {
                writeln!(text, "{header}\td\t{}", body.kind.code()).unwrap();
                append_ids(&mut text, 'b', &body.blobs);
                for (key, value) in &body.fields {
                    if !valid_key(key) {
                        return Err(Error::invalid(format!("invalid body field key: {key:?}")));
                    }
                    text.push_str("f\t");
                    text.push_str(key);
                    text.push('\t');
                    append_value(&mut text, value);
                }
            }
            Self::Event(event) => {
                if event.operation_id.is_empty() || event.target.is_empty() {
                    return Err(Error::invalid(
                        "event operation ID and target must be nonempty",
                    ));
                }
                writeln!(text, "{header}\te\t{}", event.kind.code()).unwrap();
                text.push_str("o\t");
                append_value(&mut text, &event.operation_id);
                text.push_str("t\t");
                append_value(&mut text, &event.target);
                append_ids(&mut text, 'p', &event.parents);
                append_ids(&mut text, 'b', &event.bodies);
            }
        }
        if text.len() > MAX_RECORD_BYTES {
            return Err(Error::invalid("object exceeds the size limit"));
        }
        Ok(text.into_bytes())
    }

    /// Returns the SHA-256 of this record's bytes in the current writer's generation.
    pub fn id(&self) -> Result<ObjectId> {
        Ok(ObjectId::digest(&self.canonical_bytes()?))
    }
}

fn append_ids(output: &mut String, tag: char, ids: &std::collections::BTreeSet<ObjectId>) {
    for id in ids {
        writeln!(output, "{tag}\t{id}").unwrap();
    }
}

fn valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn append_value(output: &mut String, value: &str) {
    for character in value.chars() {
        match character {
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            c if c.is_ascii_control() => write!(output, "\\x{:02x}", u32::from(c)).unwrap(),
            c => output.push(c),
        }
    }
    output.push('\n');
}

fn value(input: &str) -> Result<String> {
    let mut characters = input.chars();
    let mut decoded = String::new();
    while let Some(character) = characters.next() {
        let character = if character == '\\' {
            match characters.next() {
                Some('\\') => '\\',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('x') => {
                    let mut next_digit = || {
                        characters
                            .next()
                            .and_then(|c| c.to_digit(16))
                            .ok_or_else(|| Error::invalid("invalid hexadecimal escape"))
                    };
                    let byte = (next_digit()? * 16 + next_digit()?) as u8;
                    if !byte.is_ascii_control() {
                        return Err(Error::invalid(
                            "hexadecimal escapes must encode ASCII controls",
                        ));
                    }
                    char::from(byte)
                }
                _ => return Err(Error::invalid("invalid record escape")),
            }
        } else {
            character
        };
        decoded.push(character);
    }
    Ok(decoded)
}

pub(crate) struct Encoded {
    pub id: ObjectId,
    pub bytes: Vec<u8>,
    pub generation: Generation,
}

pub(crate) fn encode(record: &Record) -> Result<Encoded> {
    encode_for(record, Generation::WRITE)
}

pub(crate) fn encode_for(record: &Record, generation: Generation) -> Result<Encoded> {
    let bytes = record.canonical_bytes_for(generation)?;
    Ok(Encoded {
        id: ObjectId::digest(&bytes),
        bytes,
        generation,
    })
}

pub(crate) fn decode(generation: Generation, expected: ObjectId, bytes: &[u8]) -> Result<Record> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(Error::invalid("object exceeds the size limit"));
    }
    if ObjectId::digest(bytes) != expected {
        return Err(Error::invalid("content hash does not match the filename"));
    }
    let text = str::from_utf8(bytes).map_err(|_| Error::invalid("object is not UTF-8"))?;
    let (header, payload) = split(text, '\n')?;
    let (version, kind) = split(header, '\t')?;
    let actual = Generation::READABLE
        .into_iter()
        .find(|candidate| candidate.header() == version)
        .ok_or_else(|| Error::unsupported("record version", version))?;
    if actual != generation {
        return Err(Error::invalid(format!(
            "record version {version} does not match object directory {}",
            generation.directory()
        )));
    }
    match generation {
        Generation::V1 | Generation::V2 | Generation::V3 => {
            decode_text(generation, kind, payload, bytes)
        }
    }
}

fn decode_text(generation: Generation, kind: &str, payload: &str, bytes: &[u8]) -> Result<Record> {
    let record = match kind.split_once('\t') {
        None if kind == "b" => Record::Blob(Blob(payload.into())),
        Some(("d", code)) => Record::Body(read_body(BodyKind::from_code(code)?, payload)?),
        Some(("e", code)) => Record::Event(read_event(EventKind::from_code(code)?, payload)?),
        _ => return Err(Error::unsupported("record kind", kind)),
    };
    // Parsing uses sets and maps. Byte equality rejects reordered and duplicate rows.
    if record.canonical_bytes_for(generation)? != bytes {
        return Err(Error::invalid("object is not canonical"));
    }
    Ok(record)
}

fn read_body(kind: BodyKind, payload: &str) -> Result<Body> {
    let mut body = Body {
        kind,
        fields: Default::default(),
        blobs: Default::default(),
    };
    for line in rows(payload) {
        let (tag, rest) = split(line?, '\t')?;
        match tag {
            "b" => {
                body.blobs.insert(rest.parse()?);
            }
            "f" => {
                let (key, content) = split(rest, '\t')?;
                body.fields.insert(key.into(), value(content)?);
            }
            _ => return Err(Error::unsupported("body row", tag)),
        }
    }
    Ok(body)
}

fn read_event(kind: EventKind, payload: &str) -> Result<Event> {
    let mut lines = rows(payload);
    let mut read_value = |prefix: &str| {
        let line = lines
            .next()
            .ok_or_else(|| Error::invalid("missing event row"))??;
        let content = line
            .strip_prefix(prefix)
            .ok_or_else(|| Error::invalid(format!("expected event row {prefix:?}")))?;
        value(content)
    };
    let mut event = Event {
        kind,
        operation_id: read_value("o\t")?,
        target: read_value("t\t")?,
        parents: Default::default(),
        bodies: Default::default(),
    };
    for line in lines {
        let (tag, address) = split(line?, '\t')?;
        match tag {
            "p" => {
                event.parents.insert(address.parse()?);
            }
            "b" => {
                event.bodies.insert(address.parse()?);
            }
            _ => return Err(Error::unsupported("event row", tag)),
        }
    }
    Ok(event)
}

fn split(text: &str, separator: char) -> Result<(&str, &str)> {
    text.split_once(separator)
        .ok_or_else(|| Error::invalid(format!("missing separator {separator:?}")))
}

fn rows(mut input: &str) -> impl Iterator<Item = Result<&str>> {
    std::iter::from_fn(move || {
        if input.is_empty() {
            return None;
        }
        match input.split_once('\n') {
            Some((row, rest)) => {
                input = rest;
                Some(Ok(row))
            }
            None => {
                input = "";
                Some(Err(Error::invalid("record row is missing its final LF")))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(expected: ObjectId, bytes: &[u8]) -> Result<Record> {
        super::decode(Generation::V1, expected, bytes)
    }

    #[test]
    fn stores_exact_utf8_blob_content_and_escapes_small_fields() {
        let blob = Record::Blob(Blob("一行目\r\n∃ λ\n末尾".into()));
        let encoded = encode(&blob).unwrap();
        assert_eq!(encoded.bytes, "k1\tb\n一行目\r\n∃ λ\n末尾".as_bytes());
        assert_eq!(decode(encoded.id, &encoded.bytes).unwrap(), blob);
        assert!(Record::Blob(Blob("bad\0text".into())).id().is_err());

        let body = Record::Body(Body {
            kind: BodyKind::Snapshot,
            fields: [("n".into(), "symbols\t\n\r\\\0\u{007f}😀".into())].into(),
            blobs: [encoded.id].into(),
        });
        let encoded = encode(&body).unwrap();
        assert!(
            encoded
                .bytes
                .ends_with("f\tn\tsymbols\\t\\n\\r\\\\\\x00\\x7f😀\n".as_bytes())
        );
        assert_eq!(decode(encoded.id, &encoded.bytes).unwrap(), body);
    }

    #[test]
    fn rejects_noncanonical_rows_even_at_their_matching_hash() {
        let id = ObjectId::digest(b"sample");
        let cases = [
            "k1\td\ts\nf\ta\tfirst\nf\ta\tsecond\n".into(),
            "k1\td\ts\nf\tz\tfirst\nf\ta\tsecond\n".into(),
            "k1\td\ts\nf\ta\tmissing final LF".into(),
            "k1\td\ts\nf\ta\tliteral\ttab\n".into(),
            "k1\td\ts\nf\ta\t\\x0a\n".into(),
            "k1\td\ts\nf\tA\tlowercase key required\n".into(),
            format!("k1\td\ts\nb\t{id}\nb\t{id}\n"),
            format!("k1\te\tu\no\top\nt\ttarget\nb\t{id}\np\t{id}\n"),
        ];
        for text in cases {
            assert!(
                matches!(
                    decode(ObjectId::digest(text.as_bytes()), text.as_bytes()),
                    Err(Error::Invalid(_))
                ),
                "{text:?}"
            );
        }
    }

    #[test]
    fn reports_unknown_versions_and_kinds() {
        for (component, text) in [
            ("record version", "k4\tb\n"),
            ("record kind", "k1\tz\n"),
            ("body kind", "k1\td\tz\n"),
            ("event kind", "k1\te\tz\n"),
        ] {
            assert!(
                matches!(decode(ObjectId::digest(text.as_bytes()), text.as_bytes()), Err(Error::Unsupported { component: actual, .. }) if component == actual)
            );
        }
    }

    #[test]
    fn enforces_size_and_file_hash() {
        let bytes = b"k1\tb\ncontent";
        assert!(matches!(
            decode(ObjectId::digest(b"different"), bytes),
            Err(Error::Invalid(_))
        ));
        let max_text_bytes = MAX_RECORD_BYTES - b"k1\tb\n".len();
        let exactly = Record::Blob(Blob("a".repeat(max_text_bytes)));
        let encoded = encode(&exactly).unwrap();
        assert_eq!(encoded.bytes.len(), MAX_RECORD_BYTES);
        assert_eq!(decode(encoded.id, &encoded.bytes).unwrap(), exactly);
        let too_long = Record::Blob(Blob("a".repeat(max_text_bytes + 1)));
        assert!(matches!(too_long.id(), Err(Error::Invalid(_))));
    }
}
