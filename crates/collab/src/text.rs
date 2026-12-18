//! A text document: one shared text buffer merged by a CRDT (Loro), so two
//! people typing in the same file both keep their words.
//!
//! Ops commute, so the replica applies a remote edit beside pending local ones
//! without reverting anything ([`DocumentAdapter::COMMUTATIVE`]). The wire op
//! is a Loro update; everything that reads it is bounded:
//!
//! * an update is at most `Limits::max_frame` bytes (the frame decoder);
//! * an import runs under `catch_unwind` and a failed one leaves the text as it
//!   was;
//! * the resulting text may not exceed [`TextDoc::max_len`] bytes; an edit that
//!   would exceed it is refused (on the authority, the document is rebuilt
//!   from the history before the import, so the bad update leaves no trace).
//!
//! Positions are UTF-8 byte offsets, the unit the input widgets use.

use crate::codec::{fnv64, DecodeError, Reader, Wire, Writer};
use crate::doc::{Actor, DocumentAdapter, Origin, Reject, RejectCode, Touch};
use crate::ids::{FieldKey, ObjectId};
use crate::schema::{Merge, Policy};
use loro::{cursor::Side, ExportMode, LoroDoc, LoroText};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// The one field a text document has.
pub const TEXT_KEY: FieldKey = FieldKey { obj: ObjectId { owner: 0, n: 0 }, field: 0 };

const POLICY: Policy = Policy::SHARED.merge(Merge::Text);

/// A Loro update.
#[derive(Clone, Debug, PartialEq)]
pub struct TextOp {
    pub update: Vec<u8>,
}

impl Wire for TextOp {
    fn encode(&self, w: &mut Writer) {
        w.bytes(&self.update);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let max = r.limits().max_frame;
        Ok(TextOp { update: r.bytes(max, "text update")?.to_vec() })
    }
}

/// A stable position in the text: it follows its character through other
/// people's edits.
pub struct Anchor(loro::cursor::Cursor);

pub struct TextDoc {
    doc: LoroDoc,
    text: LoroText,
    max_len: usize,
}

impl TextDoc {
    pub fn new(max_len: usize) -> Self {
        let doc = LoroDoc::new();
        // Peers must have distinct ids or their edits collide. Derive one from
        // the OS clock and a counter; the authority's copy never edits.
        let _ = doc.set_peer_id(fresh_peer_id());
        let text = doc.get_text("t");
        TextDoc { doc, text, max_len }
    }

    pub fn max_len(&self) -> usize {
        self.max_len
    }

    pub fn len(&self) -> usize {
        self.text.len_utf8()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn text(&self) -> String {
        self.text.to_string()
    }

    /// Replace `del` bytes at `at` with `ins` and return the op to send. Takes
    /// effect at once; hand the op to `DocReplica::local_applied`. Offsets must
    /// fall on character boundaries.
    pub fn edit(&mut self, at: usize, del: usize, ins: &str) -> Result<TextOp, Reject> {
        let len = self.len();
        if at > len || del > len - at {
            return Err(Reject::new(RejectCode::BadValue));
        }
        if len - del + ins.len() > self.max_len {
            return Err(Reject::new(RejectCode::TooLarge));
        }
        let before = self.doc.oplog_vv();
        let r = catch_unwind(AssertUnwindSafe(|| {
            if del > 0 {
                self.text.delete_utf8(at, del)?;
            }
            if !ins.is_empty() {
                self.text.insert_utf8(at, ins)?;
            }
            Ok::<(), loro::LoroError>(())
        }));
        if !matches!(r, Ok(Ok(()))) {
            return Err(Reject::new(RejectCode::BadValue));
        }
        self.doc.commit();
        let update = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|_| Reject::new(RejectCode::Internal))?;
        Ok(TextOp { update })
    }

