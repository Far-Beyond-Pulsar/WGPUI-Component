//! The authority's protocol surface, driven with raw frames (no `Client`):
//! handshake and security, resume, join/replay/snapshot, presence, digests, term.

mod common;
use collab::codec::fnv64;
use collab::host::HostMetrics;
use collab::protocol::VERSION;
use collab::statedoc::OBJECT_FIELD;
use collab::testkit::Rng;
use collab::*;
use common::*;
use std::collections::BTreeSet;

fn make_doc() -> StateDoc {
    new_doc()
}
fn host_schemas() -> Vec<(String, u64)> {
    schemas()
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
fn refuse(reason: RefuseReason, detail: u32) -> Frame {
    Frame::Refuse { reason, detail }
}
fn light_fp() -> (String, u64) {
    (Light::schema().name.to_string(), Light::schema().fingerprint())
}

/// A hello frame with an explicit version and schema list.
fn hello_with(version: u16, schemas: Vec<(String, u64)>, auth: &[u8], name: &str) -> Frame {
    Frame::Hello { version, name: name.to_string(), resume: None, schemas, auth: auth.to_vec() }
}

// ===========================================================================
// HANDSHAKE
// ===========================================================================

#[test]
fn welcome_carries_the_host_term_role_and_a_participant_id() {
    let mut r = Rig::with(|c| c.term = 7);
    assert_eq!(r.host.term(), 7);
    let c = r.open();
    let fs = r.say(c, &hello("someone", &[]));
    match fs.as_slice() {
        [Frame::Welcome { participant: 1, token, term: 7, role }] => {
            assert_eq!(*role, Role::Editor as u8);
            assert_ne!(*token, 0);
        }
        o => panic!("{o:?}"),
    }
}

#[test]
fn welcome_reports_the_authenticated_role() {
    let mut r = Rig::new();
    for (name, auth, role) in [("viewer1", &b""[..], 0u8), ("ed", b"", 1), ("admin1", b"pw", 2)] {
        let c = r.open();
        match r.say(c, &hello(name, auth)).as_slice() {
            [Frame::Welcome { role: got, .. }] => assert_eq!(*got, role, "{name}"),
            o => panic!("{o:?}"),
        }
    }
}

#[test]
fn participant_ids_are_sequential_and_tokens_differ() {
    let mut r = Rig::new();
    let a = r.peer("a");
    let b = r.peer("b");
    let c = r.peer("c");
    assert_eq!((a.pid, b.pid, c.pid), (1, 2, 3));
    assert!(a.token != b.token && b.token != c.token && a.token != c.token);
}

#[test]
fn tokens_are_a_function_of_the_seed() {
    let tokens = |seed: u64| {
        let mut r = Rig::with(|c| c.seed = seed);
        let a = r.peer("a");
        let b = r.peer("b");
        (a.token, b.token)
    };
    assert_eq!(tokens(5), tokens(5));
    assert_ne!(tokens(5), tokens(6));
}

#[test]
fn wrong_protocol_version_is_refused_with_the_supported_version() {
    let mut r = Rig::new();
    for v in [0u16, VERSION + 1, u16::MAX] {
        let c = r.open();
        let fs = r.say(c, &hello_with(v, host_schemas(), &[], "a"));
        assert_eq!(fs, vec![refuse(RefuseReason::BadVersion, VERSION as u32)], "version {v}");
    }
    assert!(r.host.participants().is_empty());
}

#[test]
fn a_refused_hello_does_not_burn_a_participant_id_or_a_strike() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 2);
    let c = r.open();
    for _ in 0..5 {
        let fs = r.say(c, &hello_with(VERSION + 1, host_schemas(), &[], "a"));
        assert_eq!(fs.len(), 1);
    }
    assert_eq!(r.host.metrics().malformed, 0);
    let fs = r.say(c, &hello("a", &[]));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { participant: 1, .. }]), "{fs:?}");
}

#[test]
fn schema_fingerprint_mismatch_names_the_class_index() {
    let mut r = Rig::new();
    let (name, fp) = light_fp();
    let c = r.open();
    let fs = r.say(c, &hello_with(VERSION, vec![(name.clone(), fp ^ 1)], &[], "a"));
    assert_eq!(fs, vec![refuse(RefuseReason::SchemaMismatch, 0)]);
    // The bad class is the second in the list: detail is its index.
    let fs = r.say(c, &hello_with(VERSION, vec![(name.clone(), fp), (name, fp.wrapping_add(7))], &[], "a"));
    assert_eq!(fs, vec![refuse(RefuseReason::SchemaMismatch, 1)]);
    assert!(r.host.participants().is_empty());
}

#[test]
fn a_class_the_host_does_not_know_is_refused() {
    let mut r = Rig::new();
    let (name, fp) = light_fp();
    let c = r.open();
    let fs = r.say(c, &hello_with(VERSION, vec![(name, fp), ("Ghost".to_string(), 1)], &[], "a"));
    assert_eq!(fs, vec![refuse(RefuseReason::SchemaMismatch, 1)]);
}

#[test]
fn a_known_class_under_the_wrong_name_is_refused() {
    let mut r = Rig::new();
    let (_, fp) = light_fp();
    let c = r.open();
    let fs = r.say(c, &hello_with(VERSION, vec![("light".to_string(), fp)], &[], "a"));
    assert_eq!(fs, vec![refuse(RefuseReason::SchemaMismatch, 0)]);
}

#[test]
fn a_client_may_know_fewer_classes_than_the_host() {
    let mut r = Rig::new();
    let c = r.open();
    let fs = r.say(c, &hello_with(VERSION, vec![], &[], "a"));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { .. }]));
}

#[test]
fn a_rejecting_authenticator_gives_auth_failed_and_no_participant() {
    let mut r = Rig::new();
    let c = r.open();
    let fs = r.say(c, &hello("rejected-user", &[]));
    assert_eq!(fs, vec![refuse(RefuseReason::AuthFailed, 0)]);
    assert!(r.host.participants().is_empty());
    // The connection is still unauthenticated and may try again.
    let fs = r.say(c, &hello("fine", &[]));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { participant: 1, .. }]), "{fs:?}");
}

#[test]
fn auth_bytes_reach_the_authenticator() {
    let mut r = Rig::new();
    let c = r.open();
    assert_eq!(r.say(c, &hello("admin1", b"wrong")), vec![refuse(RefuseReason::AuthFailed, 0)]);
    assert_eq!(r.say(c, &hello("admin1", b"")), vec![refuse(RefuseReason::AuthFailed, 0)]);
    let fs = r.say(c, &hello("admin1", b"pw"));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { role: 2, .. }]), "{fs:?}");
}

#[test]
fn refusals_are_checked_version_then_schema_then_auth() {
    let mut r = Rig::new();
    let c = r.open();
    let bad_schema = vec![("Ghost".to_string(), 1)];
    let fs = r.say(c, &hello_with(VERSION + 1, bad_schema.clone(), &[], "rejected"));
    assert_eq!(fs, vec![refuse(RefuseReason::BadVersion, VERSION as u32)]);
    let fs = r.say(c, &hello_with(VERSION, bad_schema, &[], "rejected"));
    assert_eq!(fs, vec![refuse(RefuseReason::SchemaMismatch, 0)]);
}

#[test]
fn a_refused_participant_cannot_use_the_session() {
    let mut r = Rig::new();
    let c = r.open();
    r.say(c, &hello("rejected", &[]));
    let fs = r.say(c, &Frame::JoinDoc { doc: doc_id(), last_seq: None, term: 1 });
    assert!(fs.is_empty());
    assert_eq!(r.host.metrics().malformed, 1, "an unauthenticated JoinDoc is a strike");
}

#[test]
fn ping_is_answered_even_before_hello_and_pong_is_ignored() {
    let mut r = Rig::new();
    let c = r.open();
    assert_eq!(r.say(c, &Frame::Ping { t: 123 }), vec![Frame::Pong { t: 123 }]);
    assert!(r.say(c, &Frame::Pong { t: 5 }).is_empty());
    assert_eq!(r.host.metrics().malformed, 0);
}

