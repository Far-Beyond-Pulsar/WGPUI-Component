//! The authority, driven with raw frames (no `Client`): authorization, op
//! handling, leases, the host's own edits and batch atomicity.

mod common;
use collab::host::HostMetrics;
use collab::protocol::VERSION;
use collab::statedoc::OBJECT_FIELD;
use collab::testkit::NetCfg;
use collab::*;
use common::*;
use std::collections::BTreeSet;

/// A second class with a text field, for the Text-merge rules.
#[derive(Default, Clone, Debug, PartialEq, Replicated)]
pub struct Note {
    #[replicate(text)]
    pub body: String,
}

fn make_doc() -> StateDoc {
    StateDoc::new(vec![Light::schema(), Note::schema()]).with_merge(1, max_merge)
}
fn host_schemas() -> Vec<(String, u64)> {
    vec![
        (Light::schema().name.to_string(), Light::schema().fingerprint()),
        (Note::schema().name.to_string(), Note::schema().fingerprint()),
    ]
}

// ---------------------------------------------------------------------------
// Raw-frame rig: drives `Host` directly, independent of `Client`.
// ---------------------------------------------------------------------------

/// Role by name: `reject*` fails, `admin*` needs auth bytes `pw`, `viewer*` is a
/// viewer, everything else an editor.
struct ByName;
impl Authenticator for ByName {
    fn authenticate(&mut self, name: &str, auth: &[u8]) -> Result<Role, ()> {
        if name.starts_with("reject") {
            Err(())
        } else if name.starts_with("admin") {
            if auth == b"pw" {
                Ok(Role::Admin)
            } else {
                Err(())
            }
        } else if name.starts_with("viewer") {
            Ok(Role::Viewer)
        } else {
            Ok(Role::Editor)
        }
    }
}

struct Rig {
    host: Host,
    now: u64,
    lim: Limits,
    next_conn: ConnId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct P {
    conn: ConnId,
    pid: u32,
    token: u64,
}

fn hello(name: &str, auth: &[u8]) -> Frame {
    Frame::Hello { version: VERSION, name: name.to_string(), resume: None, schemas: host_schemas(), auth: auth.to_vec() }
}
fn resume_hello(name: &str, pid: u32, token: u64) -> Frame {
    Frame::Hello { version: VERSION, name: name.to_string(), resume: Some((pid, token)), schemas: host_schemas(), auth: vec![] }
}
fn oid(p: P, n: u64) -> ObjectId {
    ObjectId { owner: p.pid, n }
}
fn light_create(obj: ObjectId, l: &Light) -> StateOp {
    StateOp::Create { obj, class: 0, init: l.to_values() }
}
fn light_op(p: P, n: u64, l: &Light) -> StateOp {
    light_create(oid(p, n), l)
}
fn set(o: ObjectId, f: u16, v: Value) -> StateOp {
    StateOp::set(o, f, v)
}
fn col(r: f64, g: f64, b: f64) -> Value {
    Value::List(vec![Value::Float(r), Value::Float(g), Value::Float(b)])
}
fn s(v: &str) -> Value {
    Value::Str(v.to_string())
}
fn rj(code: RejectCode, detail: u32) -> Reject {
    Reject::with(code, detail)
}
fn key(o: ObjectId, f: u16) -> FieldKey {
    FieldKey { obj: o, field: f }
}
/// `(seq, from, n)` of every Accepted, in order.
fn accepted(fs: &[Frame]) -> Vec<(u64, u32, u64)> {
    fs.iter()
        .filter_map(|f| match f {
            Frame::Accepted { seq, from, n, .. } => Some((*seq, *from, *n)),
            _ => None,
        })
        .collect()
}
fn rejected(fs: &[Frame]) -> Vec<(u64, Reject)> {
    fs.iter()
        .filter_map(|f| match f {
            Frame::Rejected { n, reject, .. } => Some((*n, *reject)),
            _ => None,
        })
        .collect()
}
fn only_reject(fs: &[Frame]) -> Reject {
    assert_eq!(fs.len(), 1, "expected exactly one frame, got {fs:?}");
    match &fs[0] {
        Frame::Rejected { reject, .. } => *reject,
        o => panic!("expected Rejected, got {o:?}"),
    }
}
fn is_left(f: &Frame, who: u32) -> bool {
    matches!(f, Frame::Presence { from, counter, data, .. } if *from == who && *counter == u64::MAX && data.is_empty())
}

impl Rig {
    fn new() -> Rig {
        Rig::with(|_| {})
    }
    fn limits(l: Limits) -> Rig {
        Rig::with(move |c| c.limits = l)
    }
    fn with(f: impl FnOnce(&mut HostConfig)) -> Rig {
        let mut cfg = HostConfig::new(host_schemas());
        f(&mut cfg);
        let lim = cfg.limits;
        let mut host = Host::new(cfg, Box::new(ByName));
        host.add_doc(doc_id(), make_doc()).unwrap();
        Rig { host, now: 1000, lim, next_conn: 1 }
    }

    fn dec(&self, o: &Out) -> Frame {
        Frame::from_bytes(&o.bytes, self.lim).expect("the host only emits decodable frames")
    }
    fn to(&self, outs: &[Out], c: ConnId) -> Vec<Frame> {
        outs.iter().filter(|o| o.conn == c).map(|o| self.dec(o)).collect()
    }
    fn conns_of(&self, outs: &[Out]) -> BTreeSet<ConnId> {
        outs.iter().map(|o| o.conn).collect()
    }
    fn open(&mut self) -> ConnId {
        let c = self.next_conn;
        self.next_conn += 1;
        self.host.connect(c);
        c
    }
    fn send(&mut self, c: ConnId, f: &Frame) -> Vec<Out> {
        self.host.recv(c, &f.to_bytes(), self.now)
    }
    fn raw(&mut self, c: ConnId, bytes: &[u8]) -> Vec<Out> {
        self.host.recv(c, bytes, self.now)
    }
    /// Send a frame and return the frames addressed back to the sender.
    fn say(&mut self, c: ConnId, f: &Frame) -> Vec<Frame> {
        let o = self.send(c, f);
        self.to(&o, c)
    }
    fn peer_auth(&mut self, name: &str, auth: &[u8]) -> P {
        let c = self.open();
        let fs = self.say(c, &hello(name, auth));
        match fs.as_slice() {
            [Frame::Welcome { participant, token, .. }] => P { conn: c, pid: *participant, token: *token },
            o => panic!("expected Welcome, got {o:?}"),
        }
    }
    fn peer(&mut self, name: &str) -> P {
        self.peer_auth(name, &[])
    }
    fn join_doc(&mut self, p: P) -> Vec<Frame> {
        let t = self.host.term();
        self.say(p.conn, &Frame::JoinDoc { doc: doc_id(), last_seq: None, term: t })
    }
    fn join_at(&mut self, p: P, last_seq: Option<u64>, term: u64) -> Vec<Frame> {
        self.say(p.conn, &Frame::JoinDoc { doc: doc_id(), last_seq, term })
    }
    fn member_auth(&mut self, name: &str, auth: &[u8]) -> P {
        let p = self.peer_auth(name, auth);
        let fs = self.join_doc(p);
        assert!(matches!(fs.first(), Some(Frame::Joined { snapshot: true, .. })), "join gave {fs:?}");
        p
    }
    fn member(&mut self, name: &str) -> P {
        self.member_auth(name, &[])
    }
    fn submit(&mut self, p: P, n: u64, op: &StateOp) -> Vec<Out> {
        self.send(p.conn, &Frame::Submit { doc: doc_id(), n, op: op.to_bytes() })
    }
    fn submit_bytes(&mut self, p: P, n: u64, op: Vec<u8>) -> Vec<Out> {
        self.send(p.conn, &Frame::Submit { doc: doc_id(), n, op })
    }
    /// Create a default light as `p` with op number `n`; asserts it was accepted.
    fn make(&mut self, p: P, n: u64) -> ObjectId {
        self.make_with(p, n, &Light::default())
    }
    fn make_with(&mut self, p: P, n: u64, l: &Light) -> ObjectId {
        let outs = self.submit(p, n, &light_op(p, n, l));
        let fs = self.to(&outs, p.conn);
        assert_eq!(accepted(&fs).len(), 1, "create was not accepted: {fs:?}");
        oid(p, n)
    }
    fn seq(&self) -> u64 {
        self.host.doc_state(&doc_id()).unwrap().0
    }
    fn digest(&self) -> u64 {
        self.host.doc_state(&doc_id()).unwrap().1
    }
    fn state(&self) -> &StateDoc {
        self.host.doc::<StateDoc>(&doc_id()).unwrap()
    }
    fn role_of(&self, pid: u32) -> Role {
        self.host.participants().into_iter().find(|p| p.0 == pid).expect("participant").2
    }
    fn connected(&self, pid: u32) -> bool {
        self.host.participants().into_iter().find(|p| p.0 == pid).map_or(false, |p| p.3)
    }
}

fn lim_with(f: impl FnOnce(&mut Limits)) -> Limits {
    let mut l = Limits::default();
    f(&mut l);
    l
}

// ===========================================================================
// AUTHORIZATION
// ===========================================================================

#[test]
fn viewer_cannot_create() {
    let mut r = Rig::new();
    let v = r.member("viewer1");
    let outs = r.submit(v, 1, &light_op(v, 1, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, v.conn)), rj(RejectCode::Unauthorized, OBJECT_FIELD as u32));
    assert_eq!(r.seq(), 0);
    assert_eq!(r.state().len(), 0);
}

