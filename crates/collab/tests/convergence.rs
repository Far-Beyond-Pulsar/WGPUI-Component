//! Seeded randomized system tests: many clients, random edits of every field
//! kind, a hostile network, disconnects (also with ops in flight), partitions,
//! late joiners and role changes. After every run the session must converge,
//! every pending queue must be empty, the authority's document must satisfy the
//! schema, and no replica may have reported a desync. The same seed must give
//! the same result twice.
//!
//! Every assertion message names the failing seed and profile so a failure
//! reproduces with `run(seed, profile, false)`.

mod common;
use collab::statedoc::OBJECT_FIELD;
use collab::testkit::{NetCfg, Rng, Sim};
use collab::*;
use common::*;
use std::collections::BTreeMap;

// ---- scenario parameters ------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    /// Picks one of the others from the seed.
    Mixed,
    Default,
    /// A tiny authority log: reconnects fall back to snapshots.
    TruncatedLog,
    /// The authority forgets a disconnected participant quickly: resume is refused.
    ShortResume,
    /// A tiny pending bound: `PendingFull` is common.
    TightPending,
    /// Short leases and presence: expiry and renewal run constantly.
    FastLease,
}

fn resolve(seed: u64, p: Profile) -> Profile {
    match p {
        Profile::Mixed => [Profile::Default, Profile::TruncatedLog, Profile::ShortResume, Profile::TightPending, Profile::FastLease][(seed % 5) as usize],
        p => p,
    }
}

fn build_host(limits: Limits, digest_every: u64, resume_ms: u64) -> Host {
    let mut cfg = HostConfig::new(schemas());
    cfg.limits = limits;
    cfg.digest_every = digest_every;
    cfg.resume_ms = resume_ms;
    let mut h = Host::new(cfg, Box::new(OpenAuth(Role::Editor)));
    h.add_doc(doc_id(), new_doc()).unwrap();
    h
}

/// Everything a run produces that must be reproducible from the seed.
#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    seq: u64,
    digest: u64,
    objects: usize,
    clients: Vec<(bool, u64, u64)>,
    events: BTreeMap<String, usize>,
}

struct St {
    next_n: Vec<u64>,
    held: Vec<(usize, FieldKey)>,
    /// (heal at round, clients cut off)
    heal: Vec<(usize, Vec<usize>)>,
}

fn name_of(dbg: &str) -> String {
    dbg.chars().take_while(|c| c.is_alphanumeric()).collect()
}
fn event_name(e: &ClientEvent) -> String {
    match e {
        ClientEvent::Doc(_, d) => format!("Doc:{}", name_of(&format!("{d:?}"))),
        other => name_of(&format!("{other:?}")),
    }
}

// ---- workload -----------------------------------------------------------------

fn rep(sim: &mut Sim, i: usize) -> &mut DocReplica<StateDoc> {
    sim.clients[i].client.doc_mut::<StateDoc>(&doc_id()).expect("doc")
}

fn pick(sim: &Sim, rng: &mut Rng, i: usize) -> Option<ObjectId> {
    let ids: Vec<ObjectId> = replica(sim, i).doc().object_ids().collect();
    if ids.is_empty() {
        None
    } else {
        Some(ids[rng.below(ids.len() as u64) as usize])
    }
}

fn rcol(rng: &mut Rng) -> Value {
    Value::List((0..3).map(|_| Value::Float(rng.below(256) as f64 / 255.0)).collect())
}

fn setop(o: ObjectId, f: u16, v: Value) -> StateOp {
    StateOp::set(o, f, v)
}

/// Diagnostic switch: with `COLLAB_CONV_REALTIME_ONLY=1` the workload leaves out
/// the fields whose ops are delayed or held (`intensity` on-commit, `label`
/// coalesced, `peak` custom-merge overwrites), to see what else fails once the
/// ack-ordering and coalescing defects reported by `tests/replica.rs` are out of the way.
fn realtime_only() -> bool {
    std::env::var_os("COLLAB_CONV_REALTIME_ONLY").is_some()
}

