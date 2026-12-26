#![allow(dead_code)]
//! Ids, schema fingerprints, policy algebra, field checks, `Field` impls and
//! the `#[derive(Replicated)]` attribute surface.

mod common;
use collab::value::ElemKind;
use collab::*;
use common::{Light, *};
use std::collections::HashSet;

fn lim() -> Limits {
    Limits::default()
}

// ===================================================================== ids

fn id(kind: &str, path: &str) -> Result<String, IdError> {
    DocumentId::new(kind, path).map(|d| d.as_str().to_string())
}

#[test]
fn new_normalizes_backslashes() {
    assert_eq!(id("level", "maps\\sub\\a.level").unwrap(), "level:maps/sub/a.level");
    assert_eq!(id("level", "maps/sub\\a.level").unwrap(), "level:maps/sub/a.level");
}

#[test]
fn new_drops_dot_and_empty_segments() {
    assert_eq!(id("level", "./maps//a.level/").unwrap(), "level:maps/a.level");
    assert_eq!(id("level", "maps/./././a").unwrap(), "level:maps/a");
    assert_eq!(id("level", "a//b///c").unwrap(), "level:a/b/c");
    assert_eq!(id("level", "a/").unwrap(), "level:a");
    assert_eq!(id("level", "./a").unwrap(), "level:a");
}

#[test]
fn new_rejects_parent_segments_as_escapes() {
    for p in ["..", "../a", "a/..", "a/../b", "a\\..\\b", "./../a", "a/b/../../../c"] {
        assert_eq!(id("level", p), Err(IdError::Escapes), "{p}");
    }
}

#[test]
fn new_does_not_treat_dotted_names_as_parent_segments() {
    assert_eq!(id("level", "...").unwrap(), "level:...");
    assert_eq!(id("level", "a../b").unwrap(), "level:a../b");
    assert_eq!(id("level", ".hidden").unwrap(), "level:.hidden");
}

#[test]
fn new_rejects_absolute_paths_and_drives_as_escapes() {
    for p in ["/abs", "/", "\\abs", "\\\\server\\share", "C:\\x", "C:/x", "c:x", "a:b", "maps/C:/x", "//a"] {
        assert_eq!(id("level", p), Err(IdError::Escapes), "{p}");
    }
}

#[test]
fn new_rejects_control_characters() {
    for p in ["a\nb", "a\tb", "a\0b", "\x1b[0m", "a\r", "a\u{7f}", "a\u{85}b"] {
        assert_eq!(id("level", p), Err(IdError::BadChar), "{p:?}");
    }
    // Checked before the escape rules.
    assert_eq!(id("level", "/a\n"), Err(IdError::BadChar));
}

#[test]
fn new_rejects_empty_paths() {
    for p in ["", ".", "./.", "./", ".\\.\\"] {
        assert_eq!(id("level", p), Err(IdError::Empty), "{p:?}");
    }
}

#[test]
fn new_enforces_the_length_bound_on_the_whole_id() {
    let kind_len = "level:".len();
    let ok = "a".repeat(MAX_LEN - kind_len);
    assert_eq!(id("level", &ok).unwrap().len(), MAX_LEN);
    let over = "a".repeat(MAX_LEN - kind_len + 1);
    assert_eq!(id("level", &over), Err(IdError::TooLong));
    assert_eq!(id("level", &"a".repeat(10_000)), Err(IdError::TooLong));
    // Many short segments count their separators.
    let segs = vec!["ab"; 200].join("/");
    assert_eq!(id("level", &segs), Err(IdError::TooLong));
}
const MAX_LEN: usize = ids::MAX_DOC_ID_LEN;

#[test]
fn new_counts_bytes_not_chars() {
    // 'e acute' is two bytes.
    let s = "\u{e9}".repeat((MAX_LEN - 6) / 2 + 1);
    assert_eq!(id("level", &s), Err(IdError::TooLong));
    let s = "\u{e9}".repeat((MAX_LEN - 6) / 2);
    assert!(id("level", &s).is_ok());
}

#[test]
fn new_rejects_bad_kinds() {
    for k in ["", "Level", "LEVEL", "a-b", "a b", "a:b", "a/b", "\u{e9}", ".", "a.b"] {
        assert_eq!(id(k, "x"), Err(IdError::BadKind), "{k:?}");
    }
    assert_eq!(id(&"k".repeat(33), "x"), Err(IdError::BadKind));
    assert!(id(&"k".repeat(32), "x").is_ok());
    assert!(id("a_b9", "x").is_ok());
    assert!(id("0", "x").is_ok());
    // The kind is checked first, so a bad kind with an empty path is BadKind.
    assert_eq!(id("", ""), Err(IdError::BadKind));
}

#[test]
fn new_accepts_unicode_and_spaces_in_segments() {
    assert_eq!(id("level", "my maps/\u{e9}t\u{e9}.level").unwrap(), "level:my maps/\u{e9}t\u{e9}.level");
}

#[test]
fn accessors_and_display() {
    let d = DocumentId::new("level", "maps\\a.level").unwrap();
    assert_eq!(d.kind(), "level");
    assert_eq!(d.as_str(), "level:maps/a.level");
    assert_eq!(d.to_string(), "level:maps/a.level");
    assert_eq!(IdError::Escapes.to_string(), "Escapes");
}

#[test]
fn normalization_is_idempotent() {
    for p in ["a/b", "./a//b/", "a\\b\\.\\c", "x"] {
        let first = DocumentId::new("level", p).unwrap();
        let path = first.as_str().strip_prefix("level:").unwrap();
        assert_eq!(DocumentId::new("level", path).unwrap(), first);
    }
}

#[test]
fn spellings_of_one_path_are_one_id() {
    let a = DocumentId::new("level", "maps/a.level").unwrap();
    let b = DocumentId::new("level", "maps\\a.level").unwrap();
    let c = DocumentId::new("level", "./maps//a.level").unwrap();
    assert_eq!(a, b);
    assert_eq!(b, c);
    let set: HashSet<_> = [a, b, c].into_iter().collect();
    assert_eq!(set.len(), 1);
}

#[test]
fn case_sensitive_by_default_and_aliased_when_asked() {
    let a = DocumentId::new("level", "Maps/A.level").unwrap();
    let b = DocumentId::new("level", "maps/a.LEVEL").unwrap();
    assert_ne!(a, b);
    let ia = DocumentId::new_case_insensitive("level", "Maps/A.level").unwrap();
    let ib = DocumentId::new_case_insensitive("level", "maps/a.LEVEL").unwrap();
    assert_eq!(ia, ib);
    assert_eq!(ia.as_str(), "level:maps/a.level");
    // Still validated.
    assert_eq!(DocumentId::new_case_insensitive("level", "../A"), Err(IdError::Escapes));
    assert_eq!(DocumentId::new_case_insensitive("level", ""), Err(IdError::Empty));
    // The kind is never folded: an uppercase kind stays invalid.
    assert_eq!(DocumentId::new_case_insensitive("Level", "a"), Err(IdError::BadKind));
}

#[test]
fn documents_of_different_kinds_never_alias() {
    assert_ne!(DocumentId::new("level", "a").unwrap(), DocumentId::new("text", "a").unwrap());
}

