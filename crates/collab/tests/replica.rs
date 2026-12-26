//! Replica scenarios through the simulated network: optimistic apply, rollback,
//! coalescing, commit/cancel, previews, leases, offline editing, authority
//! restart, sequence-gap recovery, presence, multi-document routing.

mod common;
use collab::testkit::{NetCfg, Sim};
use collab::*;
use common::*;

// ---- helpers ---------------------------------------------------------------

/// A network with one fixed one-way delay, so message order is exact.
fn fixed(d: u64) -> NetCfg {
    NetCfg { min_delay: d, max_delay: d, drop_lossy: 0.0, dup_lossy: 0.0 }
}
fn s(x: &str) -> Value {
    Value::Str(x.into())
}
fn u(x: u64) -> Value {
    Value::UInt(x)
}
fn fl(x: f64) -> Value {
    Value::Float(x)
}
fn col(r: f64, g: f64, b: f64) -> Value {
    Value::List(vec![fl(r), fl(g), fl(b)])
}
fn key(o: ObjectId, f: u16) -> FieldKey {
    FieldKey { obj: o, field: f }
}
fn set(sim: &mut Sim, i: usize, o: ObjectId, f: u16, v: Value) -> Result<u64, LocalError> {
    edit(sim, i, StateOp::set(o, f, v))
}
fn rep_mut(sim: &mut Sim, i: usize) -> &mut DocReplica<StateDoc> {
    sim.clients[i].client.doc_mut::<StateDoc>(&doc_id()).expect("doc")
}
fn host_seq(sim: &Sim) -> u64 {
    sim.host.doc_state(&doc_id()).unwrap().0
}
fn host_digest(sim: &Sim) -> u64 {
    sim.host.doc_state(&doc_id()).unwrap().1
}
fn host_field(sim: &Sim, o: ObjectId, f: u16) -> Value {
    sim.host.doc::<StateDoc>(&doc_id()).unwrap().field(o, f).cloned().expect("field on host")
}
fn digest_of(sim: &Sim, i: usize) -> u64 {
    replica(sim, i).doc().digest()
}
/// Hand a frame to client `i` now and collect the events it raised.
fn recv_frame(sim: &mut Sim, i: usize, f: Frame) {
    let now = sim.now;
    sim.clients[i].client.recv(&f.to_bytes(), now);
    for e in sim.clients[i].client.take_events() {
        sim.events.push((i, e));
    }
}
/// Change a role and tell the client at once.
fn demote(sim: &mut Sim, i: usize, role: Role) {
    let p = pid(sim, i);
    let outs = sim.host.set_role(p, role);
    for o in outs {
        let now = sim.now;
        sim.clients[i].client.recv(&o.bytes, now);
    }
    for e in sim.clients[i].client.take_events() {
        sim.events.push((i, e));
    }
}
/// Change a role on the authority only: the client still believes the old one.
fn silent_role(sim: &mut Sim, i: usize, role: Role) {
    let p = pid(sim, i);
    let _ = sim.host.set_role(p, role);
}
fn has(evs: &[DocEvent], f: impl Fn(&DocEvent) -> bool) -> bool {
    evs.iter().any(f)
}
fn count(evs: &[DocEvent], f: impl Fn(&DocEvent) -> bool) -> usize {
    evs.iter().filter(|e| f(e)).count()
}
fn pos(evs: &[DocEvent], f: impl Fn(&DocEvent) -> bool) -> usize {
    evs.iter().position(f).unwrap_or_else(|| panic!("event missing in {evs:?}"))
}
/// Step until client `i` emits an event matching `pred`; returns all events seen.
fn step_until(sim: &mut Sim, i: usize, max: u64, pred: impl Fn(&DocEvent) -> bool) -> Vec<DocEvent> {
    let mut acc = Vec::new();
    for _ in 0..max {
        sim.step();
        let evs = events(sim, i);
        let hit = evs.iter().any(&pred);
        acc.extend(evs);
        if hit {
            return acc;
        }
    }
    panic!("event not seen: {acc:?}");
}
/// Two settled clients and one object, events drained.
fn two_with_object(cfg: NetCfg, seed: u64) -> (Sim, ObjectId) {
    let mut sim = session(2, seed, cfg);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    events(&mut sim, 0);
    events(&mut sim, 1);
    (sim, o)
}
fn second_doc() -> DocumentId {
    DocumentId::new("level", "maps/b.level").unwrap()
}
fn add_second_doc(sim: &mut Sim) -> DocumentId {
    let b = second_doc();
    sim.host.add_doc(b.clone(), new_doc()).unwrap();
    for i in 0..sim.clients.len() {
        sim.clients[i].client.add_doc(b.clone(), new_doc());
    }
    settle(sim);
    b
}
fn rep_b<'a>(sim: &'a Sim, i: usize, b: &DocumentId) -> &'a DocReplica<StateDoc> {
    sim.clients[i].client.doc::<StateDoc>(b).expect("doc b")
}
fn edit_b(sim: &mut Sim, i: usize, b: &DocumentId, op: StateOp) -> Result<u64, LocalError> {
    let now = sim.now;
    sim.clients[i].client.doc_mut::<StateDoc>(b).expect("doc b").local(op, now)
}
fn create_b(sim: &mut Sim, i: usize, b: &DocumentId, n: u64) -> ObjectId {
    let o = obj(sim, i, n);
    let op = rep_b(sim, i, b).doc().create_op(o, &Light::default()).unwrap();
    edit_b(sim, i, b, op).expect("create in b");
    o
}
fn host_seq_of(sim: &Sim, d: &DocumentId) -> u64 {
    sim.host.doc_state(d).unwrap().0
}
fn restarted_host(old: &Host, term: u64) -> Host {
    let mut w = Writer::new();
    old.doc::<StateDoc>(&doc_id()).unwrap().snapshot(&mut w);
    let bytes = w.finish();
    let mut d = new_doc();
    d.restore_from(&mut Reader::new(&bytes, Limits::default())).unwrap();
    let mut cfg = HostConfig::new(schemas());
    cfg.term = term;
    cfg.seed = 0xDEAD_BEEF;
    let mut h = Host::new(cfg, Box::new(OpenAuth(Role::Editor)));
    h.add_doc(doc_id(), d).unwrap();
    h
}
/// A replica driven by hand (no network): live, with identity `pid`.
fn lone_replica(pid: u32, role: Role, doc: StateDoc, limits: Limits) -> DocReplica<StateDoc> {
    let mut r = DocReplica::new(doc_id(), doc, limits);
    let frames = r.on_welcome(Actor { id: ParticipantId(pid), role }, 1);
    assert!(matches!(frames[0], Frame::JoinDoc { .. }));
    r.on_frame(Frame::Joined { doc: doc_id(), seq: 0, snapshot: false, my_high: 0 }, 0);
    assert!(r.is_live());
    r.take_events();
    r
}

// ---- optimistic apply and ordering ------------------------------------------

/// `first` and `second` write the same plain field before either hears the
/// other. `first` reaches the authority first. Returns events of both.
fn race(first: usize, second: usize, seed: u64) -> (Sim, ObjectId, Vec<DocEvent>, Vec<DocEvent>) {
    let (mut sim, o) = two_with_object(fixed(10), seed);
    set(&mut sim, first, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    sim.run(1);
    set(&mut sim, second, o, COLOR, col(0.0, 0.0, 1.0)).unwrap();
    // Run to the moment the first writer's op reaches the second writer.
    let ev_second = step_until(&mut sim, second, 100, |e| matches!(e, DocEvent::Applied { .. }));
    // The second writer still shows its own value, marked pending.
    assert_eq!(field(&sim, second, o, COLOR), Some(col(0.0, 0.0, 1.0)), "local value must stay on screen");
    assert_eq!(replica(&sim, second).pending_len(), 1);
    assert!(replica(&sim, second).is_field_pending(&key(o, COLOR)));
    let ev_first = events(&mut sim, first);
    (sim, o, ev_first, ev_second)
}

#[test]
fn remote_edit_keeps_local_value_when_local_is_sequenced_after_remote() {
    let (mut sim, o, _ef, mut es) = race(0, 1, 100);
    settle(&mut sim);
    es.extend(events(&mut sim, 1));
    let p0 = pid(&sim, 0);
    // Create was seq 1; client 0's write seq 2; client 1's write seq 3.
    assert!(has(&es, |e| *e == DocEvent::Applied { from: p0, seq: 2 }), "{es:?}");
    assert!(has(&es, |e| matches!(e, DocEvent::Confirmed { seq: 3, .. })), "{es:?}");
    assert!(pos(&es, |e| matches!(e, DocEvent::Applied { .. })) < pos(&es, |e| matches!(e, DocEvent::Confirmed { .. })));
    for i in 0..2 {
        assert_eq!(field(&sim, i, o, COLOR), Some(col(0.0, 0.0, 1.0)), "client {i}");
    }
    assert_eq!(host_field(&sim, o, COLOR), col(0.0, 0.0, 1.0));
    assert_converged(&sim);
}

#[test]
fn remote_edit_keeps_local_value_when_local_is_sequenced_after_remote_reversed_roles() {
    let (mut sim, o, _ef, _es) = race(1, 0, 101);
    settle(&mut sim);
    for i in 0..2 {
        assert_eq!(field(&sim, i, o, COLOR), Some(col(0.0, 0.0, 1.0)), "client {i}");
    }
    assert_converged(&sim);
}

#[test]
fn earlier_sequenced_writer_sees_its_value_then_the_later_remote_value() {
    let (mut sim, o, ef, _es) = race(0, 1, 102);
    // The first writer was confirmed (its op came first) but has not yet seen the other op.
    assert!(has(&ef, |e| matches!(e, DocEvent::Confirmed { seq: 2, .. })), "{ef:?}");
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    let mut ef2 = events(&mut sim, 0);
    settle(&mut sim);
    ef2.extend(events(&mut sim, 0));
    let p1 = pid(&sim, 1);
    assert!(has(&ef2, |e| *e == DocEvent::Applied { from: p1, seq: 3 }), "{ef2:?}");
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(0.0, 0.0, 1.0)));
    assert_converged(&sim);
}

#[test]
fn simultaneous_writes_converge_on_whichever_the_authority_sequenced_last() {
    for seed in 0..40 {
        let (mut sim, o) = two_with_object(calm(), 200 + seed);
        set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
        set(&mut sim, 1, o, COLOR, col(0.0, 0.0, 1.0)).unwrap();
        settle(&mut sim);
        assert_converged(&sim);
        let seq_of = |evs: &[DocEvent]| {
            evs.iter()
                .find_map(|e| if let DocEvent::Confirmed { seq, .. } = e { Some(*seq) } else { None })
                .expect("confirmed")
        };
        let (e0, e1) = (events(&mut sim, 0), events(&mut sim, 1));
        let (s0, s1) = (seq_of(&e0), seq_of(&e1));
        assert_ne!(s0, s1);
        let want = if s0 > s1 { col(1.0, 0.0, 0.0) } else { col(0.0, 0.0, 1.0) };
        assert_eq!(host_field(&sim, o, COLOR), want, "seed {seed}");
        assert_eq!(field(&sim, 0, o, COLOR), Some(want.clone()), "seed {seed}");
        assert_eq!(field(&sim, 1, o, COLOR), Some(want), "seed {seed}");
    }
}

#[test]
fn a_remote_edit_to_another_field_leaves_the_pending_field_untouched() {
    let (mut sim, o) = two_with_object(fixed(10), 103);
    set(&mut sim, 1, o, COLOR, col(0.0, 1.0, 0.0)).unwrap();
    set(&mut sim, 0, o, VIEWER_NOTE, s("hi")).unwrap();
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, VIEWER_NOTE), Some(s("hi")));
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(0.0, 1.0, 0.0)));
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(0.0, 1.0, 0.0)));
    assert_converged(&sim);
}

#[test]
fn the_view_applies_at_once_before_any_network_time() {
    let (mut sim, o) = two_with_object(fixed(10), 104);
    let before = host_seq(&sim);
    set(&mut sim, 1, o, COLOR, col(0.5, 0.5, 0.5)).unwrap();
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(0.5, 0.5, 0.5)));
    assert_eq!(host_seq(&sim), before);
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(0.0, 0.0, 0.0)));
}

