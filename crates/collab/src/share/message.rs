//! The share messages. Every length is bounded before anything is allocated.

use crate::codec::{DecodeError, Reader, Wire, Writer};
use crate::document::FieldRef;
use crate::ids::DocumentId;
use crate::limits::Limits;
use crate::value::Value;

/// Largest share message, bytes (a whole large file seeding a late joiner).
pub const MAX_MESSAGE: usize = 8 << 20;
/// Longest shared text, bytes.
pub const MAX_TEXT: usize = 4 << 20;
/// Longest display name, bytes.
pub const MAX_NAME: usize = 128;
/// Most documents one participant lists as open.
pub const MAX_OPEN: usize = 128;
/// Longest encoded version vector.
const MAX_VERSION: usize = 64 << 10;
/// Longest description of what a participant is doing in a document.
pub const MAX_ACTIVITY: usize = 16 << 10;
/// Longest encoded caret anchor.
pub(crate) const MAX_ANCHOR: usize = 64;

/// Where a participant's caret is in a field. `anchor` and `head` are byte
/// offsets; the encoded anchors, when present, follow their characters through
/// other people's edits and win over the offsets.
#[derive(Clone, Debug, PartialEq)]
pub struct Focus {
    pub field: FieldRef,
    pub anchor: u32,
    pub head: u32,
    pub anchor_id: Vec<u8>,
    pub head_id: Vec<u8>,
}

/// One participant's presence, complete (no deltas: any one message is enough).
#[derive(Clone, Debug, PartialEq)]
pub struct PresenceMsg {
    pub who: u32,
    /// Rises with every message of one participant; older ones are ignored.
    pub seq: u64,
    pub color: u32,
    pub name: String,
    pub open: Vec<DocumentId>,
    pub focus: Option<Focus>,
    /// What the participant is doing in one document (selection, a drag, the
    /// pointer), in the editor's own words. Never stored.
    pub activity: Option<(DocumentId, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// New operations of a shared text.
    Update { field: FieldRef, update: Vec<u8> },
    /// "Send me what this version lacks." `joining`: the sender has nothing and
    /// waits for an answer, so say so if you have nothing either.
    Need { field: FieldRef, version: Vec<u8>, joining: bool },
    /// The answer to a joining `Need` from someone without the field.
    Lacks { field: FieldRef },
    /// A whole value; `(clock, who)` orders concurrent writes.
    Value { field: FieldRef, value: Value, clock: u64, who: u32 },
    Presence(PresenceMsg),
    /// A participant left the session.
    Bye { who: u32 },
}

impl Message {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            Message::Update { field, update } => {
                w.u8(1);
                field.encode(&mut w);
                w.bytes(update);
            }
            Message::Need { field, version, joining } => {
                w.u8(2);
                field.encode(&mut w);
                w.bytes(version);
                w.bool(*joining);
            }
            Message::Lacks { field } => {
                w.u8(3);
                field.encode(&mut w);
            }
            Message::Value { field, value, clock, who } => {
                w.u8(4);
                field.encode(&mut w);
                value.encode(&mut w);
                w.u64(*clock);
                w.u32(*who);
            }
            Message::Presence(p) => {
                w.u8(5);
                w.u32(p.who);
                w.u64(p.seq);
                w.u32(p.color);
                w.str(&p.name);
                w.u32(p.open.len() as u32);
                for d in &p.open {
                    d.encode(&mut w);
                }
                w.bool(p.focus.is_some());
                if let Some(f) = &p.focus {
                    f.field.encode(&mut w);
                    w.u32(f.anchor);
                    w.u32(f.head);
                    w.bytes(&f.anchor_id);
                    w.bytes(&f.head_id);
                }
                w.bool(p.activity.is_some());
                if let Some((doc, what)) = &p.activity {
                    doc.encode(&mut w);
                    w.str(what);
                }
            }
            Message::Bye { who } => {
                w.u8(6);
                w.u32(*who);
            }
        }
        w.finish()
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Message, DecodeError> {
        if bytes.len() > MAX_MESSAGE {
            return Err(DecodeError::TooLarge("share message"));
        }
        let limits = Limits { max_frame: MAX_MESSAGE, max_string: MAX_TEXT, ..Limits::default() };
        let mut r = Reader::new(bytes, limits);
        let msg = match r.u8()? {
            1 => Message::Update {
                field: FieldRef::decode(&mut r)?,
                update: r.bytes(MAX_MESSAGE, "update")?.to_vec(),
            },
            2 => Message::Need {
                field: FieldRef::decode(&mut r)?,
                version: r.bytes(MAX_VERSION, "version")?.to_vec(),
                joining: r.bool()?,
            },
            3 => Message::Lacks { field: FieldRef::decode(&mut r)? },
            4 => Message::Value {
                field: FieldRef::decode(&mut r)?,
                value: Value::decode(&mut r)?,
                clock: r.u64()?,
                who: r.u32()?,
            },
            5 => {
                let who = r.u32()?;
                let seq = r.u64()?;
                let color = r.u32()?;
                let name = r.string(MAX_NAME, "name")?;
                let n = r.count(MAX_OPEN, 4, "open documents")?;
                let mut open = Vec::with_capacity(n);
                for _ in 0..n {
                    open.push(DocumentId::decode(&mut r)?);
                }
                let focus = if r.bool()? {
                    Some(Focus {
                        field: FieldRef::decode(&mut r)?,
                        anchor: r.u32()?,
                        head: r.u32()?,
                        anchor_id: r.bytes(MAX_ANCHOR, "anchor")?.to_vec(),
                        head_id: r.bytes(MAX_ANCHOR, "anchor")?.to_vec(),
                    })
                } else {
                    None
                };
                let activity = if r.bool()? {
                    Some((DocumentId::decode(&mut r)?, r.string(MAX_ACTIVITY, "activity")?))
                } else {
                    None
                };
                Message::Presence(PresenceMsg { who, seq, color, name, open, focus, activity })
            }
            6 => Message::Bye { who: r.u32()? },
            tag => return Err(DecodeError::BadTag { what: "share message", tag }),
        };
        r.finish()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_round_trips_and_no_truncation_panics() {
        let doc = DocumentId::new("script", "a/b.rs").unwrap();
        let field = FieldRef::text(doc.clone());
        let focus = Focus { field: field.clone(), anchor: 1, head: 9, anchor_id: vec![1, 2], head_id: vec![] };
        let all = [
            Message::Update { field: field.clone(), update: vec![1, 2, 3] },
            Message::Need { field: field.clone(), version: vec![0], joining: true },
            Message::Lacks { field: field.clone() },
            Message::Value { field, value: Value::Float(0.5), clock: 7, who: 2 },
            Message::Presence(PresenceMsg {
                who: 1,
                seq: 2,
                color: 0xff00ff,
                name: "Ana".into(),
                open: vec![doc],
                focus: Some(focus),
                activity: Some((DocumentId::new("script", "a/b.rs").unwrap(), "{}".into())),
            }),
            Message::Bye { who: 3 },
        ];
        for m in all {
            let bytes = m.to_bytes();
            assert_eq!(Message::from_bytes(&bytes).unwrap(), m);
            for n in 0..bytes.len() {
                assert!(Message::from_bytes(&bytes[..n]).is_err(), "{m:?} cut at {n}");
            }
            let mut long = bytes;
            long.push(0);
            assert!(Message::from_bytes(&long).is_err());
        }
    }
}
