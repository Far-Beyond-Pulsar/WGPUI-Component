#![allow(dead_code)]
//! Shared fixture: one class exercising every policy axis, and helpers to stand
//! up a simulated session.

use collab::testkit::{NetCfg, Sim};
use collab::*;

#[derive(Default, Clone, Debug, PartialEq, Replicated)]
pub struct Light {
    #[replicate]
    pub color: [f32; 3],
    #[replicate(on_commit, min = 0.0, max = 100000.0)]
    pub intensity: f32,
    #[replicate(lease)]
    pub slot: u32,
    #[replicate(host_only)]
    pub tier: u8,
    #[replicate(presence)]
    pub pinned: bool,
    #[replicate(coalesce(50))]
    pub label: String,
    #[replicate(set_union)]
    pub tags: Vec<String>,
    #[replicate(custom(1))]
    pub peak: u32,
    #[replicate(role = admin)]
    pub admin_note: String,
    #[replicate(role = viewer)]
    pub viewer_note: String,
    /// No attribute: local, never replicated.
    pub local_cache: u32,
}

// Field indices in declaration order, for readable tests.
pub const COLOR: u16 = 0;
pub const INTENSITY: u16 = 1;
pub const SLOT: u16 = 2;
pub const TIER: u16 = 3;
pub const PINNED: u16 = 4;
pub const LABEL: u16 = 5;
pub const TAGS: u16 = 6;
pub const PEAK: u16 = 7;
pub const ADMIN_NOTE: u16 = 8;
pub const VIEWER_NOTE: u16 = 9;

pub fn max_merge(cur: &Value, inc: &Value) -> Value {
    match (cur, inc) {
        (Value::UInt(a), Value::UInt(b)) => Value::UInt(*a.max(b)),
        _ => inc.clone(),
    }
}

pub fn new_doc() -> StateDoc {
    StateDoc::new(vec![Light::schema()]).with_merge(1, max_merge)
}

pub fn schemas() -> Vec<(String, u64)> {
    vec![(Light::schema().name.to_string(), Light::schema().fingerprint())]
}

pub fn doc_id() -> DocumentId {
    DocumentId::new("level", "maps/a.level").unwrap()
}

pub fn host_with(role: Role, limits: Limits, digest_every: u64) -> Host {
    let mut cfg = HostConfig::new(schemas());
    cfg.limits = limits;
    cfg.digest_every = digest_every;
    let mut host = Host::new(cfg, Box::new(OpenAuth(role)));
    host.add_doc(doc_id(), new_doc()).unwrap();
    host
}

pub fn client(name: &str, limits: Limits) -> Client {
    let mut c = Client::new(name, schemas(), limits);
    c.add_doc(doc_id(), new_doc());
    c
}

/// A session with `n` connected clients and everything settled.
pub fn session(n: usize, seed: u64, cfg: NetCfg) -> Sim {
    session_with(n, seed, cfg, Role::Editor, Limits::default(), 0)
}

pub fn session_with(n: usize, seed: u64, cfg: NetCfg, role: Role, limits: Limits, digest_every: u64) -> Sim {
    let mut sim = Sim::new(host_with(role, limits, digest_every), seed, cfg);
    for i in 0..n {
        let i = sim.add_client(client(&format!("user{i}"), limits));
        sim.connect(i);
    }
    assert!(sim.run_until_quiet(5000), "session did not settle");
    sim
}

pub fn calm() -> NetCfg {
    NetCfg { min_delay: 5, max_delay: 30, drop_lossy: 0.0, dup_lossy: 0.0 }
}

pub fn pid(sim: &Sim, i: usize) -> u32 {
    sim.clients[i].client.participant().expect("connected")
}

pub fn obj(sim: &Sim, i: usize, n: u64) -> ObjectId {
    ObjectId { owner: pid(sim, i), n }
}

pub fn replica(sim: &Sim, i: usize) -> &DocReplica<StateDoc> {
    sim.clients[i].client.doc::<StateDoc>(&doc_id()).expect("doc")
}

pub fn edit(sim: &mut Sim, i: usize, op: StateOp) -> Result<u64, LocalError> {
    let now = sim.now;
    sim.clients[i].client.doc_mut::<StateDoc>(&doc_id()).expect("doc").local(op, now)
}

pub fn create(sim: &mut Sim, i: usize, n: u64, light: &Light) -> ObjectId {
    let o = obj(sim, i, n);
    let op = replica(sim, i).doc().create_op(o, light).expect("class registered");
    edit(sim, i, op).expect("create");
    o
}

pub fn field(sim: &Sim, i: usize, o: ObjectId, f: u16) -> Option<Value> {
    replica(sim, i).doc().field(o, f).cloned()
}

pub fn events(sim: &mut Sim, i: usize) -> Vec<DocEvent> {
    let mut out = Vec::new();
    sim.events.retain(|(c, e)| {
        if *c == i {
            if let ClientEvent::Doc(_, d) = e {
                out.push(d.clone());
            }
            false
        } else {
            true
        }
    });
    out
}

pub fn settle(sim: &mut Sim) {
    assert!(sim.run_until_quiet(20_000), "did not settle");
}

pub fn assert_converged(sim: &Sim) {
    if let Err(e) = sim.check_converged(&doc_id()) {
        panic!("not converged: {e}");
    }
}