// ---- rejects, rollback ------------------------------------------------------

#[test]
fn rejected_create_takes_a_dependent_pending_set_with_it() {
    let mut sim = session(2, 110, fixed(10));
    let digest0 = digest_of(&sim, 0);
    let seq0 = host_seq(&sim);
    silent_role(&mut sim, 0, Role::Viewer); // the authority will refuse client 0's ops
    let o = obj(&sim, 0, 1);
    let op = replica(&sim, 0).doc().create_op(o, &Light::default()).unwrap();
    let n1 = edit(&mut sim, 0, op).unwrap();
    let n2 = set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    assert!(replica(&sim, 0).doc().contains(o));
    assert_eq!(replica(&sim, 0).pending_len(), 2);
    settle(&mut sim);
    let ev = events(&mut sim, 0);
    let rej1 = ev.iter().find_map(|e| match e {
        DocEvent::Rejected { n, reject } if *n == n1 => Some(*reject),
        _ => None,
    });
    assert_eq!(rej1.map(|r| r.code), Some(RejectCode::Unauthorized), "{ev:?}");
    assert!(has(&ev, |e| *e == DocEvent::Superseded { n: n2 }), "dependent op must be superseded: {ev:?}");
    // The authority also refuses the dependent op (its target never existed).
    let rej2 = ev.iter().find_map(|e| match e {
        DocEvent::Rejected { n, reject } if *n == n2 => Some(*reject),
        _ => None,
    });
    assert_eq!(rej2.map(|r| r.code), Some(RejectCode::UnknownObject), "{ev:?}");
    assert!(pos(&ev, |e| matches!(e, DocEvent::Superseded { .. })) < pos(&ev, |e| matches!(e, DocEvent::Rejected { n, .. } if *n == n2)));
    assert!(!replica(&sim, 0).doc().contains(o));
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    assert!(!replica(&sim, 0).is_field_pending(&key(o, COLOR)));
    assert_eq!(digest_of(&sim, 0), digest0, "view must return to the confirmed state");
    assert_eq!(host_seq(&sim), seq0);
    assert_converged(&sim);
}

#[test]
fn rejected_event_carries_the_typed_reason_and_field() {
    let (mut sim, o) = two_with_object(fixed(10), 111);
    silent_role(&mut sim, 1, Role::Viewer);
    let n = set(&mut sim, 1, o, COLOR, col(1.0, 1.0, 1.0)).unwrap();
    settle(&mut sim);
    let ev = events(&mut sim, 1);
    assert!(
        has(&ev, |e| *e == DocEvent::Rejected { n, reject: Reject::with(RejectCode::Unauthorized, COLOR as u32) }),
        "{ev:?}"
    );
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(0.0, 0.0, 0.0)));
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_converged(&sim);
}

#[test]
fn authority_host_only_check_names_the_field() {
    let mut sim = session_with(1, 112, fixed(10), Role::Admin, Limits::default(), 0);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    events(&mut sim, 0);
    silent_role(&mut sim, 0, Role::Editor); // the client still believes it is an admin
    let n = set(&mut sim, 0, o, TIER, u(3)).unwrap();
    settle(&mut sim);
    let ev = events(&mut sim, 0);
    assert!(has(&ev, |e| *e == DocEvent::Rejected { n, reject: Reject::with(RejectCode::HostOnly, TIER as u32) }), "{ev:?}");
    assert_eq!(field(&sim, 0, o, TIER), Some(u(0)));
    assert_converged(&sim);
}

#[test]
fn rollback_of_a_mixed_pending_queue_restores_the_exact_digest() {
    let (mut sim, o) = two_with_object(fixed(10), 113);
    let d0 = digest_of(&sim, 0);
    silent_role(&mut sim, 0, Role::Viewer);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("t")] }).unwrap();
    let o2 = obj(&sim, 0, 2);
    let c = replica(&sim, 0).doc().create_op(o2, &Light { peak: 4, ..Default::default() }).unwrap();
    edit(&mut sim, 0, c).unwrap();
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    assert_ne!(digest_of(&sim, 0), d0);
    assert!(!replica(&sim, 0).doc().contains(o));
    settle(&mut sim);
    assert_eq!(digest_of(&sim, 0), d0);
    assert!(replica(&sim, 0).doc().contains(o));
    assert!(!replica(&sim, 0).doc().contains(o2));
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    assert_eq!(count(&events(&mut sim, 0), |e| matches!(e, DocEvent::Rejected { .. })), 4);
    assert_converged(&sim);
}

#[test]
fn partial_rejection_keeps_the_ops_the_authority_accepted() {
    // The authority's view of the role changes between two submits: the first
    // is accepted, the editor-level write that follows is refused, and the
    // viewer-level write that follows is still accepted.
    let (mut sim, o) = two_with_object(fixed(10), 114);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    sim.run(15); // op 1 reached and was accepted by the authority
    silent_role(&mut sim, 0, Role::Viewer);
    set(&mut sim, 0, o, VIEWER_NOTE, s("x")).unwrap(); // viewer-level field: allowed for a Viewer
    set(&mut sim, 0, o, COLOR, col(0.0, 1.0, 0.0)).unwrap(); // editor-level: refused
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, VIEWER_NOTE), s("x"));
    assert_eq!(host_field(&sim, o, COLOR), col(1.0, 0.0, 0.0));
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    assert_converged(&sim);
}

#[test]
fn pending_op_on_a_deleted_target_is_superseded_then_rejected() {
    let (mut sim, o) = two_with_object(fixed(10), 115);
    // The delete leaves one ms before the write, so the authority orders it first.
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    sim.run(1);
    let n = set(&mut sim, 1, o, COLOR, col(0.0, 1.0, 0.0)).unwrap();
    let mut ev = Vec::new();
    for _ in 0..300 {
        sim.step();
        ev.extend(events(&mut sim, 1));
    }
    settle(&mut sim);
    assert!(has(&ev, |e| *e == DocEvent::Superseded { n }), "{ev:?}");
    assert!(
        has(&ev, |e| matches!(e, DocEvent::Rejected { n: m, reject } if *m == n && reject.code == RejectCode::UnknownObject)),
        "{ev:?}"
    );
    assert!(pos(&ev, |e| matches!(e, DocEvent::Superseded { .. })) < pos(&ev, |e| matches!(e, DocEvent::Rejected { .. })));
    assert!(!replica(&sim, 1).doc().contains(o));
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_converged(&sim);
}

#[test]
fn an_unsent_coalescing_op_whose_target_vanishes_is_dropped_without_reaching_the_authority() {
    let (mut sim, o) = two_with_object(fixed(10), 116);
    set(&mut sim, 1, o, LABEL, s("late")).unwrap(); // held 50 ms by the coalesce window
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    let before = sim.host.metrics().accepted;
    settle(&mut sim);
    let ev = events(&mut sim, 1);
    assert!(has(&ev, |e| matches!(e, DocEvent::Superseded { .. })), "{ev:?}");
    assert!(!has(&ev, |e| matches!(e, DocEvent::Rejected { .. })), "never sent, so never rejected: {ev:?}");
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_eq!(sim.host.metrics().accepted - before, 1, "only the delete");
    assert_eq!(sim.host.metrics().rejected, 0);
    assert_converged(&sim);
}

// ---- coalescing -------------------------------------------------------------

#[test]
fn coalesce_window_sends_one_submit_and_the_final_value_wins() {
    let (mut sim, o) = two_with_object(fixed(10), 120);
    let seq0 = host_seq(&sim);
    set(&mut sim, 0, o, LABEL, s("a")).unwrap();
    for (k, v) in ["b", "c", "d", "e"].iter().enumerate() {
        sim.run(8);
        let n = set(&mut sim, 0, o, LABEL, s(v)).unwrap();
        assert_eq!(n, replica(&sim, 0).pending_ids()[0], "write {k} merged into the open op");
    }
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    assert_eq!(field(&sim, 0, o, LABEL), Some(s("e")));
    assert_eq!(host_seq(&sim), seq0, "nothing sent inside the window");
    settle(&mut sim);
    assert_eq!(host_seq(&sim), seq0 + 1);
    assert_eq!(host_field(&sim, o, LABEL), s("e"));
    assert_eq!(field(&sim, 1, o, LABEL), Some(s("e")));
    assert_converged(&sim);
}

#[test]
fn coalesce_window_starts_at_the_first_write_not_the_last() {
    let (mut sim, o) = two_with_object(fixed(10), 121);
    let seq0 = host_seq(&sim);
    // A write every 20 ms for 140 ms. If the window restarted at each write
    // nothing would be sent until the end.
    for k in 0..8u64 {
        set(&mut sim, 0, o, LABEL, s(&format!("w{k}"))).unwrap();
        if k < 7 {
            sim.run(20);
        }
    }
    sim.run(1);
    // First submit left 50 ms after write 0 (carrying w2), second 50 ms after w3 (w5).
    let mid = host_seq(&sim) - seq0;
    assert_eq!(mid, 2, "two windows closed already");
    assert_eq!(host_field(&sim, o, LABEL), s("w5"));
    settle(&mut sim);
    assert_eq!(host_seq(&sim) - seq0, 3);
    assert_eq!(host_field(&sim, o, LABEL), s("w7"));
    assert_converged(&sim);
}

#[test]
fn a_write_after_the_window_closed_is_a_new_op() {
    let (mut sim, o) = two_with_object(fixed(10), 122);
    let seq0 = host_seq(&sim);
    let n1 = set(&mut sim, 0, o, LABEL, s("one")).unwrap();
    sim.run(60); // window closed and submitted
    let n2 = set(&mut sim, 0, o, LABEL, s("two")).unwrap();
    assert_ne!(n1, n2);
    settle(&mut sim);
    assert_eq!(host_seq(&sim) - seq0, 2);
    assert_eq!(host_field(&sim, o, LABEL), s("two"));
}

#[test]
fn writes_to_different_coalesced_fields_do_not_merge() {
    let (mut sim, o) = two_with_object(fixed(10), 123);
    let a = set(&mut sim, 0, o, LABEL, s("x")).unwrap();
    let b = set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    assert_ne!(a, b);
    assert_eq!(replica(&sim, 0).pending_len(), 2);
    settle(&mut sim);
    assert_converged(&sim);
}

#[test]
fn a_structural_op_between_two_writes_blocks_coalescing_them() {
    let (mut sim, o) = two_with_object(fixed(10), 124);
    let a = set(&mut sim, 0, o, LABEL, s("x")).unwrap();
    let o2 = obj(&sim, 0, 9);
    let op = replica(&sim, 0).doc().create_op(o2, &Light::default()).unwrap();
    edit(&mut sim, 0, op).unwrap();
    let b = set(&mut sim, 0, o, LABEL, s("y")).unwrap();
    assert_ne!(a, b, "ops separated by a create keep their order");
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, LABEL), s("y"));
    assert_converged(&sim);
}

#[test]
fn back_to_back_writes_on_a_custom_merge_field_still_converge() {
    // Max-merge is not an overwrite: 9 then 3 must leave 9 everywhere.
    let (mut sim, o) = two_with_object(fixed(10), 125);
    set(&mut sim, 0, o, PEAK, u(9)).unwrap();
    set(&mut sim, 0, o, PEAK, u(3)).unwrap();
    assert_eq!(field(&sim, 0, o, PEAK), Some(u(9)));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, PEAK), u(9));
    assert_converged(&sim);
}

// ---- OnCommit ---------------------------------------------------------------

