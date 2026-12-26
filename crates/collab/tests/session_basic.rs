mod common;
use collab::testkit::NetCfg;
use collab::*;
use common::*;

#[test]
fn derive_builds_schema_in_declaration_order() {
    let s = Light::schema();
    assert_eq!(s.name, "Light");
    let names: Vec<_> = s.fields.iter().map(|f| f.name).collect();
    assert_eq!(names, ["color", "intensity", "slot", "tier", "pinned", "label", "tags", "peak", "admin_note", "viewer_note"]);
    assert_eq!(s.fields[SLOT as usize].policy.mode, Mode::Lease);
    assert_eq!(s.fields[TIER as usize].policy.mode, Mode::HostOnly);
    assert_eq!(s.fields[PINNED as usize].policy.mode, Mode::PresenceOnly);
    assert_eq!(s.fields[INTENSITY as usize].policy.rate, Rate::OnCommit);
    assert_eq!(s.fields[LABEL as usize].policy.rate, Rate::Coalesce(50));
    assert_eq!(s.fields[TAGS as usize].policy.merge, Merge::SetUnion);
    assert_eq!(s.fields[PEAK as usize].policy.merge, Merge::Custom(1));
    assert_eq!(s.fields[ADMIN_NOTE as usize].policy.min_role, Role::Admin);
    assert_eq!(s.fields[VIEWER_NOTE as usize].policy.min_role, Role::Viewer);
    assert_eq!(s.fields[INTENSITY as usize].range, Some((0.0, 100000.0)));
}

#[test]
fn local_field_is_not_in_the_schema() {
    assert!(Light::schema().fields.iter().all(|f| f.name != "local_cache"));
    let mut l = Light::default();
    l.local_cache = 7;
    assert_eq!(l.to_values().len(), 10);
}

#[test]
fn two_clients_join_and_a_create_reaches_both() {
    let mut sim = session(2, 1, calm());
    let o = create(&mut sim, 0, 1, &Light { peak: 3, ..Default::default() });
    // Optimistic: visible to the author before any network time passes.
    assert!(replica(&sim, 0).doc().contains(o));
    assert!(!replica(&sim, 1).doc().contains(o));
    settle(&mut sim);
    assert!(replica(&sim, 1).doc().contains(o));
    assert_converged(&sim);
    assert_eq!(replica(&sim, 1).doc().get::<Light>(o).unwrap().peak, 3);
}

#[test]
fn an_edit_is_confirmed_and_pending_drains() {
    let mut sim = session(1, 2, calm());
    let o = create(&mut sim, 0, 1, &Light::default());
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    settle(&mut sim);
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    let ev = events(&mut sim, 0);
    assert!(ev.iter().any(|e| matches!(e, DocEvent::Confirmed { .. })));
    let _ = o;
}

#[test]
fn no_echo_a_confirmed_op_is_applied_once() {
    // A Create applied twice would be rejected as Exists and desync the replica.
    let mut sim = session(2, 3, calm());
    for k in 1..=20 {
        create(&mut sim, 0, k, &Light::default());
    }
    settle(&mut sim);
    assert_eq!(replica(&sim, 0).doc().len(), 20);
    assert_eq!(replica(&sim, 1).doc().len(), 20);
    assert!(events(&mut sim, 0).iter().all(|e| !matches!(e, DocEvent::Desync | DocEvent::Rejected { .. })));
    assert_converged(&sim);
}

#[test]
fn concurrent_writes_to_one_field_converge_on_the_authority_order() {
    let mut sim = session(3, 4, calm());
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    // Two clients write the same field before either hears the other.
    edit(&mut sim, 1, StateOp::set(o, COLOR, Value::List(vec![Value::Float(1.0), Value::Float(0.0), Value::Float(0.0)]))).unwrap();
    edit(&mut sim, 2, StateOp::set(o, COLOR, Value::List(vec![Value::Float(0.0), Value::Float(0.0), Value::Float(1.0)]))).unwrap();
    // Each sees its own value at once.
    assert_ne!(field(&sim, 1, o, COLOR), field(&sim, 2, o, COLOR));
    settle(&mut sim);
    assert_converged(&sim);
    assert_eq!(field(&sim, 0, o, COLOR), field(&sim, 1, o, COLOR));
    assert_eq!(field(&sim, 1, o, COLOR), field(&sim, 2, o, COLOR));
}

#[test]
fn a_reject_rolls_the_view_back() {
    let mut sim = session(2, 5, calm());
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    // Viewer-level field is fine; admin-only field is not for an editor.
    // The local preflight catches it before it is ever queued.
    let e = edit(&mut sim, 1, StateOp::set(o, ADMIN_NOTE, Value::Str("x".into())));
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::Unauthorized));
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    settle(&mut sim);
    assert_converged(&sim);
}

#[test]
fn a_late_joiner_gets_a_snapshot() {
    let mut sim = session(1, 6, calm());
    for k in 1..=10 {
        create(&mut sim, 0, k, &Light { peak: k as u32, ..Default::default() });
    }
    settle(&mut sim);
    let i = sim.add_client(client("late", Limits::default()));
    sim.connect(i);
    settle(&mut sim);
    assert_eq!(replica(&sim, i).doc().len(), 10);
    assert_converged(&sim);
}

#[test]
fn unreliable_lane_never_corrupts_documents() {
    let cfg = NetCfg { min_delay: 5, max_delay: 60, drop_lossy: 0.5, dup_lossy: 0.5 };
    let mut sim = session(3, 7, cfg);
    let o = create(&mut sim, 0, 1, &Light::default());
    for round in 0..50u64 {
        let p = Presence { color: round as u32, active: true, selection: vec![o], ..Default::default() };
        sim.clients[1].client.doc_mut::<StateDoc>(&doc_id()).unwrap().set_presence(p);
        sim.run(20);
    }
    settle(&mut sim);
    assert_converged(&sim);
}

/// The authority's presence is set once and not moved again (an editor camera
/// standing still): members keep seeing it past the expiry time, and one who
/// joins later is told.
#[test]
fn an_idle_authority_stays_visible_to_early_and_late_members() {
    let mut sim = session(1, 7, calm());
    let limits = Limits::default();
    sim.run(100);
    sim.host.set_local_presence(&doc_id(), &Presence { active: true, ..Default::default() });
    sim.run(limits.presence_ttl_ms * 3);
    assert!(replica(&sim, 0).presences().any(|(p, _)| p == 0), "expired while idle");

    let late = sim.add_client(client("Late", limits));
    sim.connect(late);
    sim.run(500);
    assert!(replica(&sim, late).presences().any(|(p, _)| p == 0), "not told on joining");
}
