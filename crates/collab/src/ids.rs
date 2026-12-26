//! Identities. Nothing here is derived from memory layout, `TypeId` or
//! registry order: a document is named by its kind and a normalized path, an
//! object by who created it and a counter, so two peers agree on both without
//! asking the authority.

use crate::codec::{DecodeError, Reader, Wire, Writer};
use std::fmt;

/// Longest document id, bytes.
pub const MAX_DOC_ID_LEN: usize = 256;

/// Why an id was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    Empty,
    TooLong,
    /// A control character, or a character the format reserves.
    BadChar,
    /// An absolute path, a drive, or `..`: outside the workspace.
    Escapes,
    BadKind,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for IdError {}

/// `kind:normalized/project/relative/path`. Construct with [`DocumentId::new`];
/// every other path to one (the wire included) re-validates.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocumentId(String);

impl DocumentId {
    /// Normalize separators (`\` becomes `/`), drop empty and `.` segments,
    /// reject `..`, absolute paths, drives and control characters.
    pub fn new(kind: &str, path: &str) -> Result<Self, IdError> {
        if kind.is_empty() || kind.len() > 32 || !kind.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return Err(IdError::BadKind);
        }
        if path.is_empty() {
            return Err(IdError::Empty);
        }
        if path.chars().any(|c| c.is_control()) {
            return Err(IdError::BadChar);
        }
        let unified = path.replace('\\', "/");
        if unified.starts_with('/') || unified.contains(':') {
            return Err(IdError::Escapes);
        }
        let mut segs: Vec<&str> = Vec::new();
        for s in unified.split('/') {
            match s {
                "" | "." => {}
                ".." => return Err(IdError::Escapes),
                s => segs.push(s),
            }
        }
        if segs.is_empty() {
            return Err(IdError::Empty);
        }
        let id = format!("{kind}:{}", segs.join("/"));
        if id.len() > MAX_DOC_ID_LEN {
            return Err(IdError::TooLong);
        }
        Ok(DocumentId(id))
    }

    /// As [`new`](Self::new) with the path lower-cased, for a workspace on a
    /// case-insensitive file system, so `A.level` and `a.level` are one document.
    pub fn new_case_insensitive(kind: &str, path: &str) -> Result<Self, IdError> {
        Self::new(kind, &path.to_lowercase())
    }

    /// Validate an id received as a string: it must already be normalized.
    pub fn parse(s: &str) -> Result<Self, IdError> {
        let (kind, path) = s.split_once(':').ok_or(IdError::BadKind)?;
        let id = Self::new(kind, path)?;
        if id.0 == s {
            Ok(id)
        } else {
            Err(IdError::BadChar)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn kind(&self) -> &str {
        self.0.split_once(':').map_or("", |(k, _)| k)
    }
}

impl fmt::Display for DocumentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Wire for DocumentId {
    fn encode(&self, w: &mut Writer) {
        w.str(&self.0);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let s = r.string(MAX_DOC_ID_LEN, "document id")?;
        DocumentId::parse(&s).map_err(|_| DecodeError::Invalid("document id"))
    }
}

/// A participant in a session. `0` is the authority itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ParticipantId(pub u32);

impl ParticipantId {
    pub const HOST: ParticipantId = ParticipantId(0);
}

/// An object in a document. `owner` is the participant that created it, `n` that
/// participant's counter, so ids never collide and need no round trip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId {
    pub owner: u32,
    pub n: u64,
}

impl Wire for ObjectId {
    fn encode(&self, w: &mut Writer) {
        w.u32(self.owner);
        w.u64(self.n);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ObjectId { owner: r.u32()?, n: r.u64()? })
    }
}

/// One field of one object: the unit that policy, leases, coalescing and
/// preview are keyed by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FieldKey {
    pub obj: ObjectId,
    pub field: u16,
}

impl Wire for FieldKey {
    fn encode(&self, w: &mut Writer) {
        self.obj.encode(w);
        w.u16(self.field);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(FieldKey { obj: ObjectId::decode(r)?, field: r.u16()? })
    }
}
