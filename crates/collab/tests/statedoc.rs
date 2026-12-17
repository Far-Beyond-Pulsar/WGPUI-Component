#![allow(dead_code)]
//! `StateDoc` driven directly through `DocumentAdapter`: apply, revert,
//! touched, snapshots (including hostile ones), digests and typed access.

mod common;
use collab::codec::fnv64;
use collab::statedoc::{StateUndo, OBJECT_FIELD};
use collab::*;
use common::{Light, *};

// ---------------------------------------------------------------- fixtures

#[derive(Default, Clone, Debug, PartialEq, Replicated)]
struct Notes {
    #[replicate(text)]
    body: String,
    #[replicate]
    title: String,
}

fn notes_doc() -> StateDoc {
    StateDoc::new(vec![Light::schema(), Notes::schema()]).with_merge(1, max_merge)
}

fn who(id: u32, role: Role) -> Actor {
    Actor { id: ParticipantId(id), role }
}
fn editor(id: u32) -> Actor {
    who(id, Role::Editor)
}
fn admin(id: u32) -> Actor {
    who(id, Role::Admin)
}
fn o(owner: u32, n: u64) -> ObjectId {
    ObjectId { owner, n }
}
fn lim() -> Limits {
    Limits::default()
}

fn snap(d: &StateDoc) -> Vec<u8> {
    let mut w = Writer::new();
    d.snapshot(&mut w);
    w.finish()
}

fn restore(d: &mut StateDoc, bytes: &[u8]) -> Result<(), DecodeError> {
    let mut r = Reader::new(bytes, lim());
    d.restore_from(&mut r)
}

fn create(d: &mut StateDoc, id: ObjectId, l: &Light) -> StateUndo {
    let op = d.create_op(id, l).expect("class registered");
    d.apply(&op, editor(id.owner), Origin::Local).expect("create")
}

fn set(d: &mut StateDoc, id: ObjectId, f: u16, v: Value) -> Result<StateUndo, Reject> {
    d.apply(&StateOp::set(id, f, v), editor(id.owner), Origin::Local)
}

fn add(id: ObjectId, items: &[&str]) -> StateOp {
    StateOp::SetAdd { obj: id, field: TAGS, items: items.iter().map(|s| Value::Str((*s).into())).collect() }
}
fn remove(id: ObjectId, items: &[&str]) -> StateOp {
    StateOp::SetRemove { obj: id, field: TAGS, items: items.iter().map(|s| Value::Str((*s).into())).collect() }
}
fn strs(d: &StateDoc, id: ObjectId, f: u16) -> Vec<String> {
    match d.field(id, f).expect("field") {
        Value::List(l) => l.iter().map(|v| if let Value::Str(s) = v { s.clone() } else { panic!("{v:?}") }).collect(),
        other => panic!("{other:?}"),
    }
}

fn err(r: Result<StateUndo, Reject>) -> Reject {
    r.err().expect("expected a rejection")
}

/// A doc with a few non-default objects, for revert and restore tests.
fn populated() -> StateDoc {
    let mut d = new_doc();
    create(&mut d, o(1, 1), &Light { peak: 5, label: "one".into(), tags: vec!["x".into(), "y".into()], ..Default::default() });
    create(&mut d, o(1, 2), &Light { intensity: 9.0, color: [1.0, 0.5, 0.25], ..Default::default() });
    create(&mut d, o(2, 1), &Light::default());
    d
}

// ---------------------------------------------------------- create / delete

#[test]
fn create_makes_the_object_with_its_values() {
    let mut d = new_doc();
    assert!(d.is_empty());
    let l = Light { peak: 3, label: "hi".into(), color: [0.5, 0.25, 1.0], ..Default::default() };
    let u = create(&mut d, o(1, 1), &l);
    assert!(matches!(u, StateUndo::Created(id) if id == o(1, 1)));
    assert_eq!(d.len(), 1);
    assert!(d.contains(o(1, 1)));
    assert_eq!(d.get::<Light>(o(1, 1)), Some(l));
}

#[test]
fn delete_removes_the_object() {
    let mut d = populated();
    let before = d.len();
    let u = d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap();
    assert!(matches!(u, StateUndo::Deleted(id, 0, _) if id == o(1, 1)));
    assert_eq!(d.len(), before - 1);
    assert!(!d.contains(o(1, 1)));
    assert_eq!(d.field(o(1, 1), PEAK), None);
}

#[test]
fn delete_of_an_unknown_object_is_rejected_and_twice_is_rejected() {
    let mut d = populated();
    let e = err(d.apply(&StateOp::Delete { obj: o(9, 9) }, editor(9), Origin::Local));
    assert_eq!(e, Reject::new(RejectCode::UnknownObject));
    d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap();
    let e = err(d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local));
    assert_eq!(e.code, RejectCode::UnknownObject);
}

#[test]
fn set_on_a_deleted_object_is_rejected() {
    let mut d = populated();
    d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap();
    assert_eq!(err(set(&mut d, o(1, 1), PEAK, Value::UInt(1))).code, RejectCode::UnknownObject);
}

#[test]
fn recreating_a_deleted_object_is_allowed() {
    let mut d = populated();
    d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap();
    create(&mut d, o(1, 1), &Light { peak: 99, ..Default::default() });
    assert_eq!(d.get::<Light>(o(1, 1)).unwrap().peak, 99);
}

#[test]
fn set_changes_one_field_and_nothing_else() {
    let mut d = populated();
    let before = d.get::<Light>(o(1, 1)).unwrap();
    let u = set(&mut d, o(1, 1), LABEL, Value::Str("changed".into())).unwrap();
    assert!(matches!(u, StateUndo::Field { obj, field: LABEL, old: Value::Str(ref s) } if obj == o(1, 1) && s == "one"));
    let after = d.get::<Light>(o(1, 1)).unwrap();
    assert_eq!(after, Light { label: "changed".into(), ..before });
    // Other objects untouched.
    assert_eq!(d.get::<Light>(o(1, 2)).unwrap().intensity, 9.0);
}

#[test]
fn create_with_an_existing_id_is_rejected_with_exists() {
    let mut d = populated();
    let before = snap(&d);
    let op = d.create_op(o(1, 1), &Light { peak: 77, ..Default::default() }).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::new(RejectCode::Exists));
    assert_eq!(snap(&d), before);
    // Same for the authority and for a remote op.
    assert_eq!(err(d.apply(&op, admin(0), Origin::Authority)).code, RejectCode::Exists);
    assert_eq!(err(d.apply(&op, editor(1), Origin::Remote)).code, RejectCode::Exists);
}

#[test]
fn create_of_an_unknown_class_is_rejected() {
    let mut d = new_doc();
    let op = StateOp::Create { obj: o(1, 1), class: 5, init: Light::default().to_values() };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::new(RejectCode::UnknownClass));
    assert!(d.is_empty());
}

#[test]
fn create_with_the_wrong_number_of_values_is_rejected() {
    let mut d = new_doc();
    let mut init = Light::default().to_values();
    init.pop();
    let op = StateOp::Create { obj: o(1, 1), class: 0, init: init.clone() };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)).code, RejectCode::BadValue);
    init.push(Value::Str(String::new()));
    init.push(Value::Str(String::new()));
    let op = StateOp::Create { obj: o(1, 1), class: 0, init };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)).code, RejectCode::BadValue);
    let op = StateOp::Create { obj: o(1, 1), class: 0, init: vec![] };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)).code, RejectCode::BadValue);
    assert!(d.is_empty());
}

#[test]
fn create_with_a_bad_value_names_the_field_index() {
    let mut d = new_doc();
    let mut init = Light::default().to_values();
    init[INTENSITY as usize] = Value::Float(-1.0);
    let op = StateOp::Create { obj: o(1, 1), class: 0, init };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::BadValue, INTENSITY as u32));
    let mut init = Light::default().to_values();
    init[SLOT as usize] = Value::Int(1);
    let op = StateOp::Create { obj: o(1, 1), class: 0, init };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::BadValue, SLOT as u32));
    assert!(d.is_empty());
}

#[test]
fn create_with_non_finite_values_is_rejected_even_from_a_remote() {
    for origin in [Origin::Local, Origin::Authority, Origin::Remote] {
        let mut d = new_doc();
        let mut init = Light::default().to_values();
        init[COLOR as usize] = Value::List(vec![Value::Float(f64::NAN), Value::Float(0.0), Value::Float(0.0)]);
        let op = StateOp::Create { obj: o(1, 1), class: 0, init };
        assert_eq!(err(d.apply(&op, editor(1), origin)).code, RejectCode::BadValue, "{origin:?}");
        assert!(d.is_empty());
    }
}

// ------------------------------------------------------------- ownership

