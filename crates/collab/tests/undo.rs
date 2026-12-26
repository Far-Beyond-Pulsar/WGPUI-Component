//! Collaborative undo (each participant takes back only their own edits) and
//! the replica's diagnostic counters.

mod common;
use collab::testkit::Sim;
use collab::*;
use common::*;

fn undo(sim: &mut Sim, i: usize) -> Result<bool, LocalError> {
    let now = sim.now;
    sim.clients[i].client.doc_mut::<StateDoc>(&doc_id()).unwrap().undo(now)
}

fn redo(sim: &mut Sim, i: usize) -> Result<bool, LocalError> {
    let now = sim.now;
    sim.clients[i].client.doc_mut::<StateDoc>(&doc_id()).unwrap().redo(now)
}

fn set(sim: &mut Sim, i: usize, o: ObjectId, f: u16, v: Value) {
    edit(sim, i, StateOp::set(o, f, v)).expect("set");
}

fn two() -> (Sim, ObjectId) {
    let mut sim = session(2, 7, calm());
    let o = create(&mut sim, 0, 1, &Light { peak: 1, ..Default::default() });
    settle(&mut sim);
    (sim, o)
}

#[test]
fn undo_restores_the_old_value_everywhere_and_redo_brings_it_back() {
    let (mut sim, o) = two();
    set(&mut sim, 0, o, COLOR + 0 + 5, Value::Str("first".into())); // label
    settle(&mut sim);
    set(&mut sim, 0, o, LABEL, Value::Str("second".into()));
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str("second".into())));
    assert_eq!(undo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    assert_eq!(field(&sim, 0, o, LABEL), Some(Value::Str("first".into())));
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str("first".into())));
    assert_eq!(redo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str("second".into())));
    assert_converged(&sim);
}

#[test]
fn undo_only_takes_back_my_own_edits() {
    let (mut sim, o) = two();
    set(&mut sim, 0, o, LABEL, Value::Str("mine".into()));
    settle(&mut sim);
    set(&mut sim, 1, o, TIER_OR_VIEWER, Value::Str("theirs".into()));
    settle(&mut sim);
    // User 0 undoes: their label goes, user 1's note stays.
    assert_eq!(undo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str(String::new())));
    assert_eq!(field(&sim, 1, o, VIEWER_NOTE), Some(Value::Str("theirs".into())));
    // User 1 still has their own step to undo; user 0's remaining step is their create.
    assert_eq!(undo(&mut sim, 1), Ok(true));
    settle(&mut sim);
    assert_eq!(field(&sim, 0, o, VIEWER_NOTE), Some(Value::Str(String::new())));
}

const TIER_OR_VIEWER: u16 = VIEWER_NOTE;

#[test]
fn undoing_a_create_deletes_the_object_and_undoing_a_delete_restores_its_fields() {
    let (mut sim, o) = two();
    set(&mut sim, 0, o, LABEL, Value::Str("keep me".into()));
    settle(&mut sim);
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    settle(&mut sim);
    assert!(!replica(&sim, 1).doc().contains(o));
    assert_eq!(undo(&mut sim, 0), Ok(true)); // undo the delete
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str("keep me".into())));
    // Undo the label, then the create itself.
    assert_eq!(undo(&mut sim, 0), Ok(true));
    assert_eq!(undo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    assert!(!replica(&sim, 1).doc().contains(o));
    assert_eq!(undo(&mut sim, 0), Ok(false));
    assert_converged(&sim);
}

#[test]
fn writes_merged_before_sending_are_one_undo_step() {
    let (mut sim, o) = two();
    // `label` coalesces: three quick writes go out as one op.
    set(&mut sim, 0, o, LABEL, Value::Str("a".into()));
    set(&mut sim, 0, o, LABEL, Value::Str("ab".into()));
    set(&mut sim, 0, o, LABEL, Value::Str("abc".into()));
    assert_eq!(undo(&mut sim, 0), Ok(true));
    assert_eq!(field(&sim, 0, o, LABEL), Some(Value::Str(String::new())), "one step back to before all three");
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str(String::new())));
}

#[test]
fn a_batch_is_one_step_and_undoes_in_reverse() {
    let (mut sim, o) = two();
    let batch = StateOp::Batch(vec![
        StateOp::set(o, LABEL, Value::Str("x".into())),
        StateOp::set(o, VIEWER_NOTE, Value::Str("y".into())),
        StateOp::set(o, LABEL, Value::Str("z".into())),
    ]);
    edit(&mut sim, 0, batch).unwrap();
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, LABEL), Some(Value::Str("z".into())));
    assert_eq!(undo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    for i in 0..2 {
        assert_eq!(field(&sim, i, o, LABEL), Some(Value::Str(String::new())), "label after undo on {i}");
        assert_eq!(field(&sim, i, o, VIEWER_NOTE), Some(Value::Str(String::new())));
    }
    assert_converged(&sim);
}