#[test]
fn viewer_cannot_set_an_editor_field() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let v = r.member("viewer1");
    let o = r.make(e, 1);
    let outs = r.submit(v, 1, &set(o, COLOR, col(1.0, 0.0, 0.0)));
    assert_eq!(only_reject(&r.to(&outs, v.conn)), rj(RejectCode::Unauthorized, COLOR as u32));
    assert_eq!(r.seq(), 1);
    assert_eq!(r.state().field(o, COLOR), Some(&col(0.0, 0.0, 0.0)));
}

#[test]
fn viewer_cannot_delete() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let v = r.member("viewer1");
    let o = r.make(e, 1);
    let outs = r.submit(v, 1, &StateOp::Delete { obj: o });
    assert_eq!(only_reject(&r.to(&outs, v.conn)), rj(RejectCode::Unauthorized, OBJECT_FIELD as u32));
    assert!(r.state().contains(o));
}

#[test]
fn viewer_can_write_the_viewer_level_field() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let v = r.member("viewer1");
    let o = r.make(e, 1);
    let outs = r.submit(v, 1, &set(o, VIEWER_NOTE, s("hello")));
    assert_eq!(accepted(&r.to(&outs, v.conn)), vec![(2, v.pid, 1)]);
    assert_eq!(accepted(&r.to(&outs, e.conn)), vec![(2, v.pid, 1)]);
    assert_eq!(r.state().field(o, VIEWER_NOTE), Some(&s("hello")));
}

#[test]
fn editor_cannot_write_the_admin_field() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let before = r.digest();
    let outs = r.submit(e, 2, &set(o, ADMIN_NOTE, s("x")));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::Unauthorized, ADMIN_NOTE as u32));
    assert_eq!(r.seq(), 1);
    assert_eq!(r.digest(), before);
}

#[test]
fn editor_cannot_write_the_host_only_field() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.submit(e, 2, &set(o, TIER, Value::UInt(3)));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::HostOnly, TIER as u32));
    assert_eq!(r.state().field(o, TIER), Some(&Value::UInt(0)));
}

#[test]
fn admin_can_write_admin_and_host_only_fields() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let a = r.member_auth("admin1", b"pw");
    assert_eq!(r.role_of(a.pid), Role::Admin);
    let o = r.make(e, 1);
    let outs = r.submit(a, 1, &set(o, ADMIN_NOTE, s("n")));
    assert_eq!(accepted(&r.to(&outs, a.conn)), vec![(2, a.pid, 1)]);
    let outs = r.submit(a, 2, &set(o, TIER, Value::UInt(9)));
    assert_eq!(accepted(&r.to(&outs, e.conn)), vec![(3, a.pid, 2)]);
    assert_eq!(r.state().field(o, ADMIN_NOTE), Some(&s("n")));
    assert_eq!(r.state().field(o, TIER), Some(&Value::UInt(9)));
}

#[test]
fn presence_only_field_is_not_replicated() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.submit(e, 2, &set(o, PINNED, Value::Bool(true)));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::NotReplicated, PINNED as u32));
    assert_eq!(r.state().field(o, PINNED), Some(&Value::Bool(false)));
}

#[test]
fn admin_cannot_write_the_presence_only_field_either() {
    let mut r = Rig::new();
    let a = r.member_auth("admin1", b"pw");
    let o = r.make(a, 1);
    let outs = r.submit(a, 2, &set(o, PINNED, Value::Bool(true)));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::NotReplicated, PINNED as u32));
}

#[test]
fn create_cannot_smuggle_a_presence_only_value_into_state() {
    // Intended: a presence-only field is "never stored" (Mode docs), so a create
    // may not seed it either.
    let mut r = Rig::new();
    let e = r.member("ed");
    let outs = r.submit(e, 1, &light_op(e, 1, &Light { pinned: true, ..Default::default() }));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::NotReplicated, PINNED as u32));
    assert_eq!(r.state().len(), 0);
}

#[test]
fn local_field_is_not_addressable() {
    // `local_cache` has no `#[replicate]`, so it is field index 10: past the schema.
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.submit(e, 2, &set(o, 10, Value::UInt(1)));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::UnknownField, 10));
}

#[test]
fn unknown_field_index_is_rejected_with_the_index() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    for (n, f) in [(2u64, 50u16), (3, u16::MAX), (4, 11)] {
        let outs = r.submit(e, n, &set(o, f, Value::UInt(0)));
        assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::UnknownField, f as u32));
    }
}

#[test]
fn unknown_object_is_rejected_for_every_object_op() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let ghost = ObjectId { owner: e.pid, n: 99 };
    let ops = [
        set(ghost, COLOR, col(1.0, 1.0, 1.0)),
        StateOp::Delete { obj: ghost },
        StateOp::SetAdd { obj: ghost, field: TAGS, items: vec![s("a")] },
        StateOp::SetRemove { obj: ghost, field: TAGS, items: vec![s("a")] },
    ];
    for (i, op) in ops.iter().enumerate() {
        let outs = r.submit(e, i as u64 + 1, op);
        assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::UnknownObject, 0), "op {i}");
    }
    assert_eq!(r.seq(), 0);
}

#[test]
fn unknown_class_is_rejected() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let op = StateOp::Create { obj: oid(e, 1), class: 9, init: vec![] };
    let outs = r.submit(e, 1, &op);
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::UnknownClass, 0));
}

#[test]
fn create_with_the_wrong_number_of_values_is_a_bad_value() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let mut init = Light::default().to_values();
    init.pop();
    let outs = r.submit(e, 1, &StateOp::Create { obj: oid(e, 1), class: 0, init });
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::BadValue, 0));
}

#[test]
fn creating_an_existing_object_is_exists() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.submit(e, 2, &light_create(o, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::Exists, 0));
    assert_eq!(r.seq(), 1);
}

#[test]
fn bad_values_are_rejected_with_the_field() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let cases: Vec<(u16, Value)> = vec![
        (INTENSITY, Value::Float(-1.0)),
        (INTENSITY, Value::Float(200000.0)),
        (INTENSITY, Value::Float(f64::NAN)),
        (INTENSITY, s("loud")),
        (COLOR, col(f64::INFINITY, 0.0, 0.0)),
        (COLOR, Value::List(vec![Value::UInt(1)])),
        (LABEL, s(&"x".repeat(2000))),
    ];
    for (i, (f, v)) in cases.into_iter().enumerate() {
        let outs = r.submit(e, i as u64 + 2, &set(o, f, v));
        assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::BadValue, f as u32), "case {i}");
    }
    assert_eq!(r.seq(), 1);
}