#[test]
fn on_commit_edits_apply_locally_and_send_nothing_until_commit() {
    let (mut sim, o) = two_with_object(fixed(10), 130);
    let seq0 = host_seq(&sim);
    let accepted0 = sim.host.metrics().accepted;
    for k in 1..=5 {
        set(&mut sim, 0, o, INTENSITY, fl(k as f64 * 10.0)).unwrap();
        sim.run(40);
    }
    sim.run(500);
    assert_eq!(field(&sim, 0, o, INTENSITY), Some(fl(50.0)));
    assert_eq!(replica(&sim, 0).pending_len(), 1, "edits collapse into one held op");
    assert!(replica(&sim, 0).is_field_pending(&key(o, INTENSITY)));
    assert_eq!(host_seq(&sim), seq0);
    assert_eq!(sim.host.metrics().accepted, accepted0);
    assert_eq!(field(&sim, 1, o, INTENSITY), Some(fl(0.0)));
    rep_mut(&mut sim, 0).commit(key(o, INTENSITY));
    settle(&mut sim);
    assert_eq!(host_seq(&sim), seq0 + 1);
    assert_eq!(host_field(&sim, o, INTENSITY), fl(50.0));
    assert_eq!(field(&sim, 1, o, INTENSITY), Some(fl(50.0)));
    assert!(!replica(&sim, 0).is_field_pending(&key(o, INTENSITY)));
    assert_converged(&sim);
}

#[test]
fn on_commit_cancel_restores_the_confirmed_value_and_sends_nothing() {
    let (mut sim, o) = two_with_object(fixed(10), 131);
    set(&mut sim, 0, o, INTENSITY, fl(10.0)).unwrap();
    settle(&mut sim); // still held: nothing in flight
    rep_mut(&mut sim, 0).commit(key(o, INTENSITY));
    settle(&mut sim); // confirmed value 10
    let d0 = digest_of(&sim, 0);
    let seq0 = host_seq(&sim);
    set(&mut sim, 0, o, INTENSITY, fl(70.0)).unwrap();
    set(&mut sim, 0, o, INTENSITY, fl(80.0)).unwrap();
    assert_eq!(field(&sim, 0, o, INTENSITY), Some(fl(80.0)));
    rep_mut(&mut sim, 0).cancel(key(o, INTENSITY));
    assert_eq!(field(&sim, 0, o, INTENSITY), Some(fl(10.0)));
    assert_eq!(digest_of(&sim, 0), d0);
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    settle(&mut sim);
    assert_eq!(host_seq(&sim), seq0, "a cancelled drag never reaches the authority");
    assert_converged(&sim);
}

#[test]
fn cancel_only_removes_the_held_ops_of_its_own_key() {
    let (mut sim, o) = two_with_object(fixed(10), 132);
    set(&mut sim, 0, o, INTENSITY, fl(70.0)).unwrap();
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    rep_mut(&mut sim, 0).cancel(key(o, INTENSITY));
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    assert_eq!(field(&sim, 0, o, INTENSITY), Some(fl(0.0)));
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, COLOR), col(1.0, 0.0, 0.0));
    assert_eq!(host_field(&sim, o, INTENSITY), fl(0.0));
    assert_converged(&sim);
}

#[test]
fn cancel_with_nothing_held_is_a_no_op() {
    let (mut sim, o) = two_with_object(fixed(10), 133);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    rep_mut(&mut sim, 0).cancel(key(o, INTENSITY));
    rep_mut(&mut sim, 0).cancel(key(o, COLOR)); // not held: the op must survive
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, COLOR), col(1.0, 0.0, 0.0));
}

#[test]
fn two_drags_make_two_commits() {
    let (mut sim, o) = two_with_object(fixed(10), 134);
    let seq0 = host_seq(&sim);
    let k = key(o, INTENSITY);
    set(&mut sim, 0, o, INTENSITY, fl(5.0)).unwrap();
    rep_mut(&mut sim, 0).commit(k);
    sim.run(40);
    set(&mut sim, 0, o, INTENSITY, fl(15.0)).unwrap();
    sim.run(100);
    assert_eq!(host_field(&sim, o, INTENSITY), fl(5.0), "second drag still held");
    rep_mut(&mut sim, 0).commit(k);
    settle(&mut sim);
    assert_eq!(host_seq(&sim) - seq0, 2);
    assert_eq!(host_field(&sim, o, INTENSITY), fl(15.0));
    assert_converged(&sim);
}

#[test]
fn a_held_op_is_not_sent_on_reconnect_either() {
    let (mut sim, o) = two_with_object(fixed(10), 135);
    set(&mut sim, 0, o, INTENSITY, fl(33.0)).unwrap();
    let seq0 = host_seq(&sim);
    sim.disconnect(0);
    sim.run(50);
    sim.connect(0);
    settle(&mut sim);
    assert_eq!(host_seq(&sim), seq0);
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    assert_eq!(field(&sim, 0, o, INTENSITY), Some(fl(33.0)));
    rep_mut(&mut sim, 0).commit(key(o, INTENSITY));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, INTENSITY), fl(33.0));
    assert_converged(&sim);
}

#[test]
fn out_of_range_on_commit_value_is_refused_locally() {
    let (mut sim, o) = two_with_object(fixed(10), 136);
    let e = set(&mut sim, 0, o, INTENSITY, fl(-1.0));
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::BadValue), "{e:?}");
    let e = set(&mut sim, 0, o, INTENSITY, fl(f64::NAN));
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::BadValue), "{e:?}");
    assert_eq!(replica(&sim, 0).pending_len(), 0);
}

// ---- previews ---------------------------------------------------------------

#[test]
fn preview_is_rate_limited_and_delivered_without_touching_state() {
    let (mut sim, o) = two_with_object(fixed(10), 140);
    let (seq0, d0) = (host_seq(&sim), host_digest(&sim));
    let k = key(o, INTENSITY);
    let now = sim.now;
    for v in 1..=5 {
        rep_mut(&mut sim, 0).preview(k, fl(v as f64), now);
    }
    sim.run(40);
    let ev = events(&mut sim, 1);
    assert_eq!(count(&ev, |e| *e == DocEvent::PreviewChanged(k)), 1, "burst collapses to one frame: {ev:?}");
    let p0 = pid(&sim, 0);
    assert_eq!(replica(&sim, 1).preview_of(&k), Some((p0, &fl(1.0))));
    // A later preview (past the gap) goes out.
    let now = sim.now;
    rep_mut(&mut sim, 0).preview(k, fl(9.0), now);
    sim.run(40);
    let ev = events(&mut sim, 1);
    assert_eq!(count(&ev, |e| *e == DocEvent::PreviewChanged(k)), 1);
    assert_eq!(replica(&sim, 1).preview_of(&k), Some((p0, &fl(9.0))));
    // State untouched everywhere; the sender does not see its own preview.
    assert_eq!((host_seq(&sim), host_digest(&sim)), (seq0, d0));
    assert_eq!(field(&sim, 1, o, INTENSITY), Some(fl(0.0)));
    assert_eq!(field(&sim, 0, o, INTENSITY), Some(fl(0.0)));
    assert_eq!(replica(&sim, 0).preview_of(&k), None);
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    assert_converged(&sim);
}

#[test]
fn preview_expires_after_presence_ttl() {
    let (mut sim, o) = two_with_object(fixed(10), 141);
    let k = key(o, INTENSITY);
    let now = sim.now;
    rep_mut(&mut sim, 0).preview(k, fl(4.0), now);
    sim.run(30);
    assert!(replica(&sim, 1).preview_of(&k).is_some());
    sim.run(Limits::default().presence_ttl_ms - 200);
    assert!(replica(&sim, 1).preview_of(&k).is_some(), "still inside the ttl");
    sim.run(400);
    assert_eq!(replica(&sim, 1).preview_of(&k), None);
}

#[test]
fn preview_from_a_viewer_is_not_relayed() {
    let (mut sim, o) = two_with_object(fixed(10), 142);
    demote(&mut sim, 0, Role::Viewer);
    let k = key(o, INTENSITY);
    let now = sim.now;
    rep_mut(&mut sim, 0).preview(k, fl(4.0), now);
    sim.run(100);
    assert_eq!(replica(&sim, 1).preview_of(&k), None);
}

#[test]
fn non_finite_preview_is_ignored() {
    let (mut sim, o) = two_with_object(fixed(10), 143);
    let k = key(o, INTENSITY);
    recv_frame(&mut sim, 1, Frame::Preview { doc: doc_id(), from: 77, key: k, value: fl(f64::NAN) });
    recv_frame(&mut sim, 1, Frame::Preview { doc: doc_id(), from: 77, key: k, value: Value::List(vec![fl(1.0), fl(f64::INFINITY)]) });
    assert_eq!(replica(&sim, 1).preview_of(&k), None);
    assert!(events(&mut sim, 1).is_empty());
    recv_frame(&mut sim, 1, Frame::Preview { doc: doc_id(), from: 77, key: k, value: fl(2.0) });
    assert_eq!(replica(&sim, 1).preview_of(&k), Some((77, &fl(2.0))));
}

#[test]
fn preview_of_the_object_itself_is_not_relayed() {
    let (mut sim, o) = two_with_object(fixed(10), 144);
    let k = FieldKey { obj: o, field: collab::statedoc::OBJECT_FIELD };
    let now = sim.now;
    rep_mut(&mut sim, 0).preview(k, fl(1.0), now);
    sim.run(100);
    assert_eq!(replica(&sim, 1).preview_of(&k), None);
}

// ---- leases -----------------------------------------------------------------

#[test]
fn lease_field_needs_a_lease_before_the_first_edit() {
    let (mut sim, o) = two_with_object(calm(), 150);
    let k = key(o, SLOT);
    assert_eq!(set(&mut sim, 0, o, SLOT, u(1)), Err(LocalError::LeaseRequired(k)));
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    assert_eq!(field(&sim, 0, o, SLOT), Some(u(0)));
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    let p0 = pid(&sim, 0);
    let ev = events(&mut sim, 0);
    assert!(has(&ev, |e| *e == DocEvent::LeaseGranted(k)), "{ev:?}");
    assert!(replica(&sim, 0).holds_lease(&k));
    assert_eq!(replica(&sim, 0).lease_holder(&k), Some(p0));
    // Others learn who holds it.
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseChanged(k)));
    assert_eq!(replica(&sim, 1).lease_holder(&k), Some(p0));
    assert!(!replica(&sim, 1).holds_lease(&k));
    set(&mut sim, 0, o, SLOT, u(7)).unwrap();
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, SLOT), u(7));
    assert_converged(&sim);
}

#[test]
fn another_client_is_denied_a_held_lease_and_cannot_edit() {
    let (mut sim, o) = two_with_object(calm(), 151);
    let k = key(o, SLOT);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    events(&mut sim, 1);
    rep_mut(&mut sim, 1).acquire_lease(k).unwrap();
    settle(&mut sim);
    let p0 = pid(&sim, 0);
    let ev = events(&mut sim, 1);
    assert!(has(&ev, |e| *e == DocEvent::LeaseDenied { key: k, holder: p0 }), "{ev:?}");
    let e = set(&mut sim, 1, o, SLOT, u(5));
    assert_eq!(e, Err(LocalError::Rejected(Reject::with(RejectCode::LeaseHeld, p0))));
    assert_eq!(replica(&sim, 0).lease_holder(&k), Some(p0));
}

#[test]
fn lease_request_for_a_non_lease_field_is_denied() {
    let (mut sim, o) = two_with_object(calm(), 152);
    let k = key(o, COLOR);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    let ev = events(&mut sim, 0);
    assert!(has(&ev, |e| *e == DocEvent::LeaseDenied { key: k, holder: 0 }), "{ev:?}");
    assert!(!replica(&sim, 0).holds_lease(&k));
}

#[test]
fn release_frees_the_lease_and_others_are_told() {
    let (mut sim, o) = two_with_object(calm(), 153);
    let k = key(o, SLOT);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    events(&mut sim, 0);
    events(&mut sim, 1);
    rep_mut(&mut sim, 0).release_lease(k);
    assert!(!replica(&sim, 0).holds_lease(&k));
    settle(&mut sim);
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseChanged(k)));
    assert_eq!(replica(&sim, 1).lease_holder(&k), None);
    assert_eq!(set(&mut sim, 0, o, SLOT, u(1)), Err(LocalError::LeaseRequired(k)));
    // Now the other client can take it and write.
    rep_mut(&mut sim, 1).acquire_lease(k).unwrap();
    settle(&mut sim);
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseGranted(k)));
    set(&mut sim, 1, o, SLOT, u(2)).unwrap();
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, SLOT), u(2));
    assert_converged(&sim);
}

