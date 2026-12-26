//! Replication policy and class schemas. A field's policy is const data on its
//! class; nothing is allocated per field at run time, and a build without a
//! session never reads it.

use crate::codec::{fnv64, Wire, Writer};
use crate::value::{FieldError, Value, ValueKind};

/// Who may write a field and how a write is admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Never leaves this machine. The default for an undeclared field.
    Local,
    /// Any participant with the role may write; the authority orders writes.
    Shared,
    /// One writer at a time, holding an expiring lease.
    Lease,
    /// Everyone reads it, only the host (an Admin) writes it.
    HostOnly,
    /// Shown to others but never stored: lives on the presence lane.
    PresenceOnly,
}

/// How concurrent writes to one field combine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Merge {
    /// The write the authority sequences last wins.
    LastWrite,
    /// The field is a text document; edits are text operations.
    Text,
    /// A list treated as a set: adds and removes commute.
    SetUnion,
    /// A deterministic merge function registered by id.
    Custom(u16),
}

/// How often a field's writes are sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rate {
    /// Every write is sent as it happens.
    Realtime,
    /// Writes within this many milliseconds collapse into the last one.
    Coalesce(u32),
    /// Writes are held locally and previewed; one write is sent on commit.
    OnCommit,
}

/// A participant's permission level. Ordered: `Viewer < Editor < Admin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Viewer = 0,
    Editor = 1,
    Admin = 2,
}

impl Role {
    pub fn from_u8(v: u8) -> Option<Role> {
        match v {
            0 => Some(Role::Viewer),
            1 => Some(Role::Editor),
            2 => Some(Role::Admin),
            _ => None,
        }
    }
}

/// Whether a field's writes join the author's undo group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UndoPolicy {
    Group,
    None,
}

/// All axes of one field's replication.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Policy {
    pub mode: Mode,
    pub merge: Merge,
    pub rate: Rate,
    pub min_role: Role,
    pub undo: UndoPolicy,
}

impl Policy {
    pub const LOCAL: Policy = Policy {
        mode: Mode::Local,
        merge: Merge::LastWrite,
        rate: Rate::Realtime,
        min_role: Role::Editor,
        undo: UndoPolicy::Group,
    };
    pub const SHARED: Policy = Policy { mode: Mode::Shared, ..Policy::LOCAL };

    pub const fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }
    pub const fn merge(mut self, merge: Merge) -> Self {
        self.merge = merge;
        self
    }
    pub const fn rate(mut self, rate: Rate) -> Self {
        self.rate = rate;
        self
    }
    pub const fn role(mut self, role: Role) -> Self {
        self.min_role = role;
        self
    }
    pub const fn undo(mut self, undo: UndoPolicy) -> Self {
        self.undo = undo;
        self
    }

    /// A policy a client may choose for its own view over an inherited one:
    /// it may only tighten. Stricter mode, same or higher role, and never a
    /// merge change.
    pub fn tightens(self, base: Policy) -> bool {
        let mode_ok = match (base.mode, self.mode) {
            (a, b) if a == b => true,
            (Mode::Shared, Mode::Lease) | (Mode::Shared, Mode::HostOnly) => true,
            (Mode::Lease, Mode::HostOnly) => true,
            (_, Mode::Local) => true, // a view may always opt out of sharing
            _ => false,
        };
        mode_ok && self.min_role >= base.min_role && self.merge == base.merge
    }

    fn write_to(&self, w: &mut Writer) {
        w.u8(self.mode as u8);
        match self.merge {
            Merge::LastWrite => w.u8(0),
            Merge::Text => w.u8(1),
            Merge::SetUnion => w.u8(2),
            Merge::Custom(id) => {
                w.u8(3);
                w.u16(id);
            }
        }
        match self.rate {
            Rate::Realtime => w.u8(0),
            Rate::Coalesce(ms) => {
                w.u8(1);
                w.u32(ms);
            }
            Rate::OnCommit => w.u8(2),
        }
        w.u8(self.min_role as u8);
        w.u8(self.undo as u8);
    }
}