#[test]
fn set_ops_on_a_non_set_field_are_wrong_op() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.submit(e, 2, &StateOp::SetAdd { obj: o, field: COLOR, items: vec![Value::Float(1.0)] });
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::WrongOp, COLOR as u32));
    let outs = r.submit(e, 3, &StateOp::SetRemove { obj: o, field: LABEL, items: vec![s("a")] });
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::WrongOp, LABEL as u32));
}

#[test]
fn set_union_add_and_remove_are_applied_by_the_authority() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    r.submit(e, 2, &StateOp::SetAdd { obj: o, field: TAGS, items: vec![s("b"), s("a"), s("b")] });
    assert_eq!(r.state().field(o, TAGS), Some(&Value::List(vec![s("a"), s("b")])));
    r.submit(e, 3, &StateOp::SetRemove { obj: o, field: TAGS, items: vec![s("a"), s("zzz")] });
    assert_eq!(r.state().field(o, TAGS), Some(&Value::List(vec![s("b")])));
}

#[test]
fn text_field_cannot_be_set_by_a_plain_op() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = ObjectId { owner: e.pid, n: 1 };
    let outs = r.submit(e, 1, &StateOp::Create { obj: o, class: 1, init: vec![s("")] });
    assert_eq!(accepted(&r.to(&outs, e.conn)).len(), 1);
    let outs = r.submit(e, 2, &set(o, 0, s("hello")));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::WrongOp, 0));
    assert_eq!(r.state().field(o, 0), Some(&s("")));
}

#[test]
fn text_field_cannot_be_seeded_non_empty_at_create() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let outs = r.submit(e, 1, &StateOp::Create { obj: oid(e, 1), class: 1, init: vec![s("seed")] });
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::WrongOp, 0));
    assert_eq!(r.state().len(), 0);
}

#[test]
fn custom_merge_runs_on_the_authority() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    r.submit(e, 2, &set(o, PEAK, Value::UInt(9)));
    r.submit(e, 3, &set(o, PEAK, Value::UInt(4)));
    assert_eq!(r.state().field(o, PEAK), Some(&Value::UInt(9)), "max_merge keeps the larger value");
    r.submit(e, 4, &set(o, PEAK, Value::UInt(12)));
    assert_eq!(r.state().field(o, PEAK), Some(&Value::UInt(12)));
}

// ----- create rules -----

#[test]
fn create_with_a_foreign_owner_is_not_owner() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.submit(a, 1, &light_create(ObjectId { owner: b.pid, n: 1 }, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::NotOwner, b.pid));
    assert_eq!(r.state().len(), 0);
}

#[test]
fn an_admin_may_create_on_behalf_of_another_owner() {
    let mut r = Rig::new();
    let b = r.member("b");
    let a = r.member_auth("admin1", b"pw");
    let o = ObjectId { owner: b.pid, n: 5 };
    let outs = r.submit(a, 1, &light_create(o, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, a.conn)), vec![(1, a.pid, 1)], "from is the admin, not the owner");
    assert!(r.state().contains(o));
}

#[test]
fn an_editor_may_create_an_admin_field_class_at_its_defaults() {
    let mut r = Rig::new();
    let e = r.member("ed");
    r.make_with(e, 1, &Light { viewer_note: "fine".into(), color: [1.0, 0.5, 0.25], ..Default::default() });
    assert_eq!(r.seq(), 1);
}

#[test]
fn create_with_a_non_default_admin_field_is_unauthorized_with_the_field_index() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let outs = r.submit(e, 1, &light_op(e, 1, &Light { admin_note: "x".into(), ..Default::default() }));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::Unauthorized, ADMIN_NOTE as u32));
    assert_eq!(r.state().len(), 0);
}

#[test]
fn create_with_a_non_default_host_only_field_is_host_only() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let outs = r.submit(e, 1, &light_op(e, 1, &Light { tier: 4, ..Default::default() }));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::HostOnly, TIER as u32));
}

#[test]
fn an_admin_may_create_with_privileged_fields_set() {
    let mut r = Rig::new();
    let a = r.member_auth("admin1", b"pw");
    let o = r.make_with(a, 1, &Light { tier: 4, admin_note: "boss".into(), ..Default::default() });
    assert_eq!(r.state().field(o, TIER), Some(&Value::UInt(4)));
    assert_eq!(r.state().field(o, ADMIN_NOTE), Some(&s("boss")));
}

#[test]
fn create_with_a_lease_field_value_needs_no_lease() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make_with(e, 1, &Light { slot: 5, ..Default::default() });
    assert_eq!(r.state().field(o, SLOT), Some(&Value::UInt(5)));
}

#[test]
fn create_with_an_out_of_range_value_is_a_bad_value() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let outs = r.submit(e, 1, &light_op(e, 1, &Light { intensity: -4.0, ..Default::default() }));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::BadValue, INTENSITY as u32));
}

#[test]
fn delete_by_any_editor_is_structural() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let o = r.make(a, 1);
    let outs = r.submit(b, 1, &StateOp::Delete { obj: o });
    assert_eq!(accepted(&r.to(&outs, a.conn)), vec![(2, b.pid, 1)]);
    assert!(!r.state().contains(o));
}

// ----- roles over time -----

#[test]
fn set_role_demotes_a_live_participant() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.host.set_role(e.pid, Role::Viewer);
    assert_eq!(r.to(&outs, e.conn), vec![Frame::RoleChanged { role: Role::Viewer as u8 }]);
    assert_eq!(outs.len(), 1);
    assert_eq!(r.role_of(e.pid), Role::Viewer);
    let outs = r.submit(e, 2, &set(o, COLOR, col(1.0, 1.0, 1.0)));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::Unauthorized, COLOR as u32));
    // The viewer-level field is still open to the demoted participant.
    let outs = r.submit(e, 3, &set(o, VIEWER_NOTE, s("ok")));
    assert_eq!(accepted(&r.to(&outs, e.conn)).len(), 1);
}

#[test]
fn set_role_promotes_a_live_participant() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    let outs = r.host.set_role(e.pid, Role::Admin);
    assert_eq!(r.to(&outs, e.conn), vec![Frame::RoleChanged { role: 2 }]);
    let outs = r.submit(e, 2, &set(o, ADMIN_NOTE, s("now allowed")));
    assert_eq!(accepted(&r.to(&outs, e.conn)).len(), 1);
}

#[test]
fn set_role_for_an_unknown_participant_does_nothing() {
    let mut r = Rig::new();
    let _ = r.member("ed");
    assert!(r.host.set_role(999, Role::Admin).is_empty());
}

#[test]
fn set_role_on_a_disconnected_participant_sends_nothing_but_sticks() {
    let mut r = Rig::new();
    let e = r.member("ed");
    r.host.disconnect(e.conn, r.now);
    assert!(r.host.set_role(e.pid, Role::Viewer).is_empty());
    assert_eq!(r.role_of(e.pid), Role::Viewer);
}

#[test]
fn a_demoted_lease_holder_can_no_longer_write_the_field() {
    let mut r = Rig::new();
    let e = r.member("ed");
    let o = r.make(e, 1);
    r.send(e.conn, &Frame::LeaseReq { doc: doc_id(), key: key(o, SLOT) });
    r.host.set_role(e.pid, Role::Viewer);
    let outs = r.submit(e, 2, &set(o, SLOT, Value::UInt(1)));
    assert_eq!(only_reject(&r.to(&outs, e.conn)), rj(RejectCode::Unauthorized, SLOT as u32));
}

#[test]
fn kick_sends_bye_and_removes_the_participant() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.host.kick(a.pid, r.now);
    let to_a = r.to(&outs, a.conn);
    assert_eq!(to_a.first(), Some(&Frame::Bye { code: 3 }));
    assert!(r.host.participants().iter().all(|p| p.0 != a.pid));
    // Everyone else learns the participant left.
    assert!(r.to(&outs, b.conn).iter().any(|f| is_left(f, a.pid)));
    // The connection is gone: nothing it sends is processed.
    assert!(r.submit(a, 1, &light_op(a, 1, &Light::default())).is_empty());
    assert_eq!(r.seq(), 0);
}