#[test]
fn name_of_64_bytes_is_kept_whole() {
    let mut r = Rig::new();
    let name = "n".repeat(64);
    let p = r.peer(&name);
    let listed = r.host.participants();
    assert_eq!(listed.iter().find(|x| x.0 == p.pid).unwrap().1, name);
}

#[test]
fn multibyte_name_within_64_bytes_is_kept() {
    let mut r = Rig::new();
    let name = "\u{e9}".repeat(32); // 32 chars, 64 bytes
    let p = r.peer(&name);
    assert_eq!(r.host.participants().iter().find(|x| x.0 == p.pid).unwrap().1, name);
}

#[test]
fn a_participant_name_longer_than_64_chars_is_truncated() {
    // Intended (host.rs truncates to 64 chars): a long name still joins.
    let mut r = Rig::new();
    let c = r.open();
    let fs = r.say(c, &hello(&"a".repeat(100), &[]));
    let pid = match fs.as_slice() {
        [Frame::Welcome { participant, .. }] => *participant,
        o => panic!("a long name should be admitted and truncated, got {o:?}"),
    };
    assert_eq!(r.host.participants().iter().find(|x| x.0 == pid).unwrap().1, "a".repeat(64));
}

#[test]
fn max_participants_refuses_with_full() {
    let mut r = Rig::limits(lim_with(|l| l.max_participants = 2));
    let _a = r.peer("a");
    let _b = r.peer("b");
    let c = r.open();
    assert_eq!(r.say(c, &hello("c", &[])), vec![refuse(RefuseReason::Full, 0)]);
    assert_eq!(r.host.participants().len(), 2);
}

#[test]
fn a_freed_seat_can_be_taken_by_a_new_participant() {
    let mut r = Rig::limits(lim_with(|l| l.max_participants = 2));
    let a = r.peer("a");
    let _b = r.peer("b");
    r.host.disconnect(a.conn, r.now);
    let c = r.open();
    let fs = r.say(c, &hello("c", &[]));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { participant: 3, .. }]), "{fs:?}");
}

#[test]
fn resumable_but_absent_participants_are_bounded_too() {
    // Seats of disconnected-but-resumable peers are capped at twice the live cap,
    // so a flood of connect/disconnect cannot grow the table without bound.
    let mut r = Rig::with(|c| {
        c.limits.max_participants = 2;
        c.resume_ms = 10_000;
    });
    for i in 0..4 {
        let p = r.peer(&format!("p{i}"));
        r.host.disconnect(p.conn, r.now);
    }
    let c = r.open();
    assert_eq!(r.say(c, &hello("late", &[])), vec![refuse(RefuseReason::Full, 0)]);
    // Once their resume windows pass, the table drains and a new peer fits.
    r.now += 10_000;
    r.host.tick(r.now);
    assert!(r.host.participants().is_empty());
    let fs = r.say(c, &hello("late", &[]));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { .. }]), "{fs:?}");
}

// ===========================================================================
// SECURITY: strikes, ordering, spoofing
// ===========================================================================

fn client_only_frames() -> Vec<(&'static str, Frame)> {
    let d = doc_id();
    let k = FieldKey { obj: ObjectId { owner: 1, n: 1 }, field: 2 };
    vec![
        ("Welcome", Frame::Welcome { participant: 9, token: 1, term: 1, role: 2 }),
        ("Refuse", refuse(RefuseReason::Full, 0)),
        ("Bye", Frame::Bye { code: 1 }),
        ("Joined", Frame::Joined { doc: d.clone(), seq: 0, snapshot: false, my_high: 0 }),
        ("SnapshotChunk", Frame::SnapshotChunk { doc: d.clone(), seq: 0, index: 0, total: 1, checksum: 0, data: vec![] }),
        ("Accepted", Frame::Accepted { doc: d.clone(), seq: 1, from: 1, n: 1, op: vec![] }),
        ("Rejected", Frame::Rejected { doc: d.clone(), n: 1, reject: Reject::new(RejectCode::Stale) }),
        ("LeaseGrant", Frame::LeaseGrant { doc: d.clone(), key: k, holder: 1, ttl_ms: 1 }),
        ("LeaseDeny", Frame::LeaseDeny { doc: d.clone(), key: k, holder: 1 }),
        ("LeaseFree", Frame::LeaseFree { doc: d.clone(), key: k }),
        ("Digest", Frame::Digest { doc: d, seq: 0, hash: 0 }),
        ("RoleChanged", Frame::RoleChanged { role: 2 }),
    ]
}

#[test]
fn authority_only_frames_from_a_client_are_strikes_and_have_no_effect() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 1000);
    let a = r.member("a");
    let b = r.member("b");
    let before = (r.seq(), r.digest());
    for (i, (name, f)) in client_only_frames().into_iter().enumerate() {
        let outs = r.send(a.conn, &f);
        assert!(outs.is_empty(), "{name} must not be answered or relayed: {outs:?}");
        assert_eq!(r.host.metrics().malformed, i as u64 + 1, "{name} is one strike");
    }
    assert_eq!((r.seq(), r.digest()), before);
    assert_eq!(r.role_of(a.pid), Role::Editor, "a forged RoleChanged changes nothing");
    assert!(r.connected(a.pid) && r.connected(b.pid));
}

#[test]
fn frames_before_hello_are_strikes_and_never_mutate_state() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 1000);
    let o = ObjectId { owner: 1, n: 1 };
    let k = key(o, SLOT);
    let mut frames: Vec<(&str, Frame)> = vec![
        ("Submit", Frame::Submit { doc: doc_id(), n: 1, op: light_create(o, &Light::default()).to_bytes() }),
        ("JoinDoc", Frame::JoinDoc { doc: doc_id(), last_seq: None, term: 1 }),
        ("Resync", Frame::Resync { doc: doc_id() }),
        ("Leave", Frame::Leave { doc: doc_id() }),
        ("LeaseReq", Frame::LeaseReq { doc: doc_id(), key: k }),
        ("LeaseRelease", Frame::LeaseRelease { doc: doc_id(), key: k }),
        ("Presence", Frame::Presence { doc: doc_id(), from: 1, counter: 1, data: vec![1] }),
        ("Preview", Frame::Preview { doc: doc_id(), from: 1, key: key(o, COLOR), value: col(1.0, 1.0, 1.0) }),
    ];
    frames.extend(client_only_frames());
    let c = r.open();
    for (i, (name, f)) in frames.iter().enumerate() {
        let outs = r.send(c, f);
        assert!(outs.is_empty(), "{name} before Hello gets no answer: {outs:?}");
        assert_eq!(r.host.metrics().malformed, i as u64 + 1, "{name}");
    }
    assert_eq!(r.seq(), 0);
    assert!(r.host.participants().is_empty());
    assert_eq!(r.state().len(), 0);
    // The connection still works for a proper handshake.
    let fs = r.say(c, &hello("a", &[]));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { .. }]));
}

#[test]
fn a_second_hello_on_a_live_connection_is_a_strike() {
    let mut r = Rig::new();
    let a = r.peer("a");
    let outs = r.send(a.conn, &hello("again", &[]));
    assert!(outs.is_empty());
    assert_eq!(r.host.metrics().malformed, 1);
    let listed = r.host.participants();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1, "a", "identity is not renegotiated");
}

#[test]
fn a_second_hello_cannot_escalate_the_role() {
    let mut r = Rig::new();
    let v = r.peer("viewer1");
    r.send(v.conn, &hello("admin1", b"pw"));
    assert_eq!(r.role_of(v.pid), Role::Viewer);
}