#[test]
fn create_for_another_owner_is_not_owner() {
    let mut d = new_doc();
    let op = d.create_op(o(2, 1), &Light::default()).unwrap();
    for origin in [Origin::Local, Origin::Authority] {
        assert_eq!(err(d.apply(&op, editor(1), origin)), Reject::with(RejectCode::NotOwner, 2), "{origin:?}");
        assert_eq!(err(d.apply(&op, who(1, Role::Viewer), origin)).code, RejectCode::NotOwner);
    }
    assert!(d.is_empty());
}

#[test]
fn admin_may_create_for_another_owner() {
    let mut d = new_doc();
    let op = d.create_op(o(2, 1), &Light::default()).unwrap();
    d.apply(&op, admin(1), Origin::Local).unwrap();
    assert!(d.contains(o(2, 1)));
    // The host itself (participant 0) creating on behalf of a client.
    let op = d.create_op(o(7, 1), &Light::default()).unwrap();
    d.apply(&op, admin(0), Origin::Authority).unwrap();
    assert!(d.contains(o(7, 1)));
}

#[test]
fn an_editor_may_create_its_own_objects() {
    let mut d = new_doc();
    for n in 0..5 {
        let op = d.create_op(o(3, n), &Light::default()).unwrap();
        d.apply(&op, editor(3), Origin::Local).unwrap();
    }
    assert_eq!(d.len(), 5);
}

#[test]
fn remote_origin_skips_the_ownership_check() {
    let mut d = new_doc();
    let op = d.create_op(o(2, 1), &Light::default()).unwrap();
    // The authority already vetted it; a replica applies it as the creator's.
    d.apply(&op, editor(1), Origin::Remote).unwrap();
    assert!(d.contains(o(2, 1)));
}

// ---------------------------------------------- create and unwritable fields

#[test]
fn editor_cannot_create_with_a_host_only_field_changed() {
    let mut d = new_doc();
    let op = d.create_op(o(1, 1), &Light { tier: 2, ..Default::default() }).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::HostOnly, TIER as u32));
    assert!(d.is_empty());
}

#[test]
fn editor_cannot_create_with_an_admin_field_changed() {
    let mut d = new_doc();
    let op = d.create_op(o(1, 1), &Light { admin_note: "x".into(), ..Default::default() }).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::Unauthorized, ADMIN_NOTE as u32));
    assert!(d.is_empty());
}

#[test]
fn the_first_unwritable_field_is_the_one_reported() {
    let mut d = new_doc();
    let op = d.create_op(o(1, 1), &Light { tier: 1, admin_note: "x".into(), ..Default::default() }).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)).detail, TIER as u32);
}

#[test]
fn admin_may_create_with_privileged_fields() {
    let mut d = new_doc();
    let l = Light { tier: 4, admin_note: "ops".into(), ..Default::default() };
    let op = d.create_op(o(1, 1), &l).unwrap();
    d.apply(&op, admin(1), Origin::Local).unwrap();
    assert_eq!(d.get::<Light>(o(1, 1)), Some(l));
}

#[test]
fn creating_with_defaults_needs_no_write_permission() {
    // A viewer-role actor creating an all-default object: nothing it may not
    // write is non-default.
    let mut d = new_doc();
    let op = d.create_op(o(1, 1), &Light::default()).unwrap();
    d.apply(&op, who(1, Role::Viewer), Origin::Local).unwrap();
    assert!(d.contains(o(1, 1)));
}

#[test]
fn viewer_create_may_set_viewer_level_fields_only() {
    let mut d = new_doc();
    let ok = d.create_op(o(1, 1), &Light { viewer_note: "hi".into(), ..Default::default() }).unwrap();
    d.apply(&ok, who(1, Role::Viewer), Origin::Local).unwrap();
    let bad = d.create_op(o(1, 2), &Light { label: "no".into(), ..Default::default() }).unwrap();
    assert_eq!(err(d.apply(&bad, who(1, Role::Viewer), Origin::Local)), Reject::with(RejectCode::Unauthorized, LABEL as u32));
    assert!(!d.contains(o(1, 2)));
}

#[test]
fn viewer_create_of_a_host_only_field_reports_host_only() {
    let mut d = new_doc();
    let op = d.create_op(o(1, 1), &Light { tier: 1, ..Default::default() }).unwrap();
    assert_eq!(err(d.apply(&op, who(1, Role::Viewer), Origin::Local)).code, RejectCode::HostOnly);
}

#[test]
fn remote_create_trusts_the_authority_for_field_permissions() {
    let mut d = new_doc();
    let l = Light { tier: 3, admin_note: "ok".into(), ..Default::default() };
    let op = d.create_op(o(1, 1), &l).unwrap();
    d.apply(&op, editor(1), Origin::Remote).unwrap();
    assert_eq!(d.get::<Light>(o(1, 1)), Some(l));
}

// ------------------------------------------------------------ rejects on set

#[test]
fn set_on_an_unknown_object_is_rejected() {
    let mut d = populated();
    assert_eq!(err(set(&mut d, o(9, 9), LABEL, Value::Str("x".into()))), Reject::new(RejectCode::UnknownObject));
}

#[test]
fn set_on_an_unknown_field_names_the_field() {
    let mut d = populated();
    for f in [10u16, 99, OBJECT_FIELD] {
        assert_eq!(err(set(&mut d, o(1, 1), f, Value::UInt(1))), Reject::with(RejectCode::UnknownField, f as u32));
    }
}

#[test]
fn set_with_a_bad_value_names_the_field() {
    let mut d = populated();
    let before = snap(&d);
    let cases = [
        (INTENSITY, Value::Float(-0.5)),
        (INTENSITY, Value::Float(100001.0)),
        (INTENSITY, Value::Float(f64::NAN)),
        (INTENSITY, Value::Float(f64::INFINITY)),
        (INTENSITY, Value::Int(5)),
        (LABEL, Value::Str("x".repeat(1025))),
        (LABEL, Value::UInt(1)),
        (TAGS, Value::List(vec![Value::Int(1)])),
        (SLOT, Value::Bool(true)),
    ];
    for (f, v) in cases {
        let r = err(set(&mut d, o(1, 1), f, v.clone()));
        assert_eq!(r, Reject::with(RejectCode::BadValue, f as u32), "field {f} value {v:?}");
    }
    assert_eq!(snap(&d), before);
}

#[test]
fn set_accepts_the_boundary_values() {
    let mut d = populated();
    set(&mut d, o(1, 1), INTENSITY, Value::Float(0.0)).unwrap();
    set(&mut d, o(1, 1), INTENSITY, Value::Float(100000.0)).unwrap();
    set(&mut d, o(1, 1), LABEL, Value::Str("x".repeat(1024))).unwrap();
    assert_eq!(d.get::<Light>(o(1, 1)).unwrap().intensity, 100000.0);
}

// ------------------------------------------------------------ text fields

#[test]
fn text_merge_field_rejects_set() {
    let mut d = notes_doc();
    let n = o(1, 1);
    d.apply(&d.create_op(n, &Notes::default()).unwrap(), editor(1), Origin::Local).unwrap();
    let e = err(d.apply(&StateOp::set(n, 0, Value::Str("text".into())), editor(1), Origin::Local));
    assert_eq!(e, Reject::with(RejectCode::WrongOp, 0));
    // Even a value of the wrong kind is WrongOp first, not BadValue.
    let e = err(d.apply(&StateOp::set(n, 0, Value::UInt(1)), editor(1), Origin::Local));
    assert_eq!(e.code, RejectCode::WrongOp);
    // The sibling plain field is fine.
    d.apply(&StateOp::set(n, 1, Value::Str("t".into())), editor(1), Origin::Local).unwrap();
}

#[test]
fn text_merge_field_rejects_a_non_empty_create_value() {
    let mut d = notes_doc();
    let op = d.create_op(o(1, 1), &Notes { body: "hello".into(), title: "t".into() }).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::WrongOp, 0));
    assert!(d.is_empty());
    let ok = d.create_op(o(1, 1), &Notes { body: String::new(), title: "t".into() }).unwrap();
    d.apply(&ok, editor(1), Origin::Local).unwrap();
}

#[test]
fn text_merge_field_rejects_set_add_and_remove() {
    let mut d = notes_doc();
    let n = o(1, 1);
    d.apply(&d.create_op(n, &Notes::default()).unwrap(), editor(1), Origin::Local).unwrap();
    for op in [
        StateOp::SetAdd { obj: n, field: 0, items: vec![Value::Str("a".into())] },
        StateOp::SetRemove { obj: n, field: 0, items: vec![] },
    ] {
        assert_eq!(err(d.apply(&op, editor(1), Origin::Local)).code, RejectCode::WrongOp);
    }
}