#[test]
fn releasing_a_lease_you_do_not_hold_does_nothing() {
    let (mut sim, o) = two_with_object(calm(), 154);
    let k = key(o, SLOT);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    rep_mut(&mut sim, 1).release_lease(k);
    settle(&mut sim);
    assert!(replica(&sim, 0).holds_lease(&k));
    assert_eq!(replica(&sim, 1).lease_holder(&k), Some(pid(&sim, 0)));
}

fn fast_lease() -> Limits {
    Limits { lease_ttl_ms: 1000, ..Limits::default() }
}

#[test]
fn a_lease_in_use_renews_itself() {
    let mut sim = session_with(2, 155, calm(), Role::Editor, fast_lease(), 0);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    let k = key(o, SLOT);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    events(&mut sim, 0);
    for v in 1..=30u64 {
        set(&mut sim, 0, o, SLOT, u(v)).expect("lease must still be held");
        sim.run(200);
    }
    let ev = events(&mut sim, 0);
    assert!(!has(&ev, |e| matches!(e, DocEvent::LeaseLost(_))), "{ev:?}");
    assert!(replica(&sim, 0).holds_lease(&k));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, SLOT), u(30));
    assert_converged(&sim);
}

#[test]
fn an_idle_lease_lapses_and_the_holder_is_told_once() {
    let mut sim = session_with(2, 156, calm(), Role::Editor, fast_lease(), 0);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    let k = key(o, SLOT);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    events(&mut sim, 0);
    events(&mut sim, 1);
    sim.run(4000);
    let ev = events(&mut sim, 0);
    assert_eq!(count(&ev, |e| *e == DocEvent::LeaseLost(k)), 1, "{ev:?}");
    assert!(!replica(&sim, 0).holds_lease(&k));
    assert_eq!(set(&mut sim, 0, o, SLOT, u(1)), Err(LocalError::LeaseRequired(k)));
    // The other participant sees it free and can take it.
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseChanged(k)));
    assert_eq!(replica(&sim, 1).lease_holder(&k), None);
    rep_mut(&mut sim, 1).acquire_lease(k).unwrap();
    settle(&mut sim);
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseGranted(k)));
}

#[test]
fn disconnecting_frees_the_lease() {
    let (mut sim, o) = two_with_object(calm(), 157);
    let k = key(o, SLOT);
    rep_mut(&mut sim, 0).acquire_lease(k).unwrap();
    settle(&mut sim);
    events(&mut sim, 0);
    events(&mut sim, 1);
    sim.disconnect(0);
    sim.run(200);
    let e0 = events(&mut sim, 0);
    assert!(has(&e0, |e| *e == DocEvent::LeaseLost(k)), "{e0:?}");
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseChanged(k)));
    assert_eq!(replica(&sim, 1).lease_holder(&k), None);
    rep_mut(&mut sim, 1).acquire_lease(k).unwrap();
    sim.run(200);
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::LeaseGranted(k)));
    // After reconnecting, the first client no longer holds anything.
    sim.connect(0);
    settle(&mut sim);
    assert!(!replica(&sim, 0).holds_lease(&k));
    let e = set(&mut sim, 0, o, SLOT, u(3));
    assert!(matches!(e, Err(LocalError::LeaseRequired(_)) | Err(LocalError::Rejected(_))), "{e:?}");
    assert_eq!(replica(&sim, 0).pending_len(), 0);
}

#[test]
fn the_authority_refuses_a_lease_write_without_a_lease() {
    // Hand the client a lease it does not have on the authority by granting it
    // from a forged frame; the authority must still refuse the write.
    let (mut sim, o) = two_with_object(fixed(10), 158);
    let k = key(o, SLOT);
    let p0 = pid(&sim, 0);
    recv_frame(&mut sim, 0, Frame::LeaseGrant { doc: doc_id(), key: k, holder: p0, ttl_ms: 10_000 });
    assert!(replica(&sim, 0).holds_lease(&k));
    let n = set(&mut sim, 0, o, SLOT, u(9)).unwrap();
    settle(&mut sim);
    let ev = events(&mut sim, 0);
    assert!(
        has(&ev, |e| matches!(e, DocEvent::Rejected { n: m, reject } if *m == n && reject.code == RejectCode::LeaseRequired)),
        "{ev:?}"
    );
    assert_eq!(field(&sim, 0, o, SLOT), Some(u(0)));
    assert_converged(&sim);
}

// ---- preflight, limits ------------------------------------------------------

#[test]
fn preflight_refusals_are_local_and_queue_nothing() {
    let (mut sim, o) = two_with_object(calm(), 160);
    let seq0 = host_seq(&sim);
    let r = |code, detail| Err(LocalError::Rejected(Reject::with(code, detail)));
    assert_eq!(set(&mut sim, 0, o, TIER, u(2)), r(RejectCode::HostOnly, TIER as u32));
    assert_eq!(set(&mut sim, 0, o, ADMIN_NOTE, s("x")), r(RejectCode::Unauthorized, ADMIN_NOTE as u32));
    assert_eq!(set(&mut sim, 0, o, PINNED, Value::Bool(true)), r(RejectCode::NotReplicated, PINNED as u32));
    assert_eq!(set(&mut sim, 0, o, 99, u(1)), r(RejectCode::UnknownField, 99));
    let ghost = ObjectId { owner: 1, n: 999 };
    assert_eq!(set(&mut sim, 0, ghost, COLOR, col(0.0, 0.0, 0.0)), Err(LocalError::Rejected(Reject::new(RejectCode::UnknownObject))));
    assert_eq!(set(&mut sim, 0, o, COLOR, Value::Str("x".into())), r(RejectCode::BadValue, COLOR as u32));
    assert_eq!(
        edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: COLOR, items: vec![fl(1.0)] }),
        r(RejectCode::WrongOp, COLOR as u32)
    );
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    settle(&mut sim);
    assert_eq!(host_seq(&sim), seq0);
    assert_eq!(sim.host.metrics().rejected, 0);
}

#[test]
fn creating_with_a_non_default_host_only_field_is_refused_for_an_editor() {
    let mut sim = session(1, 161, calm());
    let o = obj(&sim, 0, 1);
    let op = replica(&sim, 0).doc().create_op(o, &Light { tier: 3, ..Default::default() }).unwrap();
    let e = edit(&mut sim, 0, op);
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::HostOnly && r.detail == TIER as u32), "{e:?}");
    assert!(!replica(&sim, 0).doc().contains(o));
}

#[test]
fn admin_may_write_host_only_and_admin_fields() {
    let mut sim = session_with(2, 162, calm(), Role::Admin, Limits::default(), 0);
    let o = create(&mut sim, 0, 1, &Light { tier: 2, ..Default::default() });
    settle(&mut sim);
    set(&mut sim, 1, o, TIER, u(5)).unwrap();
    set(&mut sim, 1, o, ADMIN_NOTE, s("n")).unwrap();
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, TIER), u(5));
    assert_eq!(host_field(&sim, o, ADMIN_NOTE), s("n"));
    assert_converged(&sim);
}

#[test]
fn viewer_may_write_only_viewer_level_fields() {
    let (mut sim, o) = two_with_object(calm(), 163);
    demote(&mut sim, 1, Role::Viewer);
    assert!(sim.events.iter().any(|(i, e)| *i == 1 && matches!(e, ClientEvent::RoleChanged(Role::Viewer))));
    assert_eq!(sim.clients[1].client.role(), Role::Viewer);
    let e = set(&mut sim, 1, o, COLOR, col(1.0, 0.0, 0.0));
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::Unauthorized), "{e:?}");
    let o2 = obj(&sim, 1, 1);
    let op = replica(&sim, 1).doc().create_op(o2, &Light::default()).unwrap();
    assert!(matches!(edit(&mut sim, 1, op), Err(LocalError::Rejected(r)) if r.code == RejectCode::Unauthorized));
    set(&mut sim, 1, o, VIEWER_NOTE, s("seen")).unwrap();
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, VIEWER_NOTE), s("seen"));
    assert_converged(&sim);
}

fn has_client_event(sim: &Sim, f: impl Fn(&ClientEvent) -> bool) -> bool {
    sim.events.iter().any(|(_, e)| f(e))
}

#[test]
fn role_change_takes_effect_in_the_replica_preflight() {
    let (mut sim, o) = two_with_object(calm(), 164);
    set(&mut sim, 1, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    demote(&mut sim, 1, Role::Viewer);
    let e = set(&mut sim, 1, o, COLOR, col(0.0, 1.0, 0.0));
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::Unauthorized), "{e:?}");
    demote(&mut sim, 1, Role::Editor);
    set(&mut sim, 1, o, COLOR, col(0.0, 0.0, 1.0)).unwrap();
    demote(&mut sim, 1, Role::Admin);
    set(&mut sim, 1, o, TIER, u(1)).unwrap();
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, TIER), u(1));
    assert_converged(&sim);
}

#[test]
fn pending_full_is_refused_without_touching_the_view() {
    let limits = Limits { max_pending: 3, ..Limits::default() };
    let mut sim = session_with(1, 165, calm(), Role::Editor, limits, 0);
    for n in 1..=3 {
        create(&mut sim, 0, n, &Light::default());
    }
    let o4 = obj(&sim, 0, 4);
    let op = replica(&sim, 0).doc().create_op(o4, &Light::default()).unwrap();
    assert_eq!(edit(&mut sim, 0, op.clone()), Err(LocalError::PendingFull));
    assert!(!replica(&sim, 0).doc().contains(o4));
    assert_eq!(replica(&sim, 0).pending_len(), 3);
    settle(&mut sim);
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    edit(&mut sim, 0, op).unwrap();
    settle(&mut sim);
    assert_eq!(replica(&sim, 0).doc().len(), 4);
    assert_converged(&sim);
}

#[test]
fn not_ready_before_the_first_connection() {
    let mut sim = session(1, 166, calm());
    let i = sim.add_client(client("offline", Limits::default()));
    let o = ObjectId { owner: 5, n: 1 };
    assert_eq!(set(&mut sim, i, o, COLOR, col(0.0, 0.0, 0.0)), Err(LocalError::NotReady));
    assert_eq!(rep_mut(&mut sim, i).acquire_lease(key(o, SLOT)), Err(LocalError::NotReady));
    assert_eq!(sim.clients[i].client.participant(), None);
}

#[test]
fn acquire_lease_while_detached_is_not_ready() {
    let (mut sim, o) = two_with_object(calm(), 167);
    sim.disconnect(0);
    assert_eq!(rep_mut(&mut sim, 0).acquire_lease(key(o, SLOT)), Err(LocalError::NotReady));
}

// ---- offline editing and reconnect -------------------------------------------

#[test]
fn offline_edits_grow_pending_then_resend_with_the_same_numbers() {
    let (mut sim, o) = two_with_object(fixed(10), 170);
    sim.disconnect(1);
    let o2 = create(&mut sim, 1, 1, &Light::default());
    set(&mut sim, 1, o, COLOR, col(0.0, 1.0, 0.0)).unwrap();
    set(&mut sim, 1, o2, PEAK, u(5)).unwrap();
    let ids = replica(&sim, 1).pending_ids();
    assert_eq!(ids.len(), 3);
    assert_eq!(field(&sim, 1, o2, PEAK), Some(u(5)));
    // Meanwhile the other client edits.
    set(&mut sim, 0, o, VIEWER_NOTE, s("meanwhile")).unwrap();
    let seq0 = host_seq(&sim);
    sim.run(500);
    assert_eq!(host_seq(&sim), seq0 + 1, "nothing from the offline client");
    assert_eq!(replica(&sim, 1).pending_ids(), ids, "pending survives the outage unchanged");
    events(&mut sim, 1);
    sim.connect(1);
    settle(&mut sim);
    let ev = events(&mut sim, 1);
    let confirmed: Vec<u64> = ev
        .iter()
        .filter_map(|e| if let DocEvent::Confirmed { n, .. } = e { Some(*n) } else { None })
        .collect();
    assert_eq!(confirmed, ids, "every op confirmed exactly once, in order: {ev:?}");
    assert!(!has(&ev, |e| matches!(e, DocEvent::Rejected { .. } | DocEvent::Desync | DocEvent::Superseded { .. })));
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_eq!(host_seq(&sim), seq0 + 4);
    assert_eq!(field(&sim, 0, o2, PEAK), Some(u(5)));
    assert_eq!(field(&sim, 1, o, VIEWER_NOTE), Some(s("meanwhile")));
    assert_converged(&sim);
}