#[test]
fn kick_releases_the_leases_of_the_kicked() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let o = r.make(a, 1);
    r.send(a.conn, &Frame::LeaseReq { doc: doc_id(), key: key(o, SLOT) });
    let outs = r.host.kick(a.pid, r.now);
    assert!(r.to(&outs, b.conn).contains(&Frame::LeaseFree { doc: doc_id(), key: key(o, SLOT) }));
    let fs = r.say(b.conn, &Frame::LeaseReq { doc: doc_id(), key: key(o, SLOT) });
    assert!(matches!(fs.as_slice(), [Frame::LeaseGrant { holder, .. }] if *holder == b.pid));
}

#[test]
fn kicked_participant_cannot_resume() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.host.kick(a.pid, r.now);
    let c = r.open();
    let fs = r.say(c, &resume_hello("a", a.pid, a.token));
    assert_eq!(fs, vec![Frame::Refuse { reason: RefuseReason::BadResume, detail: 0 }]);
}

#[test]
fn kick_of_a_disconnected_participant_removes_it_quietly() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.host.disconnect(a.conn, r.now);
    assert!(r.host.kick(a.pid, r.now).is_empty());
    assert!(r.host.participants().is_empty());
}

#[test]
fn kick_of_an_unknown_participant_is_a_no_op() {
    let mut r = Rig::new();
    let _ = r.member("a");
    assert!(r.host.kick(42, r.now).is_empty());
    assert_eq!(r.host.participants().len(), 1);
}

#[test]
fn accepted_from_is_always_the_authenticated_participant() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.submit(a, 1, &light_op(a, 1, &Light::default()));
    let outs2 = r.submit(b, 1, &light_op(b, 1, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, b.conn)), vec![(1, a.pid, 1)]);
    assert_eq!(accepted(&r.to(&outs2, a.conn)), vec![(2, b.pid, 1)]);
    // The only way to claim another identity is the object owner, and that is refused.
    let outs = r.submit(a, 2, &light_create(ObjectId { owner: b.pid, n: 9 }, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::NotOwner, b.pid));
}

// ===========================================================================
// OPS
// ===========================================================================

#[test]
fn seq_is_contiguous_and_starts_at_one() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let obs = r.peer("obs");
    let mut n = [0u64; 2];
    for i in 0..20u64 {
        let (p, k) = if i % 2 == 0 { (a, 0) } else { (b, 1) };
        n[k] += 1;
        r.submit(p, n[k], &light_op(p, n[k], &Light::default()));
    }
    // Replay for the observer proves the whole ordered history.
    let t = r.host.term();
    let fs = r.join_at(obs, Some(0), t);
    assert!(matches!(fs[0], Frame::Joined { snapshot: false, seq: 20, .. }), "{:?}", fs[0]);
    let acc = accepted(&fs);
    assert_eq!(acc.iter().map(|x| x.0).collect::<Vec<_>>(), (1..=20).collect::<Vec<_>>());
    for (i, (seq, from, n)) in acc.iter().enumerate() {
        let expect = if i % 2 == 0 { a.pid } else { b.pid };
        assert_eq!(*from, expect, "seq {seq}");
        assert_eq!(*n, i as u64 / 2 + 1);
    }
}

#[test]
fn accepted_carries_the_submitted_op_bytes_unchanged() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let op = light_op(a, 1, &Light { label: "hi".into(), ..Default::default() });
    let outs = r.submit(a, 1, &op);
    for c in [a.conn, b.conn] {
        match r.to(&outs, c).as_slice() {
            [Frame::Accepted { doc, seq: 1, from, n: 1, op: bytes }] => {
                assert_eq!(doc, &doc_id());
                assert_eq!(*from, a.pid);
                assert_eq!(bytes, &op.to_bytes());
            }
            o => panic!("unexpected {o:?}"),
        }
    }
}

#[test]
fn accepted_reaches_every_member_including_the_author_and_no_one_else() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outsider = r.peer("c");
    let _stranger = r.open();
    let outs = r.submit(a, 1, &light_op(a, 1, &Light::default()));
    assert_eq!(r.conns_of(&outs), BTreeSet::from([a.conn, b.conn]));
    assert!(r.to(&outs, outsider.conn).is_empty());
    assert_eq!(outs.len(), 2);
}

#[test]
fn accepted_is_not_sent_to_a_disconnected_member() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    r.host.disconnect(b.conn, r.now);
    let outs = r.submit(a, 1, &light_op(a, 1, &Light::default()));
    assert_eq!(r.conns_of(&outs), BTreeSet::from([a.conn]));
}

#[test]
fn submit_without_joining_is_not_member_and_changes_nothing() {
    let mut r = Rig::new();
    let p = r.peer("a");
    let outs = r.submit(p, 1, &light_op(p, 1, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, p.conn)), rj(RejectCode::NotMember, 0));
    assert_eq!(r.seq(), 0);
    assert_eq!(r.host.metrics().malformed, 0, "NotMember is not a protocol violation");
    // After joining the same op number is usable: the refusal was not remembered.
    r.join_doc(p);
    let outs = r.submit(p, 1, &light_op(p, 1, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, p.conn)), vec![(1, p.pid, 1)]);
}

#[test]
fn submit_after_leave_is_not_member() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.send(a.conn, &Frame::Leave { doc: doc_id() });
    let outs = r.submit(a, 1, &light_op(a, 1, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::NotMember, 0));
}

#[test]
fn submit_to_an_unknown_document_is_unknown_document() {
    let mut r = Rig::new();
    let a = r.member("a");
    let other = DocumentId::new("level", "maps/zzz.level").unwrap();
    let fs = r.say(a.conn, &Frame::Submit { doc: other, n: 7, op: light_op(a, 1, &Light::default()).to_bytes() });
    assert_eq!(fs.len(), 1);
    assert!(matches!(&fs[0], Frame::Rejected { n: 7, reject, .. } if *reject == rj(RejectCode::UnknownDocument, 0)), "{fs:?}");
    assert_eq!(r.seq(), 0);
}

#[test]
fn duplicate_submit_of_an_accepted_op_is_idempotent() {
    let mut r = Rig::new();
    let a = r.member("a");
    let _b = r.member("b");
    let op = light_op(a, 1, &Light::default());
    let first = r.submit(a, 1, &op);
    assert_eq!(first.len(), 2);
    let again = r.submit(a, 1, &op);
    assert!(again.is_empty(), "no second Accepted, no Rejected: {again:?}");
    let third = r.submit(a, 1, &op);
    assert!(third.is_empty());
    assert_eq!(r.seq(), 1);
    assert_eq!(r.state().len(), 1);
}

#[test]
fn duplicate_of_an_accepted_op_is_not_counted_as_a_second_accept() {
    let mut r = Rig::new();
    let a = r.member("a");
    let op = light_op(a, 1, &Light::default());
    r.submit(a, 1, &op);
    r.submit(a, 1, &op);
    assert_eq!(r.host.metrics().accepted, 1, "one op was accepted; the duplicate was a no-op");
}

#[test]
fn duplicate_of_a_rejected_op_resends_the_same_rejection() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let o = r.make(a, 1);
    let bad = set(o, ADMIN_NOTE, s("x"));
    let first = r.submit(a, 2, &bad);
    let want = only_reject(&r.to(&first, a.conn));
    assert_eq!(want, rj(RejectCode::Unauthorized, ADMIN_NOTE as u32));
    // Even if the retry carries a different (here valid) payload, the n was decided.
    let again = r.submit(a, 2, &set(o, COLOR, col(1.0, 1.0, 1.0)));
    assert_eq!(r.to(&again, a.conn), vec![Frame::Rejected { doc: doc_id(), n: 2, reject: want }]);
    assert!(r.to(&again, b.conn).is_empty());
    assert_eq!(r.seq(), 1);
    assert_eq!(r.state().field(o, COLOR), Some(&col(0.0, 0.0, 0.0)));
}