#[test]
fn a_resume_hello_on_an_already_bound_connection_is_a_strike_too() {
    let mut r = Rig::new();
    let a = r.peer("a");
    let b = r.peer("b");
    let outs = r.send(a.conn, &resume_hello("b", b.pid, b.token));
    assert!(outs.is_empty());
    assert_eq!(r.host.metrics().malformed, 1);
    // `a` did not become `b`.
    let o = r.member_from(a);
    let outs = r.submit(a, 1, &light_op(a, 1, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, a.conn)), vec![(1, a.pid, 1)]);
    let _ = o;
}

impl Rig {
    fn member_from(&mut self, p: P) -> Vec<Frame> {
        self.join_doc(p)
    }
}

#[test]
fn n_malformed_frames_drop_the_connection_with_bye() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 4);
    let a = r.member("a");
    let b = r.member("b");
    for i in 1..4 {
        let outs = r.raw(a.conn, &[0u8, 1, 2, 3]);
        assert!(outs.is_empty(), "strike {i} is silent");
    }
    let outs = r.raw(a.conn, &[0xff]);
    assert_eq!(r.to(&outs, a.conn), vec![Frame::Bye { code: 1 }]);
    assert!(!r.connected(a.pid));
    // Other members are told, and the dropped connection is dead.
    assert!(r.to(&outs, b.conn).iter().any(|f| is_left(f, a.pid)));
    assert!(r.raw(a.conn, &Frame::Ping { t: 1 }.to_bytes()).is_empty());
    // The participant may still resume within the window.
    let c = r.open();
    let fs = r.say(c, &resume_hello("a", a.pid, a.token));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { participant, .. }] if *participant == a.pid), "{fs:?}");
}

#[test]
fn strikes_accumulate_across_valid_traffic() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 3);
    let a = r.member("a");
    r.raw(a.conn, &[9]);
    for t in 0..50 {
        r.say(a.conn, &Frame::Ping { t });
    }
    r.raw(a.conn, &[9]);
    assert!(r.connected(a.pid));
    let outs = r.raw(a.conn, &[9]);
    assert_eq!(r.to(&outs, a.conn), vec![Frame::Bye { code: 1 }]);
}

#[test]
fn strikes_are_per_connection() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 2);
    let a = r.member("a");
    let b = r.member("b");
    r.raw(a.conn, &[9]);
    r.raw(b.conn, &[9]);
    assert!(r.connected(a.pid) && r.connected(b.pid));
    r.raw(a.conn, &[9]);
    assert!(!r.connected(a.pid));
    assert!(r.connected(b.pid));
}

#[test]
fn an_unauthenticated_connection_is_dropped_after_max_strikes_too() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 2);
    let c = r.open();
    assert!(r.raw(c, &[1, 2]).is_empty());
    let outs = r.raw(c, &[1, 2]);
    assert_eq!(r.to(&outs, c), vec![Frame::Bye { code: 1 }]);
    assert!(r.raw(c, &hello("a", &[]).to_bytes()).is_empty(), "the connection is gone");
}

#[test]
fn bytes_from_an_unknown_connection_are_ignored() {
    let mut r = Rig::new();
    assert!(r.host.recv(777, &hello("a", &[]).to_bytes(), 1).is_empty());
    assert!(r.host.participants().is_empty());
    assert_eq!(r.host.metrics(), HostMetrics::default());
    assert!(r.host.disconnect(777, 1).is_empty());
}

#[test]
fn disconnect_is_idempotent_and_marks_the_participant_absent() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.host.disconnect(a.conn, r.now);
    assert!(r.to(&outs, b.conn).iter().any(|f| is_left(f, a.pid)));
    assert!(r.host.disconnect(a.conn, r.now).is_empty());
    assert!(!r.connected(a.pid));
    assert_eq!(r.host.participants().len(), 2);
}

#[test]
fn garbage_bytes_never_panic_and_never_change_state() {
    let mut r = Rig::with(|c| c.limits.max_strikes = u32::MAX);
    let a = r.member("a");
    let c = r.open();
    let mut rng = Rng::new(0xBAD);
    let before = (r.seq(), r.digest());
    for _ in 0..3000 {
        let len = rng.below(200) as usize;
        let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        r.raw(a.conn, &bytes);
        r.raw(c, &bytes);
    }
    // Mostly-valid prefixes: magic byte then random tag and body.
    for _ in 0..3000 {
        let len = rng.below(120) as usize;
        let mut bytes = vec![0xC0, (rng.below(30)) as u8];
        bytes.extend((0..len).map(|_| rng.next() as u8));
        r.raw(a.conn, &bytes);
        r.raw(c, &bytes);
    }
    assert_eq!(r.seq(), r.host.metrics().accepted, "every accepted op is accounted for");
    assert_eq!(before.0, 0);
}

#[test]
fn empty_and_oversized_input_is_a_strike_not_a_panic() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 100);
    let a = r.member("a");
    assert!(r.raw(a.conn, &[]).is_empty());
    assert!(r.raw(a.conn, &vec![0xC0; r.lim.max_frame + 1]).is_empty());
    assert_eq!(r.host.metrics().malformed, 2);
}

#[test]
fn bad_magic_and_unknown_tag_are_strikes() {
    let mut r = Rig::with(|c| c.limits.max_strikes = 100);
    let a = r.member("a");
    let mut good = Frame::Ping { t: 1 }.to_bytes();
    let o = r.raw(a.conn, &good);
    assert_eq!(r.to(&o, a.conn), vec![Frame::Pong { t: 1 }]);
    good[0] = 0x00;
    r.raw(a.conn, &good);
    assert_eq!(r.host.metrics().malformed, 1);
    r.raw(a.conn, &[0xC0, 99]);
    assert_eq!(r.host.metrics().malformed, 2);
    // Trailing bytes after a valid frame are malformed.
    let mut extra = Frame::Ping { t: 1 }.to_bytes();
    extra.push(0);
    assert!(r.raw(a.conn, &extra).is_empty());
    assert_eq!(r.host.metrics().malformed, 3);
}

#[test]
fn mutated_valid_frames_never_corrupt_the_ordered_history() {
    // Seeded fuzz: bit-flipped, truncated and extended copies of real frames
    // from one participant. Invariant: the observer sees exactly seq 1..=N
    // with no gap or duplicate, and N is the host's seq.
    let mut r = Rig::with(|c| {
        c.limits.max_strikes = u32::MAX;
        c.limits.ops_per_second = 1_000_000;
        c.limits.op_burst = 1_000_000;
        c.limits.presence_per_second = 1_000_000;
    });
    let obs = r.member("obs");
    let fz = r.member("fz");
    let o = oid(fz, 1);
    let corpus: Vec<Vec<u8>> = vec![
        Frame::Submit { doc: doc_id(), n: 1, op: light_op(fz, 1, &Light::default()).to_bytes() },
        Frame::Submit { doc: doc_id(), n: 2, op: set(o, COLOR, col(1.0, 0.5, 0.25)).to_bytes() },
        Frame::Submit { doc: doc_id(), n: 3, op: StateOp::Batch(vec![set(o, VIEWER_NOTE, s("b")), set(o, LABEL, s("l"))]).to_bytes() },
        Frame::Submit { doc: doc_id(), n: 4, op: StateOp::Delete { obj: o }.to_bytes() },
        Frame::JoinDoc { doc: doc_id(), last_seq: Some(1), term: 1 },
        Frame::Resync { doc: doc_id() },
        Frame::LeaseReq { doc: doc_id(), key: key(o, SLOT) },
        Frame::LeaseRelease { doc: doc_id(), key: key(o, SLOT) },
        Frame::Presence { doc: doc_id(), from: 0, counter: 3, data: vec![1, 2, 3] },
        Frame::Preview { doc: doc_id(), from: 0, key: key(o, COLOR), value: col(1.0, 1.0, 1.0) },
        Frame::Ping { t: 7 },
        hello("again", &[]),
        Frame::Leave { doc: doc_id() },
    ]
    .iter()
    .map(|f| f.to_bytes())
    .collect();
    let mut rng = Rng::new(0xF00D);
    let mut seen: Vec<u64> = Vec::new();
    let mut run = |r: &mut Rig, bytes: &[u8]| {
        let outs = r.raw(fz.conn, bytes);
        seen.extend(accepted(&r.to(&outs, obs.conn)).into_iter().map(|a| a.0));
    };
    for _ in 0..6000 {
        let mut b = corpus[rng.below(corpus.len() as u64) as usize].clone();
        match rng.below(5) {
            0 => {
                let i = rng.below(b.len() as u64) as usize;
                b[i] ^= 1 << rng.below(8);
            }
            1 => b.truncate(rng.below(b.len() as u64) as usize),
            2 => b.extend((0..rng.below(8)).map(|_| rng.next() as u8)),
            3 => {
                for _ in 0..3 {
                    let i = rng.below(b.len() as u64) as usize;
                    b[i] = rng.next() as u8;
                }
            }
            _ => {} // unmodified: real traffic mixed in
        }
        run(&mut r, &b);
    }
    assert_eq!(seen, (1..=r.seq()).collect::<Vec<_>>(), "the observer saw a gapless, duplicate-free history");
    assert!(r.connected(obs.pid), "the observer's connection was untouched");
}