#[test]
fn parse_accepts_only_normalized_ids() {
    let ok = DocumentId::parse("level:maps/a.level").unwrap();
    assert_eq!(ok, DocumentId::new("level", "maps/a.level").unwrap());
    for bad in ["level:maps\\a.level", "level:./a", "level:a//b", "level:a/", "level:a/./b"] {
        assert_eq!(DocumentId::parse(bad), Err(IdError::BadChar), "{bad}");
    }
    assert_eq!(DocumentId::parse("level:/a"), Err(IdError::Escapes));
    assert_eq!(DocumentId::parse("level:a/../b"), Err(IdError::Escapes));
    assert_eq!(DocumentId::parse("level:a:b"), Err(IdError::Escapes));
    assert_eq!(DocumentId::parse("level:"), Err(IdError::Empty));
    assert_eq!(DocumentId::parse("nokind"), Err(IdError::BadKind));
    assert_eq!(DocumentId::parse(""), Err(IdError::BadKind));
    assert_eq!(DocumentId::parse("Level:a"), Err(IdError::BadKind));
    assert_eq!(DocumentId::parse(":a"), Err(IdError::BadKind));
    assert_eq!(DocumentId::parse("level:a\n"), Err(IdError::BadChar));
}

#[test]
fn parse_round_trips_every_constructed_id() {
    for p in ["a", "a/b/c.ext", "\u{e9}/x", "with space/x", ".hidden/y"] {
        let d = DocumentId::new("level", p).unwrap();
        assert_eq!(DocumentId::parse(d.as_str()), Ok(d));
    }
}

#[test]
fn wire_round_trip_revalidates_and_rejects_non_normalized_ids() {
    let d = DocumentId::new("level", "maps/a.level").unwrap();
    assert_eq!(DocumentId::from_bytes(&d.to_bytes(), lim()), Ok(d));
    for bad in ["level:maps\\a", "level:a//b", "level:./a", "level:/a", "level:a/../b", "level:", "x", "", "level:a\u{1}"] {
        let mut w = Writer::new();
        w.str(bad);
        assert_eq!(DocumentId::from_bytes(&w.finish(), lim()), Err(DecodeError::Invalid("document id")), "{bad:?}");
    }
}

#[test]
fn object_id_orders_by_owner_then_counter() {
    let a = ObjectId { owner: 1, n: 100 };
    let b = ObjectId { owner: 2, n: 0 };
    let c = ObjectId { owner: 2, n: 1 };
    assert!(a < b && b < c);
    let mut v = vec![c, a, b, ObjectId { owner: 0, n: u64::MAX }];
    v.sort();
    assert_eq!(v, vec![ObjectId { owner: 0, n: u64::MAX }, a, b, c]);
    assert_eq!(a, ObjectId { owner: 1, n: 100 });
}

#[test]
fn object_id_wire_is_twelve_little_endian_bytes() {
    let o = ObjectId { owner: 0x0102_0304, n: 0x1112_1314_1516_1718 };
    let b = o.to_bytes();
    assert_eq!(b, vec![4, 3, 2, 1, 0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11]);
    assert_eq!(ObjectId::from_bytes(&b, lim()), Ok(o));
    assert!(ObjectId::from_bytes(&b[..11], lim()).is_err());
}

#[test]
fn field_key_orders_by_object_then_field() {
    let k = |owner, n, field| FieldKey { obj: ObjectId { owner, n }, field };
    assert!(k(1, 5, 9) < k(2, 0, 0));
    assert!(k(1, 5, 1) < k(1, 5, 2));
    assert!(k(1, 4, 99) < k(1, 5, 0));
    let mut v = vec![k(2, 0, 0), k(1, 5, 2), k(1, 5, 1)];
    v.sort();
    assert_eq!(v, vec![k(1, 5, 1), k(1, 5, 2), k(2, 0, 0)]);
}

#[test]
fn field_key_wire_round_trip() {
    let k = FieldKey { obj: ObjectId { owner: 7, n: 8 }, field: u16::MAX };
    let b = k.to_bytes();
    assert_eq!(b.len(), 14);
    assert_eq!(FieldKey::from_bytes(&b, lim()), Ok(k));
    assert!(FieldKey::from_bytes(&b[..13], lim()).is_err());
}

#[test]
fn host_participant_is_zero() {
    assert_eq!(ParticipantId::HOST, ParticipantId(0));
    assert!(ParticipantId(1) > ParticipantId::HOST);
}

#[test]
fn role_ordering_and_from_u8() {
    assert!(Role::Viewer < Role::Editor && Role::Editor < Role::Admin);
    for (n, r) in [(0u8, Role::Viewer), (1, Role::Editor), (2, Role::Admin)] {
        assert_eq!(Role::from_u8(n), Some(r));
        assert_eq!(r as u8, n);
    }
    assert_eq!(Role::from_u8(3), None);
    assert_eq!(Role::from_u8(255), None);
}

// ======================================================= fingerprints

macro_rules! variant {
    ($name:ident, $ty:ty; $($attr:tt)*) => {
        #[derive(Default, Replicated)]
        #[replicate(class = "V")]
        struct $name {
            #[replicate($($attr)*)]
            a: $ty,
        }
    };
}

variant!(V0, u32;);
variant!(VFieldKindInt, i32;);
variant!(VFieldKindFloat, f32;);
variant!(VFieldKindStr, String;);
variant!(VFieldKindBool, bool;);
variant!(VFieldKindListU, Vec<u32>;);
variant!(VFieldKindListS, Vec<String>;);
variant!(VFieldKindListF, Vec<f32>;);
variant!(VLease, u32; lease);
variant!(VHost, u32; host_only);
variant!(VPresence, u32; presence);
variant!(VText, u32; text);
variant!(VSetUnion, u32; set_union);
variant!(VCustom1, u32; custom(1));
variant!(VCustom2, u32; custom(2));
variant!(VOnCommit, u32; on_commit);
variant!(VCoalesce10, u32; coalesce(10));
variant!(VCoalesce20, u32; coalesce(20));
variant!(VRoleAdmin, u32; role = admin);
variant!(VRoleViewer, u32; role = viewer);
variant!(VUndoNone, u32; undo = none);
variant!(VMin0, u32; min = 0);
variant!(VMin1, u32; min = 1);
variant!(VMax10, u32; max = 10);
variant!(VMax11, u32; max = 11);
variant!(VMin0Max10, u32; min = 0, max = 10);
variant!(VMinNeg1Max10, u32; min = -1, max = 10);
variant!(VMaxLen10, u32; max_len = 10);
variant!(VMaxLen11, u32; max_len = 11);

#[derive(Replicated)]
#[replicate(class = "V")]
struct VDefault5 {
    #[replicate]
    a: u32,
}
impl Default for VDefault5 {
    fn default() -> Self {
        VDefault5 { a: 5 }
    }
}

#[derive(Default, Replicated)]
#[replicate(class = "Renamed")]
struct VClassName {
    #[replicate]
    a: u32,
}

#[derive(Default, Replicated)]
#[replicate(class = "V")]
struct VFieldName {
    #[replicate]
    b: u32,
}

