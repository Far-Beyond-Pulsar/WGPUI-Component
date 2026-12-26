//! The generic state document: objects of registered classes whose replicated
//! fields change by op. This is what application state, the example app and the
//! conformance tests use; the engine's scene adapter is another implementation
//! of the same trait.

use crate::codec::{DecodeError, Reader, Wire, Writer};
use crate::doc::{Actor, DocumentAdapter, Origin, Reject, RejectCode, Touch};
use crate::ids::{FieldKey, ObjectId};
use crate::schema::{ClassSchema, Merge, Mode, Policy, Replicated, Role};
use crate::value::{FieldError, Value};
use std::collections::BTreeMap;

/// A deterministic merge for `Merge::Custom(id)`: `(current, incoming) -> new`.
pub type MergeFn = fn(&Value, &Value) -> Value;

/// Field index used for the object-level touch of a create or delete.
pub const OBJECT_FIELD: u16 = u16::MAX;

#[derive(Clone, Debug, PartialEq)]
pub enum StateOp {
    /// New object with every replicated field's initial value, in order.
    Create { obj: ObjectId, class: u16, init: Vec<Value> },
    Delete { obj: ObjectId },
    Set { obj: ObjectId, field: u16, value: Value },
    /// Add items to a `SetUnion` list.
    SetAdd { obj: ObjectId, field: u16, items: Vec<Value> },
    /// Remove items from a `SetUnion` list.
    SetRemove { obj: ObjectId, field: u16, items: Vec<Value> },
    /// Several ops, atomically. Does not nest.
    Batch(Vec<StateOp>),
}

impl StateOp {
    pub fn set(obj: ObjectId, field: u16, value: Value) -> Self {
        StateOp::Set { obj, field, value }
    }
}

fn encode_values(w: &mut Writer, vs: &[Value]) {
    w.u32(vs.len() as u32);
    for v in vs {
        v.encode(w);
    }
}

fn decode_values(r: &mut Reader<'_>) -> Result<Vec<Value>, DecodeError> {
    let lim = r.limits();
    let n = r.count(lim.max_list, 2, "values")?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(Value::decode(r)?);
    }
    Ok(out)
}

impl StateOp {
    fn decode_inner(r: &mut Reader<'_>, allow_batch: bool) -> Result<StateOp, DecodeError> {
        match r.u8()? {
            0 => Ok(StateOp::Create { obj: ObjectId::decode(r)?, class: r.u16()?, init: decode_values(r)? }),
            1 => Ok(StateOp::Delete { obj: ObjectId::decode(r)? }),
            2 => Ok(StateOp::Set { obj: ObjectId::decode(r)?, field: r.u16()?, value: Value::decode(r)? }),
            3 => Ok(StateOp::SetAdd { obj: ObjectId::decode(r)?, field: r.u16()?, items: decode_values(r)? }),
            4 => Ok(StateOp::SetRemove { obj: ObjectId::decode(r)?, field: r.u16()?, items: decode_values(r)? }),
            5 if allow_batch => {
                let lim = r.limits();
                let n = r.count(lim.max_batch, 2, "batch")?;
                let mut ops = Vec::with_capacity(n);
                for _ in 0..n {
                    ops.push(StateOp::decode_inner(r, false)?);
                }
                Ok(StateOp::Batch(ops))
            }
            5 => Err(DecodeError::Invalid("nested batch")),
            tag => Err(DecodeError::BadTag { what: "state op", tag }),
        }
    }
}