#[test]
fn second_registered_class_has_its_own_index() {
    let d = notes_doc();
    assert_eq!(d.class_index::<Light>(), Some(0));
    assert_eq!(d.class_index::<Notes>(), Some(1));
    let op = d.create_op(o(1, 1), &Notes::default()).unwrap();
    assert!(matches!(op, StateOp::Create { class: 1, .. }));
}

// ------------------------------------------------------------- set union

#[test]
fn set_add_keeps_the_list_sorted_and_deduplicated() {
    let mut d = populated();
    let t = o(1, 2);
    d.apply(&add(t, &["b", "a", "b", "c"]), editor(1), Origin::Local).unwrap();
    let after = strs(&d, t, TAGS);
    assert_eq!(after.len(), 3);
    let mut sorted = after.clone();
    sorted.sort_by_key(|s| Value::Str(s.clone()).to_bytes());
    assert_eq!(after, sorted, "kept in canonical order");
    // Adding again, including items already present, changes nothing.
    let digest = d.digest();
    d.apply(&add(t, &["a", "c", "b"]), editor(1), Origin::Local).unwrap();
    assert_eq!(d.digest(), digest);
    assert_eq!(strs(&d, t, TAGS).len(), 3);
}

#[test]
fn set_add_merges_with_existing_items() {
    let mut d = populated();
    let t = o(1, 1); // starts with x, y
    d.apply(&add(t, &["z", "x"]), editor(1), Origin::Local).unwrap();
    let mut got = strs(&d, t, TAGS);
    got.sort();
    assert_eq!(got, ["x", "y", "z"]);
}

#[test]
fn set_remove_drops_items_and_ignores_absent_ones() {
    let mut d = populated();
    let t = o(1, 1);
    d.apply(&remove(t, &["x", "nope"]), editor(1), Origin::Local).unwrap();
    assert_eq!(strs(&d, t, TAGS), ["y"]);
    d.apply(&remove(t, &["y"]), editor(1), Origin::Local).unwrap();
    assert!(strs(&d, t, TAGS).is_empty());
    // Removing from an empty set is fine.
    d.apply(&remove(t, &["y"]), editor(1), Origin::Local).unwrap();
}

fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let head = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, head.clone());
            out.push(p);
        }
    }
    out
}

fn fresh_with_object() -> StateDoc {
    let mut d = new_doc();
    create(&mut d, o(1, 1), &Light { tags: vec!["seed".into()], ..Default::default() });
    d
}

#[test]
fn set_adds_commute() {
    let t = o(1, 1);
    let ops = vec![add(t, &["b", "a"]), add(t, &["c", "a"]), add(t, &["d"]), add(t, &["b"])];
    let mut digests = std::collections::HashSet::new();
    for perm in permutations(&ops) {
        let mut d = fresh_with_object();
        for op in &perm {
            d.apply(op, editor(1), Origin::Local).unwrap();
        }
        digests.insert(d.digest());
        let mut got = strs(&d, t, TAGS);
        got.sort();
        assert_eq!(got, ["a", "b", "c", "d", "seed"]);
    }
    assert_eq!(digests.len(), 1, "all 24 orders must reach one state");
}

#[test]
fn set_removes_of_distinct_items_commute() {
    let t = o(1, 1);
    let base = |d: &mut StateDoc| {
        d.apply(&add(t, &["a", "b", "c", "d"]), editor(1), Origin::Local).unwrap();
    };
    let ops = vec![remove(t, &["a"]), remove(t, &["c"]), remove(t, &["a", "d"])];
    let mut digests = std::collections::HashSet::new();
    for perm in permutations(&ops) {
        let mut d = fresh_with_object();
        base(&mut d);
        for op in &perm {
            d.apply(op, editor(1), Origin::Local).unwrap();
        }
        digests.insert(d.digest());
    }
    assert_eq!(digests.len(), 1);
}

#[test]
fn an_add_and_a_remove_of_different_items_commute() {
    let t = o(1, 1);
    let a = add(t, &["new"]);
    let r = remove(t, &["seed"]);
    let mut d1 = fresh_with_object();
    d1.apply(&a, editor(1), Origin::Local).unwrap();
    d1.apply(&r, editor(1), Origin::Local).unwrap();
    let mut d2 = fresh_with_object();
    d2.apply(&r, editor(1), Origin::Local).unwrap();
    d2.apply(&a, editor(1), Origin::Local).unwrap();
    assert_eq!(d1.digest(), d2.digest());
    assert_eq!(strs(&d1, t, TAGS), ["new"]);
}

#[test]
fn set_add_and_remove_on_a_non_set_union_field_are_wrong_op() {
    let mut d = populated();
    let t = o(1, 1);
    for f in [COLOR, LABEL, PEAK, SLOT, INTENSITY] {
        let a = StateOp::SetAdd { obj: t, field: f, items: vec![] };
        let r = StateOp::SetRemove { obj: t, field: f, items: vec![] };
        assert_eq!(err(d.apply(&a, editor(1), Origin::Local)), Reject::with(RejectCode::WrongOp, f as u32), "add {f}");
        assert_eq!(err(d.apply(&r, editor(1), Origin::Local)), Reject::with(RejectCode::WrongOp, f as u32), "remove {f}");
    }
}

#[test]
fn set_add_on_unknown_object_or_field() {
    let mut d = populated();
    let e = err(d.apply(&add(o(9, 9), &["a"]), editor(1), Origin::Local));
    assert_eq!(e.code, RejectCode::UnknownObject);
    let op = StateOp::SetAdd { obj: o(1, 1), field: 77, items: vec![] };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::UnknownField, 77));
}

#[test]
fn set_add_of_a_wrong_kind_item_is_bad_value_and_changes_nothing() {
    let mut d = populated();
    let before = snap(&d);
    let op = StateOp::SetAdd { obj: o(1, 1), field: TAGS, items: vec![Value::Str("ok".into()), Value::Int(3)] };
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::with(RejectCode::BadValue, TAGS as u32));
    assert_eq!(snap(&d), before);
}

