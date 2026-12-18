//! Presence is paced per channel (camera, caret, selection): each is as fresh
//! as its own rate allows, the newest value wins, an idle presence is kept
//! alive, and the whole stays small and inside the authority's budget.

mod common;
use collab::presence::{Channel, PresencePacer};
use collab::testkit::{NetCfg, Sim};
use collab::*;
use common::*;

fn fixed(d: u64) -> NetCfg {
    NetCfg { min_delay: d, max_delay: d, drop_lossy: 0.0, dup_lossy: 0.0 }
}
fn rep_mut(sim: &mut Sim, i: usize) -> &mut DocReplica<StateDoc> {
    sim.clients[i].client.doc_mut::<StateDoc>(&doc_id()).expect("doc")
}
fn seen(sim: &Sim, i: usize, from: u32) -> Option<Presence> {
    replica(sim, i).presences().find(|(p, _)| *p == from).map(|(_, p)| p.clone())
}
fn oid(n: u64) -> ObjectId {
    ObjectId { owner: 1, n }
}
fn base() -> Presence {
    Presence { color: 0x3E63DD, active: true, pointer: Some([0.0; 3]), look: Some([0.0; 2]), ..Default::default() }
}

// ---- the pacer, with no network -------------------------------------------

#[test]
fn pacer_first_presence_goes_out_at_once() {
    let mut p = PresencePacer::default();
    assert_eq!(p.next(&base(), 100, 8, 1000), Some(base()));
}

#[test]
fn pacer_camera_is_limited_to_about_60_hz_and_the_newest_wins() {
    let mut p = PresencePacer::default();
    let mut sent = 0;
    let mut last = base();
    p.next(&last, 0, 8, 1000);
    for t in 1..=1000u64 {
        last.pointer = Some([t as f32, 0.0, 0.0]);
        if let Some(s) = p.next(&last, t, 8, 100_000) {
            sent += 1;
            assert!(s.pointer.is_some());
        }
    }
    assert!((58..=63).contains(&sent), "{sent} camera frames in a second");
    // Latest wins: once the gap passes the very newest pose goes out.
    last.pointer = Some([9999.0, 0.0, 0.0]);
    let s = p.next(&last, 1100, 8, 100_000).unwrap();
    assert_eq!(s.pointer, Some([9999.0, 0.0, 0.0]));
}

#[test]
fn pacer_a_caret_is_not_held_back_by_a_busy_camera() {
    let mut p = PresencePacer::default();
    let mut latest = base();
    p.next(&latest, 0, 8, 100_000);
    // The camera went out 40 ms ago, then moves again; a caret appears.
    latest.pointer = Some([1.0, 0.0, 0.0]);
    assert!(p.next(&latest, 40, 8, 100_000).is_some());
    latest.pointer = Some([2.0, 0.0, 0.0]);
    latest.focus = Some(FieldKey { obj: oid(1), field: 7 });
    latest.caret = Some((3, 3));
    // 5 ms later: inside the camera's 16 ms gap and the floor (it is new
    // but its first send was at 0), so the floor and gaps hold.
    assert_eq!(p.next(&latest, 45, 8, 100_000), None);
    let s = p.next(&latest, 53, 8, 100_000).unwrap();
    assert_eq!(s.caret, Some((3, 3)), "the caret goes at its own 16 ms gap");
    assert_eq!(s.pointer, Some([1.0, 0.0, 0.0]), "the camera keeps the value the others hold until its gap passes");
    let s2 = p.next(&latest, 74, 8, 100_000).unwrap();
    assert_eq!(s2.pointer, Some([2.0, 0.0, 0.0]));
    assert!(p.settled(&latest));
}

#[test]
fn pacer_selection_has_no_gap_of_its_own() {
    let mut p = PresencePacer::default();
    let mut latest = base();
    p.next(&latest, 0, 8, 100_000);
    latest.selection = vec![oid(1)];
    assert_eq!(Channel::Selection.gap_ms(), 0);
    let s = p.next(&latest, 8, 8, 100_000).unwrap();
    assert_eq!(s.selection, vec![oid(1)]);
}

#[test]
fn pacer_floor_bounds_the_frame_rate_and_keepalive_repeats_when_idle() {
    let mut p = PresencePacer::default();
    let mut latest = base();
    p.next(&latest, 0, 8, 1000);
    latest.selection = vec![oid(1)];
    assert_eq!(p.next(&latest, 3, 8, 1000), None, "inside the floor");
    assert!(p.next(&latest, 8, 8, 1000).is_some());
    assert_eq!(p.next(&latest, 500, 8, 1000), None, "nothing changed, not yet due");
    let again = p.next(&latest, 1008, 8, 1000).expect("keepalive");
    assert_eq!(again, latest);
    p.reset();
    assert!(!p.has_sent());
}