impl Wire for StateOp {
    fn encode(&self, w: &mut Writer) {
        match self {
            StateOp::Create { obj, class, init } => {
                w.u8(0);
                obj.encode(w);
                w.u16(*class);
                encode_values(w, init);
            }
            StateOp::Delete { obj } => {
                w.u8(1);
                obj.encode(w);
            }
            StateOp::Set { obj, field, value } => {
                w.u8(2);
                obj.encode(w);
                w.u16(*field);
                value.encode(w);
            }
            StateOp::SetAdd { obj, field, items } => {
                w.u8(3);
                obj.encode(w);
                w.u16(*field);
                encode_values(w, items);
            }
            StateOp::SetRemove { obj, field, items } => {
                w.u8(4);
                obj.encode(w);
                w.u16(*field);
                encode_values(w, items);
            }
            StateOp::Batch(ops) => {
                w.u8(5);
                w.u32(ops.len() as u32);
                for op in ops {
                    op.encode(w);
                }
            }
        }
    }
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        StateOp::decode_inner(r, true)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Obj {
    class: u16,
    fields: Vec<Value>,
}

/// What reverts one applied [`StateOp`].
#[derive(Debug)]
pub enum StateUndo {
    Created(ObjectId),
    Deleted(ObjectId, u16, Vec<Value>),
    Field { obj: ObjectId, field: u16, old: Value },
    Batch(Vec<StateUndo>),
}

/// Objects of registered classes. Class index = position in the list given to
/// [`StateDoc::new`]; peers must register the same classes (the handshake
/// checks fingerprints).
pub struct StateDoc {
    classes: Vec<&'static ClassSchema>,
    objects: BTreeMap<ObjectId, Obj>,
    merges: Vec<(u16, MergeFn)>,
    max_objects: usize,
}

impl StateDoc {
    pub fn new(classes: Vec<&'static ClassSchema>) -> Self {
        StateDoc { classes, objects: BTreeMap::new(), merges: Vec::new(), max_objects: crate::Limits::default().max_objects }
    }
    pub fn with_merge(mut self, id: u16, f: MergeFn) -> Self {
        self.merges.push((id, f));
        self
    }
    pub fn with_max_objects(mut self, n: usize) -> Self {
        self.max_objects = n;
        self
    }