#[test]
fn set_add_past_max_len_is_bad_value() {
    let mut d = populated();
    let t = o(1, 2);
    let many: Vec<String> = (0..1025).map(|i| format!("t{i}")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    let before = snap(&d);
    assert_eq!(err(d.apply(&add(t, &refs), editor(1), Origin::Local)).code, RejectCode::BadValue);
    assert_eq!(snap(&d), before);
    // Exactly the limit is fine.
    d.apply(&add(t, &refs[..1024]), editor(1), Origin::Local).unwrap();
    assert_eq!(strs(&d, t, TAGS).len(), 1024);
}

#[test]
fn set_ops_can_be_used_on_an_object_created_earlier_in_a_batch() {
    let mut d = new_doc();
    let t = o(1, 1);
    let batch = StateOp::Batch(vec![d.create_op(t, &Light::default()).unwrap(), add(t, &["a"]), add(t, &["b"]), remove(t, &["a"])]);
    d.apply(&batch, editor(1), Origin::Local).unwrap();
    assert_eq!(strs(&d, t, TAGS), ["b"]);
}

// ------------------------------------------------------------- custom merge

#[test]
fn custom_merge_one_keeps_the_maximum() {
    let mut d = populated();
    let t = o(1, 1); // peak starts at 5
    set(&mut d, t, PEAK, Value::UInt(3)).unwrap();
    assert_eq!(d.field(t, PEAK), Some(&Value::UInt(5)));
    set(&mut d, t, PEAK, Value::UInt(9)).unwrap();
    assert_eq!(d.field(t, PEAK), Some(&Value::UInt(9)));
    set(&mut d, t, PEAK, Value::UInt(9)).unwrap();
    set(&mut d, t, PEAK, Value::UInt(0)).unwrap();
    assert_eq!(d.field(t, PEAK), Some(&Value::UInt(9)));
}

#[test]
fn custom_merge_is_order_independent_for_max() {
    let t = o(1, 1);
    let mut digests = std::collections::HashSet::new();
    for perm in permutations(&[4u64, 17, 2, 17, 9]) {
        let mut d = fresh_with_object();
        for v in perm {
            set(&mut d, t, PEAK, Value::UInt(v)).unwrap();
        }
        assert_eq!(d.field(t, PEAK), Some(&Value::UInt(17)));
        digests.insert(d.digest());
    }
    assert_eq!(digests.len(), 1);
}

#[test]
fn custom_merge_without_a_registered_function_is_internal() {
    let mut d = StateDoc::new(vec![Light::schema()]);
    let t = o(1, 1);
    create(&mut d, t, &Light { peak: 4, ..Default::default() });
    let before = snap(&d);
    assert_eq!(err(set(&mut d, t, PEAK, Value::UInt(9))), Reject::new(RejectCode::Internal));
    assert_eq!(snap(&d), before);
    // A different custom id registered does not help.
    let mut d = StateDoc::new(vec![Light::schema()]).with_merge(2, max_merge);
    create(&mut d, t, &Light::default());
    assert_eq!(err(set(&mut d, t, PEAK, Value::UInt(1))).code, RejectCode::Internal);
}

#[test]
fn custom_merge_result_is_checked_against_the_field() {
    let mut d = StateDoc::new(vec![Light::schema()]).with_merge(1, |_, _| Value::Str("not a number".into()));
    let t = o(1, 1);
    create(&mut d, t, &Light::default());
    assert_eq!(err(set(&mut d, t, PEAK, Value::UInt(1))), Reject::with(RejectCode::BadValue, PEAK as u32));
    assert_eq!(d.field(t, PEAK), Some(&Value::UInt(0)));
}

#[test]
fn custom_merge_input_is_checked_before_the_function_runs() {
    let mut d = populated();
    assert_eq!(err(set(&mut d, o(1, 1), PEAK, Value::Int(3))).code, RejectCode::BadValue);
    assert_eq!(err(set(&mut d, o(1, 1), PEAK, Value::Str("x".into()))).code, RejectCode::BadValue);
}

#[test]
fn custom_merge_undo_restores_the_pre_merge_value() {
    let mut d = populated();
    let t = o(1, 1);
    let before = snap(&d);
    let u = set(&mut d, t, PEAK, Value::UInt(50)).unwrap();
    assert_ne!(snap(&d), before);
    d.revert(u);
    assert_eq!(snap(&d), before);
    // A merge that changes nothing still reverts cleanly.
    let u = set(&mut d, t, PEAK, Value::UInt(1)).unwrap();
    d.revert(u);
    assert_eq!(snap(&d), before);
}

// ------------------------------------------------------------- batches

#[test]
fn a_batch_applies_all_of_its_ops() {
    let mut d = new_doc();
    let a = o(1, 1);
    let b = o(1, 2);
    let batch = StateOp::Batch(vec![
        d.create_op(a, &Light::default()).unwrap(),
        d.create_op(b, &Light::default()).unwrap(),
        StateOp::set(a, LABEL, Value::Str("A".into())),
        StateOp::set(b, LABEL, Value::Str("B".into())),
    ]);
    let u = d.apply(&batch, editor(1), Origin::Local).unwrap();
    assert!(matches!(u, StateUndo::Batch(ref v) if v.len() == 4));
    assert_eq!(d.get::<Light>(a).unwrap().label, "A");
    assert_eq!(d.get::<Light>(b).unwrap().label, "B");
}

#[test]
fn an_empty_batch_is_a_no_op() {
    let mut d = populated();
    let before = snap(&d);
    let u = d.apply(&StateOp::Batch(vec![]), editor(1), Origin::Local).unwrap();
    assert_eq!(snap(&d), before);
    d.revert(u);
    assert_eq!(snap(&d), before);
}

#[test]
fn a_failing_op_in_the_middle_leaves_the_doc_unchanged() {
    let mut d = populated();
    let before = snap(&d);
    let digest = d.digest();
    let new_obj = o(1, 50);
    let batch = StateOp::Batch(vec![
        d.create_op(new_obj, &Light { peak: 1, ..Default::default() }).unwrap(),
        StateOp::set(o(1, 1), LABEL, Value::Str("changed".into())),
        add(o(1, 1), &["q"]),
        StateOp::Delete { obj: o(1, 2) },
        StateOp::set(o(9, 9), LABEL, Value::Str("boom".into())), // unknown object
        StateOp::set(o(1, 1), LABEL, Value::Str("never".into())),
    ]);
    assert_eq!(err(d.apply(&batch, editor(1), Origin::Local)).code, RejectCode::UnknownObject);
    assert_eq!(snap(&d), before);
    assert_eq!(d.digest(), digest);
    assert!(!d.contains(new_obj));
    assert!(d.contains(o(1, 2)));
}

#[test]
fn a_failing_first_and_last_op_are_also_atomic() {
    let mut d = populated();
    let before = snap(&d);
    let first_bad = StateOp::Batch(vec![StateOp::set(o(9, 9), LABEL, Value::Str("x".into())), StateOp::set(o(1, 1), LABEL, Value::Str("y".into()))]);
    assert!(d.apply(&first_bad, editor(1), Origin::Local).is_err());
    assert_eq!(snap(&d), before);
    let last_bad = StateOp::Batch(vec![
        StateOp::set(o(1, 1), LABEL, Value::Str("y".into())),
        StateOp::set(o(1, 1), INTENSITY, Value::Float(-1.0)),
    ]);
    assert_eq!(err(d.apply(&last_bad, editor(1), Origin::Local)), Reject::with(RejectCode::BadValue, INTENSITY as u32));
    assert_eq!(snap(&d), before);
}

#[test]
fn a_batch_failing_on_ownership_or_exists_is_atomic() {
    let mut d = populated();
    let before = snap(&d);
    let batch = StateOp::Batch(vec![
        StateOp::set(o(1, 1), LABEL, Value::Str("y".into())),
        d.create_op(o(5, 1), &Light::default()).unwrap(),
    ]);
    assert_eq!(err(d.apply(&batch, editor(1), Origin::Local)), Reject::with(RejectCode::NotOwner, 5));
    assert_eq!(snap(&d), before);
    let batch = StateOp::Batch(vec![
        StateOp::set(o(1, 1), LABEL, Value::Str("y".into())),
        d.create_op(o(1, 1), &Light::default()).unwrap(),
    ]);
    assert_eq!(err(d.apply(&batch, editor(1), Origin::Local)).code, RejectCode::Exists);
    assert_eq!(snap(&d), before);
}

#[test]
fn a_batch_with_a_custom_merge_failure_rolls_back_earlier_merges() {
    let mut d = StateDoc::new(vec![Light::schema()]);
    let t = o(1, 1);
    create(&mut d, t, &Light::default());
    let before = snap(&d);
    let batch = StateOp::Batch(vec![StateOp::set(t, LABEL, Value::Str("a".into())), StateOp::set(t, PEAK, Value::UInt(4))]);
    assert_eq!(err(d.apply(&batch, editor(1), Origin::Local)).code, RejectCode::Internal);
    assert_eq!(snap(&d), before);
}

#[test]
fn a_batch_past_max_objects_is_atomic() {
    let mut d = new_doc().with_max_objects(2);
    let ops: Vec<StateOp> = (1..=3).map(|n| d.create_op(o(1, n), &Light::default()).unwrap()).collect();
    let before = snap(&d);
    assert_eq!(err(d.apply(&StateOp::Batch(ops), editor(1), Origin::Local)), Reject::new(RejectCode::TooLarge));
    assert_eq!(snap(&d), before);
    assert!(d.is_empty());
}

#[test]
fn batch_ops_see_the_effect_of_earlier_ops() {
    let mut d = new_doc();
    let a = o(1, 1);
    let batch = StateOp::Batch(vec![
        d.create_op(a, &Light::default()).unwrap(),
        StateOp::Delete { obj: a },
        d.create_op(a, &Light { peak: 8, ..Default::default() }).unwrap(),
    ]);
    d.apply(&batch, editor(1), Origin::Local).unwrap();
    assert_eq!(d.get::<Light>(a).unwrap().peak, 8);
}

// -------------------------------------------------------------- max_objects

#[test]
fn max_objects_caps_creates() {
    let mut d = new_doc().with_max_objects(2);
    create(&mut d, o(1, 1), &Light::default());
    create(&mut d, o(1, 2), &Light::default());
    let op = d.create_op(o(1, 3), &Light::default()).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)), Reject::new(RejectCode::TooLarge));
    assert_eq!(d.len(), 2);
    // A delete frees a slot.
    d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap();
    d.apply(&op, editor(1), Origin::Local).unwrap();
    assert_eq!(d.len(), 2);
}

#[test]
fn max_objects_applies_to_remote_creates_too() {
    let mut d = new_doc().with_max_objects(1);
    create(&mut d, o(1, 1), &Light::default());
    let op = d.create_op(o(1, 2), &Light::default()).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Remote)).code, RejectCode::TooLarge);
}

#[test]
fn max_objects_zero_refuses_every_create() {
    let mut d = new_doc().with_max_objects(0);
    let op = d.create_op(o(1, 1), &Light::default()).unwrap();
    assert_eq!(err(d.apply(&op, editor(1), Origin::Local)).code, RejectCode::TooLarge);
}

// --------------------------------------------------------------------- revert