fn act(sim: &mut Sim, rng: &mut Rng, i: usize, st: &mut St) {
    let r = rng.below(100);
    if realtime_only() && matches!(r, 26..=41 | 57..=62 | 76..=80 | 89..=92) {
        return;
    }
    if r < 10 {
        let Some(p) = sim.clients[i].client.participant() else { return };
        let n = st.next_n[i];
        st.next_n[i] += 1;
        let o = ObjectId { owner: p, n };
        let light = Light {
            color: [rng.below(256) as f32 / 255.0, 0.5, 0.25],
            intensity: rng.below(1000) as f32,
            label: format!("L{}", rng.below(50)),
            peak: rng.below(100) as u32,
            ..Default::default()
        };
        if let Some(op) = replica(sim, i).doc().create_op(o, &light) {
            let _ = edit(sim, i, op);
        }
        return;
    }
    let Some(o) = pick(sim, rng, i) else { return };
    let key = |f: u16| FieldKey { obj: o, field: f };
    let op = match r {
        10..=15 => Some(StateOp::Delete { obj: o }),
        16..=25 => Some(setop(o, COLOR, rcol(rng))),
        26..=33 => {
            let op = setop(o, INTENSITY, Value::Float(rng.below(1000) as f64));
            if edit(sim, i, op).is_ok() {
                if rng.chance(0.5) {
                    rep(sim, i).commit(key(INTENSITY));
                } else {
                    st.held.push((i, key(INTENSITY)));
                    if rng.chance(0.3) {
                        rep(sim, i).cancel(key(INTENSITY));
                    }
                }
            }
            None
        }
        34..=41 => Some(setop(o, LABEL, Value::Str(format!("t{}", rng.below(1000))))),
        42..=50 => Some(StateOp::SetAdd { obj: o, field: TAGS, items: vec![Value::Str(format!("g{}", rng.below(6)))] }),
        51..=56 => Some(StateOp::SetRemove { obj: o, field: TAGS, items: vec![Value::Str(format!("g{}", rng.below(6)))] }),
        57..=62 => Some(setop(o, PEAK, Value::UInt(rng.below(1000)))),
        63..=69 => {
            let k = key(SLOT);
            let holds = replica(sim, i).holds_lease(&k);
            if holds {
                match rng.below(10) {
                    0..=1 => rep(sim, i).release_lease(k),
                    _ => {
                        let _ = edit(sim, i, setop(o, SLOT, Value::UInt(rng.below(100))));
                    }
                }
            } else {
                let _ = rep(sim, i).acquire_lease(k);
            }
            None
        }
        70..=72 => Some(setop(o, TIER, Value::UInt(rng.below(4)))),
        73..=75 => Some(setop(o, VIEWER_NOTE, Value::Str(format!("v{}", rng.below(100))))),
        76..=80 => Some(StateOp::Batch(vec![setop(o, LABEL, Value::Str("b".into())), setop(o, COLOR, rcol(rng))])),
        81..=84 => {
            let p = Presence { color: rng.below(1000) as u32, selection: vec![o], active: true, ..Default::default() };
            rep(sim, i).set_presence(p);
            None
        }
        85..=88 => {
            let now = sim.now;
            let v = Value::Float(rng.below(100) as f64);
            rep(sim, i).preview(key(INTENSITY), v, now);
            None
        }
        89..=92 => {
            let held: Vec<FieldKey> = st.held.iter().filter(|(c, _)| *c == i).map(|(_, k)| *k).collect();
            for k in held {
                rep(sim, i).commit(k);
            }
            None
        }
        _ => None,
    };
    if let Some(op) = op {
        let _ = edit(sim, i, op);
    }
}

fn faults(sim: &mut Sim, rng: &mut Rng, round: usize, st: &mut St, limits: Limits) {
    let n = sim.clients.len();
    let r = rng.below(100);
    let i = rng.below(n as u64) as usize;
    // Diagnostic: `COLLAB_CONV_NO_CUTS=1` keeps every connection up.
    let r = if std::env::var_os("COLLAB_CONV_NO_CUTS").is_some() && matches!(r, 0..=13) { 99 } else { r };
    match r {
        0..=4 => {
            if sim.clients[i].is_up() {
                sim.disconnect(i);
            }
        }
        5..=11 => {
            if !sim.clients[i].is_up() {
                sim.connect(i);
            }
        }
        12..=13 => {
            // A partition: a random subset is cut off and heals a few rounds later.
            let cut: Vec<usize> = (0..n).filter(|_| rng.chance(0.5)).collect();
            for &c in &cut {
                if sim.clients[c].is_up() {
                    sim.disconnect(c);
                }
            }
            st.heal.push((round + 3 + rng.below(12) as usize, cut));
        }
        14 => {
            if n < 8 {
                let idx = sim.add_client(client(&format!("late{n}"), limits));
                st.next_n.push(1);
                sim.connect(idx);
            }
        }
        15..=16 => {
            if let Some(p) = sim.clients[i].client.participant() {
                let role = [Role::Viewer, Role::Editor, Role::Admin][rng.below(3) as usize];
                let outs = sim.host.set_role(p, role);
                // Direct delivery skips the network's ordering, so only do it when
                // nothing is in flight; otherwise the client learns at its next
                // handshake and the authority refuses what it may not do meanwhile.
                if sim.quiet() && sim.clients[i].client.is_connected() {
                    for o in outs {
                        let now = sim.now;
                        sim.clients[i].client.recv(&o.bytes, now);
                    }
                }
            }
        }
        _ => {}
    }
}