// ----- identity -----

#[test]
fn presence_from_is_overwritten_with_the_real_sender() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.send(a.conn, &Frame::Presence { doc: doc_id(), from: 999, counter: 5, data: vec![1, 2, 3] });
    assert_eq!(r.to(&outs, b.conn), vec![Frame::Presence { doc: doc_id(), from: a.pid, counter: 5, data: vec![1, 2, 3] }]);
}

#[test]
fn preview_from_is_overwritten_with_the_real_sender() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let o = r.make(a, 1);
    let outs = r.send(a.conn, &Frame::Preview { doc: doc_id(), from: b.pid, key: key(o, COLOR), value: col(1.0, 0.0, 0.0) });
    assert_eq!(
        r.to(&outs, b.conn),
        vec![Frame::Preview { doc: doc_id(), from: a.pid, key: key(o, COLOR), value: col(1.0, 0.0, 0.0) }]
    );
}

#[test]
fn a_forged_leave_marker_cannot_be_relayed() {
    // An empty presence payload means "left"; a client must not be able to send one.
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.send(a.conn, &Frame::Presence { doc: doc_id(), from: b.pid, counter: u64::MAX, data: vec![] });
    assert!(r.to(&outs, b.conn).is_empty(), "{outs:?}");
}

// ===========================================================================
// RESUME
// ===========================================================================

#[test]
fn resume_with_the_right_token_rebinds_the_same_participant_and_role() {
    let mut r = Rig::new();
    let a = r.member("viewer-a");
    assert_eq!(r.role_of(a.pid), Role::Viewer);
    r.host.disconnect(a.conn, r.now);
    assert!(!r.connected(a.pid));
    let c = r.open();
    let fs = r.say(c, &resume_hello("viewer-a", a.pid, a.token));
    assert_eq!(fs, vec![Frame::Welcome { participant: a.pid, token: a.token, term: 1, role: 0 }]);
    assert!(r.connected(a.pid));
    assert_eq!(r.host.participants().len(), 1, "no second participant was created");
}

#[test]
fn after_resume_the_participant_rejoins_by_log_and_my_high_survives() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    r.make(a, 1);
    r.make(a, 2);
    r.host.disconnect(a.conn, r.now);
    r.make(b, 1); // a misses seq 3
    let c = r.open();
    let fs = r.say(c, &resume_hello("a", a.pid, a.token));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { .. }]));
    let a2 = P { conn: c, ..a };
    // Membership ended with the old connection, so a must rejoin first.
    let outs = r.submit(a2, 3, &light_op(a, 3, &Light::default()));
    assert_eq!(only_reject(&r.to(&outs, c)), rj(RejectCode::NotMember, 0));
    let fs = r.join_at(a2, Some(2), 1);
    assert!(matches!(fs[0], Frame::Joined { seq: 3, snapshot: false, my_high: 2, .. }), "{:?}", fs[0]);
    assert_eq!(accepted(&fs), vec![(3, b.pid, 1)]);
}

#[test]
fn resume_keeps_a_role_the_host_changed_meanwhile() {
    // Intended: a demotion is not undone by reconnecting. The authenticator
    // admitted this person as an editor, but the host later made them a viewer.
    let mut r = Rig::new();
    let a = r.member("a");
    r.host.set_role(a.pid, Role::Viewer);
    r.host.disconnect(a.conn, r.now);
    let c = r.open();
    let fs = r.say(c, &resume_hello("a", a.pid, a.token));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { role: 0, .. }]), "demoted participant came back as {fs:?}");
    assert_eq!(r.role_of(a.pid), Role::Viewer);
}

#[test]
fn resume_with_a_wrong_token_is_bad_resume() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.host.disconnect(a.conn, r.now);
    let c = r.open();
    let fs = r.say(c, &resume_hello("a", a.pid, a.token ^ 1));
    assert_eq!(fs, vec![refuse(RefuseReason::BadResume, 0)]);
    assert!(!r.connected(a.pid));
}

#[test]
fn resume_of_an_unknown_participant_is_bad_resume() {
    let mut r = Rig::new();
    let c = r.open();
    assert_eq!(r.say(c, &resume_hello("a", 999, 5)), vec![refuse(RefuseReason::BadResume, 0)]);
    assert!(r.host.participants().is_empty());
    // The connection can still do a fresh handshake.
    assert!(matches!(r.say(c, &hello("a", &[])).as_slice(), [Frame::Welcome { participant: 1, .. }]));
}

#[test]
fn one_participants_token_does_not_resume_another() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    r.host.disconnect(b.conn, r.now);
    let c = r.open();
    assert_eq!(r.say(c, &resume_hello("b", b.pid, a.token)), vec![refuse(RefuseReason::BadResume, 0)]);
}

#[test]
fn resume_window_expires_after_resume_ms() {
    let mut r = Rig::with(|c| c.resume_ms = 1000);
    let a = r.member("a");
    let t0 = r.now;
    r.host.disconnect(a.conn, t0);
    r.host.tick(t0 + 999);
    assert_eq!(r.host.participants().len(), 1, "still resumable one ms before expiry");
    let c = r.open();
    r.now = t0 + 999;
    assert!(matches!(r.say(c, &resume_hello("a", a.pid, a.token)).as_slice(), [Frame::Welcome { .. }]));
    // A second participant that is left to expire.
    let b = r.member("b");
    r.host.disconnect(b.conn, t0 + 2000);
    r.host.tick(t0 + 3000);
    assert!(r.host.participants().iter().all(|p| p.0 != b.pid));
    let c2 = r.open();
    assert_eq!(r.say(c2, &resume_hello("b", b.pid, b.token)), vec![refuse(RefuseReason::BadResume, 0)]);
}

#[test]
fn a_connected_participant_never_expires() {
    let mut r = Rig::with(|c| c.resume_ms = 10);
    let a = r.member("a");
    r.host.tick(r.now + 1_000_000);
    assert!(r.connected(a.pid));
}

#[test]
fn resume_while_the_old_connection_is_bound_sends_bye_to_the_old_one() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let c = r.open();
    let outs = r.send(c, &resume_hello("a", a.pid, a.token));
    assert_eq!(r.to(&outs, a.conn), vec![Frame::Bye { code: 2 }]);
    assert!(matches!(r.to(&outs, c).as_slice(), [Frame::Welcome { participant, .. }] if *participant == a.pid));
    assert_eq!(r.host.participants().len(), 2);
    // The old connection is dead: nothing it sends is processed.
    assert!(r.send(a.conn, &Frame::Ping { t: 1 }).is_empty());
    assert!(r.submit(a, 1, &light_op(a, 1, &Light::default())).is_empty());
    assert_eq!(r.seq(), 0);
    // Later broadcasts go to the new connection, not the old one.
    let outs = r.submit(b, 1, &light_op(b, 1, &Light::default()));
    assert_eq!(r.to(&outs, c).len(), 1);
    assert!(r.to(&outs, a.conn).is_empty());
}