/// Default longest string, bytes, for a field that declares no `max_len`.
pub const DEFAULT_MAX_LEN: u32 = 1024;

/// One replicated field of a class.
#[derive(Clone, Copy, Debug)]
pub struct FieldDesc {
    pub name: &'static str,
    pub kind: ValueKind,
    pub policy: Policy,
    /// Inclusive numeric bounds, for numbers and the elements of number lists.
    pub range: Option<(f64, f64)>,
    /// Longest string / byte blob / list.
    pub max_len: u32,
    /// Exact list length, for fixed-size array fields.
    pub fixed_len: Option<u32>,
}

impl FieldDesc {
    /// Check a value against this field: kind, finiteness, range, length.
    pub fn check(&self, v: &Value) -> Result<(), FieldError> {
        if !v.is_kind(self.kind) {
            return Err(FieldError::Kind);
        }
        if !v.is_finite() {
            return Err(FieldError::Range);
        }
        let len = match v {
            Value::Str(s) => s.len(),
            Value::Bytes(b) => b.len(),
            Value::List(l) => l.len(),
            _ => 0,
        };
        if len > self.max_len as usize {
            return Err(FieldError::Range);
        }
        if let (Some(n), Value::List(_)) = (self.fixed_len, v) {
            if len != n as usize {
                return Err(FieldError::Range);
            }
        }
        if let Some((lo, hi)) = self.range {
            let bad = |x: &Value| x.as_f64().is_some_and(|n| n < lo || n > hi);
            let out = match v {
                Value::List(items) => items.iter().any(bad),
                other => bad(other),
            };
            if out {
                return Err(FieldError::Range);
            }
        }
        Ok(())
    }
}

/// The replicated shape of one class, in declaration order. Wire field indices
/// are positions in `fields`; the fingerprint covers order, kinds and policy, so
/// two peers whose fingerprints match agree on every index.
#[derive(Clone, Copy, Debug)]
pub struct ClassSchema {
    pub name: &'static str,
    pub fields: &'static [FieldDesc],
    /// The class's default field values, in order. A creator who may not write a
    /// field must leave it at its default.
    pub defaults: fn() -> Vec<Value>,
}

impl ClassSchema {
    pub fn fingerprint(&self) -> u64 {
        let mut w = Writer::new();
        w.str(self.name);
        w.u32(self.fields.len() as u32);
        for f in self.fields {
            w.str(f.name);
            w.u8(f.kind.tag());
            f.policy.write_to(&mut w);
            match f.range {
                Some((lo, hi)) => {
                    w.u8(1);
                    w.f64(lo);
                    w.f64(hi);
                }
                None => w.u8(0),
            }
            w.u32(f.max_len);
            match f.fixed_len {
                Some(n) => {
                    w.u8(1);
                    w.u32(n);
                }
                None => w.u8(0),
            }
        }
        for v in (self.defaults)() {
            v.encode(&mut w);
        }
        fnv64(&w.finish())
    }
}

/// A Rust type whose replicated fields are declared with `#[derive(Replicated)]`.
pub trait Replicated: Default + Sized + 'static {
    fn schema() -> &'static ClassSchema;
    /// Field `index` (a position in the schema) as a value.
    fn get(&self, index: usize) -> Option<Value>;
    /// Write field `index`. The value is checked against the schema first.
    fn set(&mut self, index: usize, value: &Value) -> Result<(), FieldError>;

    /// Every replicated field, in order.
    fn to_values(&self) -> Vec<Value> {
        (0..Self::schema().fields.len()).filter_map(|i| self.get(i)).collect()
    }
    /// A value built from a full field list.
    fn from_values(values: &[Value]) -> Result<Self, FieldError> {
        let schema = Self::schema();
        if values.len() != schema.fields.len() {
            return Err(FieldError::Index);
        }
        let mut out = Self::default();
        for (i, v) in values.iter().enumerate() {
            schema.fields[i].check(v)?;
            out.set(i, v)?;
        }
        Ok(out)
    }
}