#[test]
fn an_op_accepted_just_before_the_cut_is_confirmed_once_and_applied_once() {
    let (mut sim, _o) = two_with_object(fixed(10), 171);
    let seq0 = host_seq(&sim);
    let o2 = create(&mut sim, 1, 1, &Light::default());
    sim.run(12); // the authority has accepted it; the ack is still on the wire
    assert_eq!(host_seq(&sim), seq0 + 1);
    sim.disconnect(1);
    sim.run(100);
    events(&mut sim, 1);
    sim.connect(1);
    settle(&mut sim);
    let ev = events(&mut sim, 1);
    assert_eq!(count(&ev, |e| matches!(e, DocEvent::Confirmed { n: 1, .. })), 1, "{ev:?}");
    assert!(!has(&ev, |e| matches!(e, DocEvent::Rejected { .. } | DocEvent::Desync | DocEvent::Resynced { .. })), "{ev:?}");
    assert_eq!(host_seq(&sim), seq0 + 1, "the resend must not be applied a second time");
    assert!(replica(&sim, 0).doc().contains(o2));
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_converged(&sim);
}

#[test]
fn a_dead_op_whose_verdict_was_lost_in_the_cut_still_clears() {
    // Client 1's write loses to a delete; the authority's Rejected is lost
    // when the connection drops right after the replica marked the op dead.
    let (mut sim, o) = two_with_object(fixed(10), 172);
    // The delete leaves one ms earlier than the write, so it is sequenced first.
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    sim.run(1);
    set(&mut sim, 1, o, COLOR, col(0.0, 1.0, 0.0)).unwrap();
    // Run until client 1 has processed the delete (op marked dead), then cut.
    let ev = step_until(&mut sim, 1, 200, |e| matches!(e, DocEvent::Superseded { .. }));
    assert!(has(&ev, |e| matches!(e, DocEvent::Superseded { .. })));
    sim.disconnect(1);
    sim.run(100);
    sim.connect(1);
    settle(&mut sim);
    assert_eq!(replica(&sim, 1).pending_len(), 0, "a dead op must not wedge the queue");
    assert!(!replica(&sim, 1).doc().contains(o));
    assert_converged(&sim);
}

#[test]
fn reconnect_after_the_log_was_truncated_falls_back_to_a_snapshot() {
    let limits = Limits { max_log: 4, ..Limits::default() };
    let mut sim = session_with(2, 173, fixed(10), Role::Editor, limits, 0);
    let ob = create(&mut sim, 1, 1, &Light::default());
    sim.run(12); // accepted by the authority, ack lost
    sim.disconnect(1);
    let ob2 = create(&mut sim, 1, 2, &Light::default()); // never sent
    for n in 1..=10 {
        create(&mut sim, 0, n, &Light { peak: n as u32, ..Default::default() });
    }
    sim.run(500);
    events(&mut sim, 1);
    sim.connect(1);
    settle(&mut sim);
    let ev = events(&mut sim, 1);
    assert_eq!(count(&ev, |e| *e == DocEvent::Superseded { n: 1 }), 1, "op already resolved by the snapshot: {ev:?}");
    assert!(!has(&ev, |e| matches!(e, DocEvent::Confirmed { n: 1, .. })), "{ev:?}");
    assert!(has(&ev, |e| matches!(e, DocEvent::Resynced { .. })), "{ev:?}");
    assert!(has(&ev, |e| matches!(e, DocEvent::Confirmed { n: 2, .. })), "later op still goes through: {ev:?}");
    assert!(replica(&sim, 1).doc().contains(ob));
    assert!(replica(&sim, 1).doc().contains(ob2));
    assert!(replica(&sim, 0).doc().contains(ob2));
    assert_eq!(replica(&sim, 1).doc().len(), 12);
    assert_eq!(host_seq(&sim), 1 + 10 + 1);
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_converged(&sim);
}

#[test]
fn snapshot_replays_still_valid_pending_ops_on_top() {
    let limits = Limits { max_log: 2, ..Limits::default() };
    let mut sim = session_with(2, 174, fixed(10), Role::Editor, limits, 0);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    sim.disconnect(1);
    set(&mut sim, 1, o, VIEWER_NOTE, s("offline")).unwrap();
    for k in 0..6 {
        set(&mut sim, 0, o, COLOR, col(k as f64, 0.0, 0.0)).unwrap();
        sim.run(30);
    }
    events(&mut sim, 1);
    sim.connect(1);
    // Right after the snapshot lands the pending op shows on top of it.
    let _ = step_until(&mut sim, 1, 500, |e| matches!(e, DocEvent::Resynced { .. }));
    assert_eq!(field(&sim, 1, o, VIEWER_NOTE), Some(s("offline")));
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(5.0, 0.0, 0.0)));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, VIEWER_NOTE), s("offline"));
    assert_converged(&sim);
}

#[test]
fn a_pending_op_invalidated_by_the_snapshot_is_dropped() {
    let limits = Limits { max_log: 2, ..Limits::default() };
    let mut sim = session_with(2, 175, fixed(10), Role::Editor, limits, 0);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    sim.disconnect(1);
    let n = set(&mut sim, 1, o, VIEWER_NOTE, s("offline")).unwrap();
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    for k in 2..8 {
        create(&mut sim, 0, k, &Light::default());
        sim.run(20);
    }
    events(&mut sim, 1);
    sim.connect(1);
    settle(&mut sim);
    let ev = events(&mut sim, 1);
    assert!(has(&ev, |e| *e == DocEvent::Superseded { n }), "{ev:?}");
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert!(!replica(&sim, 1).doc().contains(o));
    assert_converged(&sim);
}

#[test]
fn restarted_authority_makes_clients_report_term_changed_and_rejoin_by_snapshot() {
    let (mut sim, o) = two_with_object(fixed(10), 176);
    sim.disconnect(1);
    create(&mut sim, 1, 1, &Light::default());
    create(&mut sim, 1, 2, &Light::default());
    assert_eq!(replica(&sim, 1).pending_len(), 2);
    let new_host = restarted_host(&sim.host, 2);
    sim.host = new_host;
    sim.disconnect(0);
    // The resume tokens mean nothing to the new authority: refused, then a fresh join.
    sim.connect(0);
    sim.connect(1);
    settle(&mut sim);
    assert!(has_client_event(&sim, |e| matches!(e, ClientEvent::Refused { reason: RefuseReason::BadResume, .. })));
    events(&mut sim, 0);
    events(&mut sim, 1);
    sim.connect(0);
    sim.connect(1);
    settle(&mut sim);
    let e1 = events(&mut sim, 1);
    let e0 = events(&mut sim, 0);
    assert!(has(&e1, |e| *e == DocEvent::TermChanged { dropped: 2 }), "{e1:?}");
    assert!(has(&e0, |e| *e == DocEvent::TermChanged { dropped: 0 }), "{e0:?}");
    assert!(has(&e1, |e| matches!(e, DocEvent::Resynced { .. })), "{e1:?}");
    assert!(has(&e0, |e| matches!(e, DocEvent::Resynced { .. })), "{e0:?}");
    assert_eq!(sim.host.term(), 2);
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert!(replica(&sim, 1).doc().contains(o));
    assert_eq!(replica(&sim, 1).doc().len(), 1, "unconfirmed offline ops died with the old authority");
    assert_converged(&sim);
}

#[test]
fn edits_after_an_authority_restart_work_normally() {
    let (mut sim, o) = two_with_object(fixed(10), 177);
    let new_host = restarted_host(&sim.host, 2);
    sim.host = new_host;
    for i in 0..2 {
        sim.disconnect(i);
        sim.connect(i);
    }
    settle(&mut sim);
    for i in 0..2 {
        sim.connect(i);
    }
    settle(&mut sim);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    assert_converged(&sim);
}

// ---- sequence gaps, duplicates, digests ----------------------------------------

fn fake_accepted(o: ObjectId, seq: u64) -> Frame {
    Frame::Accepted { doc: doc_id(), seq, from: 0, n: 0, op: StateOp::set(o, COLOR, col(9.0, 9.0, 9.0)).to_bytes() }
}

#[test]
fn a_sequence_gap_makes_the_replica_ask_for_a_resync() {
    // Frame-level: after a gap the replica must put a Resync on the wire.
    let mut r = lone_replica(1, Role::Editor, new_doc(), Limits::default());
    let o = ObjectId { owner: 2, n: 1 };
    let f = Frame::Accepted { doc: doc_id(), seq: 2, from: 2, n: 1, op: StateOp::set(o, COLOR, col(0.0, 0.0, 0.0)).to_bytes() };
    r.on_frame(f, 1);
    let out = r.drain_out(2);
    assert!(out.iter().any(|f| matches!(f, Frame::Resync { .. })), "a gap must produce a Resync frame, got {out:?}");
}

#[test]
fn a_sequence_gap_recovers_through_the_simulated_network() {
    let (mut sim, o) = two_with_object(fixed(10), 180);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    settle(&mut sim);
    events(&mut sim, 1);
    let applied = replica(&sim, 1).applied_seq();
    recv_frame(&mut sim, 1, fake_accepted(o, applied + 2));
    assert!(replica(&sim, 1).is_syncing());
    sim.run(500);
    let ev = events(&mut sim, 1);
    assert!(has(&ev, |e| matches!(e, DocEvent::Resynced { .. })), "{ev:?}");
    assert!(replica(&sim, 1).is_live());
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(1.0, 0.0, 0.0)), "the forged op never applied");
    // And it keeps working afterwards.
    set(&mut sim, 0, o, COLOR, col(0.0, 1.0, 0.0)).unwrap();
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(0.0, 1.0, 0.0)));
    assert_converged(&sim);
}

#[test]
fn a_duplicate_accepted_is_ignored() {
    let (mut sim, o) = two_with_object(fixed(10), 181);
    let c = replica(&sim, 1).doc().create_op(obj(&sim, 0, 5), &Light::default()).unwrap();
    edit(&mut sim, 0, c.clone()).unwrap();
    settle(&mut sim);
    events(&mut sim, 1);
    let seq = replica(&sim, 1).applied_seq();
    let p0 = pid(&sim, 0);
    // Replay of the create (would be `Exists` if applied twice) and of an old seq.
    recv_frame(&mut sim, 1, Frame::Accepted { doc: doc_id(), seq, from: p0, n: 2, op: c.to_bytes() });
    recv_frame(&mut sim, 1, Frame::Accepted { doc: doc_id(), seq: 1, from: p0, n: 1, op: c.to_bytes() });
    assert_eq!(replica(&sim, 1).applied_seq(), seq);
    assert!(replica(&sim, 1).is_live());
    assert!(events(&mut sim, 1).is_empty());
    let _ = o;
    assert_converged(&sim);
}

#[test]
fn a_digest_mismatch_reports_desync_and_asks_for_a_resync() {
    let mut r = lone_replica(1, Role::Editor, new_doc(), Limits::default());
    r.on_frame(Frame::Digest { doc: doc_id(), seq: 0, hash: r.doc().digest() ^ 1 }, 1);
    assert!(r.take_events().contains(&DocEvent::Desync));
    let out = r.drain_out(2);
    assert!(out.iter().any(|f| matches!(f, Frame::Resync { .. })), "desync must put a Resync on the wire: {out:?}");
}

#[test]
fn a_digest_mismatch_recovers_through_the_simulated_network() {
    let (mut sim, o) = two_with_object(fixed(10), 182);
    settle(&mut sim);
    events(&mut sim, 1);
    let seq = replica(&sim, 1).applied_seq();
    let h = digest_of(&sim, 1);
    recv_frame(&mut sim, 1, Frame::Digest { doc: doc_id(), seq, hash: h ^ 0xFF });
    sim.run(500);
    let ev = events(&mut sim, 1);
    assert!(has(&ev, |e| *e == DocEvent::Desync), "{ev:?}");
    assert!(has(&ev, |e| matches!(e, DocEvent::Resynced { .. })), "{ev:?}");
    assert!(replica(&sim, 1).is_live());
    set(&mut sim, 0, o, COLOR, col(0.0, 0.0, 1.0)).unwrap();
    settle(&mut sim);
    assert_converged(&sim);
}