#[derive(Default, Replicated)]
#[replicate(class = "V")]
struct VTwoAB {
    #[replicate]
    a: u32,
    #[replicate]
    b: u32,
}
#[derive(Default, Replicated)]
#[replicate(class = "V")]
struct VTwoBA {
    #[replicate]
    b: u32,
    #[replicate]
    a: u32,
}
#[derive(Default, Replicated)]
#[replicate(class = "V")]
struct VExtraLocal {
    #[replicate]
    a: u32,
    // No attribute: local, so it does not change the schema.
    cache: u32,
}

fn fp<T: Replicated>() -> u64 {
    T::schema().fingerprint()
}

#[test]
fn fingerprint_is_stable_across_calls() {
    let a = Light::schema().fingerprint();
    for _ in 0..10 {
        assert_eq!(Light::schema().fingerprint(), a);
    }
    assert_eq!(fp::<V0>(), fp::<V0>());
    // Distinct instances of the same schema pointer.
    assert!(std::ptr::eq(Light::schema(), Light::schema()));
}

#[test]
fn fingerprint_ignores_local_fields() {
    assert_eq!(fp::<VExtraLocal>(), fp::<V0>());
}

#[test]
fn fingerprint_changes_when_any_input_changes() {
    let all: Vec<(&str, u64)> = vec![
        ("base", fp::<V0>()),
        ("class name", fp::<VClassName>()),
        ("field name", fp::<VFieldName>()),
        ("two a,b", fp::<VTwoAB>()),
        ("two b,a", fp::<VTwoBA>()),
        ("kind int", fp::<VFieldKindInt>()),
        ("kind float", fp::<VFieldKindFloat>()),
        ("kind str", fp::<VFieldKindStr>()),
        ("kind bool", fp::<VFieldKindBool>()),
        ("kind list uint", fp::<VFieldKindListU>()),
        ("kind list str", fp::<VFieldKindListS>()),
        ("kind list float", fp::<VFieldKindListF>()),
        ("mode lease", fp::<VLease>()),
        ("mode host", fp::<VHost>()),
        ("mode presence", fp::<VPresence>()),
        ("merge text", fp::<VText>()),
        ("merge set_union", fp::<VSetUnion>()),
        ("merge custom 1", fp::<VCustom1>()),
        ("merge custom 2", fp::<VCustom2>()),
        ("rate on_commit", fp::<VOnCommit>()),
        ("rate coalesce 10", fp::<VCoalesce10>()),
        ("rate coalesce 20", fp::<VCoalesce20>()),
        ("role admin", fp::<VRoleAdmin>()),
        ("role viewer", fp::<VRoleViewer>()),
        ("undo none", fp::<VUndoNone>()),
        ("range min 0", fp::<VMin0>()),
        ("range min 1", fp::<VMin1>()),
        ("range max 10", fp::<VMax10>()),
        ("range max 11", fp::<VMax11>()),
        ("range 0..10", fp::<VMin0Max10>()),
        ("range -1..10", fp::<VMinNeg1Max10>()),
        ("max_len 10", fp::<VMaxLen10>()),
        ("max_len 11", fp::<VMaxLen11>()),
        ("default 5", fp::<VDefault5>()),
    ];
    let mut seen: std::collections::HashMap<u64, &str> = std::collections::HashMap::new();
    for (name, f) in &all {
        if let Some(prev) = seen.insert(*f, name) {
            panic!("fingerprints collide: {prev:?} and {name:?}");
        }
    }
}

#[test]
fn fingerprint_distinguishes_field_order() {
    assert_ne!(fp::<VTwoAB>(), fp::<VTwoBA>());
}

#[test]
fn fingerprint_covers_the_default_values() {
    // Same name, field, kind and policy; only Default differs.
    assert_ne!(fp::<VDefault5>(), fp::<V0>());
}

#[test]
fn fingerprint_of_two_different_classes_in_the_fixture() {
    assert_ne!(fp::<Light>(), fp::<V0>());
}

// ===================================================== Policy::tightens

const MODES: [Mode; 5] = [Mode::Local, Mode::Shared, Mode::Lease, Mode::HostOnly, Mode::PresenceOnly];

fn p(mode: Mode) -> Policy {
    Policy::SHARED.mode(mode)
}

/// The rule stated independently of the implementation.
fn mode_may_tighten(base: Mode, to: Mode) -> bool {
    if base == to || to == Mode::Local {
        return true;
    }
    matches!((base, to), (Mode::Shared, Mode::Lease) | (Mode::Shared, Mode::HostOnly) | (Mode::Lease, Mode::HostOnly))
}

#[test]
fn tightens_mode_truth_table() {
    for base in MODES {
        for to in MODES {
            assert_eq!(p(to).tightens(p(base)), mode_may_tighten(base, to), "{base:?} -> {to:?}");
        }
    }
}

#[test]
fn tightens_named_cases() {
    assert!(p(Mode::Lease).tightens(p(Mode::Shared)));
    assert!(p(Mode::HostOnly).tightens(p(Mode::Shared)));
    assert!(p(Mode::HostOnly).tightens(p(Mode::Lease)));
    assert!(!p(Mode::Shared).tightens(p(Mode::Lease)));
    assert!(!p(Mode::Shared).tightens(p(Mode::HostOnly)));
    assert!(!p(Mode::Lease).tightens(p(Mode::HostOnly)));
    // Nothing loosens out of Local.
    assert!(!p(Mode::Shared).tightens(p(Mode::Local)));
    assert!(!p(Mode::Lease).tightens(p(Mode::Local)));
    // A shared field cannot become presence-only through a view.
    assert!(!p(Mode::PresenceOnly).tightens(p(Mode::Shared)));
    assert!(!p(Mode::Shared).tightens(p(Mode::PresenceOnly)));
    // Anything may opt out of sharing.
    for base in MODES {
        assert!(p(Mode::Local).tightens(p(base)), "{base:?} -> Local");
    }
}

#[test]
fn tightens_role_must_not_drop() {
    let base = Policy::SHARED.role(Role::Editor);
    assert!(Policy::SHARED.role(Role::Editor).tightens(base));
    assert!(Policy::SHARED.role(Role::Admin).tightens(base));
    assert!(!Policy::SHARED.role(Role::Viewer).tightens(base));
    let admin = Policy::SHARED.role(Role::Admin);
    assert!(!Policy::SHARED.role(Role::Editor).tightens(admin));
    assert!(!Policy::SHARED.role(Role::Viewer).tightens(admin));
    assert!(Policy::SHARED.role(Role::Admin).tightens(admin));
    // Going Local does not excuse lowering the role.
    assert!(!Policy::SHARED.mode(Mode::Local).role(Role::Viewer).tightens(base));
}

#[test]
fn tightens_never_changes_the_merge() {
    let merges = [Merge::LastWrite, Merge::Text, Merge::SetUnion, Merge::Custom(1), Merge::Custom(2)];
    for a in merges {
        for b in merges {
            let got = Policy::SHARED.merge(a).tightens(Policy::SHARED.merge(b));
            assert_eq!(got, a == b, "{b:?} -> {a:?}");
        }
    }
    // Not even when going Local or stricter.
    assert!(!Policy::SHARED.mode(Mode::Local).merge(Merge::Text).tightens(Policy::SHARED));
    assert!(!Policy::SHARED.mode(Mode::Lease).merge(Merge::SetUnion).tightens(Policy::SHARED));
}