    pub fn classes(&self) -> &[&'static ClassSchema] {
        &self.classes
    }
    pub fn len(&self) -> usize {
        self.objects.len()
    }
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
    pub fn contains(&self, obj: ObjectId) -> bool {
        self.objects.contains_key(&obj)
    }
    pub fn object_ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.objects.keys().copied()
    }
    pub fn class_of(&self, obj: ObjectId) -> Option<&'static ClassSchema> {
        self.objects.get(&obj).and_then(|o| self.classes.get(o.class as usize).copied())
    }
    pub fn field(&self, obj: ObjectId, field: u16) -> Option<&Value> {
        self.objects.get(&obj).and_then(|o| o.fields.get(field as usize))
    }
    pub fn class_index<T: Replicated>(&self) -> Option<u16> {
        let fp = T::schema().fingerprint();
        self.classes.iter().position(|c| c.fingerprint() == fp).map(|i| i as u16)
    }
    /// An op that creates `obj` holding `value`.
    pub fn create_op<T: Replicated>(&self, obj: ObjectId, value: &T) -> Option<StateOp> {
        Some(StateOp::Create { obj, class: self.class_index::<T>()?, init: value.to_values() })
    }
    /// Read an object back as its Rust type.
    pub fn get<T: Replicated>(&self, obj: ObjectId) -> Option<T> {
        let o = self.objects.get(&obj)?;
        if self.classes.get(o.class as usize)?.fingerprint() != T::schema().fingerprint() {
            return None;
        }
        T::from_values(&o.fields).ok()
    }
    /// Position of a named field of an object's class.
    pub fn field_index(&self, obj: ObjectId, name: &str) -> Option<u16> {
        self.class_of(obj)?.fields.iter().position(|f| f.name == name).map(|i| i as u16)
    }

    fn merge_fn(&self, id: u16) -> Option<MergeFn> {
        self.merges.iter().find(|(i, _)| *i == id).map(|(_, f)| *f)
    }

    fn desc(&self, class: u16, field: u16) -> Result<&'static crate::schema::FieldDesc, Reject> {
        let c = self.classes.get(class as usize).ok_or(Reject::new(RejectCode::UnknownClass))?;
        c.fields.get(field as usize).ok_or(Reject::with(RejectCode::UnknownField, field as u32))
    }

    fn bad(field: u16) -> Reject {
        Reject::with(RejectCode::BadValue, field as u32)
    }

    fn apply_one(&mut self, op: &StateOp, actor: Actor, origin: Origin) -> Result<StateUndo, Reject> {
        let strict = origin != Origin::Remote;
        match op {
            StateOp::Create { obj, class, init } => {
                if strict && obj.owner != actor.id.0 && actor.role < Role::Admin {
                    return Err(Reject::with(RejectCode::NotOwner, obj.owner));
                }
                if self.objects.contains_key(obj) {
                    return Err(Reject::new(RejectCode::Exists));
                }
                if self.objects.len() >= self.max_objects {
                    return Err(Reject::new(RejectCode::TooLarge));
                }
                let c = self.classes.get(*class as usize).ok_or(Reject::new(RejectCode::UnknownClass))?;
                if init.len() != c.fields.len() {
                    return Err(Reject::new(RejectCode::BadValue));
                }
                let defaults = (c.defaults)();
                for (i, v) in init.iter().enumerate() {
                    c.fields[i].check(v).map_err(|_| Self::bad(i as u16))?;
                    let p = c.fields[i].policy;
                    let may_write = actor.role >= p.min_role && (p.mode != Mode::HostOnly || actor.role >= Role::Admin);
                    let stored = matches!(p.mode, Mode::Shared | Mode::Lease | Mode::HostOnly);
                    if strict && !stored && defaults.get(i) != Some(v) {
                        return Err(Reject::with(RejectCode::NotReplicated, i as u32));
                    }
                    if strict && !may_write && defaults.get(i) != Some(v) {
                        let code = if p.mode == Mode::HostOnly && actor.role < Role::Admin { RejectCode::HostOnly } else { RejectCode::Unauthorized };
                        return Err(Reject::with(code, i as u32));
                    }
                    if c.fields[i].policy.merge == Merge::Text && *v != Value::Str(String::new()) {
                        return Err(Reject::with(RejectCode::WrongOp, i as u32));
                    }
                }
                self.objects.insert(*obj, Obj { class: *class, fields: init.clone() });
                Ok(StateUndo::Created(*obj))
            }
            StateOp::Delete { obj } => {
                let o = self.objects.remove(obj).ok_or(Reject::new(RejectCode::UnknownObject))?;
                Ok(StateUndo::Deleted(*obj, o.class, o.fields))
            }
            StateOp::Set { obj, field, value } => {
                let class = self.objects.get(obj).ok_or(Reject::new(RejectCode::UnknownObject))?.class;
                let d = self.desc(class, *field)?;
                if d.policy.merge == Merge::Text {
                    return Err(Reject::with(RejectCode::WrongOp, *field as u32));
                }
                d.check(value).map_err(|_| Self::bad(*field))?;
                let new = match d.policy.merge {
                    Merge::Custom(id) => {
                        let f = self.merge_fn(id).ok_or(Reject::new(RejectCode::Internal))?;
                        let cur = &self.objects[obj].fields[*field as usize];
                        let merged = f(cur, value);
                        d.check(&merged).map_err(|_| Self::bad(*field))?;
                        merged
                    }
                    _ => value.clone(),
                };
                let slot = &mut self.objects.get_mut(obj).expect("checked").fields[*field as usize];
                let old = std::mem::replace(slot, new);
                Ok(StateUndo::Field { obj: *obj, field: *field, old })
            }
            StateOp::SetAdd { obj, field, items } | StateOp::SetRemove { obj, field, items } => {
                let adding = matches!(op, StateOp::SetAdd { .. });
                let class = self.objects.get(obj).ok_or(Reject::new(RejectCode::UnknownObject))?.class;
                let d = self.desc(class, *field)?;
                if d.policy.merge != Merge::SetUnion {
                    return Err(Reject::with(RejectCode::WrongOp, *field as u32));
                }
                let cur = match &self.objects[obj].fields[*field as usize] {
                    Value::List(l) => l.clone(),
                    _ => return Err(Reject::new(RejectCode::Internal)),
                };
                let mut next = cur.clone();
                if adding {
                    for it in items {
                        if !next.contains(it) {
                            next.push(it.clone());
                        }
                    }
                } else {
                    next.retain(|x| !items.contains(x));
                }
                next.sort_by_cached_key(|v| v.to_bytes());
                d.check(&Value::List(next.clone())).map_err(|_| Self::bad(*field))?;
                let slot = &mut self.objects.get_mut(obj).expect("checked").fields[*field as usize];
                let old = std::mem::replace(slot, Value::List(next));
                Ok(StateUndo::Field { obj: *obj, field: *field, old })
            }
            StateOp::Batch(ops) => {
                let mut undos = Vec::with_capacity(ops.len());
                for o in ops {
                    match self.apply_one(o, actor, origin) {
                        Ok(u) => undos.push(u),
                        Err(e) => {
                            for u in undos.into_iter().rev() {
                                self.revert(u);
                            }
                            return Err(e);
                        }
                    }
                }
                Ok(StateUndo::Batch(undos))
            }
        }
    }

    fn touch_one(
        &self,
        op: &StateOp,
        created: &mut BTreeMap<ObjectId, u16>,
        out: &mut Vec<Touch>,
    ) -> Result<(), Reject> {
        let class_of = |obj: &ObjectId, created: &BTreeMap<ObjectId, u16>| -> Result<u16, Reject> {
            created
                .get(obj)
                .copied()
                .or_else(|| self.objects.get(obj).map(|o| o.class))
                .ok_or(Reject::new(RejectCode::UnknownObject))
        };
        match op {
            StateOp::Create { obj, class, .. } => {
                self.classes.get(*class as usize).ok_or(Reject::new(RejectCode::UnknownClass))?;
                created.insert(*obj, *class);
                out.push(Touch { key: FieldKey { obj: *obj, field: OBJECT_FIELD }, policy: Policy::SHARED, structural: true });
            }
            StateOp::Delete { obj } => {
                class_of(obj, created)?;
                out.push(Touch { key: FieldKey { obj: *obj, field: OBJECT_FIELD }, policy: Policy::SHARED, structural: true });
            }
            StateOp::Set { obj, field, .. }
            | StateOp::SetAdd { obj, field, .. }
            | StateOp::SetRemove { obj, field, .. } => {
                let class = class_of(obj, created)?;
                let d = self.desc(class, *field)?;
                out.push(Touch { key: FieldKey { obj: *obj, field: *field }, policy: d.policy, structural: false });
            }
            StateOp::Batch(ops) => {
                for o in ops {
                    self.touch_one(o, created, out)?;
                }
            }
        }
        Ok(())
    }
}