#[test]
fn a_matching_digest_is_silent() {
    let (mut sim, _o) = two_with_object(fixed(10), 183);
    events(&mut sim, 1);
    let seq = replica(&sim, 1).applied_seq();
    let h = digest_of(&sim, 1);
    recv_frame(&mut sim, 1, Frame::Digest { doc: doc_id(), seq, hash: h });
    assert!(events(&mut sim, 1).is_empty());
}

#[test]
fn digest_is_ignored_while_ops_are_pending() {
    let (mut sim, o) = two_with_object(fixed(10), 184);
    events(&mut sim, 1);
    set(&mut sim, 1, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    let seq = replica(&sim, 1).applied_seq();
    recv_frame(&mut sim, 1, Frame::Digest { doc: doc_id(), seq, hash: 0xBAD });
    assert!(!has(&events(&mut sim, 1), |e| *e == DocEvent::Desync));
    assert!(replica(&sim, 1).is_live());
    settle(&mut sim);
    assert_converged(&sim);
}

#[test]
fn digest_for_a_different_seq_is_ignored() {
    let (mut sim, _o) = two_with_object(fixed(10), 185);
    events(&mut sim, 1);
    let seq = replica(&sim, 1).applied_seq();
    recv_frame(&mut sim, 1, Frame::Digest { doc: doc_id(), seq: seq + 5, hash: 0xBAD });
    recv_frame(&mut sim, 1, Frame::Digest { doc: doc_id(), seq: 0, hash: 0xBAD });
    assert!(events(&mut sim, 1).is_empty());
}

#[test]
fn periodic_host_digests_never_cause_desync_in_a_healthy_session() {
    let mut sim = session_with(3, 186, calm(), Role::Editor, Limits::default(), 2);
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    for k in 0..40u64 {
        let i = (k % 3) as usize;
        set(&mut sim, i, o, COLOR, col(k as f64, 0.0, 0.0)).unwrap();
        edit(&mut sim, i, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s(&format!("t{k}"))] }).unwrap();
        sim.run(7);
    }
    settle(&mut sim);
    for i in 0..3 {
        assert!(!has(&events(&mut sim, i), |e| *e == DocEvent::Desync), "client {i}");
    }
    assert_converged(&sim);
}

// ---- merge kinds -------------------------------------------------------------

#[test]
fn concurrent_set_adds_both_survive_and_are_sorted() {
    let (mut sim, o) = two_with_object(calm(), 190);
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("x")] }).unwrap();
    edit(&mut sim, 1, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("y")] }).unwrap();
    assert_eq!(field(&sim, 0, o, TAGS), Some(Value::List(vec![s("x")])));
    assert_eq!(field(&sim, 1, o, TAGS), Some(Value::List(vec![s("y")])));
    settle(&mut sim);
    for i in 0..2 {
        assert_eq!(field(&sim, i, o, TAGS), Some(Value::List(vec![s("x"), s("y")])), "client {i}");
    }
    assert_converged(&sim);
}

#[test]
fn set_adds_commute_in_either_authority_order() {
    for seed in 0..20 {
        let (mut sim, o) = two_with_object(calm(), 191 + seed);
        for k in 0..4 {
            edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s(&format!("a{k}"))] }).unwrap();
            edit(&mut sim, 1, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s(&format!("b{k}"))] }).unwrap();
            sim.run(3);
        }
        settle(&mut sim);
        assert_converged(&sim);
        match field(&sim, 0, o, TAGS) {
            Some(Value::List(l)) => assert_eq!(l.len(), 8, "seed {seed}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn set_add_is_idempotent_and_remove_of_an_absent_item_is_a_no_op() {
    let (mut sim, o) = two_with_object(calm(), 192);
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("t"), s("t")] }).unwrap();
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("t")] }).unwrap();
    edit(&mut sim, 0, StateOp::SetRemove { obj: o, field: TAGS, items: vec![s("zzz")] }).unwrap();
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, TAGS), Some(Value::List(vec![s("t")])));
    assert_converged(&sim);
}

#[test]
fn concurrent_add_and_remove_of_different_items_both_apply() {
    let (mut sim, o) = two_with_object(fixed(10), 193);
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("keep"), s("drop")] }).unwrap();
    settle(&mut sim);
    edit(&mut sim, 0, StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("new")] }).unwrap();
    edit(&mut sim, 1, StateOp::SetRemove { obj: o, field: TAGS, items: vec![s("drop")] }).unwrap();
    settle(&mut sim);
    for i in 0..2 {
        // Items sort by their encoded bytes (length first), so "new" precedes "keep".
        assert_eq!(field(&sim, i, o, TAGS), Some(Value::List(vec![s("new"), s("keep")])), "client {i}");
    }
    assert_converged(&sim);
}

#[test]
fn a_set_op_on_a_set_union_field_is_a_wrong_op() {
    let (mut sim, o) = two_with_object(calm(), 194);
    // SetAdd and SetRemove require the SetUnion merge.
    for op in [
        StateOp::SetAdd { obj: o, field: LABEL, items: vec![s("a")] },
        StateOp::SetRemove { obj: o, field: PEAK, items: vec![u(1)] },
    ] {
        let e = edit(&mut sim, 0, op);
        assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::WrongOp), "{e:?}");
    }
    assert_eq!(replica(&sim, 0).pending_len(), 0);
}

#[test]
fn custom_max_merge_converges_to_the_larger_value() {
    for seed in 0..10 {
        let (mut sim, o) = two_with_object(calm(), 200 + seed);
        set(&mut sim, 0, o, PEAK, u(5)).unwrap();
        set(&mut sim, 1, o, PEAK, u(9)).unwrap();
        settle(&mut sim);
        assert_eq!(host_field(&sim, o, PEAK), u(9), "seed {seed}");
        assert_eq!(field(&sim, 0, o, PEAK), Some(u(9)));
        assert_eq!(field(&sim, 1, o, PEAK), Some(u(9)));
        assert_converged(&sim);
    }
}

#[test]
fn custom_max_merge_ignores_a_lower_later_write() {
    let (mut sim, o) = two_with_object(fixed(10), 210);
    set(&mut sim, 0, o, PEAK, u(9)).unwrap();
    settle(&mut sim);
    set(&mut sim, 1, o, PEAK, u(3)).unwrap();
    assert_eq!(field(&sim, 1, o, PEAK), Some(u(9)));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, PEAK), u(9));
    assert_converged(&sim);
}

#[test]
fn custom_max_merge_survives_remote_replay_under_a_pending_local_write() {
    let (mut sim, o) = two_with_object(fixed(10), 211);
    set(&mut sim, 1, o, PEAK, u(4)).unwrap();
    sim.run(1);
    set(&mut sim, 0, o, PEAK, u(7)).unwrap();
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, PEAK), u(7));
    assert_converged(&sim);
}

// ---- presence ----------------------------------------------------------------

fn presence_of(sim: &Sim, i: usize, from: u32) -> Option<Presence> {
    replica(sim, i).presences().find(|(p, _)| *p == from).map(|(_, p)| p.clone())
}
fn pframe(from: u32, counter: u64, p: &Presence) -> Frame {
    Frame::Presence { doc: doc_id(), from, counter, data: p.to_bytes() }
}
fn pc(color: u32) -> Presence {
    Presence { color, active: true, ..Default::default() }
}

#[test]
fn presence_latest_counter_wins_and_stale_is_ignored() {
    let (mut sim, _o) = two_with_object(fixed(10), 220);
    events(&mut sim, 1);
    recv_frame(&mut sim, 1, pframe(77, 5, &pc(1)));
    assert_eq!(presence_of(&sim, 1, 77).unwrap().color, 1);
    recv_frame(&mut sim, 1, pframe(77, 3, &pc(2))); // reordered, older
    assert_eq!(presence_of(&sim, 1, 77).unwrap().color, 1);
    recv_frame(&mut sim, 1, pframe(77, 5, &pc(3))); // duplicate counter
    assert_eq!(presence_of(&sim, 1, 77).unwrap().color, 1);
    recv_frame(&mut sim, 1, pframe(77, 7, &pc(4)));
    assert_eq!(presence_of(&sim, 1, 77).unwrap().color, 4);
    let ev = events(&mut sim, 1);
    assert_eq!(count(&ev, |e| *e == DocEvent::PresenceChanged(77)), 2, "{ev:?}");
}

#[test]
fn presence_expires_after_the_ttl_unless_refreshed() {
    let (mut sim, _o) = two_with_object(fixed(10), 221);
    events(&mut sim, 1);
    recv_frame(&mut sim, 1, pframe(77, 1, &pc(1)));
    recv_frame(&mut sim, 1, pframe(78, 1, &pc(2)));
    sim.run(3000);
    recv_frame(&mut sim, 1, pframe(78, 2, &pc(2))); // 78 refreshed, 77 not
    sim.run(2100);
    assert!(presence_of(&sim, 1, 77).is_none(), "77 expired");
    assert!(presence_of(&sim, 1, 78).is_some(), "78 still fresh");
    let ev = events(&mut sim, 1);
    assert!(has(&ev, |e| *e == DocEvent::PresenceChanged(77)));
    sim.run(3500);
    assert!(presence_of(&sim, 1, 78).is_none());
}

#[test]
fn empty_presence_payload_removes_the_participant() {
    let (mut sim, _o) = two_with_object(fixed(10), 222);
    recv_frame(&mut sim, 1, pframe(77, 1, &pc(1)));
    events(&mut sim, 1);
    recv_frame(&mut sim, 1, Frame::Presence { doc: doc_id(), from: 77, counter: u64::MAX, data: Vec::new() });
    assert!(presence_of(&sim, 1, 77).is_none());
    assert_eq!(events(&mut sim, 1), vec![DocEvent::PresenceChanged(77)]);
    // Removing someone unknown is silent.
    recv_frame(&mut sim, 1, Frame::Presence { doc: doc_id(), from: 78, counter: 1, data: Vec::new() });
    assert!(events(&mut sim, 1).is_empty());
}

#[test]
fn leaving_participants_presence_is_removed_for_others() {
    let (mut sim, _o) = two_with_object(fixed(10), 223);
    rep_mut(&mut sim, 0).set_presence(pc(5));
    sim.run(100);
    let p0 = pid(&sim, 0);
    assert!(presence_of(&sim, 1, p0).is_some());
    events(&mut sim, 1);
    sim.disconnect(0);
    sim.run(100);
    assert!(presence_of(&sim, 1, p0).is_none());
    assert!(has(&events(&mut sim, 1), |e| *e == DocEvent::PresenceChanged(p0)));
}

#[test]
fn own_presence_is_never_echoed() {
    let (mut sim, _o) = two_with_object(fixed(10), 224);
    let p0 = pid(&sim, 0);
    recv_frame(&mut sim, 0, pframe(p0, 1, &pc(9)));
    assert!(presence_of(&sim, 0, p0).is_none());
    rep_mut(&mut sim, 0).set_presence(pc(5));
    sim.run(200);
    assert_eq!(replica(&sim, 0).presences().count(), 0);
    assert_eq!(replica(&sim, 1).presences().count(), 1);
}

#[test]
fn selection_focus_caret_and_pointer_round_trip() {
    let (mut sim, o) = two_with_object(fixed(10), 225);
    let o2 = ObjectId { owner: 3, n: 4 };
    let p = Presence {
        color: 0x00FF_8800,
        pointer: Some([1.5, -2.0, 3.25]),
        selection: vec![o, o2],
        focus: Some(key(o, LABEL)),
        caret: Some((2, 5)),
        active: true,
        look: Some([0.5, -0.25]),
        name: "Ana".to_string(),
    };
    rep_mut(&mut sim, 0).set_presence(p.clone());
    sim.run(100);
    let p0 = pid(&sim, 0);
    assert_eq!(presence_of(&sim, 1, p0), Some(p));
}