fn assert_revert_restores(op: StateOp, who: Actor) {
    let mut d = populated();
    let before = snap(&d);
    let digest = d.digest();
    let u = d.apply(&op, who, Origin::Local).unwrap_or_else(|e| panic!("{op:?}: {e}"));
    assert_ne!(snap(&d), before, "the op must have changed something: {op:?}");
    d.revert(u);
    assert_eq!(snap(&d), before, "{op:?}");
    assert_eq!(d.digest(), digest);
}

#[test]
fn revert_of_create() {
    let d = populated();
    let op = d.create_op(o(1, 99), &Light { peak: 7, ..Default::default() }).unwrap();
    assert_revert_restores(op, editor(1));
}

#[test]
fn revert_of_delete() {
    assert_revert_restores(StateOp::Delete { obj: o(1, 1) }, editor(1));
    assert_revert_restores(StateOp::Delete { obj: o(2, 1) }, editor(2));
}

#[test]
fn revert_of_set() {
    assert_revert_restores(StateOp::set(o(1, 1), LABEL, Value::Str("zzz".into())), editor(1));
    assert_revert_restores(StateOp::set(o(1, 2), COLOR, Value::List(vec![Value::Float(0.0); 3])), editor(1));
    assert_revert_restores(StateOp::set(o(1, 1), PEAK, Value::UInt(500)), editor(1));
}

#[test]
fn revert_of_set_add_and_remove() {
    assert_revert_restores(add(o(1, 1), &["new", "x"]), editor(1));
    assert_revert_restores(remove(o(1, 1), &["x"]), editor(1));
}

#[test]
fn revert_of_a_batch_of_every_kind() {
    let d = populated();
    let batch = StateOp::Batch(vec![
        d.create_op(o(1, 99), &Light::default()).unwrap(),
        StateOp::set(o(1, 99), LABEL, Value::Str("fresh".into())),
        StateOp::set(o(1, 1), LABEL, Value::Str("a".into())),
        StateOp::set(o(1, 1), LABEL, Value::Str("b".into())), // same field twice: undo must be in reverse
        add(o(1, 1), &["n"]),
        remove(o(1, 1), &["x"]),
        StateOp::set(o(1, 1), PEAK, Value::UInt(100)),
        StateOp::Delete { obj: o(1, 2) },
    ]);
    assert_revert_restores(batch, editor(1));
}

#[test]
fn revert_of_create_then_delete_in_one_batch() {
    let d = populated();
    let batch = StateOp::Batch(vec![
        d.create_op(o(1, 99), &Light::default()).unwrap(),
        StateOp::Delete { obj: o(1, 99) },
        StateOp::Delete { obj: o(1, 1) },
        d.create_op(o(1, 1), &Light { peak: 1234, ..Default::default() }).unwrap(),
    ]);
    assert_revert_restores(batch, editor(1));
}

#[test]
fn reverting_a_stack_of_ops_in_reverse_order_returns_to_the_start() {
    let mut d = populated();
    let before = snap(&d);
    let mut undos = Vec::new();
    undos.push(set(&mut d, o(1, 1), LABEL, Value::Str("1".into())).unwrap());
    undos.push(set(&mut d, o(1, 1), LABEL, Value::Str("2".into())).unwrap());
    undos.push(d.apply(&add(o(1, 1), &["q"]), editor(1), Origin::Local).unwrap());
    undos.push(d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap());
    let l = Light { peak: 3, ..Default::default() };
    undos.push(d.apply(&d.create_op(o(1, 1), &l).unwrap(), editor(1), Origin::Local).unwrap());
    while let Some(u) = undos.pop() {
        d.revert(u);
    }
    assert_eq!(snap(&d), before);
}

#[test]
fn revert_after_a_state_change_is_harmless() {
    // The replica may revert after the object vanished; it must not panic.
    let mut d = populated();
    let u = set(&mut d, o(1, 1), LABEL, Value::Str("x".into())).unwrap();
    d.apply(&StateOp::Delete { obj: o(1, 1) }, editor(1), Origin::Local).unwrap();
    d.revert(u);
    assert!(!d.contains(o(1, 1)));
}

// -------------------------------------------------------------------- coalesce

#[test]
fn coalesce_of_two_sets_on_the_same_field_keeps_the_last() {
    let a = StateOp::set(o(1, 1), LABEL, Value::Str("first".into()));
    let b = StateOp::set(o(1, 1), LABEL, Value::Str("second".into()));
    assert_eq!(StateDoc::coalesce(&a, &b), Some(b.clone()));
    assert_eq!(StateDoc::coalesce(&b, &a), Some(a));
}

#[test]
fn coalesce_refuses_different_fields_objects_and_op_kinds() {
    let s = |obj, f| StateOp::set(obj, f, Value::UInt(1));
    assert_eq!(StateDoc::coalesce(&s(o(1, 1), 1), &s(o(1, 1), 2)), None);
    assert_eq!(StateDoc::coalesce(&s(o(1, 1), 1), &s(o(1, 2), 1)), None);
    assert_eq!(StateDoc::coalesce(&s(o(1, 1), 1), &s(o(2, 1), 1)), None);
    let del = StateOp::Delete { obj: o(1, 1) };
    let cre = StateOp::Create { obj: o(1, 1), class: 0, init: vec![] };
    assert_eq!(StateDoc::coalesce(&s(o(1, 1), 1), &del), None);
    assert_eq!(StateDoc::coalesce(&del, &s(o(1, 1), 1)), None);
    assert_eq!(StateDoc::coalesce(&cre, &s(o(1, 1), 1)), None);
    assert_eq!(StateDoc::coalesce(&s(o(1, 1), 1), &add(o(1, 1), &["a"])), None);
    assert_eq!(StateDoc::coalesce(&add(o(1, 1), &["a"]), &add(o(1, 1), &["a"])), None);
    let batch = StateOp::Batch(vec![s(o(1, 1), 1)]);
    assert_eq!(StateDoc::coalesce(&batch, &batch), None);
}

#[test]
fn coalesced_op_has_the_effect_of_both() {
    let t = o(1, 1);
    let a = StateOp::set(t, LABEL, Value::Str("first".into()));
    let b = StateOp::set(t, LABEL, Value::Str("second".into()));
    let merged = StateDoc::coalesce(&a, &b).unwrap();
    let mut d1 = fresh_with_object();
    d1.apply(&a, editor(1), Origin::Local).unwrap();
    d1.apply(&b, editor(1), Origin::Local).unwrap();
    let mut d2 = fresh_with_object();
    d2.apply(&merged, editor(1), Origin::Local).unwrap();
    assert_eq!(d1.digest(), d2.digest());
}

// --------------------------------------------------------------------- touched

fn touched(d: &StateDoc, op: &StateOp) -> Result<Vec<Touch>, Reject> {
    let mut out = Vec::new();
    d.touched(op, &mut out).map(|_| out)
}

#[test]
fn touched_for_create_is_one_structural_object_touch() {
    let d = new_doc();
    let op = d.create_op(o(1, 1), &Light::default()).unwrap();
    let t = touched(&d, &op).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].key, FieldKey { obj: o(1, 1), field: OBJECT_FIELD });
    assert!(t[0].structural);
    assert_eq!(t[0].policy, Policy::SHARED);
}

#[test]
fn touched_for_delete_is_one_structural_object_touch() {
    let d = populated();
    let t = touched(&d, &StateOp::Delete { obj: o(1, 1) }).unwrap();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].key, FieldKey { obj: o(1, 1), field: OBJECT_FIELD });
    assert!(t[0].structural);
}

#[test]
fn touched_for_set_is_the_field_with_its_class_policy() {
    let d = populated();
    let schema = Light::schema();
    for f in 0..schema.fields.len() as u16 {
        let t = touched(&d, &StateOp::set(o(1, 1), f, Value::UInt(0))).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].key, FieldKey { obj: o(1, 1), field: f });
        assert_eq!(t[0].policy, schema.fields[f as usize].policy, "field {f}");
        assert!(!t[0].structural);
    }
    // Lease and host-only fields are visible to the host's checks.
    assert_eq!(touched(&d, &StateOp::set(o(1, 1), SLOT, Value::UInt(0))).unwrap()[0].policy.mode, Mode::Lease);
    assert_eq!(touched(&d, &StateOp::set(o(1, 1), TIER, Value::UInt(0))).unwrap()[0].policy.mode, Mode::HostOnly);
}

#[test]
fn touched_for_set_add_and_remove_is_the_field() {
    let d = populated();
    for op in [add(o(1, 1), &["a"]), remove(o(1, 1), &["a"])] {
        let t = touched(&d, &op).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].key.field, TAGS);
        assert_eq!(t[0].policy.merge, Merge::SetUnion);
        assert!(!t[0].structural);
    }
}