#[test]
fn tightens_ignores_rate_and_undo() {
    let base = Policy::SHARED;
    assert!(base.rate(Rate::OnCommit).tightens(base));
    assert!(base.rate(Rate::Coalesce(5)).tightens(base));
    assert!(base.undo(UndoPolicy::None).tightens(base));
}

#[test]
fn tightens_is_reflexive() {
    for m in MODES {
        let x = p(m).merge(Merge::Custom(3)).role(Role::Admin);
        assert!(x.tightens(x));
    }
}

#[test]
fn policy_builders_set_only_their_axis() {
    let base = Policy::LOCAL;
    assert_eq!(base.mode(Mode::Lease), Policy { mode: Mode::Lease, ..base });
    assert_eq!(base.merge(Merge::Text), Policy { merge: Merge::Text, ..base });
    assert_eq!(base.rate(Rate::OnCommit), Policy { rate: Rate::OnCommit, ..base });
    assert_eq!(base.role(Role::Admin), Policy { min_role: Role::Admin, ..base });
    assert_eq!(base.undo(UndoPolicy::None), Policy { undo: UndoPolicy::None, ..base });
    assert_eq!(Policy::SHARED, Policy { mode: Mode::Shared, ..Policy::LOCAL });
    assert_eq!(Policy::LOCAL.mode, Mode::Local);
    assert_eq!(Policy::LOCAL.min_role, Role::Editor);
}

// ======================================================= FieldDesc::check

fn desc(kind: ValueKind, range: Option<(f64, f64)>, max_len: u32) -> FieldDesc {
    FieldDesc { name: "x", kind, policy: Policy::SHARED, range, max_len, fixed_len: None }
}

#[test]
fn check_rejects_kind_mismatches() {
    let cases: Vec<(ValueKind, Value)> = vec![
        (ValueKind::Bool, Value::Int(1)),
        (ValueKind::Int, Value::UInt(1)),
        (ValueKind::UInt, Value::Int(1)),
        (ValueKind::Float, Value::Int(1)),
        (ValueKind::Str, Value::Bytes(vec![])),
        (ValueKind::Bytes, Value::Str(String::new())),
        (ValueKind::List(ElemKind::Float), Value::Float(1.0)),
        (ValueKind::List(ElemKind::Float), Value::List(vec![Value::Int(1)])),
        (ValueKind::List(ElemKind::Str), Value::List(vec![Value::Str("a".into()), Value::Bool(true)])),
        (ValueKind::List(ElemKind::UInt), Value::List(vec![Value::Bytes(vec![])])),
        (ValueKind::Str, Value::List(vec![])),
    ];
    for (kind, v) in cases {
        assert_eq!(desc(kind, None, 100).check(&v), Err(FieldError::Kind), "{kind:?} {v:?}");
    }
}

#[test]
fn check_accepts_matching_values() {
    let cases: Vec<(ValueKind, Value)> = vec![
        (ValueKind::Bool, Value::Bool(false)),
        (ValueKind::Int, Value::Int(i64::MIN)),
        (ValueKind::UInt, Value::UInt(u64::MAX)),
        (ValueKind::Float, Value::Float(-1e300)),
        (ValueKind::Str, Value::Str("x".into())),
        (ValueKind::Bytes, Value::Bytes(vec![1, 2])),
        (ValueKind::List(ElemKind::Float), Value::List(vec![])),
        (ValueKind::List(ElemKind::Bool), Value::List(vec![Value::Bool(true)])),
    ];
    for (kind, v) in cases {
        assert_eq!(desc(kind, None, 100).check(&v), Ok(()), "{kind:?} {v:?}");
    }
}

#[test]
fn check_rejects_nan_and_infinity_as_range_errors() {
    let d = desc(ValueKind::Float, None, 10);
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(d.check(&Value::Float(x)), Err(FieldError::Range), "{x}");
    }
    let l = desc(ValueKind::List(ElemKind::Float), None, 10);
    assert_eq!(l.check(&Value::List(vec![Value::Float(1.0), Value::Float(f64::NAN)])), Err(FieldError::Range));
    assert_eq!(l.check(&Value::List(vec![Value::Float(f64::INFINITY)])), Err(FieldError::Range));
    // Even with a range that nominally contains it.
    let r = desc(ValueKind::Float, Some((f64::NEG_INFINITY, f64::INFINITY)), 10);
    assert_eq!(r.check(&Value::Float(f64::INFINITY)), Err(FieldError::Range));
    assert_eq!(r.check(&Value::Float(f64::NAN)), Err(FieldError::Range));
}

#[test]
fn check_kind_is_reported_before_range() {
    let d = desc(ValueKind::Float, Some((0.0, 1.0)), 10);
    assert_eq!(d.check(&Value::Int(99)), Err(FieldError::Kind));
}

#[test]
fn check_range_is_inclusive() {
    let d = desc(ValueKind::Float, Some((0.0, 1.0)), 10);
    assert_eq!(d.check(&Value::Float(0.0)), Ok(()));
    assert_eq!(d.check(&Value::Float(1.0)), Ok(()));
    assert_eq!(d.check(&Value::Float(0.5)), Ok(()));
    assert_eq!(d.check(&Value::Float(-1e-12)), Err(FieldError::Range));
    assert_eq!(d.check(&Value::Float(1.000_000_1)), Err(FieldError::Range));
}

#[test]
fn check_range_applies_to_integers() {
    let i = desc(ValueKind::Int, Some((-5.0, 5.0)), 10);
    assert_eq!(i.check(&Value::Int(-5)), Ok(()));
    assert_eq!(i.check(&Value::Int(5)), Ok(()));
    assert_eq!(i.check(&Value::Int(6)), Err(FieldError::Range));
    assert_eq!(i.check(&Value::Int(i64::MIN)), Err(FieldError::Range));
    let u = desc(ValueKind::UInt, Some((0.0, 100.0)), 10);
    assert_eq!(u.check(&Value::UInt(100)), Ok(()));
    assert_eq!(u.check(&Value::UInt(101)), Err(FieldError::Range));
    assert_eq!(u.check(&Value::UInt(u64::MAX)), Err(FieldError::Range));
}

#[test]
fn check_range_applies_to_every_list_element() {
    let d = desc(ValueKind::List(ElemKind::Float), Some((0.0, 1.0)), 10);
    assert_eq!(d.check(&Value::List(vec![])), Ok(()));
    assert_eq!(d.check(&Value::List(vec![Value::Float(0.0), Value::Float(1.0)])), Ok(()));
    for bad in [0usize, 1, 2] {
        let mut items = vec![Value::Float(0.5); 3];
        items[bad] = Value::Float(2.0);
        assert_eq!(d.check(&Value::List(items)), Err(FieldError::Range), "element {bad}");
    }
    let mut items = vec![Value::Float(0.5); 3];
    items[1] = Value::Float(-0.5);
    assert_eq!(d.check(&Value::List(items)), Err(FieldError::Range));
}

