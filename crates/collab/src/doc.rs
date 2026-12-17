//! The one extension point. A document kind (a state document, a text buffer, a
//! scene) implements [`DocumentAdapter`]; the replica, the authority and the
//! protocol know nothing else about it.

use crate::codec::{fnv64, DecodeError, Reader, Wire, Writer};
use crate::ids::{FieldKey, ParticipantId};
use crate::schema::{Policy, Role};
use std::fmt;

/// Why an operation was refused. `detail` is a small code-specific number
/// (a field index, a participant id); never user text, so it is safe to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reject {
    pub code: RejectCode,
    pub detail: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RejectCode {
    /// The role is below the field's minimum.
    Unauthorized = 1,
    /// Host-only field written by a non-host.
    HostOnly = 2,
    /// Lease field written without holding its lease.
    LeaseRequired = 3,
    /// Lease held by another participant (`detail` = holder).
    LeaseHeld = 4,
    UnknownObject = 5,
    UnknownClass = 6,
    UnknownField = 7,
    /// Wrong kind, out of range, non-finite, or too long.
    BadValue = 8,
    /// Object id already exists.
    Exists = 9,
    TooLarge = 10,
    RateLimited = 11,
    /// An op number older than the remembered window.
    Stale = 12,
    /// The field is local or presence-only: not a stored, shared value.
    NotReplicated = 13,
    /// The op does not apply to this field's merge kind.
    WrongOp = 14,
    NotMember = 15,
    Malformed = 16,
    Internal = 17,
    /// The create names another participant as owner.
    NotOwner = 18,
    /// The document is not open on the authority.
    UnknownDocument = 19,
}

impl Reject {
    pub const fn new(code: RejectCode) -> Self {
        Reject { code, detail: 0 }
    }
    pub const fn with(code: RejectCode, detail: u32) -> Self {
        Reject { code, detail }
    }
}

impl RejectCode {
    pub fn from_u8(v: u8) -> Option<RejectCode> {
        use RejectCode::*;
        Some(match v {
            1 => Unauthorized,
            2 => HostOnly,
            3 => LeaseRequired,
            4 => LeaseHeld,
            5 => UnknownObject,
            6 => UnknownClass,
            7 => UnknownField,
            8 => BadValue,
            9 => Exists,
            10 => TooLarge,
            11 => RateLimited,
            12 => Stale,
            13 => NotReplicated,
            14 => WrongOp,
            15 => NotMember,
            16 => Malformed,
            17 => Internal,
            18 => NotOwner,
            19 => UnknownDocument,
            _ => return None,
        })
    }
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}({})", self.code, self.detail)
    }
}
impl std::error::Error for Reject {}

impl Wire for Reject {
    fn encode(&self, w: &mut Writer) {
        w.u8(self.code as u8);
        w.u32(self.detail);
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let tag = r.u8()?;
        let code = RejectCode::from_u8(tag).ok_or(DecodeError::BadTag { what: "reject", tag })?;
        Ok(Reject { code, detail: r.u32()? })
    }
}

/// Where an op being applied came from. Remote ops were already authorized by
/// the authority, so a replica applies them without re-checking ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Made on this machine, applied optimistically; full checks for early feedback.
    Local,
    /// Being applied by the authority itself; full checks.
    Authority,
    /// Accepted by the authority and arriving at a replica; trusted.
    Remote,
}

/// The author of an op, as the authority knows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Actor {
    pub id: ParticipantId,
    pub role: Role,
}

/// One thing an op reads policy from or writes to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub key: FieldKey,
    pub policy: Policy,
    /// Create or delete: a lease is not needed to set a field's first value or
    /// to remove the whole object.
    pub structural: bool,
}

/// A document kind. Implement this to make anything collaborative.
pub trait DocumentAdapter: Sized + Send + 'static {
    /// One edit, with a bounded wire form.
    type Op: Wire + Clone + fmt::Debug + PartialEq + Send;
    /// What [`revert`](Self::revert) needs to take an applied op back out.
    type Undo: Send;

    /// True when ops commute (a text CRDT): the replica applies remote ops
    /// beside pending local ones and never reverts, and a rejected local op
    /// triggers a resync instead of a rollback.
    const COMMUTATIVE: bool = false;

    /// Every field the op reads policy from, for authorization, lease checks,
    /// coalescing and rate. Fails when the op names something that does not
    /// exist. Must not mutate.
    fn touched(&self, op: &Self::Op, out: &mut Vec<Touch>) -> Result<(), Reject>;

    /// Apply the op atomically: all of it or none of it. `origin` decides how
    /// strictly ownership is checked.
    fn apply(&mut self, op: &Self::Op, actor: Actor, origin: Origin) -> Result<Self::Undo, Reject>;

    /// Take an applied op back out. Called in reverse order of application.
    fn revert(&mut self, undo: Self::Undo);

    /// Merge `next` into an unsent `prev` on the same field, when both are
    /// plain overwrites. `None` keeps them separate.
    fn coalesce(_prev: &Self::Op, _next: &Self::Op) -> Option<Self::Op> {
        None
    }

    /// Policy of a field, for lease and host checks outside an op.
    fn policy_of(&self, key: &FieldKey) -> Option<Policy>;

    /// The whole state in a form [`restore_from`](Self::restore_from) accepts.
    fn snapshot(&self, w: &mut Writer);

    /// Replace the whole state from a snapshot. Validates everything before
    /// touching `self`; on error `self` is unchanged.
    fn restore_from(&mut self, r: &mut Reader<'_>) -> Result<(), DecodeError>;

    /// The op that takes `op` back out, given what applying it returned, for
    /// collaborative undo. `None` when the adapter has no meaningful inverse.
    fn inverse(&self, _op: &Self::Op, _undo: &Self::Undo) -> Option<Self::Op> {
        None
    }

    /// Hash of the state, for divergence checks.
    fn digest(&self) -> u64 {
        let mut w = Writer::new();
        self.snapshot(&mut w);
        fnv64(&w.finish())
    }
}