impl DocumentAdapter for StateDoc {
    type Op = StateOp;
    type Undo = StateUndo;

    fn touched(&self, op: &StateOp, out: &mut Vec<Touch>) -> Result<(), Reject> {
        let mut created = BTreeMap::new();
        self.touch_one(op, &mut created, out)
    }

    fn apply(&mut self, op: &StateOp, actor: Actor, origin: Origin) -> Result<StateUndo, Reject> {
        self.apply_one(op, actor, origin)
    }

    fn revert(&mut self, undo: StateUndo) {
        match undo {
            StateUndo::Created(obj) => {
                self.objects.remove(&obj);
            }
            StateUndo::Deleted(obj, class, fields) => {
                self.objects.insert(obj, Obj { class, fields });
            }
            StateUndo::Field { obj, field, old } => {
                if let Some(o) = self.objects.get_mut(&obj) {
                    if let Some(slot) = o.fields.get_mut(field as usize) {
                        *slot = old;
                    }
                }
            }
            StateUndo::Batch(undos) => {
                for u in undos.into_iter().rev() {
                    self.revert(u);
                }
            }
        }
    }

    fn coalesce(prev: &StateOp, next: &StateOp) -> Option<StateOp> {
        match (prev, next) {
            (StateOp::Set { obj: a, field: fa, .. }, StateOp::Set { obj: b, field: fb, .. }) if a == b && fa == fb => {
                Some(next.clone())
            }
            _ => None,
        }
    }