#[test]
fn touched_for_a_batch_lists_every_op_in_order() {
    let d = populated();
    let batch = StateOp::Batch(vec![
        StateOp::set(o(1, 1), LABEL, Value::Str("x".into())),
        StateOp::Delete { obj: o(1, 2) },
        add(o(1, 1), &["a"]),
    ]);
    let t = touched(&d, &batch).unwrap();
    let keys: Vec<_> = t.iter().map(|t| (t.key.obj, t.key.field)).collect();
    assert_eq!(keys, vec![(o(1, 1), LABEL), (o(1, 2), OBJECT_FIELD), (o(1, 1), TAGS)]);
}

#[test]
fn touched_resolves_objects_created_earlier_in_the_same_batch() {
    let d = new_doc();
    let n = o(1, 5);
    let batch = StateOp::Batch(vec![d.create_op(n, &Light::default()).unwrap(), StateOp::set(n, SLOT, Value::UInt(1)), StateOp::Delete { obj: n }]);
    let t = touched(&d, &batch).unwrap();
    assert_eq!(t.len(), 3);
    assert_eq!(t[1].key, FieldKey { obj: n, field: SLOT });
    assert_eq!(t[1].policy.mode, Mode::Lease);
}

#[test]
fn touched_does_not_resolve_an_object_created_later_in_the_batch() {
    let d = new_doc();
    let n = o(1, 5);
    let batch = StateOp::Batch(vec![StateOp::set(n, SLOT, Value::UInt(1)), d.create_op(n, &Light::default()).unwrap()]);
    assert_eq!(touched(&d, &batch).unwrap_err(), Reject::new(RejectCode::UnknownObject));
}

#[test]
fn touched_errors_for_unknown_objects() {
    let d = populated();
    assert_eq!(touched(&d, &StateOp::set(o(9, 9), LABEL, Value::UInt(1))).unwrap_err().code, RejectCode::UnknownObject);
    assert_eq!(touched(&d, &StateOp::Delete { obj: o(9, 9) }).unwrap_err().code, RejectCode::UnknownObject);
    assert_eq!(touched(&d, &add(o(9, 9), &["a"])).unwrap_err().code, RejectCode::UnknownObject);
    let batch = StateOp::Batch(vec![StateOp::set(o(1, 1), LABEL, Value::UInt(1)), StateOp::Delete { obj: o(9, 9) }]);
    assert_eq!(touched(&d, &batch).unwrap_err().code, RejectCode::UnknownObject);
}

#[test]
fn touched_errors_for_unknown_classes_and_fields() {
    let d = populated();
    let op = StateOp::Create { obj: o(1, 9), class: 3, init: vec![] };
    assert_eq!(touched(&d, &op).unwrap_err(), Reject::new(RejectCode::UnknownClass));
    assert_eq!(touched(&d, &StateOp::set(o(1, 1), 40, Value::UInt(1))).unwrap_err(), Reject::with(RejectCode::UnknownField, 40));
    assert_eq!(touched(&d, &StateOp::set(o(1, 1), OBJECT_FIELD, Value::UInt(1))).unwrap_err().code, RejectCode::UnknownField);
}

#[test]
fn touched_does_not_mutate_the_document() {
    let d = populated();
    let before = snap(&d);
    let _ = touched(&d, &StateOp::Delete { obj: o(1, 1) });
    let _ = touched(&d, &StateOp::Batch(vec![d.create_op(o(1, 77), &Light::default()).unwrap()]));
    assert_eq!(snap(&d), before);
    assert!(!d.contains(o(1, 77)));
}

#[test]
fn touched_of_an_empty_batch_is_empty() {
    assert_eq!(touched(&new_doc(), &StateOp::Batch(vec![])).unwrap().len(), 0);
}

#[test]
fn policy_of_matches_the_schema() {
    let d = populated();
    let s = Light::schema();
    for f in 0..s.fields.len() as u16 {
        assert_eq!(d.policy_of(&FieldKey { obj: o(1, 1), field: f }), Some(s.fields[f as usize].policy));
    }
    assert_eq!(d.policy_of(&FieldKey { obj: o(1, 1), field: OBJECT_FIELD }), Some(Policy::SHARED));
    // Object-level policy does not need the object to exist (a delete may race).
    assert_eq!(d.policy_of(&FieldKey { obj: o(9, 9), field: OBJECT_FIELD }), Some(Policy::SHARED));
    assert_eq!(d.policy_of(&FieldKey { obj: o(9, 9), field: 0 }), None);
    assert_eq!(d.policy_of(&FieldKey { obj: o(1, 1), field: 10 }), None);
}

// ------------------------------------------------------------------- snapshots

#[test]
fn snapshot_round_trips_into_a_fresh_doc() {
    let d = populated();
    let bytes = snap(&d);
    let mut fresh = new_doc();
    restore(&mut fresh, &bytes).unwrap();
    assert_eq!(fresh.digest(), d.digest());
    assert_eq!(fresh.len(), d.len());
    for id in d.object_ids() {
        assert_eq!(fresh.get::<Light>(id), d.get::<Light>(id));
    }
    assert_eq!(snap(&fresh), bytes);
}

#[test]
fn restore_replaces_the_previous_contents() {
    let src = populated();
    let mut target = new_doc();
    create(&mut target, o(7, 7), &Light { peak: 1, ..Default::default() });
    restore(&mut target, &snap(&src)).unwrap();
    assert!(!target.contains(o(7, 7)));
    assert_eq!(target.digest(), src.digest());
}

#[test]
fn restoring_an_empty_snapshot_clears_the_doc() {
    let empty = snap(&new_doc());
    let mut target = populated();
    restore(&mut target, &empty).unwrap();
    assert!(target.is_empty());
}

#[test]
fn snapshot_of_a_two_class_doc_round_trips() {
    let mut d = notes_doc();
    d.apply(&d.create_op(o(1, 1), &Light { peak: 2, ..Default::default() }).unwrap(), editor(1), Origin::Local).unwrap();
    d.apply(&d.create_op(o(1, 2), &Notes { body: String::new(), title: "t".into() }).unwrap(), editor(1), Origin::Local).unwrap();
    let mut fresh = notes_doc();
    restore(&mut fresh, &snap(&d)).unwrap();
    assert_eq!(fresh.digest(), d.digest());
    assert_eq!(fresh.get::<Notes>(o(1, 2)).unwrap().title, "t");
    assert_eq!(fresh.get::<Light>(o(1, 1)).unwrap().peak, 2);
    // Cross-class reads are refused.
    assert_eq!(fresh.get::<Notes>(o(1, 1)), None);
    assert_eq!(fresh.get::<Light>(o(1, 2)), None);
}

/// Hand-built snapshot pieces for hostile inputs.
struct SnapBuilder {
    w: Writer,
}
impl SnapBuilder {
    fn header(n_objects: u32) -> Self {
        let mut w = Writer::new();
        w.u32(1);
        w.u64(Light::schema().fingerprint());
        w.u32(n_objects);
        SnapBuilder { w }
    }
    fn object(mut self, id: ObjectId, class: u16, fields: &[Value]) -> Self {
        id.encode(&mut self.w);
        self.w.u16(class);
        self.w.u32(fields.len() as u32);
        for f in fields {
            f.encode(&mut self.w);
        }
        self
    }
    fn done(self) -> Vec<u8> {
        self.w.finish()
    }
}

fn expect_restore_fails(bytes: &[u8], want: Option<DecodeError>) {
    let mut d = populated();
    let before = snap(&d);
    let digest = d.digest();
    let r = restore(&mut d, bytes);
    match (&r, &want) {
        (Err(_), None) => {}
        (Err(e), Some(w)) => assert_eq!(e, w),
        (Ok(()), _) => panic!("hostile snapshot was accepted"),
    }
    assert_eq!(snap(&d), before, "failed restore must not change the doc");
    assert_eq!(d.digest(), digest);
}

#[test]
fn hostile_snapshot_truncated_at_every_prefix() {
    let bytes = snap(&populated());
    for n in 0..bytes.len() {
        expect_restore_fails(&bytes[..n], None);
    }
    // The full bytes still restore.
    restore(&mut new_doc(), &bytes).unwrap();
}

#[test]
fn hostile_snapshot_truncated_at_every_prefix_of_a_two_class_doc() {
    let mut d = notes_doc();
    d.apply(&d.create_op(o(1, 1), &Light::default()).unwrap(), editor(1), Origin::Local).unwrap();
    d.apply(&d.create_op(o(1, 2), &Notes::default()).unwrap(), editor(1), Origin::Local).unwrap();
    let bytes = snap(&d);
    for n in 0..bytes.len() {
        let mut target = notes_doc();
        d.digest();
        let before = snap(&target);
        assert!(restore(&mut target, &bytes[..n]).is_err(), "prefix {n}");
        assert_eq!(snap(&target), before);
    }
}