    /// Turn a byte offset into a position that survives other people's edits.
    pub fn anchor(&self, at: usize) -> Option<Anchor> {
        self.text.get_cursor(self.text.convert_pos(at, loro::cursor::PosType::Bytes, loro::cursor::PosType::Unicode)?, Side::Middle).map(Anchor)
    }

    /// Where an anchor is now, as a byte offset.
    pub fn resolve(&self, a: &Anchor) -> Option<usize> {
        let p = self.doc.get_cursor_pos(&a.0).ok()?.current.pos;
        self.text.convert_pos(p, loro::cursor::PosType::Unicode, loro::cursor::PosType::Bytes)
    }

    fn import(&mut self, update: &[u8]) -> Result<(), Reject> {
        let doc = &self.doc;
        match catch_unwind(AssertUnwindSafe(|| doc.import(update))) {
            Ok(Ok(_)) => Ok(()),
            _ => Err(Reject::new(RejectCode::Malformed)),
        }
    }

    /// Rebuild the document as it was at `vv` (drops everything after it).
    fn rebuild_until(&mut self, vv: &loro::VersionVector) {
        let keep = self.doc.export(ExportMode::updates_till(vv)).ok();
        let fresh = LoroDoc::new();
        let _ = fresh.set_peer_id(fresh_peer_id());
        if let Some(bytes) = keep {
            let _ = fresh.import(&bytes);
        }
        self.text = fresh.get_text("t");
        self.doc = fresh;
    }
}

pub(crate) fn fresh_peer_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    // Never u64::MAX (reserved by Loro).
    (t.rotate_left(17) ^ N.fetch_add(0x9E37_79B9, Ordering::Relaxed)) & (u64::MAX >> 1)
}

impl DocumentAdapter for TextDoc {
    type Op = TextOp;
    type Undo = ();
    const COMMUTATIVE: bool = true;

    fn touched(&self, op: &TextOp, out: &mut Vec<Touch>) -> Result<(), Reject> {
        if op.update.is_empty() {
            return Err(Reject::new(RejectCode::Malformed));
        }
        out.push(Touch { key: TEXT_KEY, policy: POLICY, structural: false });
        Ok(())
    }

    fn apply(&mut self, op: &TextOp, _actor: Actor, origin: Origin) -> Result<(), Reject> {
        // A local edit was already applied by `edit`; applying it again is a no-op
        // by CRDT idempotence, so the replica's call is harmless.
        let before = self.doc.oplog_vv();
        self.import(&op.update)?;
        if self.len() > self.max_len {
            if origin != Origin::Local {
                self.rebuild_until(&before);
            }
            return Err(Reject::new(RejectCode::TooLarge));
        }
        Ok(())
    }

    fn revert(&mut self, _undo: ()) {}

    fn policy_of(&self, key: &FieldKey) -> Option<Policy> {
        (*key == TEXT_KEY).then_some(POLICY)
    }

    fn snapshot(&self, w: &mut Writer) {
        w.bytes(&self.doc.export(ExportMode::Snapshot).unwrap_or_default());
    }

    fn restore_from(&mut self, r: &mut Reader<'_>) -> Result<(), DecodeError> {
        let max = r.limits().max_snapshot;
        let bytes = r.bytes(max, "text snapshot")?;
        let fresh = LoroDoc::new();
        let _ = fresh.set_peer_id(fresh_peer_id());
        match catch_unwind(AssertUnwindSafe(|| fresh.import(bytes))) {
            Ok(Ok(_)) => {}
            _ => return Err(DecodeError::Invalid("text snapshot")),
        }
        let text = fresh.get_text("t");
        if text.len_utf8() > self.max_len {
            return Err(DecodeError::TooLarge("text"));
        }
        self.text = text;
        self.doc = fresh;
        Ok(())
    }

    /// The text itself: two replicas that converged have the same digest
    /// whatever order they received the edits in.
    fn digest(&self) -> u64 {
        fnv64(self.text.to_string().as_bytes())
    }
}