#[test]
fn the_transport_closing_the_replaced_connection_does_not_unbind_the_new_one() {
    let mut r = Rig::new();
    let a = r.member("a");
    let c = r.open();
    r.send(c, &resume_hello("a", a.pid, a.token));
    let outs = r.host.disconnect(a.conn, r.now);
    assert!(outs.is_empty());
    assert!(r.connected(a.pid));
    assert_eq!(r.say(c, &Frame::Ping { t: 3 }), vec![Frame::Pong { t: 3 }]);
}

#[test]
fn resume_when_the_session_is_full_is_refused() {
    // Intended: max_participants bounds live participants, resuming included.
    let mut r = Rig::limits(lim_with(|l| l.max_participants = 2));
    let a = r.peer("a");
    let _b = r.peer("b");
    r.host.disconnect(a.conn, r.now);
    let _c = r.peer("c"); // takes a's seat: two live again
    let c2 = r.open();
    let fs = r.say(c2, &resume_hello("a", a.pid, a.token));
    assert_eq!(fs, vec![refuse(RefuseReason::Full, 0)], "three live participants would exceed the cap of two");
}

#[test]
fn resume_runs_the_authenticator_again() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.host.disconnect(a.conn, r.now);
    let c = r.open();
    // Same token, but the authenticator now says no.
    let fs = r.say(c, &resume_hello("rejected", a.pid, a.token));
    assert_eq!(fs, vec![refuse(RefuseReason::AuthFailed, 0)]);
}

// ===========================================================================
// JOIN / REPLAY / SNAPSHOT
// ===========================================================================

fn fill(r: &mut Rig, p: P, n: u64) {
    for i in 1..=n {
        r.make(p, i);
    }
}
/// Reassemble snapshot chunks, checking index order and totals.
fn reassemble(fs: &[Frame]) -> (u64, u64, Vec<u8>, usize) {
    let mut data = Vec::new();
    let mut next = 0u32;
    let mut sum = None;
    let mut seq = None;
    let mut total_seen = None;
    for f in fs {
        if let Frame::SnapshotChunk { seq: s, index, total, checksum, data: d, .. } = f {
            assert_eq!(*index, next, "chunks arrive in order");
            next += 1;
            assert_eq!(*total_seen.get_or_insert(*total), *total, "total is constant");
            assert_eq!(*sum.get_or_insert(*checksum), *checksum, "checksum is constant");
            assert_eq!(*seq.get_or_insert(*s), *s);
            data.extend_from_slice(d);
        }
    }
    assert_eq!(Some(next), total_seen, "every chunk was sent");
    (seq.unwrap(), sum.unwrap(), data, next as usize)
}

#[test]
fn a_fresh_join_gets_joined_then_a_single_chunk_snapshot_of_a_small_doc() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 3);
    let b = r.peer("b");
    let fs = r.join_doc(b);
    assert_eq!(fs[0], Frame::Joined { doc: doc_id(), seq: 3, snapshot: true, my_high: 0 });
    assert_eq!(fs.len(), 2);
    let (seq, sum, bytes, n) = reassemble(&fs[1..]);
    assert_eq!((seq, n), (3, 1));
    assert_eq!(sum, fnv64(&bytes));
    assert_eq!(sum, r.digest(), "the checksum is the authority digest");
}

#[test]
fn the_snapshot_restores_to_the_authority_state() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 5);
    r.make_with(a, 6, &Light { label: "snap".into(), tags: vec!["x".into()], peak: 77, ..Default::default() });
    let b = r.peer("b");
    let fs = r.join_doc(b);
    let (_, _, bytes, _) = reassemble(&fs[1..]);
    let mut d = make_doc();
    d.restore_from(&mut Reader::new(&bytes, r.lim)).expect("snapshot restores");
    assert_eq!(d.len(), 6);
    assert_eq!(d.digest(), r.digest());
    assert_eq!(d.field(oid(a, 6), LABEL), Some(&s("snap")));
}

#[test]
fn snapshots_are_chunked_by_snapshot_chunk() {
    let mut r = Rig::limits(lim_with(|l| l.snapshot_chunk = 64));
    let a = r.member("a");
    fill(&mut r, a, 12);
    let b = r.peer("b");
    let fs = r.join_doc(b);
    let (seq, sum, bytes, n) = reassemble(&fs[1..]);
    assert_eq!(seq, 12);
    assert!(n > 4, "a 12-object doc needs several 64-byte chunks, got {n}");
    assert_eq!(n, bytes.len().div_ceil(64));
    assert_eq!(sum, fnv64(&bytes));
    for (i, f) in fs[1..].iter().enumerate() {
        let Frame::SnapshotChunk { data, index, total, .. } = f else { panic!("{f:?}") };
        assert_eq!((*index as usize, *total as usize), (i, n));
        if i + 1 < n {
            assert_eq!(data.len(), 64, "every chunk but the last is full");
        } else {
            assert_eq!(data.len(), bytes.len() - 64 * (n - 1));
        }
    }
    let mut d = make_doc();
    d.restore_from(&mut Reader::new(&bytes, r.lim)).unwrap();
    assert_eq!(d.digest(), r.digest());
}

#[test]
fn chunk_boundaries_for_an_empty_document() {
    // An empty StateDoc snapshots to 16 bytes: class count, one fingerprint, object count.
    for (chunk, want_total) in [(16usize, 1usize), (15, 2), (8, 2), (7, 3), (1, 16), (4096, 1)] {
        let mut r = Rig::limits(lim_with(|l| l.snapshot_chunk = chunk));
        let a = r.peer("a");
        let fs = r.join_doc(a);
        let (_, _, bytes, n) = reassemble(&fs[1..]);
        assert_eq!(bytes.len(), 16, "chunk {chunk}");
        assert_eq!(n, want_total, "chunk {chunk}");
    }
}

#[test]
fn a_snapshot_over_max_snapshot_is_refused() {
    let mut r = Rig::limits(lim_with(|l| l.max_snapshot = 100));
    let a = r.member("a"); // an empty doc is 16 bytes: fits
    fill(&mut r, a, 3);
    let b = r.peer("b");
    let fs = r.join_doc(b);
    assert_eq!(fs, vec![refuse(RefuseReason::SnapshotTooLarge, 0)]);
}

#[test]
fn a_refused_join_does_not_make_the_peer_a_member() {
    // Intended: Refuse means the join failed, so the peer must not receive the
    // document's traffic it can never apply.
    let mut r = Rig::limits(lim_with(|l| l.max_snapshot = 100));
    let a = r.member("a");
    fill(&mut r, a, 3);
    let b = r.peer("b");
    assert_eq!(r.join_doc(b), vec![refuse(RefuseReason::SnapshotTooLarge, 0)]);
    let outs = r.submit(a, 4, &light_op(a, 4, &Light::default()));
    assert!(r.to(&outs, b.conn).is_empty(), "b was refused and is not a member: {:?}", r.to(&outs, b.conn));
}

#[test]
fn join_inside_the_log_replays_exactly_the_missing_ops_in_order() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 10);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(4), 1);
    assert_eq!(fs[0], Frame::Joined { doc: doc_id(), seq: 10, snapshot: false, my_high: 0 });
    assert_eq!(fs.len(), 7);
    assert_eq!(accepted(&fs), (5..=10).map(|s| (s, a.pid, s)).collect::<Vec<_>>());
    for f in &fs[1..] {
        let Frame::Accepted { seq, op, .. } = f else { panic!() };
        let decoded = StateOp::from_bytes(op, r.lim).unwrap();
        assert_eq!(decoded, light_op(a, *seq, &Light::default()));
    }
}