#[test]
fn check_range_does_not_touch_non_numeric_values() {
    let d = desc(ValueKind::Str, Some((0.0, 1.0)), 100);
    assert_eq!(d.check(&Value::Str("anything".into())), Ok(()));
    let b = desc(ValueKind::List(ElemKind::Str), Some((0.0, 1.0)), 100);
    assert_eq!(b.check(&Value::List(vec![Value::Str("z".into())])), Ok(()));
}

#[test]
fn check_enforces_max_len_on_strings_in_bytes() {
    let d = desc(ValueKind::Str, None, 4);
    assert_eq!(d.check(&Value::Str(String::new())), Ok(()));
    assert_eq!(d.check(&Value::Str("abcd".into())), Ok(()));
    assert_eq!(d.check(&Value::Str("abcde".into())), Err(FieldError::Range));
    // Three chars, six bytes.
    assert_eq!(d.check(&Value::Str("\u{e9}\u{e9}\u{e9}".into())), Err(FieldError::Range));
    assert_eq!(d.check(&Value::Str("\u{e9}\u{e9}".into())), Ok(()));
}

#[test]
fn check_enforces_max_len_on_bytes_and_lists() {
    let b = desc(ValueKind::Bytes, None, 3);
    assert_eq!(b.check(&Value::Bytes(vec![0; 3])), Ok(()));
    assert_eq!(b.check(&Value::Bytes(vec![0; 4])), Err(FieldError::Range));
    let l = desc(ValueKind::List(ElemKind::UInt), None, 2);
    assert_eq!(l.check(&Value::List(vec![Value::UInt(1), Value::UInt(2)])), Ok(()));
    assert_eq!(l.check(&Value::List(vec![Value::UInt(1), Value::UInt(2), Value::UInt(3)])), Err(FieldError::Range));
    let zero = desc(ValueKind::List(ElemKind::UInt), None, 0);
    assert_eq!(zero.check(&Value::List(vec![])), Ok(()));
    assert_eq!(zero.check(&Value::List(vec![Value::UInt(1)])), Err(FieldError::Range));
}

#[test]
fn check_does_not_apply_max_len_to_scalars() {
    let d = desc(ValueKind::UInt, None, 0);
    assert_eq!(d.check(&Value::UInt(u64::MAX)), Ok(()));
}

#[test]
fn derived_fields_check_through_their_descriptors() {
    let s = Light::schema();
    assert_eq!(s.fields[INTENSITY as usize].check(&Value::Float(-1.0)), Err(FieldError::Range));
    assert_eq!(s.fields[INTENSITY as usize].check(&Value::Float(100000.0)), Ok(()));
    assert_eq!(s.fields[INTENSITY as usize].check(&Value::Float(100000.5)), Err(FieldError::Range));
    assert_eq!(s.fields[LABEL as usize].check(&Value::Str("x".repeat(1024))), Ok(()));
    assert_eq!(s.fields[LABEL as usize].check(&Value::Str("x".repeat(1025))), Err(FieldError::Range));
    assert_eq!(s.fields[COLOR as usize].check(&Value::Float(1.0)), Err(FieldError::Kind));
}

// ============================================================ Field impls

#[test]
fn integer_from_value_range_errors() {
    assert_eq!(u8::from_value(&Value::UInt(300)), Err(FieldError::Range));
    assert_eq!(u8::from_value(&Value::UInt(255)), Ok(255));
    assert_eq!(u8::from_value(&Value::UInt(256)), Err(FieldError::Range));
    assert_eq!(u16::from_value(&Value::UInt(65535)), Ok(65535));
    assert_eq!(u16::from_value(&Value::UInt(65536)), Err(FieldError::Range));
    assert_eq!(u32::from_value(&Value::UInt(u32::MAX as u64)), Ok(u32::MAX));
    assert_eq!(u32::from_value(&Value::UInt(u32::MAX as u64 + 1)), Err(FieldError::Range));
    assert_eq!(u64::from_value(&Value::UInt(u64::MAX)), Ok(u64::MAX));
    assert_eq!(i8::from_value(&Value::Int(127)), Ok(127));
    assert_eq!(i8::from_value(&Value::Int(128)), Err(FieldError::Range));
    assert_eq!(i8::from_value(&Value::Int(-128)), Ok(-128));
    assert_eq!(i8::from_value(&Value::Int(-129)), Err(FieldError::Range));
    assert_eq!(i16::from_value(&Value::Int(-32768)), Ok(i16::MIN));
    assert_eq!(i16::from_value(&Value::Int(32768)), Err(FieldError::Range));
    assert_eq!(i32::from_value(&Value::Int(i32::MIN as i64)), Ok(i32::MIN));
    assert_eq!(i32::from_value(&Value::Int(i32::MIN as i64 - 1)), Err(FieldError::Range));
    assert_eq!(i32::from_value(&Value::Int(i32::MAX as i64 + 1)), Err(FieldError::Range));
    assert_eq!(i64::from_value(&Value::Int(i64::MIN)), Ok(i64::MIN));
}

#[test]
fn integer_from_value_kind_errors() {
    assert_eq!(u8::from_value(&Value::Int(1)), Err(FieldError::Kind));
    assert_eq!(i32::from_value(&Value::UInt(1)), Err(FieldError::Kind));
    assert_eq!(u32::from_value(&Value::Float(1.0)), Err(FieldError::Kind));
    assert_eq!(i64::from_value(&Value::Bool(true)), Err(FieldError::Kind));
    assert_eq!(u64::from_value(&Value::Str("1".into())), Err(FieldError::Kind));
    assert_eq!(i8::from_value(&Value::List(vec![])), Err(FieldError::Kind));
}

#[test]
fn integer_to_value_uses_the_signed_or_unsigned_wire_kind() {
    assert_eq!((-3i8).to_value(), Value::Int(-3));
    assert_eq!(i16::MIN.to_value(), Value::Int(-32768));
    assert_eq!(i32::MAX.to_value(), Value::Int(i32::MAX as i64));
    assert_eq!(i64::MIN.to_value(), Value::Int(i64::MIN));
    assert_eq!(200u8.to_value(), Value::UInt(200));
    assert_eq!(u16::MAX.to_value(), Value::UInt(65535));
    assert_eq!(u32::MAX.to_value(), Value::UInt(u32::MAX as u64));
    assert_eq!(u64::MAX.to_value(), Value::UInt(u64::MAX));
    assert_eq!(<i8 as Field>::KIND, ValueKind::Int);
    assert_eq!(<u64 as Field>::KIND, ValueKind::UInt);
}

#[test]
fn integers_round_trip_at_their_extremes() {
    macro_rules! rt {
        ($($t:ty),*) => {$(
            for v in [<$t>::MIN, <$t>::MAX, 0 as $t, 1 as $t] {
                assert_eq!(<$t>::from_value(&v.to_value()), Ok(v), stringify!($t));
            }
        )*};
    }
    rt!(i8, i16, i32, i64, u8, u16, u32, u64);
}