#[test]
fn a_new_edit_clears_redo() {
    let (mut sim, o) = two();
    set(&mut sim, 0, o, LABEL, Value::Str("a".into()));
    settle(&mut sim);
    assert_eq!(undo(&mut sim, 0), Ok(true));
    assert!(replica(&sim, 0).can_redo());
    set(&mut sim, 0, o, VIEWER_NOTE, Value::Str("n".into()));
    assert!(!replica(&sim, 0).can_redo());
    assert_eq!(redo(&mut sim, 0), Ok(false));
}

#[test]
fn undo_after_someone_deleted_the_object_reports_it_and_drops_the_step() {
    let (mut sim, o) = two();
    set(&mut sim, 0, o, LABEL, Value::Str("a".into()));
    settle(&mut sim);
    // Another Editor deletes the object (Delete has no ownership rule, by design).
    edit(&mut sim, 1, StateOp::Delete { obj: o }).unwrap();
    settle(&mut sim);
    assert!(!replica(&sim, 0).doc().contains(o));
    // Undoing the label has nothing to act on: it is reported and the step dropped.
    assert!(matches!(undo(&mut sim, 0), Err(LocalError::Rejected(r)) if r.code == RejectCode::UnknownObject));
    // The create step is next, and fails the same way; then nothing is left.
    assert!(undo(&mut sim, 0).is_err());
    assert_eq!(undo(&mut sim, 0), Ok(false));
    assert!(!replica(&sim, 0).can_undo());
}

#[test]
fn set_undo_removes_only_my_additions() {
    let (mut sim, o) = two();
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![Value::Str("mine".into())] }).unwrap();
    edit(&mut sim, 1, StateOp::SetAdd { obj: o, field: TAGS, items: vec![Value::Str("theirs".into())] }).unwrap();
    settle(&mut sim);
    assert_eq!(undo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    let Some(Value::List(items)) = field(&sim, 1, o, TAGS) else { panic!("tags") };
    assert_eq!(items, vec![Value::Str("theirs".into())]);
    assert_converged(&sim);
}

#[test]
fn the_undo_stack_is_bounded() {
    let limits = Limits { max_undo: 3, ..Limits::default() };
    let mut sim = session_with(1, 9, calm(), Role::Editor, limits, 0);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    for i in 0..10 {
        set(&mut sim, 0, o, VIEWER_NOTE, Value::Str(format!("v{i}")));
        settle(&mut sim);
    }
    let mut steps = 0;
    while undo(&mut sim, 0) == Ok(true) {
        steps += 1;
    }
    assert_eq!(steps, 3);
    assert_eq!(field(&sim, 0, o, VIEWER_NOTE), Some(Value::Str("v6".into())));
}

#[test]
fn an_undo_that_cannot_run_yet_is_kept() {
    let (mut sim, o) = two();
    // `slot` needs a lease: take it, write, let it go, then try to undo.
    {
        let now = sim.now;
        sim.clients[0].client.doc_mut::<StateDoc>(&doc_id()).unwrap().acquire_lease(FieldKey { obj: o, field: SLOT }).unwrap();
        let _ = now;
    }
    settle(&mut sim);
    set(&mut sim, 0, o, SLOT, Value::UInt(5));
    settle(&mut sim);
    sim.clients[0].client.doc_mut::<StateDoc>(&doc_id()).unwrap().release_lease(FieldKey { obj: o, field: SLOT });
    settle(&mut sim);
    assert!(matches!(undo(&mut sim, 0), Err(LocalError::LeaseRequired(_))));
    assert!(replica(&sim, 0).can_undo(), "a step that failed only for want of a lease must stay");
    sim.clients[0].client.doc_mut::<StateDoc>(&doc_id()).unwrap().acquire_lease(FieldKey { obj: o, field: SLOT }).unwrap();
    settle(&mut sim);
    assert_eq!(undo(&mut sim, 0), Ok(true));
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, SLOT), Some(Value::UInt(0)));
}

#[test]
fn stats_count_what_happened() {
    let (mut sim, o) = two();
    set(&mut sim, 0, o, LABEL, Value::Str("x".into()));
    settle(&mut sim);
    let s0 = replica(&sim, 0).stats();
    let s1 = replica(&sim, 1).stats();
    let resyncs_before = s1.resyncs; // the join snapshot counts as one
    assert!(s0.confirmed >= 2, "{s0:?}"); // create + label
    assert!(s1.applied_remote >= 2, "{s1:?}");
    // A refused edit shows in the counter.
    let bad = StateOp::set(o, VIEWER_NOTE, Value::Str("x".repeat(100_000)));
    let _ = edit(&mut sim, 1, bad);
    settle(&mut sim);
    assert_eq!(replica(&sim, 1).stats().resyncs, resyncs_before, "a refused local edit must not cause a resync");
}
