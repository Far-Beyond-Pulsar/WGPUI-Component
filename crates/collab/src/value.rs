//! The value model. Fields cross the wire as a small closed set of kinds, never
//! as memory: a hostile peer can send the wrong kind or a huge list, but not a
//! byte pattern that is reinterpreted as a Rust object.

use crate::codec::{DecodeError, Reader, Wire, Writer};

/// Kind of one list element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ElemKind {
    Bool,
    Int,
    UInt,
    Float,
    Str,
}

/// Declared kind of a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueKind {
    Bool,
    Int,
    UInt,
    Float,
    Str,
    Bytes,
    List(ElemKind),
}

impl ValueKind {
    pub(crate) fn tag(self) -> u8 {
        match self {
            ValueKind::Bool => 0,
            ValueKind::Int => 1,
            ValueKind::UInt => 2,
            ValueKind::Float => 3,
            ValueKind::Str => 4,
            ValueKind::Bytes => 5,
            ValueKind::List(e) => 16 + e as u8,
        }
    }
}

/// A replicated value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<Value>),
}

impl Value {
    pub fn is_kind(&self, kind: ValueKind) -> bool {
        match (self, kind) {
            (Value::Bool(_), ValueKind::Bool)
            | (Value::Int(_), ValueKind::Int)
            | (Value::UInt(_), ValueKind::UInt)
            | (Value::Float(_), ValueKind::Float)
            | (Value::Str(_), ValueKind::Str)
            | (Value::Bytes(_), ValueKind::Bytes) => true,
            (Value::List(items), ValueKind::List(e)) => items.iter().all(|v| v.is_elem(e)),
            _ => false,
        }
    }

    fn is_elem(&self, e: ElemKind) -> bool {
        matches!(
            (self, e),
            (Value::Bool(_), ElemKind::Bool)
                | (Value::Int(_), ElemKind::Int)
                | (Value::UInt(_), ElemKind::UInt)
                | (Value::Float(_), ElemKind::Float)
                | (Value::Str(_), ElemKind::Str)
        )
    }

    /// Numeric view for range checks. `None` for non-numeric values.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::UInt(v) => Some(*v as f64),
            Value::Float(v) => Some(*v),
            _ => None,
        }
    }

    /// False when the value holds a NaN or an infinity anywhere.
    pub fn is_finite(&self) -> bool {
        match self {
            Value::Float(v) => v.is_finite(),
            Value::List(items) => items.iter().all(Value::is_finite),
            _ => true,
        }
    }

    fn encode_scalar(&self, w: &mut Writer) {
        match self {
            Value::Bool(v) => {
                w.u8(0);
                w.bool(*v);
            }
            Value::Int(v) => {
                w.u8(1);
                w.i64(*v);
            }
            Value::UInt(v) => {
                w.u8(2);
                w.u64(*v);
            }
            Value::Float(v) => {
                w.u8(3);
                w.f64(*v);
            }
            Value::Str(v) => {
                w.u8(4);
                w.str(v);
            }
            Value::Bytes(v) => {
                w.u8(5);
                w.bytes(v);
            }
            Value::List(_) => {
                debug_assert!(false, "lists do not nest");
                w.u8(0);
                w.bool(false);
            }
        }
    }

    fn decode_scalar(r: &mut Reader<'_>, allow_bytes: bool) -> Result<Value, DecodeError> {
        let lim = r.limits();
        match r.u8()? {
            0 => Ok(Value::Bool(r.bool()?)),
            1 => Ok(Value::Int(r.i64()?)),
            2 => Ok(Value::UInt(r.u64()?)),
            3 => Ok(Value::Float(r.f64()?)),
            4 => Ok(Value::Str(r.string(lim.max_string, "string")?)),
            5 if allow_bytes => Ok(Value::Bytes(r.bytes(lim.max_bytes, "bytes")?.to_vec())),
            tag => Err(DecodeError::BadTag { what: "value", tag }),
        }
    }
}

impl Wire for Value {
    fn encode(&self, w: &mut Writer) {
        match self {
            Value::List(items) => {
                w.u8(6);
                w.u32(items.len() as u32);
                for it in items {
                    it.encode_scalar(w);
                }
            }
            other => other.encode_scalar(w),
        }
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        // Peek the tag by decoding it in place: lists are the only compound.
        let lim = r.limits();
        // A one-byte tag; re-dispatch without a peek API by reading it here.
        let tag = r.u8()?;
        if tag == 6 {
            let n = r.count(lim.max_list, 2, "list")?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(Value::decode_scalar(r, false)?);
            }
            return Ok(Value::List(items));
        }
        match tag {
            0 => Ok(Value::Bool(r.bool()?)),
            1 => Ok(Value::Int(r.i64()?)),
            2 => Ok(Value::UInt(r.u64()?)),
            3 => Ok(Value::Float(r.f64()?)),
            4 => Ok(Value::Str(r.string(lim.max_string, "string")?)),
            5 => Ok(Value::Bytes(r.bytes(lim.max_bytes, "bytes")?.to_vec())),
            tag => Err(DecodeError::BadTag { what: "value", tag }),
        }
    }
}