#[test]
fn bool_and_float_and_string_fields() {
    assert_eq!(bool::from_value(&Value::Bool(true)), Ok(true));
    assert_eq!(bool::from_value(&Value::Int(1)), Err(FieldError::Kind));
    assert_eq!(true.to_value(), Value::Bool(true));
    assert_eq!(f64::from_value(&Value::Float(2.5)), Ok(2.5));
    assert_eq!(f64::from_value(&Value::Int(2)), Err(FieldError::Kind));
    assert_eq!(1.25f64.to_value(), Value::Float(1.25));
    assert_eq!(String::from_value(&Value::Str("s".into())), Ok("s".to_string()));
    assert_eq!(String::from_value(&Value::Bytes(vec![])), Err(FieldError::Kind));
    assert_eq!("s".to_string().to_value(), Value::Str("s".into()));
    assert_eq!(<bool as Field>::KIND, ValueKind::Bool);
    assert_eq!(<f64 as Field>::KIND, ValueKind::Float);
    assert_eq!(<String as Field>::KIND, ValueKind::Str);
}

#[test]
fn f32_overflow_and_non_finite_are_range_errors() {
    assert_eq!(f32::from_value(&Value::Float(1.0e39)), Err(FieldError::Range));
    assert_eq!(f32::from_value(&Value::Float(-1.0e39)), Err(FieldError::Range));
    assert_eq!(f32::from_value(&Value::Float(f64::NAN)), Err(FieldError::Range));
    assert_eq!(f32::from_value(&Value::Float(f64::INFINITY)), Err(FieldError::Range));
    assert_eq!(f32::from_value(&Value::Float(f64::NEG_INFINITY)), Err(FieldError::Range));
    assert_eq!(f32::from_value(&Value::Float(f32::MAX as f64)), Ok(f32::MAX));
    assert_eq!(f32::from_value(&Value::Float(f32::MIN as f64)), Ok(f32::MIN));
    assert_eq!(f32::from_value(&Value::Float(f32::MAX as f64 * 1.000_001)), Err(FieldError::Range));
    assert_eq!(f32::from_value(&Value::Int(1)), Err(FieldError::Kind));
    // Underflow is a quiet round to zero, not an error.
    assert_eq!(f32::from_value(&Value::Float(1.0e-60)), Ok(0.0));
}

#[test]
fn f32_round_trips_exactly_through_f64() {
    for x in [0.0f32, -0.0, 0.1, 1.0 / 3.0, f32::MIN_POSITIVE, f32::MAX, f32::MIN, 1.0e-45] {
        let back = f32::from_value(&x.to_value()).unwrap();
        assert_eq!(back.to_bits(), x.to_bits());
    }
}

#[test]
fn vec_field_errors_and_round_trip() {
    assert_eq!(<Vec<u8> as Field>::KIND, ValueKind::List(ElemKind::UInt));
    assert_eq!(<Vec<String> as Field>::KIND, ValueKind::List(ElemKind::Str));
    assert_eq!(<Vec<f32> as Field>::KIND, ValueKind::List(ElemKind::Float));
    assert_eq!(<Vec<bool> as Field>::KIND, ValueKind::List(ElemKind::Bool));
    assert_eq!(<Vec<i16> as Field>::KIND, ValueKind::List(ElemKind::Int));
    assert_eq!(Vec::<u8>::from_value(&Value::List(vec![Value::UInt(1), Value::UInt(300)])), Err(FieldError::Range));
    assert_eq!(Vec::<u8>::from_value(&Value::List(vec![Value::Int(1)])), Err(FieldError::Kind));
    assert_eq!(Vec::<u8>::from_value(&Value::UInt(1)), Err(FieldError::Kind));
    assert_eq!(Vec::<u8>::from_value(&Value::List(vec![])), Ok(vec![]));
    let v = vec!["a".to_string(), "b".to_string()];
    assert_eq!(Vec::<String>::from_value(&v.to_value()), Ok(v));
    let b = vec![true, false, true];
    assert_eq!(b.to_value(), Value::List(vec![Value::Bool(true), Value::Bool(false), Value::Bool(true)]));
    assert_eq!(Vec::<bool>::from_value(&b.to_value()), Ok(b));
    assert_eq!(Vec::<u32>::new().to_value(), Value::List(vec![]));
}

#[test]
fn fixed_array_length_is_enforced() {
    let three = Value::List(vec![Value::Float(1.0), Value::Float(2.0), Value::Float(3.0)]);
    assert_eq!(<[f32; 3]>::from_value(&three), Ok([1.0, 2.0, 3.0]));
    assert_eq!(<[f32; 2]>::from_value(&three), Err(FieldError::Range));
    assert_eq!(<[f32; 4]>::from_value(&three), Err(FieldError::Range));
    assert_eq!(<[f32; 3]>::from_value(&Value::List(vec![])), Err(FieldError::Range));
    assert_eq!(<[f32; 3]>::from_value(&Value::Float(1.0)), Err(FieldError::Kind));
    assert_eq!(<[f32; 0]>::from_value(&Value::List(vec![])), Ok([]));
    assert_eq!(<[f32; 1]>::from_value(&Value::List(vec![Value::Int(1)])), Err(FieldError::Kind));
    assert_eq!(<[u8; 2]>::from_value(&Value::List(vec![Value::UInt(1), Value::UInt(999)])), Err(FieldError::Range));
    assert_eq!(<[f32; 3] as Field>::KIND, ValueKind::List(ElemKind::Float));
    assert_eq!([1.0f32, 2.0, 3.0].to_value(), three);
}

// ============================================================ Replicated

#[test]
fn from_values_rejects_wrong_counts() {
    let mut vals = Light::default().to_values();
    assert_eq!(vals.len(), Light::schema().fields.len());
    assert_eq!(Light::from_values(&vals).as_ref().map(|_| ()), Ok(()));
    vals.pop();
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Index));
    vals.push(Value::Bool(false));
    vals.push(Value::Bool(false));
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Index));
    assert_eq!(Light::from_values(&[]).err(), Some(FieldError::Index));
}

#[test]
fn from_values_checks_each_value_against_its_descriptor() {
    let mut vals = Light::default().to_values();
    vals[INTENSITY as usize] = Value::Float(-1.0);
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Range));
    let mut vals = Light::default().to_values();
    vals[SLOT as usize] = Value::Int(1);
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Kind));
    let mut vals = Light::default().to_values();
    vals[TIER as usize] = Value::UInt(300);
    // 300 fits the descriptor (no range) but not a u8 field.
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Range));
    let mut vals = Light::default().to_values();
    vals[COLOR as usize] = Value::List(vec![Value::Float(0.0); 2]);
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Range));
    let mut vals = Light::default().to_values();
    vals[LABEL as usize] = Value::Str("x".repeat(2000));
    assert_eq!(Light::from_values(&vals).err(), Some(FieldError::Range));
}

#[test]
fn to_values_from_values_round_trip() {
    let l = Light {
        color: [0.25, 0.5, 1.0],
        intensity: 12.5,
        slot: 9,
        tier: 3,
        pinned: true,
        label: "hello".into(),
        tags: vec!["a".into(), "b".into()],
        peak: 77,
        admin_note: "n".into(),
        viewer_note: "v".into(),
        local_cache: 0,
    };
    let vals = l.to_values();
    assert_eq!(vals.len(), 10);
    assert_eq!(Light::from_values(&vals).unwrap(), l);
}