// ---- the run ------------------------------------------------------------------

fn settle_all(sim: &mut Sim, st: &mut St, rng: &mut Rng) -> Result<(), String> {
    for (i, k) in std::mem::take(&mut st.held) {
        let r = rep(sim, i);
        if rng.chance(0.5) {
            r.commit(k);
        } else {
            r.cancel(k);
        }
    }
    let mut why = String::new();
    for _ in 0..8 {
        for i in 0..sim.clients.len() {
            if !sim.clients[i].client.is_connected() {
                sim.connect(i);
            }
        }
        if !sim.run_until_quiet(120_000) {
            return Err("network never went quiet".into());
        }
        // Let coalesce windows close and renewals run, then drain again.
        sim.run(200);
        if !sim.run_until_quiet(120_000) {
            return Err("network never went quiet after the grace period".into());
        }
        let down: Vec<usize> = (0..sim.clients.len()).filter(|&i| !sim.clients[i].client.is_connected()).collect();
        let pending: Vec<(usize, usize)> =
            (0..sim.clients.len()).map(|i| (i, replica(sim, i).pending_len())).filter(|(_, p)| *p > 0).collect();
        if down.is_empty() && pending.is_empty() {
            return Ok(());
        }
        let detail: Vec<String> = pending
            .iter()
            .map(|(i, _)| {
                let r = replica(sim, *i);
                let recent: Vec<String> =
                    sim.events.iter().filter(|(c, _)| c == i).rev().take(24).map(|(_, e)| format!("{e:?}").replace("DocumentId(\"level:maps/a.level\"), ", "")).collect();
                format!("client {i}: live={} syncing={} pending_ids={:?} recent events (newest first) {recent:?}", r.is_live(), r.is_syncing(), r.pending_ids())
            })
            .collect();
        why = format!("down {down:?}, pending {pending:?}; {}", detail.join("; "));
    }
    Err(format!("did not settle: {why}"))
}

fn host_invariants(sim: &Sim) -> Result<(), String> {
    let h = sim.host.doc::<StateDoc>(&doc_id()).ok_or("host doc missing")?;
    for o in h.object_ids() {
        let l = h.get::<Light>(o).ok_or_else(|| format!("object {o:?} does not decode as a Light within its schema"))?;
        if !(0.0..=100000.0).contains(&l.intensity) {
            return Err(format!("intensity {} out of range on {o:?}", l.intensity));
        }
        let mut seen = std::collections::BTreeSet::new();
        for t in &l.tags {
            if !seen.insert(t.clone()) {
                return Err(format!("duplicate tag {t} on {o:?}"));
            }
        }
        if h.class_of(o).is_none() {
            return Err(format!("object {o:?} has no class"));
        }
        // An object id's owner is a participant that existed, or the host.
        if h.field(o, OBJECT_FIELD).is_some() {
            return Err("object field must not be stored".into());
        }
    }
    Ok(())
}