#[test]
fn presence_updates_are_rate_limited_but_the_latest_is_delivered() {
    let (mut sim, _o) = two_with_object(fixed(10), 226);
    let p0 = pid(&sim, 0);
    rep_mut(&mut sim, 0).set_presence(pc(1));
    sim.run(1);
    rep_mut(&mut sim, 0).set_presence(pc(2)); // inside the gap: held
    sim.run(2);
    rep_mut(&mut sim, 0).set_presence(pc(3));
    sim.run(200);
    assert_eq!(presence_of(&sim, 1, p0).unwrap().color, 3);
    let ev = events(&mut sim, 1);
    assert!(count(&ev, |e| *e == DocEvent::PresenceChanged(p0)) <= 2, "{ev:?}");
}

#[test]
fn oversized_selection_is_truncated_on_the_wire() {
    let (mut sim, o) = two_with_object(fixed(10), 227);
    let p = Presence { selection: vec![o; 100], active: true, ..Default::default() };
    rep_mut(&mut sim, 0).set_presence(p);
    sim.run(100);
    let p0 = pid(&sim, 0);
    assert_eq!(presence_of(&sim, 1, p0).unwrap().selection.len(), collab::presence::MAX_SELECTION);
}

#[test]
fn malformed_presence_payloads_are_ignored() {
    let (mut sim, _o) = two_with_object(fixed(10), 228);
    events(&mut sim, 1);
    // NaN pointer.
    let nan = Presence { pointer: Some([f32::NAN, 0.0, 0.0]), ..Default::default() };
    recv_frame(&mut sim, 1, pframe(77, 1, &nan));
    // Selection count far above the maximum.
    let mut w = Writer::new();
    w.u32(0);
    w.bool(false);
    w.u32(100_000);
    recv_frame(&mut sim, 1, Frame::Presence { doc: doc_id(), from: 78, counter: 1, data: w.finish() });
    // Garbage and truncated payloads.
    recv_frame(&mut sim, 1, Frame::Presence { doc: doc_id(), from: 79, counter: 1, data: vec![0xFF; 7] });
    // Trailing bytes after a valid payload.
    let mut ok = pc(1).to_bytes();
    ok.push(0);
    recv_frame(&mut sim, 1, Frame::Presence { doc: doc_id(), from: 80, counter: 1, data: ok });
    assert_eq!(replica(&sim, 1).presences().count(), 0);
    assert!(!has(&events(&mut sim, 1), |e| matches!(e, DocEvent::PresenceChanged(_))));
}

#[test]
fn presence_above_the_size_limit_is_a_protocol_error_not_state() {
    let (mut sim, _o) = two_with_object(fixed(10), 229);
    events(&mut sim, 1);
    let big = vec![1u8; Limits::default().max_presence + 1];
    recv_frame(&mut sim, 1, Frame::Presence { doc: doc_id(), from: 77, counter: 1, data: big });
    assert_eq!(replica(&sim, 1).presences().count(), 0);
    assert!(has_client_event(&sim, |e| matches!(e, ClientEvent::ProtocolError(_))));
}

#[test]
fn presence_never_changes_document_state() {
    let (mut sim, o) = two_with_object(fixed(10), 230);
    let (seq0, d0) = (host_seq(&sim), host_digest(&sim));
    for k in 0..30u32 {
        rep_mut(&mut sim, 0).set_presence(Presence { color: k, selection: vec![o], ..Default::default() });
        sim.run(20);
    }
    assert_eq!((host_seq(&sim), host_digest(&sim)), (seq0, d0));
    assert_eq!(replica(&sim, 1).pending_len(), 0);
    assert_converged(&sim);
}

#[test]
fn presence_for_another_document_is_not_mixed_in() {
    let (mut sim, _o) = two_with_object(fixed(10), 231);
    let b = add_second_doc(&mut sim);
    recv_frame(&mut sim, 1, Frame::Presence { doc: b.clone(), from: 77, counter: 1, data: pc(1).to_bytes() });
    assert_eq!(replica(&sim, 1).presences().count(), 0);
    assert_eq!(rep_b(&sim, 1, &b).presences().count(), 1);
}

// ---- multiple documents ------------------------------------------------------

#[test]
fn documents_have_independent_sequences_and_edits_never_cross() {
    let (mut sim, o) = two_with_object(fixed(10), 240);
    let b = add_second_doc(&mut sim);
    assert_eq!(host_seq_of(&sim, &b), 0);
    let ob = create_b(&mut sim, 0, &b, 7);
    settle(&mut sim);
    assert_eq!(host_seq_of(&sim, &b), 1);
    assert_eq!(host_seq(&sim), 1, "doc a untouched");
    assert!(rep_b(&sim, 1, &b).doc().contains(ob));
    assert!(!replica(&sim, 1).doc().contains(ob));
    assert!(!rep_b(&sim, 1, &b).doc().contains(o));
    set(&mut sim, 1, o, COLOR, col(1.0, 1.0, 1.0)).unwrap();
    settle(&mut sim);
    assert_eq!(host_seq(&sim), 2);
    assert_eq!(host_seq_of(&sim, &b), 1);
    assert_converged(&sim);
    sim.check_converged(&b).unwrap();
}

#[test]
fn each_document_keeps_its_own_ordering_and_pending() {
    let (mut sim, o) = two_with_object(fixed(10), 241);
    let b = add_second_doc(&mut sim);
    let ob = create_b(&mut sim, 0, &b, 3);
    settle(&mut sim);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    edit_b(&mut sim, 0, &b, StateOp::set(ob, COLOR, col(0.0, 1.0, 0.0))).unwrap();
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    assert_eq!(rep_b(&sim, 0, &b).pending_len(), 1);
    settle(&mut sim);
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    assert_eq!(rep_b(&sim, 0, &b).pending_len(), 0);
    assert_eq!(rep_b(&sim, 1, &b).doc().field(ob, COLOR), Some(&col(0.0, 1.0, 0.0)));
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    assert_converged(&sim);
    sim.check_converged(&b).unwrap();
}

#[test]
fn a_snapshot_for_one_document_does_not_disturb_the_other() {
    let limits = Limits { max_log: 3, ..Limits::default() };
    let mut sim = session_with(2, 242, fixed(10), Role::Editor, limits, 0);
    let b = add_second_doc(&mut sim);
    let o = create(&mut sim, 0, 1, &Light::default());
    let ob = create_b(&mut sim, 0, &b, 1);
    settle(&mut sim);
    sim.disconnect(1);
    for k in 2..10 {
        create(&mut sim, 0, k, &Light::default()); // doc a outruns the log
    }
    create_b(&mut sim, 0, &b, 2); // doc b stays inside it
    sim.run(500);
    // Client 1 has an unsent offline edit in doc b.
    edit_b(&mut sim, 1, &b, StateOp::set(ob, COLOR, col(0.0, 0.0, 1.0))).unwrap();
    events(&mut sim, 1);
    sim.connect(1);
    settle(&mut sim);
    let mut got_a = false;
    let mut got_b = false;
    for (i, e) in sim.events.iter() {
        if *i != 1 {
            continue;
        }
        if let ClientEvent::Doc(d, DocEvent::Resynced { .. }) = e {
            got_a |= *d == doc_id();
            got_b |= *d == b;
        }
    }
    assert!(got_a, "doc a needed a snapshot");
    assert!(!got_b, "doc b caught up from the log");
    assert!(replica(&sim, 1).doc().contains(o));
    assert_eq!(rep_b(&sim, 1, &b).doc().field(ob, COLOR), Some(&col(0.0, 0.0, 1.0)));
    assert_converged(&sim);
    sim.check_converged(&b).unwrap();
}

#[test]
fn leaving_one_document_keeps_the_other() {
    let (mut sim, o) = two_with_object(fixed(10), 243);
    let b = add_second_doc(&mut sim);
    sim.clients[1].client.remove_doc(&b);
    assert!(sim.clients[1].client.doc::<StateDoc>(&b).is_none());
    assert_eq!(sim.clients[1].client.doc_ids(), vec![doc_id()]);
    sim.run(100);
    create_b(&mut sim, 0, &b, 1);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(1.0, 0.0, 0.0)));
    assert_converged(&sim);
    // Rejoining gets the whole current state.
    sim.clients[1].client.add_doc(b.clone(), new_doc());
    settle(&mut sim);
    assert_eq!(rep_b(&sim, 1, &b).doc().len(), 1);
    sim.check_converged(&b).unwrap();
}

#[test]
fn removing_a_document_clears_the_leavers_presence_for_others_only_in_that_document() {
    let (mut sim, _o) = two_with_object(fixed(10), 244);
    let b = add_second_doc(&mut sim);
    let p1 = pid(&sim, 1);
    sim.clients[1].client.doc_mut::<StateDoc>(&b).unwrap().set_presence(pc(1));
    rep_mut(&mut sim, 1).set_presence(pc(2));
    sim.run(100);
    assert!(rep_b(&sim, 0, &b).presences().any(|(p, _)| p == p1));
    assert!(replica(&sim, 0).presences().any(|(p, _)| p == p1));
    sim.clients[1].client.remove_doc(&b);
    sim.run(100);
    assert!(!rep_b(&sim, 0, &b).presences().any(|(p, _)| p == p1));
    assert!(replica(&sim, 0).presences().any(|(p, _)| p == p1));
}

#[test]
fn a_document_the_authority_does_not_have_is_reported_unavailable() {
    let (mut sim, _o) = two_with_object(fixed(10), 245);
    let ghost = DocumentId::new("level", "maps/nowhere.level").unwrap();
    sim.clients[0].client.add_doc(ghost.clone(), new_doc());
    sim.run(100);
    assert!(sim.events.iter().any(|(i, e)| *i == 0 && *e == ClientEvent::DocUnavailable(ghost.clone())));
}

#[test]
fn a_second_document_added_mid_session_still_detects_an_authority_restart() {
    let (mut sim, _o) = two_with_object(fixed(10), 246);
    let b = add_second_doc(&mut sim);
    create_b(&mut sim, 0, &b, 1);
    settle(&mut sim);
    sim.disconnect(1);
    let ob2 = create_b(&mut sim, 1, &b, 2);
    // Restart: only doc a is carried over; b is fresh and empty on the new authority.
    let mut nh = restarted_host(&sim.host, 2);
    nh.add_doc(b.clone(), new_doc()).unwrap();
    sim.host = nh;
    sim.disconnect(0);
    sim.connect(0);
    sim.connect(1);
    settle(&mut sim);
    sim.connect(0);
    sim.connect(1);
    settle(&mut sim);
    let got = sim.events.iter().any(|(i, e)| *i == 1 && matches!(e, ClientEvent::Doc(d, DocEvent::TermChanged { dropped: 1 }) if *d == b));
    assert!(got, "doc b must notice the new term and drop its unconfirmed op");
    assert!(!rep_b(&sim, 1, &b).doc().contains(ob2));
    sim.check_converged(&b).unwrap();
}

// ---- local_applied and misc ----------------------------------------------------

/// A doc with one object `o` (owner 1) at its defaults.
fn doc_with_object() -> (StateDoc, ObjectId) {
    let mut d = new_doc();
    let o = ObjectId { owner: 1, n: 1 };
    let op = d.create_op(o, &Light::default()).unwrap();
    d.apply(&op, Actor { id: ParticipantId(1), role: Role::Editor }, Origin::Local).unwrap();
    (d, o)
}
fn me() -> Actor {
    Actor { id: ParticipantId(1), role: Role::Editor }
}

#[test]
fn local_applied_queues_an_already_applied_op_and_sends_it() {
    let (mut d, o) = doc_with_object();
    let op = StateOp::set(o, COLOR, col(1.0, 0.0, 0.0));
    let undo = d.apply(&op, me(), Origin::Local).unwrap(); // the application wrote straight to the doc
    let mut r = lone_replica(1, Role::Editor, d, Limits::default());
    let n = r.local_applied(op.clone(), undo, 5).unwrap();
    assert_eq!(r.pending_len(), 1);
    assert!(r.is_field_pending(&key(o, COLOR)));
    let out = r.drain_out(6);
    assert_eq!(out.iter().filter(|f| matches!(f, Frame::Submit { .. })).count(), 1);
    match &out[0] {
        Frame::Submit { n: m, op: bytes, .. } => {
            assert_eq!(*m, n);
            assert_eq!(StateOp::from_bytes(bytes, Limits::default()).unwrap(), op);
        }
        f => panic!("{f:?}"),
    }
    // The authority confirms: no re-apply, the view is unchanged.
    let d1 = r.doc().digest();
    r.on_frame(Frame::Accepted { doc: doc_id(), seq: 1, from: 1, n, op: op.to_bytes() }, 7);
    assert_eq!(r.pending_len(), 0);
    assert_eq!(r.doc().digest(), d1);
    assert!(r.take_events().contains(&DocEvent::Confirmed { n, seq: 1 }));
}

