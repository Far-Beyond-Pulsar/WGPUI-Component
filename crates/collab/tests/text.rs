#![cfg(feature = "text")]
//! The Loro text document: local edits, concurrent typing through the seeded
//! network, hostile input, bounds.

use collab::testkit::{NetCfg, Rng, Sim};
use collab::text::{TextDoc, TextOp};
use collab::*;

const MAX: usize = 4096;

fn doc_id() -> DocumentId {
    DocumentId::new("code", "src/main.rs").unwrap()
}

fn host(max_len: usize) -> Host {
    let mut h = Host::new(HostConfig::new(vec![]), Box::new(OpenAuth(Role::Editor)));
    h.add_doc(doc_id(), TextDoc::new(max_len)).unwrap();
    h
}

fn session(n: usize, seed: u64, cfg: NetCfg) -> Sim {
    let mut sim = Sim::new(host(MAX), seed, cfg);
    for i in 0..n {
        let mut c = Client::new(format!("u{i}"), vec![], Limits::default());
        c.add_doc(doc_id(), TextDoc::new(MAX));
        let i = sim.add_client(c);
        sim.connect(i);
    }
    assert!(sim.run_until_quiet(5000));
    sim
}

fn calm() -> NetCfg {
    NetCfg { min_delay: 5, max_delay: 30, drop_lossy: 0.0, dup_lossy: 0.0 }
}

fn rough() -> NetCfg {
    NetCfg { min_delay: 1, max_delay: 120, drop_lossy: 0.3, dup_lossy: 0.2 }
}

fn type_at(sim: &mut Sim, i: usize, at: usize, del: usize, ins: &str) -> Result<(), String> {
    let now = sim.now;
    let rep = sim.clients[i].client.doc_mut::<TextDoc>(&doc_id()).unwrap();
    let op = rep.doc_mut().edit(at, del, ins).map_err(|e| e.to_string())?;
    rep.local_applied(op, (), now).map_err(|e| format!("{e:?}"))?;
    Ok(())
}

fn text(sim: &Sim, i: usize) -> String {
    sim.clients[i].client.doc::<TextDoc>(&doc_id()).unwrap().doc().text()
}

fn host_text(sim: &Sim) -> String {
    sim.host.doc::<TextDoc>(&doc_id()).unwrap().text()
}

#[test]
fn a_local_edit_reaches_everyone() {
    let mut sim = session(3, 1, calm());
    type_at(&mut sim, 0, 0, 0, "hello").unwrap();
    assert!(sim.run_until_quiet(5000));
    for i in 0..3 {
        assert_eq!(text(&sim, i), "hello");
    }
    assert_eq!(host_text(&sim), "hello");
}

#[test]
fn concurrent_typing_keeps_both_users_words() {
    let mut sim = session(2, 2, calm());
    type_at(&mut sim, 0, 0, 0, "the fox jumps").unwrap();
    assert!(sim.run_until_quiet(5000));
    // Same moment, same place, different words.
    type_at(&mut sim, 0, 4, 0, "quick ").unwrap();
    type_at(&mut sim, 1, 4, 0, "brown ").unwrap();
    assert!(sim.run_until_quiet(5000));
    let t = text(&sim, 0);
    assert_eq!(t, text(&sim, 1));
    assert_eq!(t, host_text(&sim));
    assert!(t.contains("quick ") && t.contains("brown ") && t.contains("fox jumps"), "{t}");
}

#[test]
fn a_delete_and_an_insert_inside_it_both_apply_consistently() {
    let mut sim = session(2, 3, calm());
    type_at(&mut sim, 0, 0, 0, "0123456789").unwrap();
    assert!(sim.run_until_quiet(5000));
    type_at(&mut sim, 0, 2, 6, "").unwrap(); // delete 2..8
    type_at(&mut sim, 1, 5, 0, "XY").unwrap(); // insert inside it
    assert!(sim.run_until_quiet(5000));
    assert_eq!(text(&sim, 0), text(&sim, 1));
    assert_eq!(text(&sim, 0), host_text(&sim));
    assert!(text(&sim, 0).contains("XY"));
}