#[test]
fn hostile_snapshot_wrong_class_count() {
    let mut w = Writer::new();
    w.u32(2);
    w.u64(Light::schema().fingerprint());
    w.u64(Light::schema().fingerprint());
    w.u32(0);
    expect_restore_fails(&w.finish(), Some(DecodeError::Invalid("class count")));
    let mut w = Writer::new();
    w.u32(0);
    w.u32(0);
    expect_restore_fails(&w.finish(), Some(DecodeError::Invalid("class count")));
    let mut w = Writer::new();
    w.u32(u32::MAX);
    expect_restore_fails(&w.finish(), Some(DecodeError::Invalid("class count")));
    // A doc with two classes refuses a one-class snapshot.
    let one = snap(&new_doc());
    let mut two = notes_doc();
    assert_eq!(restore(&mut two, &one), Err(DecodeError::Invalid("class count")));
}

#[test]
fn hostile_snapshot_wrong_fingerprint() {
    let mut w = Writer::new();
    w.u32(1);
    w.u64(Light::schema().fingerprint() ^ 1);
    w.u32(0);
    expect_restore_fails(&w.finish(), Some(DecodeError::Invalid("class fingerprint")));
    // Right fingerprints in the wrong order for a two-class doc.
    let mut w = Writer::new();
    w.u32(2);
    w.u64(Notes::schema().fingerprint());
    w.u64(Light::schema().fingerprint());
    w.u32(0);
    assert_eq!(restore(&mut notes_doc(), &w.finish()), Err(DecodeError::Invalid("class fingerprint")));
}

#[test]
fn hostile_snapshot_duplicate_object_ids() {
    let vals = Light::default().to_values();
    let b = SnapBuilder::header(2).object(o(1, 1), 0, &vals).object(o(1, 1), 0, &vals).done();
    expect_restore_fails(&b, Some(DecodeError::Invalid("duplicate object")));
    // Control: distinct ids are fine.
    let ok = SnapBuilder::header(2).object(o(1, 1), 0, &vals).object(o(1, 2), 0, &vals).done();
    restore(&mut new_doc(), &ok).unwrap();
}

#[test]
fn hostile_snapshot_class_index_out_of_range() {
    let vals = Light::default().to_values();
    for class in [1u16, 2, 100, u16::MAX] {
        let b = SnapBuilder::header(1).object(o(1, 1), class, &vals).done();
        expect_restore_fails(&b, Some(DecodeError::Invalid("class index")));
    }
}

#[test]
fn hostile_snapshot_field_count_mismatch() {
    let mut vals = Light::default().to_values();
    let ok_len = vals.len();
    vals.pop();
    expect_restore_fails(&SnapBuilder::header(1).object(o(1, 1), 0, &vals).done(), Some(DecodeError::Invalid("field count")));
    vals.push(Value::Str(String::new()));
    vals.push(Value::Str(String::new()));
    assert_eq!(vals.len(), ok_len + 1);
    expect_restore_fails(&SnapBuilder::header(1).object(o(1, 1), 0, &vals).done(), Some(DecodeError::Invalid("field count")));
}

#[test]
fn hostile_snapshot_out_of_range_field_value() {
    let make = |f: u16, v: Value| {
        let mut vals = Light::default().to_values();
        vals[f as usize] = v;
        SnapBuilder::header(1).object(o(1, 1), 0, &vals).done()
    };
    for (f, v) in [
        (INTENSITY, Value::Float(-1.0)),
        (INTENSITY, Value::Float(1e9)),
        (INTENSITY, Value::Float(f64::NAN)),
        (INTENSITY, Value::Float(f64::INFINITY)),
        (SLOT, Value::Int(1)),
        (LABEL, Value::Str("x".repeat(1025))),
        (TAGS, Value::List(vec![Value::Int(1)])),
        (COLOR, Value::List(vec![Value::Float(f64::NAN); 3])),
        (LABEL, Value::Bytes(vec![])),
    ] {
        expect_restore_fails(&make(f, v.clone()), Some(DecodeError::Invalid("field value")));
    }
}

#[test]
fn hostile_snapshot_a_bad_object_after_good_ones_changes_nothing() {
    let good = Light::default().to_values();
    let mut bad = Light::default().to_values();
    bad[INTENSITY as usize] = Value::Float(-9.0);
    let b = SnapBuilder::header(3).object(o(1, 1), 0, &good).object(o(1, 2), 0, &good).object(o(1, 3), 0, &bad).done();
    expect_restore_fails(&b, Some(DecodeError::Invalid("field value")));
}

#[test]
fn hostile_snapshot_object_count_larger_than_the_remaining_bytes() {
    let vals = Light::default().to_values();
    let b = SnapBuilder::header(1000).object(o(1, 1), 0, &vals).done();
    expect_restore_fails(&b, Some(DecodeError::Truncated));
    // Header only, with a count and no objects at all.
    expect_restore_fails(&SnapBuilder::header(1).done(), Some(DecodeError::Truncated));
    expect_restore_fails(&SnapBuilder::header(500_000).done(), Some(DecodeError::Truncated));
}

#[test]
fn hostile_snapshot_huge_object_count() {
    expect_restore_fails(&SnapBuilder::header(u32::MAX).done(), Some(DecodeError::TooLarge("objects")));
    let b = SnapBuilder::header(u32::MAX).object(o(1, 1), 0, &Light::default().to_values()).done();
    expect_restore_fails(&b, Some(DecodeError::TooLarge("objects")));
    // Over the configured cap but under the default.
    let mut small = new_doc().with_max_objects(1);
    let two = SnapBuilder::header(2)
        .object(o(1, 1), 0, &Light::default().to_values())
        .object(o(1, 2), 0, &Light::default().to_values())
        .done();
    assert_eq!(restore(&mut small, &two), Err(DecodeError::TooLarge("objects")));
    assert!(small.is_empty());
}

#[test]
fn hostile_snapshot_per_object_field_count_bomb() {
    let mut w = Writer::new();
    w.u32(1);
    w.u64(Light::schema().fingerprint());
    w.u32(1);
    o(1, 1).encode(&mut w);
    w.u16(0);
    w.u32(u32::MAX);
    w.raw(&[0; 8]); // keep the object-count size estimate satisfied
    expect_restore_fails(&w.finish(), Some(DecodeError::TooLarge("values")));
}

#[test]
fn hostile_snapshot_random_bytes_never_panic_and_never_change_the_doc() {
    let mut x = 0x1234_5678_9ABC_DEF1u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let valid = snap(&populated());
    let mut d = populated();
    let before = snap(&d);
    for _ in 0..3000 {
        // Mutate a valid snapshot, or build a random one with a valid header.
        let mut b = valid.clone();
        for _ in 0..1 + next() % 3 {
            let i = (next() % b.len() as u64) as usize;
            b[i] = (next() >> 16) as u8;
        }
        if restore(&mut d, &b).is_ok() {
            // A mutation that is still a valid snapshot: put the doc back.
            restore(&mut d, &valid).unwrap();
        }
        assert_eq!(snap(&d), before);
    }
}

// ---------------------------------------------------------------------- digest

#[test]
fn digest_is_deterministic() {
    let d = populated();
    assert_eq!(d.digest(), d.digest());
    assert_eq!(populated().digest(), populated().digest());
}

#[test]
fn digest_is_the_fnv_of_the_snapshot() {
    let d = populated();
    assert_eq!(d.digest(), fnv64(&snap(&d)));
}

#[test]
fn digest_is_independent_of_insertion_order() {
    let ids = [o(1, 1), o(1, 2), o(2, 1), o(3, 7)];
    let mut digests = std::collections::HashSet::new();
    for perm in permutations(&ids) {
        let mut d = new_doc();
        for id in perm {
            create(&mut d, id, &Light { peak: id.n as u32, ..Default::default() });
        }
        digests.insert(d.digest());
    }
    assert_eq!(digests.len(), 1);
}

#[test]
fn digest_is_independent_of_edit_history() {
    let mut a = populated();
    set(&mut a, o(1, 1), LABEL, Value::Str("temp".into())).unwrap();
    set(&mut a, o(1, 1), LABEL, Value::Str("one".into())).unwrap();
    a.apply(&add(o(1, 1), &["tmp"]), editor(1), Origin::Local).unwrap();
    a.apply(&remove(o(1, 1), &["tmp"]), editor(1), Origin::Local).unwrap();
    assert_eq!(a.digest(), populated().digest());
}