#[test]
fn join_at_the_tip_replays_nothing() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 4);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(4), 1);
    assert_eq!(fs, vec![Frame::Joined { doc: doc_id(), seq: 4, snapshot: false, my_high: 0 }]);
}

#[test]
fn join_from_zero_on_an_untrimmed_log_replays_everything() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 5);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(0), 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: false, seq: 5, .. }));
    assert_eq!(accepted(&fs).len(), 5);
}

#[test]
fn join_on_an_empty_document_at_seq_zero_needs_no_snapshot() {
    let mut r = Rig::new();
    let b = r.peer("b");
    let fs = r.join_at(b, Some(0), 1);
    assert_eq!(fs, vec![Frame::Joined { doc: doc_id(), seq: 0, snapshot: false, my_high: 0 }]);
}

#[test]
fn join_older_than_the_retained_log_gets_a_snapshot() {
    let mut r = Rig::limits(lim_with(|l| l.max_log = 3));
    let a = r.member("a");
    fill(&mut r, a, 10); // log retains seq 8, 9, 10
    let b = r.peer("b");
    // 7 is the newest state the log can bridge from.
    let fs = r.join_at(b, Some(7), 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: false, seq: 10, .. }));
    assert_eq!(accepted(&fs).iter().map(|x| x.0).collect::<Vec<_>>(), vec![8, 9, 10]);
    for stale in [6u64, 3, 0] {
        let fs = r.join_at(b, Some(stale), 1);
        assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 10, .. }), "last_seq {stale}: {:?}", fs[0]);
        assert!(matches!(fs[1], Frame::SnapshotChunk { .. }));
        assert!(accepted(&fs).is_empty());
    }
}

#[test]
fn join_with_last_seq_in_the_future_gets_a_snapshot() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 3);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(4), 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 3, .. }), "{:?}", fs[0]);
    let fs = r.join_at(b, Some(u64::MAX), 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 3, .. }));
}

#[test]
fn join_with_a_different_term_gets_a_snapshot_even_if_the_seq_fits() {
    let mut r = Rig::with(|c| c.term = 5);
    let a = r.member("a");
    fill(&mut r, a, 3);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(2), 4);
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 3, .. }), "{:?}", fs[0]);
    assert!(accepted(&fs).is_empty());
    let fs = r.join_at(b, Some(2), 5);
    assert!(matches!(fs[0], Frame::Joined { snapshot: false, seq: 3, .. }));
    assert_eq!(accepted(&fs).len(), 1);
}

#[test]
fn join_without_last_seq_always_snapshots() {
    let mut r = Rig::new();
    let b = r.peer("b");
    let fs = r.join_at(b, None, 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 0, .. }));
    assert!(matches!(fs[1], Frame::SnapshotChunk { index: 0, total: 1, .. }));
}

#[test]
fn my_high_is_the_highest_op_number_the_authority_processed_for_that_participant() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.make(a, 1);
    r.make(a, 2);
    // A rejected op still counts as processed.
    let o = oid(a, 1);
    let outs = r.submit(a, 5, &set(o, ADMIN_NOTE, s("no")));
    assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::Rejected { n: 5, .. }]));
    r.send(a.conn, &Frame::Leave { doc: doc_id() });
    let fs = r.join_at(a, Some(2), 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: false, seq: 2, my_high: 5, .. }), "{:?}", fs[0]);
    let fs = r.join_doc(a);
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 2, my_high: 5, .. }));
    let b = r.peer("b");
    let fs = r.join_doc(b);
    assert!(matches!(fs[0], Frame::Joined { my_high: 0, .. }), "another participant's ops do not count");
}

#[test]
fn rate_limited_ops_do_not_count_toward_my_high() {
    let mut r = Rig::limits(lim_with(|l| {
        l.ops_per_second = 1;
        l.op_burst = 1;
    }));
    let a = r.member("a");
    r.make(a, 1);
    let outs = r.submit(a, 2, &light_op(a, 2, &Light::default()));
    assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::Rejected { reject, .. }] if reject.code == RejectCode::RateLimited));
    let fs = r.join_doc(a);
    assert!(matches!(fs[0], Frame::Joined { my_high: 1, .. }), "{:?}", fs[0]);
}

#[test]
fn joining_twice_does_not_double_deliver() {
    let mut r = Rig::new();
    let a = r.member("a");
    r.join_doc(a);
    let outs = r.submit(a, 1, &light_op(a, 1, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1);
    assert_eq!(outs.len(), 1);
}

#[test]
fn join_of_an_unknown_document_answers_leave() {
    let mut r = Rig::new();
    let a = r.peer("a");
    let other = DocumentId::new("level", "maps/none.level").unwrap();
    let fs = r.say(a.conn, &Frame::JoinDoc { doc: other.clone(), last_seq: None, term: 1 });
    assert_eq!(fs, vec![Frame::Leave { doc: other }]);
}

#[test]
fn resync_from_a_member_sends_a_fresh_snapshot() {
    let mut r = Rig::new();
    let a = r.member("a");
    fill(&mut r, a, 4);
    let fs = r.say(a.conn, &Frame::Resync { doc: doc_id() });
    assert_eq!(fs[0], Frame::Joined { doc: doc_id(), seq: 4, snapshot: true, my_high: 4 });
    let (seq, sum, bytes, _) = reassemble(&fs[1..]);
    assert_eq!((seq, sum), (4, r.digest()));
    assert_eq!(fnv64(&bytes), sum);
    // Still a member afterwards.
    let outs = r.submit(a, 5, &light_op(a, 5, &Light::default()));
    assert_eq!(accepted(&r.to(&outs, a.conn)).len(), 1);
}

#[test]
fn resync_from_a_non_member_or_for_an_unknown_document_is_ignored() {
    let mut r = Rig::new();
    let p = r.peer("p");
    assert!(r.send(p.conn, &Frame::Resync { doc: doc_id() }).is_empty());
    let other = DocumentId::new("level", "maps/none.level").unwrap();
    let a = r.member("a");
    assert!(r.send(a.conn, &Frame::Resync { doc: other }).is_empty());
}

#[test]
fn resync_with_a_too_large_snapshot_is_refused() {
    let mut r = Rig::limits(lim_with(|l| l.max_snapshot = 100));
    let a = r.member("a");
    fill(&mut r, a, 3);
    let fs = r.say(a.conn, &Frame::Resync { doc: doc_id() });
    assert_eq!(fs, vec![refuse(RefuseReason::SnapshotTooLarge, 0)]);
}

#[test]
fn leave_removes_membership_and_tells_the_others() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.send(a.conn, &Frame::Leave { doc: doc_id() });
    assert_eq!(r.conns_of(&outs), BTreeSet::from([b.conn]));
    assert_eq!(r.to(&outs, b.conn), vec![Frame::Presence { doc: doc_id(), from: a.pid, counter: u64::MAX, data: vec![] }]);
    // No longer receives the document's traffic.
    let outs = r.submit(b, 1, &light_op(b, 1, &Light::default()));
    assert_eq!(r.conns_of(&outs), BTreeSet::from([b.conn]));
    // Presence from the former member is not relayed.
    let outs = r.send(a.conn, &Frame::Presence { doc: doc_id(), from: a.pid, counter: 1, data: vec![1] });
    assert!(outs.is_empty());
}

#[test]
fn leave_from_a_non_member_announces_nothing() {
    let mut r = Rig::new();
    let _a = r.member("a");
    let b = r.member("b");
    let outsider = r.peer("c");
    let outs = r.send(outsider.conn, &Frame::Leave { doc: doc_id() });
    assert!(r.to(&outs, b.conn).is_empty(), "a peer that never joined cannot announce a departure: {outs:?}");
}

#[test]
fn leave_of_an_unknown_document_is_ignored() {
    let mut r = Rig::new();
    let a = r.member("a");
    let other = DocumentId::new("level", "maps/none.level").unwrap();
    assert!(r.send(a.conn, &Frame::Leave { doc: other }).is_empty());
    assert_eq!(r.host.metrics().malformed, 0);
}