    fn policy_of(&self, key: &FieldKey) -> Option<Policy> {
        if key.field == OBJECT_FIELD {
            return Some(Policy::SHARED);
        }
        let o = self.objects.get(&key.obj)?;
        self.classes.get(o.class as usize)?.fields.get(key.field as usize).map(|f| f.policy)
    }

    fn inverse(&self, op: &StateOp, undo: &StateUndo) -> Option<StateOp> {
        invert(op, undo)
    }

    fn snapshot(&self, w: &mut Writer) {
        w.u32(self.classes.len() as u32);
        for c in &self.classes {
            w.u64(c.fingerprint());
        }
        w.u32(self.objects.len() as u32);
        for (id, o) in &self.objects {
            id.encode(w);
            w.u16(o.class);
            encode_values(w, &o.fields);
        }
    }

    fn restore_from(&mut self, r: &mut Reader<'_>) -> Result<(), DecodeError> {
        let n_classes = r.u32()? as usize;
        if n_classes != self.classes.len() {
            return Err(DecodeError::Invalid("class count"));
        }
        for c in &self.classes {
            if r.u64()? != c.fingerprint() {
                return Err(DecodeError::Invalid("class fingerprint"));
            }
        }
        let n = r.u32()? as usize;
        if n > self.max_objects {
            return Err(DecodeError::TooLarge("objects"));
        }
        // An object is at least 12 bytes of id, 2 of class, 4 of field count.
        if n.checked_mul(18).is_none_or(|b| b > r.remaining()) {
            return Err(DecodeError::Truncated);
        }
        let mut objects = BTreeMap::new();
        for _ in 0..n {
            let id = ObjectId::decode(r)?;
            let class = r.u16()?;
            let c = self.classes.get(class as usize).ok_or(DecodeError::Invalid("class index"))?;
            let fields = decode_values(r)?;
            if fields.len() != c.fields.len() {
                return Err(DecodeError::Invalid("field count"));
            }
            for (i, v) in fields.iter().enumerate() {
                c.fields[i].check(v).map_err(|_| DecodeError::Invalid("field value"))?;
            }
            if objects.insert(id, Obj { class, fields }).is_some() {
                return Err(DecodeError::Invalid("duplicate object"));
            }
        }
        self.objects = objects;
        Ok(())
    }
}

impl From<FieldError> for Reject {
    fn from(_: FieldError) -> Self {
        Reject::new(RejectCode::BadValue)
    }
}

/// Whether a field's mode lets it be written through ops at all.
pub fn is_writable(mode: Mode) -> bool {
    matches!(mode, Mode::Shared | Mode::Lease | Mode::HostOnly)
}

/// The op that undoes `op`, given the undo record applying it produced.
fn invert(op: &StateOp, undo: &StateUndo) -> Option<StateOp> {
    match (op, undo) {
        (StateOp::Create { obj, .. }, StateUndo::Created(_)) => Some(StateOp::Delete { obj: *obj }),
        (StateOp::Delete { obj }, StateUndo::Deleted(_, class, fields)) => {
            Some(StateOp::Create { obj: *obj, class: *class, init: fields.clone() })
        }
        (StateOp::Set { obj, field, .. }, StateUndo::Field { old, .. }) => {
            Some(StateOp::Set { obj: *obj, field: *field, value: old.clone() })
        }
        // A set is undone by the opposite edit of the same items: it leaves
        // anyone else's concurrent additions alone.
        (StateOp::SetAdd { obj, field, items }, _) => {
            Some(StateOp::SetRemove { obj: *obj, field: *field, items: items.clone() })
        }
        (StateOp::SetRemove { obj, field, items }, _) => {
            Some(StateOp::SetAdd { obj: *obj, field: *field, items: items.clone() })
        }
        (StateOp::Batch(ops), StateUndo::Batch(undos)) if ops.len() == undos.len() => {
            let mut inv = Vec::with_capacity(ops.len());
            for (o, u) in ops.iter().zip(undos).rev() {
                inv.push(invert(o, u)?);
            }
            Some(StateOp::Batch(inv))
        }
        _ => None,
    }
}