#[test]
fn op_number_older_than_the_window_is_stale() {
    let mut r = Rig::limits(lim_with(|l| l.max_outcomes = 4));
    let a = r.member("a");
    for n in 1..=10 {
        r.make(a, n);
    }
    // 1..=6 fell out of the window; 7..=10 are remembered.
    for n in [1u64, 3, 6] {
        let outs = r.submit(a, n, &light_op(a, n, &Light::default()));
        assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Stale, 0), "n={n}");
    }
    for n in [7u64, 10] {
        assert!(r.submit(a, n, &light_op(a, n, &Light::default())).is_empty(), "n={n} is a remembered accept");
    }
    assert_eq!(r.seq(), 10);
}

#[test]
fn a_lower_op_number_than_already_processed_never_applies() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.make(a, 5);
    let outs = r.submit(a, 3, &light_op(a, 3, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Stale, 0));
    assert!(!r.state().contains(oid(a, 3)));
}

#[test]
fn op_numbers_are_per_participant() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    r.make(a, 5);
    // b's n=1 is unrelated to a's high of 5.
    let outs = r.submit(b, 1, &light_op(b, 1, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, b.conn)), vec![(2, b.pid, 1)]);
}

#[test]
fn malformed_op_bytes_are_rejected_and_are_a_strike() {
    let valid = {
        let mut r = Rig::new();
        let a = r.member("a");
        light_op(a, 1, &Light::default()).to_bytes()
    };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("unknown tag", vec![0xff, 1, 2, 3]),
        ("truncated", valid[..valid.len() - 1].to_vec()),
        ("trailing byte", {
            let mut v = valid.clone();
            v.push(0);
            v
        }),
    ];
    for (name, bytes) in cases {
        let mut r = Rig::new();
        let a = r.member("a");
        let outs = r.submit_bytes(a, 1, bytes);
        assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0), "{name}");
        assert_eq!(r.host.metrics().malformed, 1, "{name}: counts as a strike");
        assert_eq!(r.seq(), 0, "{name}");
    }
}

#[test]
fn nested_batch_is_malformed() {
    let mut r = Rig::new();
    let a = r.member("a");
    let outs = r.submit(a, 1, &StateOp::Batch(vec![StateOp::Batch(vec![])]));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0));
}

#[test]
fn op_over_a_decode_limit_is_malformed() {
    let mut r = Rig::limits(lim_with(|l| {
        l.max_batch = 2;
        l.max_list = 12;
        l.max_strikes = 100;
    }));
    let a = r.member("a");
    let o = r.make(a, 1);
    let batch = StateOp::Batch(vec![set(o, VIEWER_NOTE, s("1")), set(o, VIEWER_NOTE, s("2")), set(o, VIEWER_NOTE, s("3"))]);
    let outs = r.submit(a, 2, &batch);
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0), "batch of 3 > max_batch 2");
    let tags = Value::List((0..13).map(|i| s(&i.to_string())).collect());
    let outs = r.submit(a, 3, &set(o, TAGS, tags));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0), "list of 13 > max_list 12");
    // A batch at the limit is fine.
    let ok = StateOp::Batch(vec![set(o, VIEWER_NOTE, s("1")), set(o, VIEWER_NOTE, s("2"))]);
    let outs = r.submit(a, 4, &ok);
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1);
}

#[test]
fn a_string_over_max_string_is_malformed_not_bad_value() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let outs = r.submit(a, 2, &set(o, LABEL, s(&"y".repeat(70_000))));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0));
}

#[test]
fn a_submit_frame_over_max_frame_is_dropped_and_a_strike() {
    let mut r = Rig::limits(lim_with(|l| l.max_frame = 2048));
    let a = r.member("a");
    let outs = r.submit_bytes(a, 1, vec![0u8; 3000]);
    assert!(outs.is_empty());
    assert_eq!(r.host.metrics().malformed, 1);
    assert_eq!(r.seq(), 0);
}

#[test]
fn malformed_ops_drop_the_connection_after_max_strikes() {
    let mut r = Rig::limits(lim_with(|l| l.max_strikes = 3));
    let a = r.member("a");
    let b = r.member("b");
    for n in 1..=2 {
        let outs = r.submit_bytes(a, n, vec![0xff]);
        assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0));
    }
    let outs = r.submit_bytes(a, 3, vec![0xff]);
    let fs = r.to(&outs, a.conn);
    assert_eq!(fs.len(), 2, "{fs:?}");
    assert!(matches!(fs[0], Frame::Rejected { .. }));
    assert_eq!(fs[1], Frame::Bye { code: 1 });
    assert!(!r.connected(a.pid));
    assert!(r.to(&outs, b.conn).iter().any(|f| is_left(f, a.pid)), "others see them go");
}

#[test]
fn a_duplicate_malformed_op_is_not_a_second_strike() {
    let mut r = Rig::limits(lim_with(|l| l.max_strikes = 2));
    let a = r.member("a");
    r.submit_bytes(a, 1, vec![0xff]);
    for _ in 0..5 {
        let outs = r.submit_bytes(a, 1, vec![0xff]);
        assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Malformed, 0));
    }
    assert!(r.connected(a.pid), "one strike only so far");
    let fs = r.say(a.conn, &Frame::Ping { t: 9 });
    assert_eq!(fs, vec![Frame::Pong { t: 9 }]);
}

#[test]
fn rate_limit_rejects_then_recovers_with_time() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 10;
        l.op_burst = 3;
    }));
    let a = r.member("a");
    for n in 1..=3 {
        r.make(a, n);
    }
    let outs = r.submit(a, 4, &light_op(a, 4, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::RateLimited, 0));
    assert_eq!(r.host.metrics().rate_limited, 1);
    assert_eq!(r.seq(), 3);
    // 150 ms at 10/s refills 1.5 tokens: one op passes, the next does not.
    r.now += 150;
    let outs = r.submit(a, 4, &light_op(a, 4, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, a.conn)), vec![(4, a.pid, 4)], "the limited n was not remembered");
    let outs = r.submit(a, 5, &light_op(a, 5, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::RateLimited, 0));
    assert_eq!(r.host.metrics().rate_limited, 2);
}

#[test]
fn the_bucket_never_holds_more_than_the_burst() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 10;
        l.op_burst = 3;
    }));
    let a = r.member("a");
    r.now += 3_600_000;
    for n in 1..=3 {
        r.make(a, n);
    }
    let outs = r.submit(a, 4, &light_op(a, 4, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::RateLimited, 0));
}

#[test]
fn rate_limit_is_per_participant() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 1;
        l.op_burst = 2;
    }));
    let a = r.member("a");
    let b = r.member("b");
    r.make(a, 1);
    r.make(a, 2);
    let outs = r.submit(a, 3, &light_op(a, 3, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::RateLimited, 0));
    r.make(b, 1);
    r.make(b, 2);
}

#[test]
fn rejected_ops_still_cost_a_token() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 1;
        l.op_burst = 3;
    }));
    let v = r.member("viewer1");
    for n in 1..=3 {
        let outs = r.submit(v, n, &light_op(v, n, &Light::default()));
        assert_eq!(only_reject(&r.to(&outs, v.conn)), rj(RejectCode::Unauthorized, OBJECT_FIELD as u32));
    }
    let outs = r.submit(v, 4, &light_op(v, 4, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, v.conn)), rj(RejectCode::RateLimited, 0));
}

#[test]
fn a_clock_that_goes_backwards_does_not_refill_the_bucket() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 10;
        l.op_burst = 2;
    }));
    let a = r.member("a");
    r.make(a, 1);
    r.make(a, 2);
    r.now = 10;
    let outs = r.submit(a, 3, &light_op(a, 3, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::RateLimited, 0));
}

#[test]
fn metrics_count_accepted_rejected_and_malformed() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    r.submit(a, 2, &set(o, COLOR, col(1.0, 0.0, 0.0)));
    r.submit(a, 3, &set(o, ADMIN_NOTE, s("no")));
    r.submit_bytes(a, 4, vec![0xff]);
    let m = r.host.metrics();
    assert_eq!(m.accepted, 2);
    assert_eq!(m.malformed, 1);
    assert!(m.rejected >= 1);
    assert_eq!(m.rate_limited, 0);
}