#[test]
fn utf8_offsets_work_on_multibyte_text() {
    let mut sim = session(2, 4, calm());
    type_at(&mut sim, 0, 0, 0, "héllo ✓ wörld").unwrap();
    assert!(sim.run_until_quiet(5000));
    // "héllo " is 7 bytes; replace the check mark (3 bytes).
    type_at(&mut sim, 1, 7, 3, "ok").unwrap();
    assert!(sim.run_until_quiet(5000));
    assert_eq!(text(&sim, 0), "héllo ok wörld");
    assert_eq!(text(&sim, 1), "héllo ok wörld");
}

#[test]
fn an_edit_off_a_character_boundary_is_refused_without_changing_the_text() {
    let mut sim = session(1, 5, calm());
    type_at(&mut sim, 0, 0, 0, "é").unwrap(); // 2 bytes
    assert!(sim.run_until_quiet(5000));
    assert!(type_at(&mut sim, 0, 1, 0, "x").is_err());
    assert_eq!(text(&sim, 0), "é");
}

#[test]
fn out_of_range_edits_are_refused() {
    let mut d = TextDoc::new(MAX);
    d.edit(0, 0, "abc").unwrap();
    assert!(d.edit(4, 0, "x").is_err());
    assert!(d.edit(1, 5, "").is_err());
    assert_eq!(d.text(), "abc");
}

#[test]
fn an_edit_past_the_size_limit_is_refused_locally() {
    let mut d = TextDoc::new(10);
    d.edit(0, 0, "0123456789").unwrap();
    assert!(d.edit(10, 0, "x").is_err());
    assert_eq!(d.text(), "0123456789");
    // Replacing within the limit is fine.
    d.edit(0, 5, "ab").unwrap();
}

#[test]
fn the_authority_drops_an_update_that_would_exceed_the_limit_and_keeps_the_text() {
    // A client with a larger limit than the authority sends too much.
    let mut sim = Sim::new(host(8), 6, calm());
    let mut c = Client::new("big", vec![], Limits::default());
    c.add_doc(doc_id(), TextDoc::new(1000));
    let i = sim.add_client(c);
    sim.connect(i);
    assert!(sim.run_until_quiet(5000));
    type_at(&mut sim, 0, 0, 0, "ok").unwrap();
    assert!(sim.run_until_quiet(5000));
    assert_eq!(host_text(&sim), "ok");
    type_at(&mut sim, 0, 2, 0, "this is far too long").unwrap();
    assert!(sim.run_until_quiet(5000));
    assert_eq!(host_text(&sim), "ok", "the authority must keep its text");
    // The client was told no and repaired itself from the authority.
    assert_eq!(text(&sim, 0), "ok");
    // And can keep editing afterwards.
    type_at(&mut sim, 0, 2, 0, "!").unwrap();
    assert!(sim.run_until_quiet(5000));
    assert_eq!(host_text(&sim), "ok!");
}

#[test]
fn hostile_update_bytes_never_panic_or_change_the_text() {
    let mut d = TextDoc::new(MAX);
    d.edit(0, 0, "stable").unwrap();
    let valid = d.edit(6, 0, " text").unwrap().update;
    let mut rng = Rng::new(99);
    for round in 0..2000u32 {
        let mut buf = valid.clone();
        match round % 4 {
            0 => buf.truncate(rng.below(buf.len() as u64 + 1) as usize),
            1 => {
                let n = buf.len();
                for _ in 0..1 + rng.below(4) {
                    let i = rng.below(n as u64) as usize;
                    buf[i] ^= 1 << rng.below(8);
                }
            }
            2 => buf = (0..rng.below(200)).map(|_| rng.next() as u8).collect(),
            _ => buf.extend((0..rng.below(50)).map(|_| rng.next() as u8)),
        }
        let mut victim = TextDoc::new(MAX);
        victim.edit(0, 0, "stable").unwrap();
        let before = victim.text();
        let who = Actor { id: ParticipantId(1), role: Role::Editor };
        let r = victim.apply(&TextOp { update: buf }, who, Origin::Authority);
        if r.is_err() {
            assert_eq!(victim.text(), before, "round {round}: a refused update changed the text");
        }
    }
}