#[test]
fn local_applied_reverts_with_the_supplied_undo_when_the_authority_refuses() {
    let (mut d, o) = doc_with_object();
    let d_before = d.digest();
    let op = StateOp::set(o, COLOR, col(1.0, 0.0, 0.0));
    let undo = d.apply(&op, me(), Origin::Local).unwrap();
    let mut r = lone_replica(1, Role::Editor, d, Limits::default());
    let n = r.local_applied(op, undo, 5).unwrap();
    assert_ne!(r.doc().digest(), d_before);
    r.drain_out(6);
    r.on_frame(Frame::Rejected { doc: doc_id(), n, reject: Reject::new(RejectCode::Stale) }, 8);
    assert_eq!(r.doc().digest(), d_before, "undo restores the exact state");
    assert_eq!(r.pending_len(), 0);
    assert!(r.take_events().contains(&DocEvent::Rejected { n, reject: Reject::new(RejectCode::Stale) }));
}

#[test]
fn local_applied_reverts_when_preflight_refuses() {
    let (mut d, o) = doc_with_object();
    let d0 = d.digest();
    let op = StateOp::set(o, PINNED, Value::Bool(true)); // presence-only: never an op
    let undo = d.apply(&op, me(), Origin::Local).unwrap();
    assert_ne!(d.digest(), d0);
    let mut r = lone_replica(1, Role::Editor, d, Limits::default());
    assert!(matches!(r.local_applied(op, undo, 1), Err(LocalError::Rejected(x)) if x.code == RejectCode::NotReplicated));
    assert_eq!(r.doc().digest(), d0);
    assert_eq!(r.pending_len(), 0);
}

#[test]
fn local_applied_reverts_when_pending_is_full() {
    let (mut d, o) = doc_with_object();
    let limits = Limits { max_pending: 1, ..Limits::default() };
    let op1 = StateOp::set(o, COLOR, col(1.0, 0.0, 0.0));
    let op2 = StateOp::set(o, VIEWER_NOTE, s("n"));
    let u1 = d.apply(&op1, me(), Origin::Local).unwrap();
    let u2 = d.apply(&op2, me(), Origin::Local).unwrap();
    let mut r = lone_replica(1, Role::Editor, d, limits);
    r.local_applied(op1, u1, 1).unwrap();
    assert_eq!(r.local_applied(op2, u2, 2), Err(LocalError::PendingFull));
    assert_eq!(r.doc().field(o, VIEWER_NOTE), Some(&s("")), "the refused effect was rolled back");
    assert_eq!(r.doc().field(o, COLOR), Some(&col(1.0, 0.0, 0.0)), "the queued one stays");
    assert_eq!(r.pending_len(), 1);
}

#[test]
fn local_applied_without_an_identity_reverts_the_applied_effect() {
    let (mut d, o) = doc_with_object();
    let d0 = d.digest();
    let op = StateOp::set(o, COLOR, col(1.0, 0.0, 0.0));
    let undo = d.apply(&op, me(), Origin::Local).unwrap();
    let mut r = DocReplica::new(doc_id(), d, Limits::default()); // never welcomed
    assert_eq!(r.local_applied(op, undo, 1), Err(LocalError::NotReady));
    assert_eq!(r.doc().digest(), d0, "a refused local_applied must not leave the effect behind");
}

#[test]
fn is_field_pending_tracks_each_field_separately() {
    let (mut sim, o) = two_with_object(fixed(10), 250);
    assert!(!replica(&sim, 0).is_field_pending(&key(o, COLOR)));
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    assert!(replica(&sim, 0).is_field_pending(&key(o, COLOR)));
    assert!(!replica(&sim, 0).is_field_pending(&key(o, VIEWER_NOTE)));
    assert!(!replica(&sim, 1).is_field_pending(&key(o, COLOR)));
    settle(&mut sim);
    assert!(!replica(&sim, 0).is_field_pending(&key(o, COLOR)));
}

#[test]
fn batch_ops_apply_atomically_and_roll_back_together() {
    let (mut sim, o) = two_with_object(fixed(10), 251);
    let batch = StateOp::Batch(vec![StateOp::set(o, COLOR, col(1.0, 0.0, 0.0)), StateOp::set(o, VIEWER_NOTE, s("b"))]);
    edit(&mut sim, 0, batch).unwrap();
    assert_eq!(replica(&sim, 0).pending_len(), 1);
    settle(&mut sim);
    assert_eq!(field(&sim, 1, o, VIEWER_NOTE), Some(s("b")));
    // A batch whose second member is invalid changes nothing.
    let d0 = digest_of(&sim, 0);
    let bad = StateOp::Batch(vec![StateOp::set(o, COLOR, col(0.0, 1.0, 0.0)), StateOp::set(o, COLOR, Value::Bool(true))]);
    assert!(edit(&mut sim, 0, bad).is_err());
    assert_eq!(digest_of(&sim, 0), d0);
    assert_eq!(replica(&sim, 0).pending_len(), 0);
    // A batch touching a field the role may not write is refused whole.
    let mixed = StateOp::Batch(vec![StateOp::set(o, COLOR, col(0.0, 1.0, 0.0)), StateOp::set(o, TIER, u(1))]);
    assert!(matches!(edit(&mut sim, 0, mixed), Err(LocalError::Rejected(r)) if r.code == RejectCode::HostOnly));
    assert_eq!(digest_of(&sim, 0), d0);
}

#[test]
fn delete_then_remote_set_on_the_same_object_converges() {
    let (mut sim, o) = two_with_object(calm(), 252);
    edit(&mut sim, 0, StateOp::Delete { obj: o }).unwrap();
    set(&mut sim, 1, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    settle(&mut sim);
    assert_converged(&sim);
}

#[test]
fn create_of_an_existing_id_is_rejected_and_rolled_back() {
    let (mut sim, o) = two_with_object(fixed(10), 253);
    // Client 1 forges ownership by being the owner of nothing: use client 0's own id again.
    let op = replica(&sim, 0).doc().create_op(o, &Light::default()).unwrap();
    let e = edit(&mut sim, 0, op);
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::Exists), "{e:?}");
    assert_eq!(replica(&sim, 0).pending_len(), 0);
}

#[test]
fn a_lease_on_a_second_document_is_independent_of_the_first() {
    let (mut sim, o) = two_with_object(calm(), 255);
    let b = add_second_doc(&mut sim);
    let ob = create_b(&mut sim, 0, &b, 1);
    settle(&mut sim);
    let kb = key(ob, SLOT);
    sim.clients[0].client.doc_mut::<StateDoc>(&b).unwrap().acquire_lease(kb).unwrap();
    settle(&mut sim);
    assert!(rep_b(&sim, 0, &b).holds_lease(&kb));
    assert!(!replica(&sim, 0).holds_lease(&key(o, SLOT)));
    assert_eq!(rep_b(&sim, 1, &b).lease_holder(&kb), Some(pid(&sim, 0)));
    assert_eq!(set(&mut sim, 0, o, SLOT, u(1)), Err(LocalError::LeaseRequired(key(o, SLOT))));
    edit_b(&mut sim, 0, &b, StateOp::set(ob, SLOT, u(4))).unwrap();
    settle(&mut sim);
    assert_eq!(rep_b(&sim, 1, &b).doc().field(ob, SLOT), Some(&u(4)));
}

#[test]
fn creating_an_object_owned_by_someone_else_is_refused_locally() {
    let mut sim = session(2, 254, calm());
    let other = pid(&sim, 1);
    let o = ObjectId { owner: other, n: 1 };
    let op = replica(&sim, 0).doc().create_op(o, &Light::default()).unwrap();
    let e = edit(&mut sim, 0, op);
    assert!(matches!(e, Err(LocalError::Rejected(r)) if r.code == RejectCode::NotOwner && r.detail == other), "{e:?}");
}

#[test]
fn an_op_sent_after_a_held_on_commit_op_is_confirmed_in_order() {
    // The drag on `intensity` is held; an unrelated edit made meanwhile is sent
    // at once and acknowledged while the held op still heads the queue.
    let (mut sim, o) = two_with_object(fixed(10), 256);
    set(&mut sim, 0, o, INTENSITY, fl(40.0)).unwrap();
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    settle(&mut sim);
    let ev = events(&mut sim, 0);
    assert!(!has(&ev, |e| matches!(e, DocEvent::Desync | DocEvent::Rejected { .. })), "{ev:?}");
    assert!(replica(&sim, 0).is_live(), "the replica must not be stuck resyncing");
    assert_eq!(host_field(&sim, o, COLOR), col(1.0, 0.0, 0.0));
    assert_eq!(replica(&sim, 0).pending_len(), 1, "only the held drag remains");
    rep_mut(&mut sim, 0).commit(key(o, INTENSITY));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, INTENSITY), fl(40.0));
    assert_converged(&sim);
}

#[test]
fn an_op_sent_after_a_coalescing_op_is_confirmed_in_order() {
    let (mut sim, o) = two_with_object(fixed(10), 257);
    set(&mut sim, 0, o, LABEL, s("slow")).unwrap(); // waits out its 50 ms window
    set(&mut sim, 0, o, COLOR, col(0.0, 1.0, 0.0)).unwrap(); // goes out at once
    settle(&mut sim);
    assert!(replica(&sim, 0).is_live());
    assert_eq!(host_field(&sim, o, LABEL), s("slow"));
    assert_eq!(host_field(&sim, o, COLOR), col(0.0, 1.0, 0.0));
    assert_converged(&sim);
}

#[test]
fn a_write_is_not_coalesced_across_a_batch_touching_the_same_field() {
    // Order on the wire: label "a", batch(label "b", color), then label "c".
    // Merging "c" into "a" would put it before the batch and the authority would end on "b".
    let (mut sim, o) = two_with_object(fixed(10), 258);
    set(&mut sim, 0, o, LABEL, s("a")).unwrap();
    edit(&mut sim, 0, StateOp::Batch(vec![StateOp::set(o, LABEL, s("b")), StateOp::set(o, COLOR, col(1.0, 0.0, 0.0))])).unwrap();
    set(&mut sim, 0, o, LABEL, s("c")).unwrap();
    assert_eq!(field(&sim, 0, o, LABEL), Some(s("c")));
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, LABEL), s("c"));
    assert_eq!(field(&sim, 0, o, LABEL), Some(s("c")));
    assert_eq!(field(&sim, 1, o, LABEL), Some(s("c")));
    assert_converged(&sim);
}

#[test]
fn an_edit_after_a_cut_does_not_rewrite_an_op_the_authority_may_have_accepted() {
    let (mut sim, o) = two_with_object(fixed(10), 259);
    set(&mut sim, 0, o, COLOR, col(1.0, 0.0, 0.0)).unwrap();
    sim.run(12); // the authority accepted it; the ack is still on the wire
    assert_eq!(host_field(&sim, o, COLOR), col(1.0, 0.0, 0.0));
    sim.disconnect(0);
    // Offline, the user edits the same field again. The first op may already
    // be applied by the authority, so this must be a new op, not a rewrite.
    set(&mut sim, 0, o, COLOR, col(0.0, 0.0, 1.0)).unwrap();
    sim.run(50);
    sim.connect(0);
    settle(&mut sim);
    assert_eq!(host_field(&sim, o, COLOR), col(0.0, 0.0, 1.0));
    assert_eq!(field(&sim, 0, o, COLOR), Some(col(0.0, 0.0, 1.0)));
    assert_eq!(field(&sim, 1, o, COLOR), Some(col(0.0, 0.0, 1.0)));
    assert_converged(&sim);
}