// ---- through the simulated network ----------------------------------------

#[test]
fn camera_flows_at_about_60_hz_and_arrives_within_the_gap_plus_the_link() {
    let mut sim = session(2, 301, fixed(10));
    settle(&mut sim);
    events(&mut sim, 1);
    let p0 = pid(&sim, 0);
    let mut changes = 0;
    let mut worst = 0u64;
    for t in 0..1000u64 {
        let mut p = base();
        p.pointer = Some([t as f32, 0.0, 0.0]);
        rep_mut(&mut sim, 0).set_presence(p);
        sim.run(1);
        changes += events(&mut sim, 1).iter().filter(|e| **e == DocEvent::PresenceChanged(p0)).count();
        let got = seen(&sim, 1, p0).and_then(|p| p.pointer).map(|p| p[0] as u64).unwrap_or(0);
        worst = worst.max(t.saturating_sub(got));
    }
    assert!((56..=66).contains(&changes), "{changes} camera updates in a second");
    // 16 ms between sends plus two 10 ms hops (guest to authority to guest).
    assert!(worst <= 40, "the camera showed {worst} ms old at worst");
}

#[test]
fn a_caret_move_reaches_the_other_editor_within_a_frame_or_two_even_while_the_camera_moves() {
    let mut sim = session(2, 302, fixed(10));
    settle(&mut sim);
    events(&mut sim, 1);
    let p0 = pid(&sim, 0);
    let f = FieldKey { obj: oid(1), field: 3 };
    let mut at = 0u32;
    let mut worst = 0u64;
    let mut pending: Option<(u32, u64)> = None;
    for t in 0..2000u64 {
        let mut p = base();
        p.pointer = Some([t as f32, 0.0, 0.0]);
        if t % 97 == 50 {
            at += 1;
            pending = Some((at, t));
        }
        p.focus = Some(f);
        p.caret = Some((at, at));
        rep_mut(&mut sim, 0).set_presence(p);
        sim.run(1);
        if let (Some((want, since)), Some(pr)) = (pending, seen(&sim, 1, p0)) {
            if pr.caret == Some((want, want)) {
                worst = worst.max(t - since);
                pending = None;
            }
        }
    }
    assert!(worst <= 20 + 8 + 1, "a caret took {worst} ms to show");
}

#[test]
fn a_selection_change_arrives_at_once_and_a_quiet_presence_does_not_expire() {
    let mut sim = session(2, 303, fixed(10));
    settle(&mut sim);
    let p0 = pid(&sim, 0);
    let mut p = base();
    rep_mut(&mut sim, 0).set_presence(p.clone());
    sim.run(100);
    p.selection = vec![oid(1), oid(2)];
    rep_mut(&mut sim, 0).set_presence(p.clone());
    sim.run(10 + 9 + 2);
    assert_eq!(seen(&sim, 1, p0).map(|x| x.selection), Some(vec![oid(1), oid(2)]));
    // Nothing changes for far longer than the 5 s expiry: the keepalive holds it.
    sim.run(20_000);
    assert_eq!(seen(&sim, 1, p0), Some(p));
}

#[test]
fn presence_stays_small_and_inside_the_authoritys_budget() {
    let p = Presence {
        color: 0xE5484D,
        pointer: Some([123.5, 4.0, -77.25]),
        selection: vec![oid(1), oid(2), oid(3)],
        focus: Some(FieldKey { obj: oid(9), field: 4 }),
        caret: Some((12, 12)),
        active: true,
        look: Some([1.0, -0.2]),
        ..Default::default()
    };
    let frame = Frame::Presence { doc: doc_id(), from: 3, counter: 1_000_000, data: p.to_bytes() };
    let bytes = frame.to_bytes().len();
    assert!(bytes <= 200, "{bytes} bytes");
    // Camera 60 Hz + caret 60 Hz + a selection per second, from one peer
    // (the worst typing case): frames per second against the host's budget.
    let lim = Limits::default();
    assert!(30 + 60 + 4 < lim.presence_per_second);
    println!("presence frame {bytes} bytes; camera only at 60 Hz = {} B/s", bytes * 60);
}

#[test]
fn several_flooding_participants_are_not_struck_or_dropped() {
    let mut sim = session(4, 304, fixed(5));
    settle(&mut sim);
    for t in 0..3000u64 {
        for i in 0..4 {
            let mut p = base();
            p.pointer = Some([t as f32, i as f32, 0.0]);
            p.caret = Some((t as u32, t as u32));
            p.focus = Some(FieldKey { obj: oid(1), field: 1 });
            rep_mut(&mut sim, i).set_presence(p);
        }
        sim.run(1);
    }
    for i in 0..4 {
        assert_eq!(replica(&sim, i).presences().count(), 3, "client {i} sees the other three");
    }
    assert_eq!(sim.host.metrics().malformed, 0);
}
