use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// SHA-256 of the exact bytes stored in an object file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectId([u8; 32]);

impl ObjectId {
    pub(crate) fn digest(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    pub(crate) fn from_sha256(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl FromStr for ObjectId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::invalid("expected a 64-digit lowercase object ID"));
        }
        let mut bytes = [0; 32];
        hex::decode_to_slice(value, &mut bytes).map_err(|e| Error::invalid(e.to_string()))?;
        Ok(Self(bytes))
    }
}

impl serde::Serialize for ObjectId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for ObjectId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Large UTF-8 content stored once and referenced by any number of bodies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob(pub String);

/// Storage role of an immutable body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyKind {
    Snapshot,
    TrackingBase,
    Diff,
    Group,
    SymbolTable,
    Glossary,
    Confirmation,
    Resolution,
    Configuration,
}

impl BodyKind {
    const CODES: [(Self, &'static str); 9] = [
        (Self::Snapshot, "s"),
        (Self::TrackingBase, "i"),
        (Self::Diff, "d"),
        (Self::Group, "g"),
        (Self::SymbolTable, "n"),
        (Self::Glossary, "l"),
        (Self::Confirmation, "c"),
        (Self::Resolution, "r"),
        (Self::Configuration, "f"),
    ];

    pub(crate) fn code(self) -> &'static str {
        Self::CODES
            .iter()
            .find(|&&(kind, _)| kind == self)
            .unwrap()
            .1
    }

    pub(crate) fn from_code(code: &str) -> Result<Self> {
        Self::CODES
            .iter()
            .find(|&&(_, stored)| stored == code)
            .map(|&(kind, _)| kind)
            .ok_or_else(|| Error::unsupported("body kind", code))
    }
}

/// Small typed metadata, with references to independently shared text blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub kind: BodyKind,
    pub fields: BTreeMap<String, String>,
    pub blobs: BTreeSet<ObjectId>,
}

/// Role of a published operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventKind {
    Update,
    Confirmation,
    Resolution,
}

impl EventKind {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Update => "u",
            Self::Confirmation => "c",
            Self::Resolution => "r",
        }
    }

    pub(crate) fn from_code(code: &str) -> Result<Self> {
        match code {
            "u" => Ok(Self::Update),
            "c" => Ok(Self::Confirmation),
            "r" => Ok(Self::Resolution),
            _ => Err(Error::unsupported("event kind", code)),
        }
    }
}

/// One committed operation on a target, with unordered sets of parent and body IDs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    pub operation_id: String,
    pub target: String,
    pub parents: BTreeSet<ObjectId>,
    pub bodies: BTreeSet<ObjectId>,
}

/// An immutable blob, a typed body, or the event that publishes bodies in history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Blob(Blob),
    Body(Body),
    Event(Event),
}