#[test]
fn a_late_joiner_after_many_ops_with_a_small_log_converges_via_snapshot() {
    let mut r = Rig::limits(lim_with(|l| {
        l.max_log = 8;
        l.snapshot_chunk = 100;
    }));
    let a = r.member("a");
    fill(&mut r, a, 40);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(10), 1);
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 40, .. }));
    let (_, _, bytes, _) = reassemble(&fs[1..]);
    let mut d = make_doc();
    d.restore_from(&mut Reader::new(&bytes, r.lim)).unwrap();
    assert_eq!(d.digest(), r.digest());
    assert_eq!(d.len(), 40);
}

// ===========================================================================
// PRESENCE / PREVIEW
// ===========================================================================

fn pres(counter: u64) -> Frame {
    Frame::Presence { doc: doc_id(), from: 0, counter, data: vec![counter as u8, 9] }
}

#[test]
fn presence_goes_to_other_members_only_on_the_lossy_lane() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let c = r.member("c");
    let outsider = r.peer("d"); // authenticated, not joined
    let outs = r.send(a.conn, &pres(1));
    assert_eq!(r.conns_of(&outs), BTreeSet::from([b.conn, c.conn]), "never to the sender, never to non-members");
    assert!(outs.iter().all(|o| o.lane == Lane::Lossy));
    assert!(r.to(&outs, outsider.conn).is_empty());
    assert_eq!(r.to(&outs, b.conn), vec![Frame::Presence { doc: doc_id(), from: a.pid, counter: 1, data: vec![1, 9] }]);
}

#[test]
fn presence_from_a_non_member_is_not_relayed() {
    let mut r = Rig::new();
    let _a = r.member("a");
    let outsider = r.peer("d");
    let outs = r.send(outsider.conn, &pres(1));
    assert!(outs.is_empty());
}

#[test]
fn presence_for_an_unknown_document_is_ignored() {
    let mut r = Rig::new();
    let a = r.member("a");
    let _b = r.member("b");
    let other = DocumentId::new("level", "maps/none.level").unwrap();
    let outs = r.send(a.conn, &Frame::Presence { doc: other, from: 0, counter: 1, data: vec![1] });
    assert!(outs.is_empty());
    assert_eq!(r.host.metrics().malformed, 0);
}

#[test]
fn presence_is_not_sent_to_a_disconnected_member() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    r.host.disconnect(b.conn, r.now);
    assert!(r.send(a.conn, &pres(1)).is_empty());
}

#[test]
fn presence_is_rate_limited_per_participant() {
    let mut r = Rig::limits(lim_with(|l| l.presence_per_second = 5));
    let a = r.member("a");
    let b = r.member("b");
    assert_eq!(sent(&mut r, a, 8), 5, "burst of one second's worth, then dropped");
    assert_eq!(sent(&mut r, b, 3), 3, "the bucket is per participant");
    r.now += 1000;
    assert_eq!(sent(&mut r, a, 8), 5, "a second later the bucket is full again");
    r.now += 200;
    assert_eq!(sent(&mut r, a, 8), 1, "200 ms refills one token");
}

#[test]
fn presence_and_preview_share_one_budget() {
    let mut r = Rig::limits(lim_with(|l| l.presence_per_second = 4));
    let a = r.member("a");
    let _b = r.member("b");
    let o = r.make(a, 1);
    let pv = Frame::Preview { doc: doc_id(), from: 0, key: key(o, COLOR), value: col(1.0, 1.0, 1.0) };
    let mut relayed = 0;
    for _ in 0..3 {
        relayed += (!r.send(a.conn, &pres(1)).is_empty()) as usize;
    }
    for _ in 0..3 {
        relayed += (!r.send(a.conn, &pv).is_empty()) as usize;
    }
    assert_eq!(relayed, 4);
}

#[test]
fn rate_limited_presence_is_not_a_strike() {
    let mut r = Rig::with(|c| {
        c.limits.presence_per_second = 1;
        c.limits.max_strikes = 2;
    });
    let a = r.member("a");
    let _b = r.member("b");
    for i in 0..50 {
        r.send(a.conn, &pres(i));
    }
    assert_eq!(r.host.metrics().malformed, 0);
    assert!(r.connected(a.pid));
}

#[test]
fn oversized_presence_is_rejected_at_decode_and_is_a_strike() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let big = Frame::Presence { doc: doc_id(), from: 0, counter: 1, data: vec![7; r.lim.max_presence + 1] };
    let bytes = big.to_bytes();
    assert!(Frame::from_bytes(&bytes, r.lim).is_err());
    let outs = r.raw(a.conn, &bytes);
    assert!(outs.is_empty());
    assert!(r.to(&outs, b.conn).is_empty());
    assert_eq!(r.host.metrics().malformed, 1);
    // Exactly at the limit is fine.
    let ok = Frame::Presence { doc: doc_id(), from: 0, counter: 2, data: vec![7; r.lim.max_presence] };
    let outs = r.send(a.conn, &ok);
    assert_eq!(r.to(&outs, b.conn).len(), 1);
}

#[test]
fn an_empty_presence_from_a_client_is_not_relayed() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outs = r.send(a.conn, &Frame::Presence { doc: doc_id(), from: 0, counter: 1, data: vec![] });
    assert!(r.to(&outs, b.conn).is_empty());
}

#[test]
fn presence_never_changes_state_or_seq() {
    let mut r = Rig::new();
    let a = r.member("a");
    let _b = r.member("b");
    fill(&mut r, a, 2);
    let before = (r.seq(), r.digest(), r.state().len());
    for i in 0..20 {
        r.send(a.conn, &pres(i));
    }
    assert_eq!((r.seq(), r.digest(), r.state().len()), before);
}

#[test]
fn preview_is_relayed_for_editors_to_other_members() {
    let mut r = Rig::new();
    let a = r.member("a");
    let b = r.member("b");
    let outsider = r.peer("c");
    let o = r.make(a, 1);
    let pv = Frame::Preview { doc: doc_id(), from: 0, key: key(o, INTENSITY), value: Value::Float(5.0) };
    let outs = r.send(a.conn, &pv);
    assert_eq!(r.conns_of(&outs), BTreeSet::from([b.conn]));
    assert!(outs.iter().all(|o| o.lane == Lane::Lossy));
    assert!(r.to(&outs, outsider.conn).is_empty());
    assert_eq!(r.to(&outs, b.conn), vec![Frame::Preview { doc: doc_id(), from: a.pid, key: key(o, INTENSITY), value: Value::Float(5.0) }]);
}

#[test]
fn preview_from_a_viewer_is_not_relayed() {
    let mut r = Rig::new();
    let e = r.member("e");
    let v = r.member("viewer1");
    let o = r.make(e, 1);
    let outs = r.send(v.conn, &Frame::Preview { doc: doc_id(), from: 0, key: key(o, COLOR), value: col(1.0, 1.0, 1.0) });
    assert!(outs.is_empty());
}

#[test]
fn preview_of_the_object_level_key_is_never_relayed() {
    let mut r = Rig::new();
    let a = r.member("a");
    let _b = r.member("b");
    let o = r.make(a, 1);
    let outs = r.send(a.conn, &Frame::Preview { doc: doc_id(), from: 0, key: key(o, u16::MAX), value: Value::Bool(true) });
    assert!(outs.is_empty());
    assert_eq!(OBJECT_FIELD, u16::MAX);
}

#[test]
fn preview_from_a_non_member_is_not_relayed() {
    let mut r = Rig::new();
    let a = r.member("a");
    let outsider = r.peer("c");
    let o = r.make(a, 1);
    let outs = r.send(outsider.conn, &Frame::Preview { doc: doc_id(), from: 0, key: key(o, COLOR), value: col(1.0, 1.0, 1.0) });
    assert!(outs.is_empty());
}