#[test]
fn from_values_leaves_local_fields_at_default() {
    let l = Light { local_cache: 99, peak: 4, ..Default::default() };
    let back = Light::from_values(&l.to_values()).unwrap();
    assert_eq!(back.local_cache, 0);
    assert_eq!(back.peak, 4);
}

#[test]
fn defaults_function_matches_default_values() {
    let s = Light::schema();
    assert_eq!((s.defaults)(), Light::default().to_values());
    assert_eq!((s.defaults)().len(), s.fields.len());
}

#[test]
fn default_values_satisfy_their_own_descriptors() {
    // A freshly defaulted object must be creatable: every default passes check.
    let s = Light::schema();
    for (i, v) in (s.defaults)().iter().enumerate() {
        assert_eq!(s.fields[i].check(v), Ok(()), "field {} ({})", i, s.fields[i].name);
    }
}

#[test]
fn get_and_set_by_index() {
    let mut l = Light::default();
    assert_eq!(l.get(PEAK as usize), Some(Value::UInt(0)));
    l.set(PEAK as usize, &Value::UInt(42)).unwrap();
    assert_eq!(l.peak, 42);
    assert_eq!(l.get(PEAK as usize), Some(Value::UInt(42)));
    l.set(LABEL as usize, &Value::Str("x".into())).unwrap();
    assert_eq!(l.label, "x");
    l.set(TAGS as usize, &Value::List(vec![Value::Str("t".into())])).unwrap();
    assert_eq!(l.tags, vec!["t".to_string()]);
    l.set(COLOR as usize, &Value::List(vec![Value::Float(0.5); 3])).unwrap();
    assert_eq!(l.color, [0.5; 3]);
}

#[test]
fn get_and_set_out_of_range_index() {
    let n = Light::schema().fields.len();
    let mut l = Light::default();
    assert_eq!(l.get(n), None);
    assert_eq!(l.get(n + 1000), None);
    assert_eq!(l.get(usize::MAX), None);
    assert_eq!(l.set(n, &Value::UInt(1)), Err(FieldError::Index));
    assert_eq!(l.set(usize::MAX, &Value::UInt(1)), Err(FieldError::Index));
    // The local field is not addressable.
    assert_eq!(l.local_cache, 0);
}

#[test]
fn set_with_the_wrong_kind_or_type_range_fails_and_leaves_the_field() {
    let mut l = Light { peak: 5, ..Default::default() };
    assert_eq!(l.set(PEAK as usize, &Value::Int(1)), Err(FieldError::Kind));
    assert_eq!(l.set(PEAK as usize, &Value::UInt(u64::MAX)), Err(FieldError::Range));
    assert_eq!(l.peak, 5);
    assert_eq!(l.set(TIER as usize, &Value::UInt(256)), Err(FieldError::Range));
    assert_eq!(l.tier, 0);
}

/// The trait documents that `set` checks the value against the schema first.
/// The derive only converts the type, so a value outside the declared `min`/`max`
/// is written.
#[test]
fn set_checks_the_value_against_the_schema_first() {
    let mut l = Light { intensity: 1.0, ..Default::default() };
    assert_eq!(l.set(INTENSITY as usize, &Value::Float(-5.0)), Err(FieldError::Range));
    assert_eq!(l.intensity, 1.0);
    assert_eq!(l.set(LABEL as usize, &Value::Str("x".repeat(5000))), Err(FieldError::Range));
    assert!(l.label.is_empty());
}

// ============================================================ derive keys

#[derive(Default, Replicated)]
struct Plain {
    #[replicate]
    a: u32,
}

#[derive(Default, Replicated)]
#[replicate(class = "Custom Name")]
struct Named {
    #[replicate]
    a: u32,
}

#[derive(Default, Replicated)]
struct Empty {
    local: u32,
}

#[derive(Default, Replicated)]
struct LocalsBetween {
    first_local: u32,
    #[replicate]
    a: u32,
    middle_local: String,
    #[replicate]
    b: String,
    last_local: bool,
}

#[derive(Default, Replicated)]
struct Keys {
    #[replicate]
    bare: u32,
    #[replicate(shared)]
    shared: u32,
    #[replicate(lease)]
    lease: u32,
    #[replicate(host_only)]
    host_only: u32,
    #[replicate(presence)]
    presence: u32,
    #[replicate(last_write)]
    last_write: u32,
    #[replicate(text)]
    text: String,
    #[replicate(set_union)]
    set_union: Vec<String>,
    #[replicate(custom(7))]
    custom: u32,
    #[replicate(realtime)]
    realtime: u32,
    #[replicate(on_commit)]
    on_commit: u32,
    #[replicate(coalesce(250))]
    coalesce: u32,
    #[replicate(role = viewer)]
    role_viewer: u32,
    #[replicate(role = editor)]
    role_editor: u32,
    #[replicate(role = admin)]
    role_admin: u32,
    #[replicate(undo = none)]
    undo_none: u32,
    #[replicate(undo = group)]
    undo_group: u32,
    #[replicate(min = -5, max = -1.5)]
    negative_range: f32,
    #[replicate(min = 2)]
    only_min: i32,
    #[replicate(max = 3.5)]
    only_max: f32,
    #[replicate(min = 0, max = 255)]
    int_literals: u8,
    #[replicate(max_len = 77)]
    max_len: String,
    #[replicate(lease, set_union, coalesce(5), role = admin, undo = none, min = -1, max = 1, max_len = 3)]
    everything: Vec<f32>,
    #[replicate(role=editor,on_commit,presence)]
    packed: u32,
}

fn field_named(name: &str) -> &'static FieldDesc {
    Keys::schema().fields.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("no field {name}"))
}

#[test]
fn derive_class_name_defaults_to_the_type_name() {
    assert_eq!(Plain::schema().name, "Plain");
    assert_eq!(Keys::schema().name, "Keys");
}

#[test]
fn derive_struct_level_class_name() {
    assert_eq!(Named::schema().name, "Custom Name");
    assert_ne!(Named::schema().fingerprint(), fp::<Plain>());
}

#[test]
fn derive_bare_attribute_is_shared_last_write_realtime_editor_group() {
    let d = field_named("bare");
    assert_eq!(d.policy, Policy::SHARED);
    assert_eq!(d.policy.mode, Mode::Shared);
    assert_eq!(d.policy.merge, Merge::LastWrite);
    assert_eq!(d.policy.rate, Rate::Realtime);
    assert_eq!(d.policy.min_role, Role::Editor);
    assert_eq!(d.policy.undo, UndoPolicy::Group);
    assert_eq!(d.range, None);
    assert_eq!(d.max_len, schema::DEFAULT_MAX_LEN);
    assert_eq!(d.kind, ValueKind::UInt);
}

#[test]
fn derive_mode_keys() {
    assert_eq!(field_named("shared").policy, Policy::SHARED);
    assert_eq!(field_named("lease").policy, Policy::SHARED.mode(Mode::Lease));
    assert_eq!(field_named("host_only").policy, Policy::SHARED.mode(Mode::HostOnly));
    assert_eq!(field_named("presence").policy, Policy::SHARED.mode(Mode::PresenceOnly));
}