#[test]
fn a_snapshot_round_trips_and_a_bad_one_changes_nothing() {
    let mut d = TextDoc::new(MAX);
    d.edit(0, 0, "snapshot me").unwrap();
    let mut w = Writer::new();
    d.snapshot(&mut w);
    let bytes = w.finish();
    let mut other = TextDoc::new(MAX);
    other.restore_from(&mut Reader::new(&bytes, Limits::default())).unwrap();
    assert_eq!(other.text(), "snapshot me");
    assert_eq!(other.digest(), d.digest());
    // Garbage and truncation.
    let mut keep = TextDoc::new(MAX);
    keep.edit(0, 0, "keep").unwrap();
    let mut bad = bytes.clone();
    bad.truncate(bad.len() / 2);
    assert!(keep.restore_from(&mut Reader::new(&bad, Limits::default())).is_err());
    let mut junk = Writer::new();
    junk.bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(keep.restore_from(&mut Reader::new(&junk.finish(), Limits::default())).is_err());
    assert_eq!(keep.text(), "keep");
    // Too big for this document.
    let mut small = TextDoc::new(4);
    assert!(small.restore_from(&mut Reader::new(&bytes, Limits::default())).is_err());
}

#[test]
fn an_anchor_follows_its_character_through_other_peoples_edits() {
    let mut a = TextDoc::new(MAX);
    let op1 = a.edit(0, 0, "hello world").unwrap();
    let mut b = TextDoc::new(MAX);
    let who = Actor { id: ParticipantId(2), role: Role::Editor };
    b.apply(&op1, who, Origin::Remote).unwrap();
    let anchor = a.anchor(6).unwrap(); // before "world"
    let op2 = b.edit(0, 0, ">> ").unwrap();
    a.apply(&op2, who, Origin::Remote).unwrap();
    assert_eq!(a.resolve(&anchor), Some(9));
}

#[test]
fn a_late_joiner_gets_the_whole_text() {
    let mut sim = session(2, 7, calm());
    type_at(&mut sim, 0, 0, 0, "history ").unwrap();
    type_at(&mut sim, 1, 0, 0, "more ").unwrap();
    assert!(sim.run_until_quiet(5000));
    let mut c = Client::new("late", vec![], Limits::default());
    c.add_doc(doc_id(), TextDoc::new(MAX));
    let i = sim.add_client(c);
    sim.connect(i);
    assert!(sim.run_until_quiet(5000));
    assert_eq!(text(&sim, i), host_text(&sim));
    assert!(text(&sim, i).contains("history") && text(&sim, i).contains("more"));
}

/// Three users type, delete and reconnect over a lossy, reordering, duplicating
/// network; every copy must end up identical to the authority's.
fn soak(seed: u64) {
    let mut rng = Rng::new(seed);
    let mut sim = session(3, seed, rough());
    for step in 0..60 {
        let i = rng.below(3) as usize;
        if !sim.clients[i].is_up() {
            if rng.chance(0.5) {
                sim.connect(i);
            }
        } else if rng.chance(0.08) {
            sim.disconnect(i);
        } else {
            let len = text(&sim, i).len();
            let words = ["a", "bc", "é", "✓", " ", "line\n", "word "];
            let ins = words[rng.below(words.len() as u64) as usize];
            let at = char_boundary(&text(&sim, i), rng.below(len as u64 + 1) as usize);
            let del = if rng.chance(0.3) && len > at { char_len_at(&text(&sim, i), at) } else { 0 };
            let _ = type_at(&mut sim, i, at, del, ins);
        }
        sim.run(rng.below(60));
        let _ = step;
    }
    for i in 0..3 {
        if !sim.clients[i].is_up() {
            sim.connect(i);
        }
    }
    sim.cfg = calm();
    assert!(sim.run_until_quiet(60_000), "seed {seed}: did not settle");
    let h = host_text(&sim);
    for i in 0..3 {
        assert_eq!(text(&sim, i), h, "seed {seed}: client {i} diverged");
    }
}

fn char_boundary(s: &str, mut at: usize) -> usize {
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn char_len_at(s: &str, at: usize) -> usize {
    s[at..].chars().next().map_or(0, |c| c.len_utf8())
}

#[test]
fn typing_survives_cuts_loss_and_reordering() {
    for seed in 0..40 {
        soak(seed);
    }
}

#[test]
#[ignore = "a long soak over 3000 seeds, run on demand"]
fn text_soak() {
    for seed in 1000..4000 {
        soak(seed);
    }
}