#[test]
fn metrics_start_at_zero() {
    let r = Rig::new();
    assert_eq!(r.host.metrics(), HostMetrics::default());
}

// ----- the host's own edits -----

#[test]
fn submit_local_is_ordered_and_broadcast_to_every_member() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    r.make(a, 1);
    let op = light_create(ObjectId { owner: 0, n: 1 }, &Light { tier: 5, ..Default::default() });
    let (outs, seq) = r.host.submit_local::<StateDoc>(&doc_id(), op.clone(), r.now).unwrap();
    assert_eq!(seq, 2);
    for c in [a.conn, b.conn] {
        match r.to(&outs, c).as_slice() {
            [Frame::Accepted { seq: 2, from: 0, n: 0, op: bytes, .. }] => {
                assert_eq!(StateOp::from_bytes(bytes, r.lim).unwrap(), op)
            }
            o => panic!("unexpected {o:?}"),
        }
    }
    assert!(r.state().contains(ObjectId { owner: 0, n: 1 }));
    // A later remote op continues the sequence.
    let outs = r.submit(b, 1, &light_op(b, 1, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, a.conn)), vec![(3, b.pid, 1)]);
}

#[test]
fn submit_local_is_an_admin_edit_of_privileged_fields() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let now = r.now;
    r.host.submit_local::<StateDoc>(&doc_id(), set(o, TIER, Value::UInt(7)), now).unwrap();
    r.host.submit_local::<StateDoc>(&doc_id(), set(o, ADMIN_NOTE, s("host")), now).unwrap();
    assert_eq!(r.state().field(o, TIER), Some(&Value::UInt(7)));
    assert_eq!(r.state().field(o, ADMIN_NOTE), Some(&s("host")));
}

#[test]
fn submit_local_is_validated_like_any_op() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let ghost = ObjectId { owner: 5, n: 5 };
    let before = r.digest();
    let bad: Vec<(StateOp, Reject)> = vec![
        (set(ghost, COLOR, col(1.0, 1.0, 1.0)), rj(RejectCode::UnknownObject, 0)),
        (set(o, 77, Value::UInt(0)), rj(RejectCode::UnknownField, 77)),
        (set(o, INTENSITY, Value::Float(-3.0)), rj(RejectCode::BadValue, INTENSITY as u32)),
        (set(o, PINNED, Value::Bool(true)), rj(RejectCode::NotReplicated, PINNED as u32)),
        (light_create(o, &Light::default()), rj(RejectCode::Exists, 0)),
    ];
    let now = r.now;
    for (op, want) in bad {
        let e = r.host.submit_local::<StateDoc>(&doc_id(), op, now).unwrap_err();
        assert_eq!(e, want);
    }
    assert_eq!(r.seq(), 1);
    assert_eq!(r.digest(), before);
}

#[test]
fn submit_local_respects_a_lease_held_by_someone_else() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    r.send(a.conn, &Frame::LeaseReq { doc: doc_id(), key: key(o, SLOT) });
    let now = r.now;
    let e = r.host.submit_local::<StateDoc>(&doc_id(), set(o, SLOT, Value::UInt(1)), now).unwrap_err();
    assert_eq!(e, rj(RejectCode::LeaseHeld, a.pid));
}

#[test]
fn submit_local_without_any_lease_is_lease_required() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let now = r.now;
    let e = r.host.submit_local::<StateDoc>(&doc_id(), set(o, SLOT, Value::UInt(1)), now).unwrap_err();
    assert_eq!(e, rj(RejectCode::LeaseRequired, SLOT as u32));
}

#[test]
fn submit_local_on_an_unknown_document_fails() {
    let mut r = Rig::new();
    let other = DocumentId::new("level", "nope.level").unwrap();
    let op = light_create(ObjectId { owner: 0, n: 1 }, &Light::default());
    let now = r.now;
    assert_eq!(r.host.submit_local::<StateDoc>(&other, op, now).unwrap_err().code, RejectCode::UnknownDocument);
}

#[test]
fn submit_local_with_no_members_still_orders_and_applies() {
    let mut r = Rig::new();
    let (outs, seq) = r.host.submit_local::<StateDoc>(&doc_id(), light_create(ObjectId { owner: 0, n: 1 }, &Light::default()), 5).unwrap();
    assert!(outs.is_empty());
    assert_eq!(seq, 1);
    assert_eq!(r.state().len(), 1);
}

#[test]
fn submit_local_does_not_draw_on_a_participants_rate_bucket() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 1;
        l.op_burst = 1;
    }));
    let a = r.member("a");
    let now = r.now;
    for i in 0..5 {
        r.host.submit_local::<StateDoc>(&doc_id(), light_create(ObjectId { owner: 0, n: i }, &Light::default()), now).unwrap();
    }
    r.make(a, 1);
    assert_eq!(r.seq(), 6);
}

// ----- batches -----

#[test]
fn a_batch_is_one_accepted_op_with_one_seq() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let o = oid(a, 1);
    let batch = StateOp::Batch(vec![
        light_create(o, &Light::default()),
        set(o, COLOR, col(1.0, 0.0, 0.0)),
        set(o, LABEL, s("batched")),
    ]);
    let outs = r.submit(a, 1, &batch);
    assert_eq!(accepted(&r.to(&outs, b.conn)), vec![(1, a.pid, 1)]);
    assert_eq!(r.seq(), 1);
    assert_eq!(r.state().field(o, COLOR), Some(&col(1.0, 0.0, 0.0)));
    assert_eq!(r.state().field(o, LABEL), Some(&s("batched")));
}

#[test]
fn a_batch_with_an_unauthorized_item_changes_nothing() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = oid(a, 1);
    let before = r.digest();
    let batch = StateOp::Batch(vec![light_create(o, &Light::default()), set(o, ADMIN_NOTE, s("x"))]);
    let outs = r.submit(a, 1, &batch);
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Unauthorized, ADMIN_NOTE as u32));
    assert!(!r.state().contains(o), "the create was not kept");
    assert_eq!((r.seq(), r.digest()), (0, before));
}

#[test]
fn a_batch_that_fails_while_applying_is_rolled_back() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let before = r.digest();
    let batch = StateOp::Batch(vec![
        set(o, COLOR, col(0.5, 0.5, 0.5)),
        set(o, LABEL, s("changed")),
        set(o, INTENSITY, Value::Float(-1.0)),
    ]);
    let outs = r.submit(a, 2, &batch);
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::BadValue, INTENSITY as u32));
    assert_eq!(r.state().field(o, COLOR), Some(&col(0.0, 0.0, 0.0)));
    assert_eq!(r.state().field(o, LABEL), Some(&s("")));
    assert_eq!((r.seq(), r.digest()), (1, before));
}

#[test]
fn a_batch_creating_the_same_object_twice_rolls_back_the_first() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = oid(a, 1);
    let batch = StateOp::Batch(vec![light_create(o, &Light::default()), light_create(o, &Light::default())]);
    let outs = r.submit(a, 1, &batch);
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::Exists, 0));
    assert!(!r.state().contains(o));
}

#[test]
fn a_batch_naming_an_unknown_object_is_rejected_whole() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let batch = StateOp::Batch(vec![
        set(o, COLOR, col(1.0, 1.0, 1.0)),
        set(ObjectId { owner: a.pid, n: 77 }, COLOR, col(1.0, 1.0, 1.0)),
    ]);
    let outs = r.submit(a, 2, &batch);
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::UnknownObject, 0));
    assert_eq!(r.state().field(o, COLOR), Some(&col(0.0, 0.0, 0.0)));
}

#[test]
fn a_batch_touching_a_lease_field_without_the_lease_is_rejected_whole() {
    let mut r = Rig::new();
    let a = r.member("a");
    let o = r.make(a, 1);
    let batch = StateOp::Batch(vec![set(o, COLOR, col(1.0, 1.0, 1.0)), set(o, SLOT, Value::UInt(1))]);
    let outs = r.submit(a, 2, &batch);
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::LeaseRequired, SLOT as u32));
    assert_eq!(r.state().field(o, COLOR), Some(&col(0.0, 0.0, 0.0)));
    // With the lease the very same batch is accepted.
    r.send(a.conn, &Frame::LeaseReq { doc: doc_id(), key: key(o, SLOT) });
    let outs = r.submit(a, 3, &batch);
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1);
    assert_eq!(r.state().field(o, SLOT), Some(&Value::UInt(1)));
}

