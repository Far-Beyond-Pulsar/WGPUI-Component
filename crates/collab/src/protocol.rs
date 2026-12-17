//! The wire protocol: a versioned, bounded frame set over two lanes.
//!
//! `Reliable` is ordered and lossless (a TCP stream, a data channel in ordered
//! mode): handshake, join, snapshots, ops, leases. `Lossy` may drop and
//! reorder: presence and previews, where only the latest value matters.

use crate::codec::{DecodeError, Reader, Wire, Writer};
use crate::doc::Reject;
use crate::ids::{DocumentId, FieldKey};
use crate::limits::Limits;
use crate::value::Value;

pub const MAGIC: u8 = 0xC0;
pub const VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Reliable,
    Lossy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RefuseReason {
    BadVersion = 1,
    /// A class's fingerprint differs; `detail` is its index in the sender's list.
    SchemaMismatch = 2,
    Full = 3,
    AuthFailed = 4,
    BadResume = 5,
    Malformed = 6,
    SnapshotTooLarge = 7,
    UnknownDocument = 8,
    TooManyDocuments = 9,
}

impl RefuseReason {
    pub fn from_u8(v: u8) -> Option<Self> {
        use RefuseReason::*;
        Some(match v {
            1 => BadVersion,
            2 => SchemaMismatch,
            3 => Full,
            4 => AuthFailed,
            5 => BadResume,
            6 => Malformed,
            7 => SnapshotTooLarge,
            8 => UnknownDocument,
            9 => TooManyDocuments,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Hello { version: u16, name: String, resume: Option<(u32, u64)>, schemas: Vec<(String, u64)>, auth: Vec<u8> },
    Welcome { participant: u32, token: u64, term: u64, role: u8 },
    Refuse { reason: RefuseReason, detail: u32 },
    Bye { code: u8 },
    JoinDoc { doc: DocumentId, last_seq: Option<u64>, term: u64 },
    /// `my_high`: the highest op number of the receiver this document has processed.
    Joined { doc: DocumentId, seq: u64, snapshot: bool, my_high: u64 },
    SnapshotChunk { doc: DocumentId, seq: u64, index: u32, total: u32, checksum: u64, data: Vec<u8> },
    Submit { doc: DocumentId, n: u64, op: Vec<u8> },
    Accepted { doc: DocumentId, seq: u64, from: u32, n: u64, op: Vec<u8> },
    Rejected { doc: DocumentId, n: u64, reject: Reject },
    LeaseReq { doc: DocumentId, key: FieldKey },
    LeaseGrant { doc: DocumentId, key: FieldKey, holder: u32, ttl_ms: u64 },
    LeaseDeny { doc: DocumentId, key: FieldKey, holder: u32 },
    LeaseRelease { doc: DocumentId, key: FieldKey },
    /// Broadcast: the lease on `key` is free (released or expired).
    LeaseFree { doc: DocumentId, key: FieldKey },
    Resync { doc: DocumentId },
    Digest { doc: DocumentId, seq: u64, hash: u64 },
    Presence { doc: DocumentId, from: u32, counter: u64, data: Vec<u8> },
    Preview { doc: DocumentId, from: u32, key: FieldKey, value: Value },
    /// A state sample of fast-moving objects (a drag): lossy, the newest wins.
    /// `ts` is the sender's clock in microseconds; `data` is the adapter's own
    /// payload, opaque here. Never durable: the committed edit is an op.
    Pose { doc: DocumentId, from: u32, counter: u64, ts: u64, data: Vec<u8> },
    RoleChanged { role: u8 },
    Leave { doc: DocumentId },
    Ping { t: u64 },
    Pong { t: u64 },
}

impl Frame {
    pub fn lane(&self) -> Lane {
        match self {
            Frame::Presence { .. } | Frame::Preview { .. } | Frame::Pose { .. } => Lane::Lossy,
            _ => Lane::Reliable,
        }
    }

    fn tag(&self) -> u8 {
        match self {
            Frame::Hello { .. } => 1,
            Frame::Welcome { .. } => 2,
            Frame::Refuse { .. } => 3,
            Frame::Bye { .. } => 4,
            Frame::JoinDoc { .. } => 5,
            Frame::Joined { .. } => 6,
            Frame::SnapshotChunk { .. } => 7,
            Frame::Submit { .. } => 8,
            Frame::Accepted { .. } => 9,
            Frame::Rejected { .. } => 10,
            Frame::LeaseReq { .. } => 11,
            Frame::LeaseGrant { .. } => 12,
            Frame::LeaseDeny { .. } => 13,
            Frame::LeaseRelease { .. } => 14,
            Frame::LeaseFree { .. } => 15,
            Frame::Resync { .. } => 16,
            Frame::Digest { .. } => 17,
            Frame::Presence { .. } => 18,
            Frame::Preview { .. } => 19,
            Frame::RoleChanged { .. } => 20,
            Frame::Leave { .. } => 21,
            Frame::Ping { .. } => 22,
            Frame::Pong { .. } => 23,
            Frame::Pose { .. } => 24,
        }
    }

    /// Encode to one frame's bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(MAGIC);
        w.u8(self.tag());
        match self {
            Frame::Hello { version, name, resume, schemas, auth } => {
                w.u16(*version);
                w.str(name);
                match resume {
                    Some((p, t)) => {
                        w.bool(true);
                        w.u32(*p);
                        w.u64(*t);
                    }
                    None => w.bool(false),
                }
                w.u32(schemas.len() as u32);
                for (n, fp) in schemas {
                    w.str(n);
                    w.u64(*fp);
                }
                w.bytes(auth);
            }
            Frame::Welcome { participant, token, term, role } => {
                w.u32(*participant);
                w.u64(*token);
                w.u64(*term);
                w.u8(*role);
            }
            Frame::Refuse { reason, detail } => {
                w.u8(*reason as u8);
                w.u32(*detail);
            }
            Frame::Bye { code } => w.u8(*code),
            Frame::JoinDoc { doc, last_seq, term } => {
                doc.encode(&mut w);
                match last_seq {
                    Some(s) => {
                        w.bool(true);
                        w.u64(*s);
                    }
                    None => w.bool(false),
                }
                w.u64(*term);
            }
            Frame::Joined { doc, seq, snapshot, my_high } => {
                doc.encode(&mut w);
                w.u64(*seq);
                w.bool(*snapshot);
                w.u64(*my_high);
            }
            Frame::SnapshotChunk { doc, seq, index, total, checksum, data } => {
                doc.encode(&mut w);
                w.u64(*seq);
                w.u32(*index);
                w.u32(*total);
                w.u64(*checksum);
                w.bytes(data);
            }
            Frame::Submit { doc, n, op } => {
                doc.encode(&mut w);
                w.u64(*n);
                w.bytes(op);
            }
            Frame::Accepted { doc, seq, from, n, op } => {
                doc.encode(&mut w);
                w.u64(*seq);
                w.u32(*from);
                w.u64(*n);
                w.bytes(op);
            }
            Frame::Rejected { doc, n, reject } => {
                doc.encode(&mut w);
                w.u64(*n);
                reject.encode(&mut w);
            }
            Frame::LeaseReq { doc, key } | Frame::LeaseRelease { doc, key } | Frame::LeaseFree { doc, key } => {
                doc.encode(&mut w);
                key.encode(&mut w);
            }
            Frame::LeaseGrant { doc, key, holder, ttl_ms } => {
                doc.encode(&mut w);
                key.encode(&mut w);
                w.u32(*holder);
                w.u64(*ttl_ms);
            }
            Frame::LeaseDeny { doc, key, holder } => {
                doc.encode(&mut w);
                key.encode(&mut w);
                w.u32(*holder);
            }
            Frame::Resync { doc } | Frame::Leave { doc } => doc.encode(&mut w),
            Frame::Digest { doc, seq, hash } => {
                doc.encode(&mut w);
                w.u64(*seq);
                w.u64(*hash);
            }
            Frame::Presence { doc, from, counter, data } => {
                doc.encode(&mut w);
                w.u32(*from);
                w.u64(*counter);
                w.bytes(data);
            }
            Frame::Preview { doc, from, key, value } => {
                doc.encode(&mut w);
                w.u32(*from);
                key.encode(&mut w);
                value.encode(&mut w);
            }
            Frame::Pose { doc, from, counter, ts, data } => {
                doc.encode(&mut w);
                w.u32(*from);
                w.u64(*counter);
                w.u64(*ts);
                w.bytes(data);
            }
            Frame::RoleChanged { role } => w.u8(*role),
            Frame::Ping { t } | Frame::Pong { t } => w.u64(*t),
        }
        w.finish()
    }

    /// Decode one frame. Fails, never panics, on any malformed input.
    pub fn from_bytes(bytes: &[u8], limits: Limits) -> Result<Frame, DecodeError> {
        if bytes.len() > limits.max_frame {
            return Err(DecodeError::TooLarge("frame"));
        }
        let mut r = Reader::new(bytes, limits);
        if r.u8()? != MAGIC {
            return Err(DecodeError::Invalid("magic"));
        }
        let tag = r.u8()?;
        let blob = limits.max_frame;
        let f = match tag {
            1 => {
                let version = r.u16()?;
                let name = r.string(256, "name")?;
                let resume = if r.bool()? { Some((r.u32()?, r.u64()?)) } else { None };
                let n = r.count(256, 12, "schemas")?;
                let mut schemas = Vec::with_capacity(n);
                for _ in 0..n {
                    schemas.push((r.string(128, "class name")?, r.u64()?));
                }
                let auth = r.bytes(4096, "auth")?.to_vec();
                Frame::Hello { version, name, resume, schemas, auth }
            }
            2 => Frame::Welcome { participant: r.u32()?, token: r.u64()?, term: r.u64()?, role: r.u8()? },
            3 => {
                let t = r.u8()?;
                let reason = RefuseReason::from_u8(t).ok_or(DecodeError::BadTag { what: "refuse", tag: t })?;
                Frame::Refuse { reason, detail: r.u32()? }
            }
            4 => Frame::Bye { code: r.u8()? },
            5 => {
                let doc = DocumentId::decode(&mut r)?;
                let last_seq = if r.bool()? { Some(r.u64()?) } else { None };
                Frame::JoinDoc { doc, last_seq, term: r.u64()? }
            }
            6 => Frame::Joined {
                doc: DocumentId::decode(&mut r)?,
                seq: r.u64()?,
                snapshot: r.bool()?,
                my_high: r.u64()?,
            },
            7 => {
                let doc = DocumentId::decode(&mut r)?;
                let seq = r.u64()?;
                let index = r.u32()?;
                let total = r.u32()?;
                if total == 0 || index >= total {
                    return Err(DecodeError::Invalid("chunk index"));
                }
                let checksum = r.u64()?;
                let data = r.bytes(limits.snapshot_chunk.max(1), "chunk")?.to_vec();
                Frame::SnapshotChunk { doc, seq, index, total, checksum, data }
            }
            8 => Frame::Submit {
                doc: DocumentId::decode(&mut r)?,
                n: r.u64()?,
                op: r.bytes(blob, "op")?.to_vec(),
            },
            9 => Frame::Accepted {
                doc: DocumentId::decode(&mut r)?,
                seq: r.u64()?,
                from: r.u32()?,
                n: r.u64()?,
                op: r.bytes(blob, "op")?.to_vec(),
            },
            10 => Frame::Rejected { doc: DocumentId::decode(&mut r)?, n: r.u64()?, reject: Reject::decode(&mut r)? },
            11 => Frame::LeaseReq { doc: DocumentId::decode(&mut r)?, key: FieldKey::decode(&mut r)? },
            12 => Frame::LeaseGrant {
                doc: DocumentId::decode(&mut r)?,
                key: FieldKey::decode(&mut r)?,
                holder: r.u32()?,
                ttl_ms: r.u64()?,
            },
            13 => Frame::LeaseDeny {
                doc: DocumentId::decode(&mut r)?,
                key: FieldKey::decode(&mut r)?,
                holder: r.u32()?,
            },
            14 => Frame::LeaseRelease { doc: DocumentId::decode(&mut r)?, key: FieldKey::decode(&mut r)? },
            15 => Frame::LeaseFree { doc: DocumentId::decode(&mut r)?, key: FieldKey::decode(&mut r)? },
            16 => Frame::Resync { doc: DocumentId::decode(&mut r)? },
            17 => Frame::Digest { doc: DocumentId::decode(&mut r)?, seq: r.u64()?, hash: r.u64()? },
            18 => Frame::Presence {
                doc: DocumentId::decode(&mut r)?,
                from: r.u32()?,
                counter: r.u64()?,
                data: r.bytes(limits.max_presence, "presence")?.to_vec(),
            },
            19 => Frame::Preview {
                doc: DocumentId::decode(&mut r)?,
                from: r.u32()?,
                key: FieldKey::decode(&mut r)?,
                value: Value::decode(&mut r)?,
            },
            20 => Frame::RoleChanged { role: r.u8()? },
            21 => Frame::Leave { doc: DocumentId::decode(&mut r)? },
            22 => Frame::Ping { t: r.u64()? },
            23 => Frame::Pong { t: r.u64()? },
            24 => Frame::Pose {
                doc: DocumentId::decode(&mut r)?,
                from: r.u32()?,
                counter: r.u64()?,
                ts: r.u64()?,
                data: r.bytes(limits.max_pose, "pose")?.to_vec(),
            },
            tag => return Err(DecodeError::BadTag { what: "frame", tag }),
        };
        r.finish()?;
        Ok(f)
    }
}