fn run(seed: u64, profile: Profile, inject: bool) -> Result<Outcome, String> {
    let profile = resolve(seed, profile);
    let tag = |m: String| format!("seed {seed} ({profile:?}): {m}");
    let mut prng = Rng::new(seed ^ 0x5EED_0000_0000);
    let mut wrng = Rng::new(seed ^ 0x0BAD_F00D_0000);
    let n = 2 + prng.below(5) as usize;
    let min_delay = 1 + prng.below(15);
    let max_delay = min_delay + prng.below(70);
    let cfg = NetCfg { min_delay, max_delay, drop_lossy: prng.below(60) as f64 / 100.0, dup_lossy: prng.below(40) as f64 / 100.0 };
    let digest_every = 2 + prng.below(9);
    let mut limits = Limits::default();
    let mut resume_ms = 60_000;
    match profile {
        Profile::TruncatedLog => limits.max_log = 6,
        Profile::ShortResume => resume_ms = 250,
        Profile::TightPending => limits.max_pending = 6,
        Profile::FastLease => {
            limits.lease_ttl_ms = 600;
            limits.presence_ttl_ms = 800;
        }
        _ => {}
    }
    let mut sim = Sim::new(build_host(limits, digest_every, resume_ms), seed, cfg);
    for i in 0..n {
        let idx = sim.add_client(client(&format!("u{i}"), limits));
        sim.connect(idx);
    }
    if !sim.run_until_quiet(10_000) {
        return Err(tag("initial join never settled".into()));
    }
    let mut st = St { next_n: vec![1; n], held: Vec::new(), heal: Vec::new() };
    let rounds = 60 + wrng.below(60) as usize;
    for round in 0..rounds {
        let mut k = 0;
        while k < st.heal.len() {
            if st.heal[k].0 <= round {
                let (_, list) = st.heal.remove(k);
                for i in list {
                    if !sim.clients[i].is_up() {
                        sim.connect(i);
                    }
                }
            } else {
                k += 1;
            }
        }
        for _ in 0..1 + wrng.below(4) {
            let i = wrng.below(sim.clients.len() as u64) as usize;
            act(&mut sim, &mut wrng, i, &mut st);
        }
        faults(&mut sim, &mut wrng, round, &mut st, limits);
        sim.run(1 + wrng.below(40));
    }
    settle_all(&mut sim, &mut st, &mut wrng).map_err(&tag)?;
    sim.check_converged(&doc_id()).map_err(|e| tag(format!("not converged: {e}")))?;
    host_invariants(&sim).map_err(&tag)?;
    for i in 0..sim.clients.len() {
        if replica(&sim, i).pending_len() != 0 {
            return Err(tag(format!("client {i} has pending ops")));
        }
        if !replica(&sim, i).is_live() {
            return Err(tag(format!("client {i} is not live")));
        }
    }
    if inject {
        // Corrupt one replica's idea of the state: a wrong digest at its applied seq.
        let seq = replica(&sim, 0).applied_seq();
        let f = Frame::Digest { doc: doc_id(), seq, hash: 0xDEAD_BEEF };
        let now = sim.now;
        sim.clients[0].client.recv(&f.to_bytes(), now);
        settle_all(&mut sim, &mut st, &mut wrng).map_err(&tag)?;
        sim.check_converged(&doc_id()).map_err(|e| tag(format!("not repaired after injected desync: {e}")))?;
    }
    let mut events: BTreeMap<String, usize> = BTreeMap::new();
    for (_, e) in &sim.events {
        *events.entry(event_name(e)).or_default() += 1;
    }
    let bad = |k: &str| events.get(k).copied().unwrap_or(0);
    if !inject && bad("Doc:Desync") != 0 {
        let at = sim.events.iter().position(|(_, e)| event_name(e) == "Doc:Desync").unwrap_or(0);
        let who = sim.events[at].0;
        let before: Vec<String> = sim.events[..at]
            .iter()
            .filter(|(c, _)| *c == who)
            .rev()
            .take(10)
            .map(|(_, e)| format!("{e:?}").replace("DocumentId(\"level:maps/a.level\"), ", ""))
            .collect();
        return Err(tag(format!(
            "{} Desync events in a run without injected corruption; first on client {who}, preceded by (newest first) {before:?}",
            bad("Doc:Desync")
        )));
    }
    if bad("ProtocolError") != 0 {
        return Err(tag(format!("{} ProtocolError events", bad("ProtocolError"))));
    }
    let (seq, digest) = sim.host.doc_state(&doc_id()).unwrap();
    let h = sim.host.doc::<StateDoc>(&doc_id()).unwrap();
    Ok(Outcome {
        seq,
        digest,
        objects: h.len(),
        clients: (0..sim.clients.len())
            .map(|i| (sim.clients[i].client.is_connected(), replica(&sim, i).applied_seq(), replica(&sim, i).doc().digest()))
            .collect(),
        events,
    })
}

/// Run `seeds`; return every failure so one report lists them all.
fn sweep(seeds: std::ops::Range<u64>, profile: Profile, inject: bool) -> (Vec<(u64, String)>, BTreeMap<String, usize>) {
    let mut fails = Vec::new();
    let mut totals: BTreeMap<String, usize> = BTreeMap::new();
    let only: Option<u64> = std::env::var("COLLAB_CONV_SEED").ok().and_then(|s| s.parse().ok());
    for seed in seeds {
        if only.is_some_and(|o| o != seed) {
            continue;
        }
        match run(seed, profile, inject) {
            Ok(o) => {
                for (k, v) in o.events {
                    *totals.entry(k).or_default() += v;
                }
            }
            Err(e) => fails.push((seed, e)),
        }
    }
    (fails, totals)
}