#[test]
fn a_batch_costs_one_rate_token() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 1;
        l.op_burst = 2;
    }));
    let a = r.member("a");
    let o = oid(a, 1);
    let mut ops = vec![light_create(o, &Light::default())];
    ops.extend((0..20).map(|i| set(o, VIEWER_NOTE, s(&i.to_string()))));
    let outs = r.submit(a, 1, &StateOp::Batch(ops));
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1);
    assert_eq!(r.state().field(o, VIEWER_NOTE), Some(&s("19")));
}

// ===========================================================================
// LEASES
// ===========================================================================

fn lease_rig(l: Limits) -> (Rig, P, P, ObjectId) {
    let mut r = Rig::limits(l);
    let a = r.member("a");
    let b = r.member("b");
    let o = r.make(a, 1);
    (r, a, b, o)
}
fn lreq(r: &mut Rig, p: P, o: ObjectId, f: u16) -> Vec<Out> {
    r.send(p.conn, &Frame::LeaseReq { doc: doc_id(), key: key(o, f) })
}
fn lrel(r: &mut Rig, p: P, o: ObjectId, f: u16) -> Vec<Out> {
    r.send(p.conn, &Frame::LeaseRelease { doc: doc_id(), key: key(o, f) })
}
fn grant(holder: u32, o: ObjectId, ttl: u64) -> Frame {
    Frame::LeaseGrant { doc: doc_id(), key: key(o, SLOT), holder, ttl_ms: ttl }
}
fn free(o: ObjectId) -> Frame {
    Frame::LeaseFree { doc: doc_id(), key: key(o, SLOT) }
}
fn deny(holder: u32, o: ObjectId) -> Frame {
    Frame::LeaseDeny { doc: doc_id(), key: key(o, SLOT), holder }
}
fn is_grant(fs: &[Frame], holder: u32) -> bool {
    matches!(fs, [Frame::LeaseGrant { holder: h, .. }] if *h == holder)
}

#[test]
fn lease_field_write_without_a_lease_is_lease_required() {
    let (mut r, a, _b, o) = lease_rig(Limits::default());
    let outs = r.submit(a, 2, &set(o, SLOT, Value::UInt(4)));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::LeaseRequired, SLOT as u32));
    assert_eq!(r.state().field(o, SLOT), Some(&Value::UInt(0)));
}

#[test]
fn lease_request_is_granted_and_broadcast_to_members_only() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    let outsider = r.peer("c");
    let outs = lreq(&mut r, a, o, SLOT);
    let ttl = r.lim.lease_ttl_ms;
    assert_eq!(r.to(&outs, a.conn), vec![grant(a.pid, o, ttl)]);
    assert_eq!(r.to(&outs, b.conn), vec![grant(a.pid, o, ttl)]);
    assert!(r.to(&outs, outsider.conn).is_empty());
}

#[test]
fn holder_can_write_and_a_second_requester_is_denied_with_the_holder() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = lreq(&mut r, b, o, SLOT);
    assert_eq!(r.to(&outs, b.conn), vec![deny(a.pid, o)]);
    assert_eq!(outs.len(), 1, "a denial is sent to the requester only");
    let outs = r.submit(a, 2, &set(o, SLOT, Value::UInt(4)));
    assert_eq!(accepted(&r.to(&outs, b.conn)), vec![(2, a.pid, 2)]);
    assert_eq!(r.state().field(o, SLOT), Some(&Value::UInt(4)));
}

#[test]
fn non_holder_write_is_lease_held_with_the_holder_id() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = r.submit(b, 1, &set(o, SLOT, Value::UInt(9)));
    assert_eq!(only_reject(&r.to(&outs, b.conn)), rj(RejectCode::LeaseHeld, a.pid));
    assert_eq!(r.state().field(o, SLOT), Some(&Value::UInt(0)));
}

#[test]
fn a_lease_is_per_field_not_per_object() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = r.submit(b, 1, &set(o, COLOR, col(1.0, 0.0, 0.0)));
    assert_eq!(accepted(&r.to(&outs, b.conn)).len(), 1);
    let o2 = r.make(b, 2);
    let outs = lreq(&mut r, b, o2, SLOT);
    assert!(is_grant(&r.to(&outs, b.conn), b.pid));
}

#[test]
fn renewal_extends_the_lease_and_is_rebroadcast() {
    let (mut r, a, b, o) = lease_rig(lim_with(|l| l.lease_ttl_ms = 1000));
    let t0 = r.now;
    lreq(&mut r, a, o, SLOT);
    r.now = t0 + 800;
    let outs = lreq(&mut r, a, o, SLOT);
    assert_eq!(r.to(&outs, b.conn), vec![grant(a.pid, o, 1000)]);
    // The original deadline (t0+1000) passes without the lease expiring.
    assert!(r.host.tick(t0 + 1000).is_empty());
    r.now = t0 + 1000;
    let outs = r.submit(a, 2, &set(o, SLOT, Value::UInt(1)));
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1);
    // The renewed deadline (t0+1800) expires it.
    assert!(r.host.tick(t0 + 1799).is_empty());
    let outs = r.host.tick(t0 + 1800);
    assert_eq!(r.to(&outs, a.conn), vec![free(o)]);
    assert_eq!(r.to(&outs, b.conn), vec![free(o)]);
}

#[test]
fn expiry_via_tick_frees_and_the_next_requester_can_take_it() {
    let (mut r, a, b, o) = lease_rig(lim_with(|l| l.lease_ttl_ms = 1000));
    let t0 = r.now;
    lreq(&mut r, a, o, SLOT);
    assert!(r.host.tick(t0 + 999).is_empty(), "not expired one ms early");
    let outs = r.host.tick(t0 + 1000);
    assert_eq!(r.conns_of(&outs), BTreeSet::from([a.conn, b.conn]));
    assert_eq!(r.to(&outs, b.conn), vec![free(o)]);
    assert!(r.host.tick(t0 + 1001).is_empty(), "freed once, not repeatedly");
    r.now = t0 + 1001;
    let outs = lreq(&mut r, b, o, SLOT);
    assert_eq!(r.to(&outs, a.conn), vec![grant(b.pid, o, 1000)]);
    // The old holder is now a non-holder.
    let outs = r.submit(a, 2, &set(o, SLOT, Value::UInt(1)));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::LeaseHeld, b.pid));
}

#[test]
fn an_expired_lease_is_unusable_even_before_the_tick_runs() {
    let (mut r, a, _b, o) = lease_rig(lim_with(|l| l.lease_ttl_ms = 1000));
    let t0 = r.now;
    lreq(&mut r, a, o, SLOT);
    r.now = t0 + 1000;
    let outs = r.submit(a, 2, &set(o, SLOT, Value::UInt(1)));
    assert_eq!(only_reject(&r.to(&outs, a.conn)), rj(RejectCode::LeaseRequired, SLOT as u32));
}

#[test]
fn another_peer_can_take_an_expired_lease_without_a_tick() {
    let (mut r, a, b, o) = lease_rig(lim_with(|l| l.lease_ttl_ms = 1000));
    let t0 = r.now;
    lreq(&mut r, a, o, SLOT);
    r.now = t0 + 1500;
    let outs = lreq(&mut r, b, o, SLOT);
    assert_eq!(r.to(&outs, b.conn), vec![grant(b.pid, o, 1000)]);
}

#[test]
fn release_frees_and_broadcasts() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = lrel(&mut r, a, o, SLOT);
    assert_eq!(r.to(&outs, a.conn), vec![free(o)]);
    assert_eq!(r.to(&outs, b.conn), vec![free(o)]);
    let outs = lreq(&mut r, b, o, SLOT);
    assert!(is_grant(&r.to(&outs, b.conn), b.pid));
}