#[test]
fn preview_never_changes_state_or_seq() {
    let mut r = Rig::new();
    let a = r.member("a");
    let _b = r.member("b");
    let o = r.make(a, 1);
    let before = (r.seq(), r.digest());
    for i in 0..10 {
        r.send(a.conn, &Frame::Preview { doc: doc_id(), from: 0, key: key(o, COLOR), value: col(i as f64, 0.0, 0.0) });
    }
    assert_eq!((r.seq(), r.digest()), before);
    assert_eq!(r.state().field(o, COLOR), Some(&col(0.0, 0.0, 0.0)));
}

// ===========================================================================
// DIGEST
// ===========================================================================

#[test]
fn digest_every_n_broadcasts_a_digest_after_every_nth_accepted_op() {
    let mut r = Rig::with(|c| c.digest_every = 3);
    let a = r.member("a");
    let b = r.member("b");
    let _outsider = r.peer("c");
    let mut digests_at = Vec::new();
    let mut frames_b: Vec<Frame> = Vec::new();
    for n in 1..=7u64 {
        let outs = r.submit(a, n, &light_op(a, n, &Light::default()));
        digests_at.push(r.digest());
        frames_b.extend(r.to(&outs, b.conn));
        if n % 3 == 0 {
            // The Digest goes to every member, outsiders excluded.
            assert_eq!(r.conns_of(&outs), BTreeSet::from([a.conn, b.conn]));
            assert_eq!(r.to(&outs, a.conn).len(), 2, "Accepted then Digest");
        }
    }
    let shape: Vec<String> = frames_b
        .iter()
        .map(|f| match f {
            Frame::Accepted { seq, .. } => format!("A{seq}"),
            Frame::Digest { seq, .. } => format!("D{seq}"),
            o => panic!("{o:?}"),
        })
        .collect();
    assert_eq!(shape, ["A1", "A2", "A3", "D3", "A4", "A5", "A6", "D6", "A7"]);
    for f in &frames_b {
        if let Frame::Digest { seq, hash, .. } = f {
            assert_eq!(*hash, digests_at[*seq as usize - 1], "digest at seq {seq} is the authority state right after it");
        }
    }
}

#[test]
fn digest_every_one_follows_every_op() {
    let mut r = Rig::with(|c| c.digest_every = 1);
    let a = r.member("a");
    for n in 1..=4u64 {
        let outs = r.submit(a, n, &light_op(a, n, &Light::default()));
        let fs = r.to(&outs, a.conn);
        assert!(matches!(fs.as_slice(), [Frame::Accepted { .. }, Frame::Digest { seq, hash, .. }] if *seq == n && *hash == r.digest()), "{fs:?}");
    }
}

#[test]
fn digest_zero_never_broadcasts() {
    let mut r = Rig::new();
    let a = r.member("a");
    for n in 1..=10u64 {
        let outs = r.submit(a, n, &light_op(a, n, &Light::default()));
        assert!(r.to(&outs, a.conn).iter().all(|f| !matches!(f, Frame::Digest { .. })));
    }
}

#[test]
fn rejected_ops_neither_advance_seq_nor_trigger_a_digest() {
    let mut r = Rig::with(|c| c.digest_every = 2);
    let a = r.member("a");
    let o = r.make(a, 1);
    for n in 2..=6 {
        let outs = r.submit(a, n, &set(o, ADMIN_NOTE, s("x")));
        assert!(matches!(r.to(&outs, a.conn).as_slice(), [Frame::Rejected { .. }]));
    }
    assert_eq!(r.seq(), 1);
}

#[test]
fn host_local_edits_trigger_digests_too() {
    let mut r = Rig::with(|c| c.digest_every = 2);
    let a = r.member("a");
    r.make(a, 1); // seq 1
    let now = r.now;
    let (outs, seq) = r.host.submit_local::<StateDoc>(&doc_id(), light_create(ObjectId { owner: 0, n: 1 }, &Light::default()), now).unwrap();
    assert_eq!(seq, 2);
    let fs = r.to(&outs, a.conn);
    assert!(matches!(fs.as_slice(), [Frame::Accepted { seq: 2, from: 0, .. }, Frame::Digest { seq: 2, hash, .. }] if *hash == r.digest()), "{fs:?}");
}

#[test]
fn a_replica_replaying_the_log_matches_the_digest_the_host_sent() {
    // End to end through the codec: apply the Accepted ops to a fresh StateDoc
    // and compare against the Digest frames.
    let mut r = Rig::with(|c| c.digest_every = 5);
    let a = r.member("a");
    let b = r.member("b");
    let mut rng = Rng::new(42);
    let mut objs = Vec::new();
    let mut n = [0u64; 2];
    let mut frames = Vec::new();
    for _ in 0..40 {
        let who = rng.below(2) as usize;
        let p = [a, b][who];
        n[who] += 1;
        let op = if objs.is_empty() || rng.chance(0.4) {
            let o = oid(p, n[who]);
            objs.push(o);
            light_create(o, &Light::default())
        } else {
            let o = objs[rng.below(objs.len() as u64) as usize];
            set(o, COLOR, col(rng.below(10) as f64, 0.0, 0.0))
        };
        let outs = r.submit(p, n[who], &op);
        frames.extend(r.to(&outs, a.conn));
    }
    let mut replica = make_doc();
    let mut checked = 0;
    for f in frames {
        match f {
            Frame::Accepted { from, op, .. } => {
                let op = StateOp::from_bytes(&op, r.lim).unwrap();
                replica.apply(&op, Actor { id: ParticipantId(from), role: Role::Editor }, Origin::Remote).unwrap();
            }
            Frame::Digest { hash, .. } => {
                assert_eq!(replica.digest(), hash);
                checked += 1;
            }
            _ => {}
        }
    }
    assert_eq!(checked, 8);
    assert_eq!(replica.digest(), r.digest());
}

// ===========================================================================
// TERM
// ===========================================================================

#[test]
fn default_term_is_one_and_is_reported_in_welcome() {
    let mut r = Rig::new();
    assert_eq!(r.host.term(), 1);
    let c = r.open();
    assert!(matches!(r.say(c, &hello("a", &[])).as_slice(), [Frame::Welcome { term: 1, .. }]));
}

#[test]
fn a_new_term_is_what_a_resuming_participant_sees() {
    let mut r = Rig::with(|c| c.term = 42);
    let a = r.member("a");
    r.host.disconnect(a.conn, r.now);
    let c = r.open();
    let fs = r.say(c, &resume_hello("a", a.pid, a.token));
    assert!(matches!(fs.as_slice(), [Frame::Welcome { term: 42, .. }]), "{fs:?}");
}

#[test]
fn a_client_that_remembers_the_old_term_resyncs_by_snapshot() {
    let mut r = Rig::with(|c| c.term = 2);
    let a = r.member("a");
    fill(&mut r, a, 3);
    let b = r.peer("b");
    let fs = r.join_at(b, Some(3), 1); // last session's term
    assert!(matches!(fs[0], Frame::Joined { snapshot: true, seq: 3, .. }));
}

// ===========================================================================
// Simulated: protocol behaviours through the real client
// ===========================================================================

#[test]
fn sim_reconnect_resumes_and_converges_with_deterministic_seeds() {
    for seed in [1u64, 9, 21] {
        let mut sim = session(3, seed, calm());
        let o = create(&mut sim, 0, 1, &Light::default());
        settle(&mut sim);
        sim.disconnect(1);
        create(&mut sim, 2, 1, &Light { peak: 4, ..Default::default() });
        settle(&mut sim);
        sim.connect(1);
        settle(&mut sim);
        assert_converged(&sim);
        assert!(replica(&sim, 1).doc().contains(o), "seed {seed}");
        assert_eq!(replica(&sim, 1).doc().len(), 2, "seed {seed}");
    }
}

fn sent(r: &mut Rig, who: P, n: u64) -> usize {
    (0..n).filter(|i| !r.send(who.conn, &pres(*i)).is_empty()).count()
}