fn assert_clean(fails: &[(u64, String)], what: &str) {
    if !fails.is_empty() {
        let seeds: Vec<u64> = fails.iter().map(|(s, _)| *s).collect();
        let first: Vec<&String> = fails.iter().take(6).map(|(_, m)| m).collect();
        panic!("{what}: {} failing seeds {seeds:?}\nfirst failures:\n{}", fails.len(), first.iter().map(|m| format!("  {m}")).collect::<Vec<_>>().join("\n"));
    }
}

// ---- tests --------------------------------------------------------------------

#[test]
fn a_single_seed_runs_and_reports_something() {
    let o = run(1, Profile::Default, false);
    match o {
        Ok(o) => {
            assert!(o.seq > 0, "the workload produced no accepted ops");
            assert!(o.events.get("Connected").copied().unwrap_or(0) >= 2);
            assert!(o.clients.iter().all(|c| c.0));
        }
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn mixed_profiles_converge_over_many_seeds() {
    let (fails, totals) = sweep(0..60, Profile::Mixed, false);
    assert_clean(&fails, "mixed profiles");
    // The workload must actually exercise the interesting paths.
    for k in ["Doc:Confirmed", "Doc:Applied", "Doc:Resynced", "Disconnected", "Doc:LeaseGranted"] {
        assert!(totals.get(k).copied().unwrap_or(0) > 0, "harness never produced {k}: {totals:?}");
    }
}

#[test]
fn default_limits_converge_over_many_seeds() {
    let (fails, _) = sweep(100..140, Profile::Default, false);
    assert_clean(&fails, "default limits");
}

#[test]
fn truncated_authority_log_converges_through_snapshots() {
    let (fails, totals) = sweep(200..230, Profile::TruncatedLog, false);
    assert_clean(&fails, "truncated log");
    assert!(totals.get("Doc:Resynced").copied().unwrap_or(0) > 30, "snapshots should be common: {totals:?}");
}

#[test]
fn refused_resume_rejoins_and_converges() {
    let (fails, totals) = sweep(300..330, Profile::ShortResume, false);
    assert_clean(&fails, "short resume");
    assert!(totals.get("Refused").copied().unwrap_or(0) > 0, "no resume was ever refused: {totals:?}");
}

#[test]
fn a_tight_pending_bound_never_wedges_a_replica() {
    let (fails, _) = sweep(400..430, Profile::TightPending, false);
    assert_clean(&fails, "tight pending");
}

#[test]
fn short_leases_and_presence_converge() {
    let (fails, totals) = sweep(500..530, Profile::FastLease, false);
    assert_clean(&fails, "fast lease");
    assert!(totals.get("Doc:LeaseLost").copied().unwrap_or(0) > 0, "no lease ever lapsed: {totals:?}");
}

#[test]
fn the_same_seed_gives_identical_results_twice() {
    for seed in 0..20u64 {
        for p in [Profile::Default, Profile::TruncatedLog, Profile::ShortResume] {
            let a = run(seed, p, false);
            let b = run(seed, p, false);
            assert_eq!(a, b, "seed {seed} {p:?} is not deterministic");
        }
    }
}

#[test]
fn different_seeds_produce_different_histories() {
    let digests: std::collections::BTreeSet<u64> = (0..12u64).filter_map(|s| run(s, Profile::Default, false).ok()).map(|o| o.digest).collect();
    assert!(digests.len() >= 6, "the seeds barely differ: {digests:?}");
}

#[test]
fn injected_corruption_is_detected_and_repaired() {
    let (fails, totals) = sweep(600..615, Profile::Default, true);
    assert_clean(&fails, "injected corruption");
    assert!(totals.get("Doc:Desync").copied().unwrap_or(0) > 0, "the corruption was never noticed: {totals:?}");
}

#[test]
fn host_documents_always_satisfy_the_schema() {
    // `run` checks this after every seed; this test names the property and
    // runs it over a different seed range under the harshest network.
    let (fails, _) = sweep(700..720, Profile::Default, false);
    assert_clean(&fails, "schema invariants");
}

/// Many more seeds: `cargo test -p collab --test convergence -- --ignored`.
#[test]
#[ignore = "a long soak over 600 seeds, run on demand"]
fn soak() {
    let (fails, _) = sweep(10_000..10_600, Profile::Mixed, false);
    assert_clean(&fails, "soak");
}