#[test]
fn release_by_a_non_holder_or_of_a_free_lease_does_nothing() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    assert!(lrel(&mut r, a, o, SLOT).is_empty(), "nothing held");
    lreq(&mut r, a, o, SLOT);
    assert!(lrel(&mut r, b, o, SLOT).is_empty(), "b does not hold it");
    let outs = r.submit(a, 2, &set(o, SLOT, Value::UInt(1)));
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1, "a still holds it");
}

#[test]
fn disconnect_releases_leases_and_tells_the_others() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = r.host.disconnect(a.conn, r.now);
    let to_b = r.to(&outs, b.conn);
    assert!(to_b.contains(&free(o)), "{to_b:?}");
    assert!(to_b.iter().any(|f| is_left(f, a.pid)));
    assert!(r.to(&outs, a.conn).is_empty());
    let outs = lreq(&mut r, b, o, SLOT);
    assert!(is_grant(&r.to(&outs, b.conn), b.pid));
}

#[test]
fn leaving_the_document_releases_leases() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = r.send(a.conn, &Frame::Leave { doc: doc_id() });
    let to_b = r.to(&outs, b.conn);
    assert!(to_b.contains(&free(o)));
    assert!(to_b.iter().any(|f| is_left(f, a.pid)));
}

#[test]
fn max_leases_per_peer_is_enforced_and_renewals_are_exempt() {
    let (mut r, a, _b, o1) = lease_rig(lim_with(|l| l.max_leases_per_peer = 2));
    let o2 = r.make(a, 2);
    let o3 = r.make(a, 3);
    for o in [o1, o2] {
        let outs = lreq(&mut r, a, o, SLOT);
        assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::LeaseGrant { .. }]));
    }
    let outs = lreq(&mut r, a, o3, SLOT);
    assert_eq!(r.to(&outs, a.conn), vec![deny(0, o3)]);
    // Renewing one already held is not a new lease.
    let outs = lreq(&mut r, a, o1, SLOT);
    assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::LeaseGrant { .. }]));
    // Releasing one makes room.
    lrel(&mut r, a, o2, SLOT);
    let outs = lreq(&mut r, a, o3, SLOT);
    assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::LeaseGrant { .. }]));
}

#[test]
fn expired_leases_do_not_count_against_the_cap() {
    let (mut r, a, _b, o1) = lease_rig(lim_with(|l| {
        l.max_leases_per_peer = 1;
        l.lease_ttl_ms = 1000;
    }));
    let o2 = r.make(a, 2);
    lreq(&mut r, a, o1, SLOT);
    r.now += 2000;
    let outs = lreq(&mut r, a, o2, SLOT);
    assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::LeaseGrant { .. }]));
}

#[test]
fn the_cap_is_per_peer() {
    let (mut r, a, b, o1) = lease_rig(lim_with(|l| l.max_leases_per_peer = 1));
    let o2 = r.make(a, 2);
    lreq(&mut r, a, o1, SLOT);
    let outs = lreq(&mut r, b, o2, SLOT);
    assert!(is_grant(&r.to(&outs, b.conn), b.pid));
}

#[test]
fn lease_request_on_a_non_lease_field_is_denied() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    for f in [COLOR, TIER, PINNED, LABEL, TAGS] {
        let outs = lreq(&mut r, a, o, f);
        assert_eq!(r.to(&outs, a.conn), vec![Frame::LeaseDeny { doc: doc_id(), key: key(o, f), holder: 0 }], "field {f}");
        assert_eq!(outs.len(), 1);
    }
    // Nothing was granted: b can still write COLOR freely.
    let outs = r.submit(b, 1, &set(o, COLOR, col(1.0, 1.0, 1.0)));
    assert_eq!(accepted(&r.to(&outs, b.conn)).len(), 1);
}

#[test]
fn lease_request_for_an_unknown_key_is_denied() {
    let (mut r, a, _b, o) = lease_rig(Limits::default());
    let ghost = ObjectId { owner: a.pid, n: 404 };
    for k in [key(ghost, SLOT), key(o, 99), key(o, OBJECT_FIELD)] {
        let outs = r.send(a.conn, &Frame::LeaseReq { doc: doc_id(), key: k });
        assert_eq!(r.to(&outs, a.conn), vec![Frame::LeaseDeny { doc: doc_id(), key: k, holder: 0 }]);
    }
}

#[test]
fn a_viewer_cannot_lease() {
    let (mut r, a, _b, o) = lease_rig(Limits::default());
    let v = r.member("viewer1");
    let outs = lreq(&mut r, v, o, SLOT);
    assert_eq!(r.to(&outs, v.conn), vec![deny(0, o)]);
    assert_eq!(outs.len(), 1);
    let outs = lreq(&mut r, a, o, SLOT);
    assert!(is_grant(&r.to(&outs, a.conn), a.pid));
}

#[test]
fn a_non_member_lease_request_gets_no_answer_and_no_lease() {
    let (mut r, a, _b, o) = lease_rig(Limits::default());
    let c = r.peer("c");
    assert!(lreq(&mut r, c, o, SLOT).is_empty());
    let outs = lreq(&mut r, a, o, SLOT);
    assert!(is_grant(&r.to(&outs, a.conn), a.pid));
}

#[test]
fn lease_request_for_an_unknown_document_is_ignored() {
    let (mut r, a, _b, o) = lease_rig(Limits::default());
    let other = DocumentId::new("level", "maps/other.level").unwrap();
    let outs = r.send(a.conn, &Frame::LeaseReq { doc: other, key: key(o, SLOT) });
    assert!(outs.is_empty());
}

#[test]
fn deleting_an_object_does_not_need_its_leases() {
    // Delete is structural (Touch::structural): documented in `doc.rs`.
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    let outs = r.submit(b, 1, &StateOp::Delete { obj: o });
    assert_eq!(accepted(&r.to(&outs, b.conn)).len(), 1);
}

#[test]
fn a_lease_survives_other_participants_leaving() {
    let (mut r, a, b, o) = lease_rig(Limits::default());
    lreq(&mut r, a, o, SLOT);
    r.host.disconnect(b.conn, r.now);
    let c = r.member("c");
    let outs = lreq(&mut r, c, o, SLOT);
    assert_eq!(r.to(&outs, c.conn), vec![deny(a.pid, o)]);
}

// ===========================================================================
// Simulated multi-client scenarios
// ===========================================================================

#[test]
fn sim_concurrent_creates_get_a_gapless_order_and_converge() {
    for seed in [3u64, 11, 29] {
        let cfg = NetCfg { min_delay: 2, max_delay: 60, drop_lossy: 0.0, dup_lossy: 0.0 };
        let mut sim = session(3, seed, cfg);
        for round in 1..=10u64 {
            for c in 0..3 {
                create(&mut sim, c, round, &Light { peak: round as u32, ..Default::default() });
            }
            sim.run(7);
        }
        settle(&mut sim);
        assert_converged(&sim);
        let (seq, _) = sim.host.doc_state(&doc_id()).unwrap();
        assert_eq!(seq, 30, "seed {seed}");
        let m = sim.host.metrics();
        assert_eq!((m.accepted, m.rejected, m.malformed, m.rate_limited), (30, 0, 0, 0), "seed {seed}");
        assert_eq!(sim.host.doc::<StateDoc>(&doc_id()).unwrap().len(), 30);
    }
}

#[test]
fn sim_a_rejected_edit_leaves_every_replica_at_the_authority_state() {
    let mut sim = session(3, 77, calm());
    let o = create(&mut sim, 0, 1, &Light::default());
    settle(&mut sim);
    // A lease field without a lease: whatever the local preflight says, the
    // authority's state must not change and every replica must agree with it.
    let _ = edit(&mut sim, 1, StateOp::set(o, SLOT, Value::UInt(5)));
    settle(&mut sim);
    assert_converged(&sim);
    assert_eq!(sim.host.doc::<StateDoc>(&doc_id()).unwrap().field(o, SLOT), Some(&Value::UInt(0)));
    for i in 0..3 {
        assert_eq!(field(&sim, i, o, SLOT), Some(Value::UInt(0)), "client {i}");
    }
}