#[test]
fn derive_merge_keys() {
    assert_eq!(field_named("last_write").policy, Policy::SHARED);
    assert_eq!(field_named("text").policy, Policy::SHARED.merge(Merge::Text));
    assert_eq!(field_named("text").kind, ValueKind::Str);
    assert_eq!(field_named("set_union").policy, Policy::SHARED.merge(Merge::SetUnion));
    assert_eq!(field_named("set_union").kind, ValueKind::List(ElemKind::Str));
    assert_eq!(field_named("custom").policy, Policy::SHARED.merge(Merge::Custom(7)));
}

#[test]
fn derive_rate_keys() {
    assert_eq!(field_named("realtime").policy, Policy::SHARED);
    assert_eq!(field_named("on_commit").policy, Policy::SHARED.rate(Rate::OnCommit));
    assert_eq!(field_named("coalesce").policy, Policy::SHARED.rate(Rate::Coalesce(250)));
}

#[test]
fn derive_role_keys() {
    assert_eq!(field_named("role_viewer").policy.min_role, Role::Viewer);
    assert_eq!(field_named("role_editor").policy.min_role, Role::Editor);
    assert_eq!(field_named("role_admin").policy.min_role, Role::Admin);
}

#[test]
fn derive_undo_keys() {
    assert_eq!(field_named("undo_none").policy.undo, UndoPolicy::None);
    assert_eq!(field_named("undo_group").policy.undo, UndoPolicy::Group);
}

#[test]
fn derive_ranges_including_negative_and_half_open() {
    assert_eq!(field_named("negative_range").range, Some((-5.0, -1.5)));
    assert_eq!(field_named("only_min").range, Some((2.0, f64::INFINITY)));
    assert_eq!(field_named("only_max").range, Some((f64::NEG_INFINITY, 3.5)));
    assert_eq!(field_named("int_literals").range, Some((0.0, 255.0)));
    assert_eq!(field_named("bare").range, None);
}

#[test]
fn derive_half_open_ranges_check_correctly() {
    let min = field_named("only_min");
    assert_eq!(min.check(&Value::Int(2)), Ok(()));
    assert_eq!(min.check(&Value::Int(1)), Err(FieldError::Range));
    assert_eq!(min.check(&Value::Int(i64::MAX)), Ok(()));
    let max = field_named("only_max");
    assert_eq!(max.check(&Value::Float(3.5)), Ok(()));
    assert_eq!(max.check(&Value::Float(3.6)), Err(FieldError::Range));
    assert_eq!(max.check(&Value::Float(-1e300)), Ok(()));
    let neg = field_named("negative_range");
    assert_eq!(neg.check(&Value::Float(-5.0)), Ok(()));
    assert_eq!(neg.check(&Value::Float(-1.5)), Ok(()));
    assert_eq!(neg.check(&Value::Float(-1.4)), Err(FieldError::Range));
    assert_eq!(neg.check(&Value::Float(-5.1)), Err(FieldError::Range));
    assert_eq!(neg.check(&Value::Float(0.0)), Err(FieldError::Range));
}

#[test]
fn derive_max_len() {
    assert_eq!(field_named("max_len").max_len, 77);
    assert_eq!(field_named("max_len").check(&Value::Str("x".repeat(77))), Ok(()));
    assert_eq!(field_named("max_len").check(&Value::Str("x".repeat(78))), Err(FieldError::Range));
}

#[test]
fn derive_combined_keys() {
    let d = field_named("everything");
    assert_eq!(
        d.policy,
        Policy {
            mode: Mode::Lease,
            merge: Merge::SetUnion,
            rate: Rate::Coalesce(5),
            min_role: Role::Admin,
            undo: UndoPolicy::None,
        }
    );
    assert_eq!(d.range, Some((-1.0, 1.0)));
    assert_eq!(d.max_len, 3);
    assert_eq!(d.kind, ValueKind::List(ElemKind::Float));
}

#[test]
fn derive_attribute_without_spaces() {
    let d = field_named("packed");
    assert_eq!(d.policy, Policy::SHARED.mode(Mode::PresenceOnly).rate(Rate::OnCommit));
}

#[test]
fn derive_field_order_is_declaration_order() {
    let names: Vec<_> = Keys::schema().fields.iter().map(|f| f.name).collect();
    assert_eq!(names[0], "bare");
    assert_eq!(names[1], "shared");
    assert_eq!(names[names.len() - 1], "packed");
    assert_eq!(names.len(), 24);
}

#[test]
fn derive_every_field_is_gettable_and_defaults_check() {
    let k = Keys::default();
    let s = Keys::schema();
    for i in 0..s.fields.len() {
        let v = k.get(i).unwrap_or_else(|| panic!("no value at {i}"));
        assert!(v.is_kind(s.fields[i].kind), "{} holds {v:?}", s.fields[i].name);
    }
    assert_eq!(k.get(s.fields.len()), None);
}

#[test]
fn derive_excludes_local_fields_and_keeps_indices_dense() {
    let s = LocalsBetween::schema();
    let names: Vec<_> = s.fields.iter().map(|f| f.name).collect();
    assert_eq!(names, ["a", "b"]);
    let mut x = LocalsBetween { first_local: 1, a: 10, middle_local: "m".into(), b: "bee".into(), last_local: true };
    assert_eq!(x.get(0), Some(Value::UInt(10)));
    assert_eq!(x.get(1), Some(Value::Str("bee".into())));
    assert_eq!(x.get(2), None);
    x.set(1, &Value::Str("new".into())).unwrap();
    assert_eq!(x.b, "new");
    assert_eq!(x.middle_local, "m");
    assert_eq!(x.set(2, &Value::UInt(0)), Err(FieldError::Index));
    let back = LocalsBetween::from_values(&x.to_values()).unwrap();
    assert_eq!((back.a, back.b.as_str()), (10, "new"));
    assert_eq!((back.first_local, back.last_local), (0, false));
}

#[test]
fn derive_struct_with_no_replicated_fields() {
    let s = Empty::schema();
    assert_eq!(s.fields.len(), 0);
    assert_eq!(Empty::default().to_values(), vec![]);
    assert_eq!(Empty::default().get(0), None);
    assert_eq!(Empty::from_values(&[]).unwrap().local, 0);
    assert_eq!(Empty::from_values(&[Value::Bool(true)]).err(), Some(FieldError::Index));
    // Still has a fingerprint, distinct from a class with a field.
    assert_ne!(s.fingerprint(), fp::<Plain>());
}

#[test]
fn light_fixture_covers_every_policy_axis() {
    let s = Light::schema();
    let modes: HashSet<_> = s.fields.iter().map(|f| f.policy.mode).collect();
    for m in [Mode::Shared, Mode::Lease, Mode::HostOnly, Mode::PresenceOnly] {
        assert!(modes.contains(&m), "{m:?}");
    }
    let roles: HashSet<_> = s.fields.iter().map(|f| f.policy.min_role).collect();
    assert_eq!(roles.len(), 3);
}