#[test]
fn digest_changes_with_any_edit() {
    let base = populated().digest();
    let edits: Vec<StateOp> = vec![
        StateOp::set(o(1, 1), LABEL, Value::Str("other".into())),
        StateOp::set(o(1, 2), INTENSITY, Value::Float(10.0)),
        StateOp::set(o(1, 1), COLOR, Value::List(vec![Value::Float(0.0), Value::Float(0.0), Value::Float(0.5)])),
        add(o(1, 1), &["fresh"]),
        remove(o(1, 1), &["x"]),
        StateOp::Delete { obj: o(2, 1) },
        StateOp::Create { obj: o(1, 99), class: 0, init: Light::default().to_values() },
    ];
    let mut seen = std::collections::HashSet::new();
    for op in edits {
        let mut d = populated();
        d.apply(&op, admin(1), Origin::Local).unwrap();
        let dg = d.digest();
        assert_ne!(dg, base, "{op:?}");
        assert!(seen.insert(dg), "two edits reached one digest: {op:?}");
    }
}

#[test]
fn digest_of_an_empty_doc_depends_on_its_classes() {
    assert_eq!(new_doc().digest(), new_doc().digest());
    assert_ne!(new_doc().digest(), notes_doc().digest());
    assert_ne!(new_doc().digest(), populated().digest());
}

#[test]
fn digest_returns_after_revert() {
    let mut d = populated();
    let base = d.digest();
    let u = set(&mut d, o(1, 1), LABEL, Value::Str("temp".into())).unwrap();
    assert_ne!(d.digest(), base);
    d.revert(u);
    assert_eq!(d.digest(), base);
}

// ------------------------------------------------------------ typed accessors

#[test]
fn get_round_trips_a_light_with_every_field_set() {
    let mut d = new_doc();
    let l = Light {
        color: [0.25, 0.5, 0.75],
        intensity: 123.5,
        slot: 4,
        tier: 2,
        pinned: false, // presence-only: never stored, so a create must leave it at the default
        label: "hello \u{2713}".into(),
        tags: vec!["a".into(), "b".into()],
        peak: 99,
        admin_note: "n".into(),
        viewer_note: "v".into(),
        local_cache: 0,
    };
    let op = d.create_op(o(1, 1), &l).unwrap();
    d.apply(&op, admin(1), Origin::Local).unwrap();
    assert_eq!(d.get::<Light>(o(1, 1)), Some(l));
}

#[test]
fn get_does_not_return_local_state() {
    let mut d = new_doc();
    let l = Light { local_cache: 77, peak: 1, ..Default::default() };
    create(&mut d, o(1, 1), &l);
    let back = d.get::<Light>(o(1, 1)).unwrap();
    assert_eq!(back.local_cache, 0);
    assert_eq!(back.peak, 1);
}

#[test]
fn get_of_a_missing_object_is_none() {
    assert_eq!(populated().get::<Light>(o(9, 9)), None);
    assert_eq!(new_doc().get::<Light>(o(1, 1)), None);
}

#[test]
fn class_index_finds_the_registered_class_by_fingerprint() {
    assert_eq!(new_doc().class_index::<Light>(), Some(0));
    assert_eq!(new_doc().class_index::<Notes>(), None);
    let reversed = StateDoc::new(vec![Notes::schema(), Light::schema()]);
    assert_eq!(reversed.class_index::<Light>(), Some(1));
    assert_eq!(reversed.class_index::<Notes>(), Some(0));
}

#[test]
fn create_op_needs_a_registered_class() {
    assert!(new_doc().create_op(o(1, 1), &Notes::default()).is_none());
    let op = new_doc().create_op(o(1, 1), &Light::default()).unwrap();
    match op {
        StateOp::Create { obj, class, init } => {
            assert_eq!(obj, o(1, 1));
            assert_eq!(class, 0);
            assert_eq!(init, Light::default().to_values());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn field_index_looks_up_by_name() {
    let d = populated();
    let s = Light::schema();
    for (i, f) in s.fields.iter().enumerate() {
        assert_eq!(d.field_index(o(1, 1), f.name), Some(i as u16));
    }
    assert_eq!(d.field_index(o(1, 1), "tags"), Some(TAGS));
    assert_eq!(d.field_index(o(1, 1), "local_cache"), None);
    assert_eq!(d.field_index(o(1, 1), "nope"), None);
    assert_eq!(d.field_index(o(1, 1), ""), None);
    assert_eq!(d.field_index(o(9, 9), "tags"), None);
}

#[test]
fn accessors_report_the_contents() {
    let d = populated();
    assert_eq!(d.len(), 3);
    assert!(!d.is_empty());
    assert_eq!(d.object_ids().collect::<Vec<_>>(), vec![o(1, 1), o(1, 2), o(2, 1)]);
    assert_eq!(d.class_of(o(1, 1)).map(|c| c.name), Some("Light"));
    assert!(d.class_of(o(9, 9)).is_none());
    assert_eq!(d.field(o(1, 1), PEAK), Some(&Value::UInt(5)));
    assert_eq!(d.field(o(1, 1), 99), None);
    assert_eq!(d.field(o(9, 9), PEAK), None);
    assert_eq!(d.classes().len(), 1);
    assert!(is_writable_modes());
}

fn is_writable_modes() -> bool {
    use collab::statedoc::is_writable;
    is_writable(Mode::Shared) && is_writable(Mode::Lease) && is_writable(Mode::HostOnly) && !is_writable(Mode::Local) && !is_writable(Mode::PresenceOnly)
}

#[test]
fn field_error_converts_to_bad_value() {
    for e in [FieldError::Kind, FieldError::Range, FieldError::Index] {
        assert_eq!(Reject::from(e), Reject::new(RejectCode::BadValue));
    }
}

#[test]
fn reject_display_and_wire() {
    let r = Reject::with(RejectCode::LeaseHeld, 3);
    assert_eq!(r.to_string(), "LeaseHeld(3)");
    assert_eq!(Reject::from_bytes(&r.to_bytes(), lim()), Ok(r));
}

// ------------------------------------------- fixed-length array fields

/// `color` is `[f32; 3]`: a list of any other length cannot be read back into
/// the Rust type. The schema descriptor does not carry the length, so the doc
/// would store it, and every typed read of that object would then fail.
#[test]
fn set_rejects_a_list_of_the_wrong_length_for_a_fixed_array_field() {
    for len in [0usize, 1, 2, 4, 100] {
        let mut d = populated();
        let r = set(&mut d, o(1, 1), COLOR, Value::List(vec![Value::Float(0.5); len]));
        assert!(r.is_err(), "a {len}-element list was accepted for a [f32; 3] field");
        assert!(d.get::<Light>(o(1, 1)).is_some(), "object became unreadable as Light after a Set");
    }
}

#[test]
fn create_rejects_a_list_of_the_wrong_length_for_a_fixed_array_field() {
    let mut d = new_doc();
    let mut init = Light::default().to_values();
    init[COLOR as usize] = Value::List(vec![Value::Float(0.5)]);
    let op = StateOp::Create { obj: o(1, 1), class: 0, init };
    let r = d.apply(&op, editor(1), Origin::Local);
    assert!(r.is_err(), "accepted a 1-element color");
}

#[test]
fn restore_rejects_a_list_of_the_wrong_length_for_a_fixed_array_field() {
    let mut vals = Light::default().to_values();
    vals[COLOR as usize] = Value::List(vec![Value::Float(0.5); 2]);
    let b = SnapBuilder::header(1).object(o(1, 1), 0, &vals).done();
    let mut d = new_doc();
    assert!(restore(&mut d, &b).is_err(), "accepted a 2-element color");
}

// ---------------------------------------- zero-field classes in a snapshot

#[derive(Default, Replicated)]
struct Marker {
    local_only: u32,
}

#[test]
fn snapshot_of_objects_of_a_class_with_no_replicated_fields_round_trips() {
    let mk = || StateDoc::new(vec![Marker::schema()]);
    let mut d = mk();
    for n in 1..=3 {
        d.apply(&d.create_op(o(1, n), &Marker::default()).unwrap(), editor(1), Origin::Local).unwrap();
    }
    assert_eq!(d.len(), 3);
    let bytes = snap(&d);
    let mut fresh = mk();
    // The snapshot is valid (the doc wrote it); restoring it must succeed.
    assert_eq!(restore(&mut fresh, &bytes), Ok(()));
    assert_eq!(fresh.digest(), d.digest());
}

#[test]
fn a_minimal_object_is_eighteen_bytes_on_the_snapshot() {
    // 12 (id) + 2 (class) + 4 (field count). `restore_from` assumes 22.
    let mut d = StateDoc::new(vec![Marker::schema()]);
    d.apply(&d.create_op(o(1, 1), &Marker::default()).unwrap(), editor(1), Origin::Local).unwrap();
    let with_one = snap(&d).len();
    let empty = snap(&StateDoc::new(vec![Marker::schema()])).len();
    assert_eq!(with_one - empty, 18);
}