/// Why a Rust value could not be read from, or written to, a [`Value`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldError {
    /// The value is of another kind.
    Kind,
    /// The value is outside the Rust type's range.
    Range,
    /// No such field.
    Index,
}

/// A Rust type that can be a replicated field.
pub trait Field: Sized {
    const KIND: ValueKind;
    /// Exact element count for a fixed-size array field; `None` otherwise.
    const FIXED_LEN: Option<u32> = None;
    fn to_value(&self) -> Value;
    fn from_value(v: &Value) -> Result<Self, FieldError>;
}

/// A scalar usable as a list element.
pub trait Scalar: Field {
    const ELEM: ElemKind;
}

macro_rules! int_field {
    ($(($t:ty, $variant:ident, $wide:ty, $kind:ident)),* $(,)?) => {$(
        impl Field for $t {
            const KIND: ValueKind = ValueKind::$kind;
            fn to_value(&self) -> Value { Value::$variant(*self as $wide) }
            fn from_value(v: &Value) -> Result<Self, FieldError> {
                match v {
                    Value::$variant(x) => <$t>::try_from(*x).map_err(|_| FieldError::Range),
                    _ => Err(FieldError::Kind),
                }
            }
        }
        impl Scalar for $t { const ELEM: ElemKind = ElemKind::$kind; }
    )*};
}
int_field!(
    (i8, Int, i64, Int), (i16, Int, i64, Int), (i32, Int, i64, Int), (i64, Int, i64, Int),
    (u8, UInt, u64, UInt), (u16, UInt, u64, UInt), (u32, UInt, u64, UInt), (u64, UInt, u64, UInt),
);

impl Field for bool {
    const KIND: ValueKind = ValueKind::Bool;
    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }
    fn from_value(v: &Value) -> Result<Self, FieldError> {
        match v {
            Value::Bool(b) => Ok(*b),
            _ => Err(FieldError::Kind),
        }
    }
}
impl Scalar for bool {
    const ELEM: ElemKind = ElemKind::Bool;
}

impl Field for f64 {
    const KIND: ValueKind = ValueKind::Float;
    fn to_value(&self) -> Value {
        Value::Float(*self)
    }
    fn from_value(v: &Value) -> Result<Self, FieldError> {
        match v {
            Value::Float(x) => Ok(*x),
            _ => Err(FieldError::Kind),
        }
    }
}
impl Scalar for f64 {
    const ELEM: ElemKind = ElemKind::Float;
}

impl Field for f32 {
    const KIND: ValueKind = ValueKind::Float;
    fn to_value(&self) -> Value {
        Value::Float(*self as f64)
    }
    fn from_value(v: &Value) -> Result<Self, FieldError> {
        match v {
            Value::Float(x) if x.is_finite() && x.abs() <= f32::MAX as f64 => Ok(*x as f32),
            Value::Float(_) => Err(FieldError::Range),
            _ => Err(FieldError::Kind),
        }
    }
}
impl Scalar for f32 {
    const ELEM: ElemKind = ElemKind::Float;
}

impl Field for String {
    const KIND: ValueKind = ValueKind::Str;
    fn to_value(&self) -> Value {
        Value::Str(self.clone())
    }
    fn from_value(v: &Value) -> Result<Self, FieldError> {
        match v {
            Value::Str(s) => Ok(s.clone()),
            _ => Err(FieldError::Kind),
        }
    }
}
impl Scalar for String {
    const ELEM: ElemKind = ElemKind::Str;
}

impl<T: Scalar> Field for Vec<T> {
    const KIND: ValueKind = ValueKind::List(T::ELEM);
    fn to_value(&self) -> Value {
        Value::List(self.iter().map(Field::to_value).collect())
    }
    fn from_value(v: &Value) -> Result<Self, FieldError> {
        match v {
            Value::List(items) => items.iter().map(T::from_value).collect(),
            _ => Err(FieldError::Kind),
        }
    }
}

impl<T: Scalar, const N: usize> Field for [T; N] {
    const KIND: ValueKind = ValueKind::List(T::ELEM);
    const FIXED_LEN: Option<u32> = Some(N as u32);
    fn to_value(&self) -> Value {
        Value::List(self.iter().map(Field::to_value).collect())
    }
    fn from_value(v: &Value) -> Result<Self, FieldError> {
        match v {
            Value::List(items) if items.len() == N => {
                let parsed: Result<Vec<T>, _> = items.iter().map(T::from_value).collect();
                parsed?.try_into().map_err(|_| FieldError::Range)
            }
            Value::List(_) => Err(FieldError::Range),
            _ => Err(FieldError::Kind),
        }
    }
}
