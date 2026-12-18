//! The authority. It owns the accepted state of every document, validates every
//! op, assigns the order, and tells every member. Sans-IO: feed it received
//! bytes and a clock, send what it returns. It trusts nothing a connection says
//! about identity after the handshake: the sender of an op is the participant
//! the connection authenticated as.

use crate::codec::{fnv64, Reader, Wire, Writer};
use crate::doc::{Actor, DocumentAdapter, Origin, Reject, RejectCode, Touch};
use crate::ids::{DocumentId, FieldKey, ParticipantId};
use crate::limits::Limits;
use crate::protocol::{Frame, Lane, RefuseReason, VERSION};
use crate::schema::{Mode, Role};
use crate::statedoc::OBJECT_FIELD;
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// A transport connection, assigned by the caller.
pub type ConnId = u64;

/// One message to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub conn: ConnId,
    pub lane: Lane,
    pub bytes: Vec<u8>,
}

/// Decides who may join and with which role.
pub trait Authenticator: Send {
    #[allow(clippy::result_unit_err)]
    fn authenticate(&mut self, name: &str, auth: &[u8]) -> Result<Role, ()>;
}

/// Admits everyone with one role. For tests and trusted networks.
pub struct OpenAuth(pub Role);
impl Authenticator for OpenAuth {
    fn authenticate(&mut self, _: &str, _: &[u8]) -> Result<Role, ()> {
        Ok(self.0)
    }
}

pub struct HostConfig {
    pub limits: Limits,
    /// Seeds session tokens. Pass operating-system randomness in production.
    pub seed: u64,
    /// Broadcast a state digest every this many accepted ops per document; 0 = never.
    pub digest_every: u64,
    /// How long a disconnected participant may resume, milliseconds.
    pub resume_ms: u64,
    /// `(class name, fingerprint)` for every class the host knows.
    pub schemas: Vec<(String, u64)>,
    /// Term of this authority; a restarted or migrated authority uses a new one.
    pub term: u64,
}

impl HostConfig {
    pub fn new(schemas: Vec<(String, u64)>) -> Self {
        HostConfig { limits: Limits::default(), seed: 0x9E37_79B9_7F4A_7C15, digest_every: 0, resume_ms: 60_000, schemas, term: 1 }
    }
}

struct Bucket {
    tokens: f64,
    last: u64,
}
impl Bucket {
    fn new(burst: u32, now: u64) -> Self {
        Bucket { tokens: burst as f64, last: now }
    }
    fn take(&mut self, now: u64, rate: u32, burst: u32) -> bool {
        let dt = now.saturating_sub(self.last) as f64 / 1000.0;
        self.last = now.max(self.last);
        self.tokens = (self.tokens + dt * rate as f64).min(burst as f64);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct Peer {
    name: String,
    role: Role,
    token: u64,
    conn: Option<ConnId>,
    ops: Bucket,
    pres: Bucket,
    pose: Bucket,
    gone_at: Option<u64>,
}

struct ConnState {
    pid: Option<u32>,
    strikes: u32,
}

type Outbox = Vec<(u32, Frame)>;

struct Lease {
    holder: u32,
    until: u64,
}

enum Outcome {
    Accepted,
    Rejected(Reject),
}

#[derive(Default)]
struct Outcomes {
    high: u64,
    recent: VecDeque<(u64, Outcome)>,
}

struct LogEntry {
    seq: u64,
    from: u32,
    n: u64,
    op: Vec<u8>,
}

/// What one submit amounted to, for metrics and strikes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmitResult {
    Accepted,
    Rejected,
    /// A repeat of an op already answered: nothing new happened.
    Duplicate,
    /// The op bytes did not decode: rejected, and a strike.
    Malformed,
}

trait ErasedDoc: Send {
    fn join(&mut self, pid: u32, last_seq: Option<u64>, term_ok: bool, out: &mut Outbox) -> Result<(), RefuseReason>;
    fn leave(&mut self, pid: u32, out: &mut Outbox);
    fn submit(&mut self, actor: Actor, n: u64, op: &[u8], now: u64, out: &mut Outbox) -> SubmitResult;
    fn lease_req(&mut self, actor: Actor, key: FieldKey, now: u64, out: &mut Outbox);
    fn lease_release(&mut self, pid: u32, key: FieldKey, out: &mut Outbox);
    fn relay(&self, from: u32, frame: Frame, out: &mut Outbox);
    fn broadcast_all(&self, frame: Frame, out: &mut Outbox);
    fn broadcast_digest(&self, out: &mut Outbox);
    fn is_member(&self, pid: u32) -> bool;
    fn tick(&mut self, now: u64, out: &mut Outbox);
    fn state(&self) -> (u64, u64);
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// One document's authority.
pub struct DocAuth<A: DocumentAdapter> {
    id: DocumentId,
    doc: A,
    seq: u64,
    log: VecDeque<LogEntry>,
    members: BTreeSet<u32>,
    outcomes: HashMap<u32, Outcomes>,
    leases: HashMap<FieldKey, Lease>,
    limits: Limits,
    digest_every: u64,
    lease_ttl: u64,
}

impl<A: DocumentAdapter> DocAuth<A> {
    fn broadcast(&self, out: &mut Outbox, f: &Frame, except: Option<u32>) {
        for &p in &self.members {
            if Some(p) != except {
                out.push((p, f.clone()));
            }
        }
    }

    fn send_snapshot(&self, pid: u32, out: &mut Outbox) -> Result<(), RefuseReason> {
        let mut w = Writer::new();
        self.doc.snapshot(&mut w);
        let bytes = w.finish();
        if bytes.len() > self.limits.max_snapshot {
            return Err(RefuseReason::SnapshotTooLarge);
        }
        let high = self.outcomes.get(&pid).map_or(0, |o| o.high);
        out.push((pid, Frame::Joined { doc: self.id.clone(), seq: self.seq, snapshot: true, my_high: high }));
        let checksum = fnv64(&bytes);
        let chunk = self.limits.snapshot_chunk.max(1);
        let total = bytes.len().div_ceil(chunk).max(1) as u32;
        for i in 0..total as usize {
            let lo = i * chunk;
            let hi = (lo + chunk).min(bytes.len());
            out.push((
                pid,
                Frame::SnapshotChunk {
                    doc: self.id.clone(),
                    seq: self.seq,
                    index: i as u32,
                    total,
                    checksum,
                    data: bytes[lo..hi].to_vec(),
                },
            ));
        }
        Ok(())
    }

    fn authorize(&self, actor: Actor, touches: &[Touch], now: u64) -> Result<(), Reject> {
        for t in touches {
            let p = t.policy;
            if actor.role < p.min_role {
                return Err(Reject::with(RejectCode::Unauthorized, t.key.field as u32));
            }
            if t.structural {
                continue;
            }
            match p.mode {
                Mode::Local | Mode::PresenceOnly => {
                    return Err(Reject::with(RejectCode::NotReplicated, t.key.field as u32));
                }
                Mode::HostOnly if actor.role < Role::Admin => {
                    return Err(Reject::with(RejectCode::HostOnly, t.key.field as u32));
                }
                Mode::Lease => match self.leases.get(&t.key) {
                    Some(l) if l.until > now && l.holder == actor.id.0 => {}
                    Some(l) if l.until > now => return Err(Reject::with(RejectCode::LeaseHeld, l.holder)),
                    _ => return Err(Reject::with(RejectCode::LeaseRequired, t.key.field as u32)),
                },
                _ => {}
            }
        }
        Ok(())
    }

    fn record(&mut self, pid: u32, n: u64, o: Outcome) {
        let max = self.limits.max_outcomes;
        let e = self.outcomes.entry(pid).or_default();
        e.high = e.high.max(n);
        e.recent.push_back((n, o));
        while e.recent.len() > max {
            e.recent.pop_front();
        }
    }

    /// Apply an op as `actor`; the shared path of a network submit and the
    /// host's own edit. Returns the seq on success.
    #[allow(clippy::too_many_arguments)]
    fn accept(&mut self, actor: Actor, n: u64, op: A::Op, raw: Vec<u8>, now: u64, out: &mut Outbox, applied: bool) -> Result<u64, Reject> {
        let mut touches = Vec::new();
        self.doc.touched(&op, &mut touches)?;
        self.authorize(actor, &touches, now)?;
        if !applied {
            self.doc.apply(&op, actor, Origin::Authority)?;
        }
        self.seq += 1;
        let seq = self.seq;
        self.log.push_back(LogEntry { seq, from: actor.id.0, n, op: raw.clone() });
        while self.log.len() > self.limits.max_log {
            self.log.pop_front();
        }
        let f = Frame::Accepted { doc: self.id.clone(), seq, from: actor.id.0, n, op: raw };
        self.broadcast(out, &f, None);
        if self.digest_every > 0 && seq.is_multiple_of(self.digest_every) {
            let d = Frame::Digest { doc: self.id.clone(), seq, hash: self.doc.digest() };
            self.broadcast(out, &d, None);
        }
        Ok(seq)
    }
}

impl<A: DocumentAdapter> ErasedDoc for DocAuth<A> {
    fn join(&mut self, pid: u32, last_seq: Option<u64>, term_ok: bool, out: &mut Outbox) -> Result<(), RefuseReason> {
        let floor = self.log.front().map_or(self.seq, |e| e.seq - 1);
        match last_seq {
            Some(s) if term_ok && s <= self.seq && s >= floor => {
                self.members.insert(pid);
                let high = self.outcomes.get(&pid).map_or(0, |o| o.high);
                out.push((pid, Frame::Joined { doc: self.id.clone(), seq: self.seq, snapshot: false, my_high: high }));
                for e in self.log.iter().filter(|e| e.seq > s) {
                    out.push((
                        pid,
                        Frame::Accepted { doc: self.id.clone(), seq: e.seq, from: e.from, n: e.n, op: e.op.clone() },
                    ));
                }
                Ok(())
            }
            _ => {
                self.send_snapshot(pid, out)?;
                self.members.insert(pid);
                Ok(())
            }
        }
    }

    fn leave(&mut self, pid: u32, out: &mut Outbox) {
        if !self.members.remove(&pid) {
            return;
        }
        let freed: Vec<FieldKey> = self.leases.iter().filter(|(_, l)| l.holder == pid).map(|(k, _)| *k).collect();
        for k in freed {
            self.leases.remove(&k);
            self.broadcast(out, &Frame::LeaseFree { doc: self.id.clone(), key: k }, None);
        }
        // An empty presence payload means "this participant left".
        self.broadcast(out, &Frame::Presence { doc: self.id.clone(), from: pid, counter: u64::MAX, data: Vec::new() }, Some(pid));
    }

    fn submit(&mut self, actor: Actor, n: u64, op: &[u8], now: u64, out: &mut Outbox) -> SubmitResult {
        let pid = actor.id.0;
        if !self.members.contains(&pid) {
            out.push((pid, Frame::Rejected { doc: self.id.clone(), n, reject: Reject::new(RejectCode::NotMember) }));
            return SubmitResult::Rejected;
        }
        if let Some(o) = self.outcomes.get(&pid) {
            if n <= o.high {
                match o.recent.iter().find(|(m, _)| *m == n) {
                    Some((_, Outcome::Rejected(r))) => {
                        out.push((pid, Frame::Rejected { doc: self.id.clone(), n, reject: *r }));
                    }
                    Some((_, Outcome::Accepted)) => {} // replay delivers it
                    None => out.push((
                        pid,
                        Frame::Rejected { doc: self.id.clone(), n, reject: Reject::new(RejectCode::Stale) },
                    )),
                }
                return SubmitResult::Duplicate;
            }
        }
        let decoded = A::Op::from_bytes(op, self.limits);
        let op_val = match decoded {
            Ok(o) => o,
            Err(_) => {
                let r = Reject::new(RejectCode::Malformed);
                self.record(pid, n, Outcome::Rejected(r));
                out.push((pid, Frame::Rejected { doc: self.id.clone(), n, reject: r }));
                return SubmitResult::Malformed;
            }
        };
        match self.accept(actor, n, op_val, op.to_vec(), now, out, false) {
            Ok(_) => {
                self.record(pid, n, Outcome::Accepted);
                SubmitResult::Accepted
            }
            Err(r) => {
                self.record(pid, n, Outcome::Rejected(r));
                out.push((pid, Frame::Rejected { doc: self.id.clone(), n, reject: r }));
                SubmitResult::Rejected
            }
        }
    }

    fn lease_req(&mut self, actor: Actor, key: FieldKey, now: u64, out: &mut Outbox) {
        let pid = actor.id.0;
        let deny = |holder: u32| Frame::LeaseDeny { doc: self.id.clone(), key, holder };
        if !self.members.contains(&pid) {
            return;
        }
        let policy = match self.doc.policy_of(&key) {
            Some(p) => p,
            None => return out.push((pid, deny(0))),
        };
        if policy.mode != Mode::Lease || actor.role < policy.min_role {
            return out.push((pid, deny(0)));
        }
        if let Some(l) = self.leases.get(&key) {
            if l.until > now && l.holder != pid {
                return out.push((pid, deny(l.holder)));
            }
        }
        let held = self.leases.values().filter(|l| l.holder == pid && l.until > now).count();
        let renewing = self.leases.get(&key).is_some_and(|l| l.holder == pid && l.until > now);
        if !renewing && held >= self.limits.max_leases_per_peer {
            return out.push((pid, deny(0)));
        }
        self.leases.insert(key, Lease { holder: pid, until: now + self.lease_ttl });
        let g = Frame::LeaseGrant { doc: self.id.clone(), key, holder: pid, ttl_ms: self.lease_ttl };
        self.broadcast(out, &g, None);
    }

    fn lease_release(&mut self, pid: u32, key: FieldKey, out: &mut Outbox) {
        if self.leases.get(&key).is_some_and(|l| l.holder == pid) {
            self.leases.remove(&key);
            self.broadcast(out, &Frame::LeaseFree { doc: self.id.clone(), key }, None);
        }
    }

    fn relay(&self, from: u32, frame: Frame, out: &mut Outbox) {
        if self.members.contains(&from) {
            self.broadcast(out, &frame, Some(from));
        }
    }

    fn broadcast_all(&self, frame: Frame, out: &mut Outbox) {
        self.broadcast(out, &frame, None);
    }

    fn broadcast_digest(&self, out: &mut Outbox) {
        let d = Frame::Digest { doc: self.id.clone(), seq: self.seq, hash: self.doc.digest() };
        self.broadcast(out, &d, None);
    }

    fn is_member(&self, pid: u32) -> bool {
        self.members.contains(&pid)
    }

    fn tick(&mut self, now: u64, out: &mut Outbox) {
        let expired: Vec<FieldKey> = self.leases.iter().filter(|(_, l)| l.until <= now).map(|(k, _)| *k).collect();
        for k in expired {
            self.leases.remove(&k);
            self.broadcast(out, &Frame::LeaseFree { doc: self.id.clone(), key: k }, None);
        }
    }

    fn state(&self) -> (u64, u64) {
        (self.seq, self.doc.digest())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Most pose samples held for the host's application before the oldest go.
pub const MAX_POSES_QUEUED: usize = 1024;

/// A pose sample a guest sent.
#[derive(Clone, Debug)]
pub struct PoseIn {
    pub doc: DocumentId,
    pub from: u32,
    pub ts: u64,
    pub data: Vec<u8>,
}

/// One document's authority.
pub struct Host {
    cfg: HostConfig,
    authn: Box<dyn Authenticator>,
    conns: HashMap<ConnId, ConnState>,
    peers: BTreeMap<u32, Peer>,
    docs: BTreeMap<DocumentId, Box<dyn ErasedDoc>>,
    next_pid: u32,
    presences: BTreeMap<(DocumentId, u32), crate::presence::Presence>,
    host_presence_counter: u64,
    /// The authority's own presence per document and when it was last sent
    /// (`None`: since the last tick). Members expire presence that is not
    /// repeated, and one who joins later has to be told.
    host_presence: BTreeMap<DocumentId, (Vec<u8>, Option<u64>)>,
    pose_counter: u64,
    poses: VecDeque<PoseIn>,
    rng: u64,
    metrics: HostMetrics,
}

/// Counters for diagnostics; never carry field payloads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostMetrics {
    pub accepted: u64,
    pub rejected: u64,
    pub malformed: u64,
    pub rate_limited: u64,
}

impl Host {
    pub fn new(cfg: HostConfig, authn: Box<dyn Authenticator>) -> Self {
        let rng = cfg.seed | 1;
        Host {
            cfg,
            authn,
            conns: HashMap::new(),
            peers: BTreeMap::new(),
            docs: BTreeMap::new(),
            next_pid: 1,
            presences: BTreeMap::new(),
            host_presence_counter: 0,
            host_presence: BTreeMap::new(),
            pose_counter: 0,
            poses: VecDeque::new(),
            rng,
            metrics: HostMetrics::default(),
        }
    }

    pub fn term(&self) -> u64 {
        self.cfg.term
    }
    pub fn metrics(&self) -> HostMetrics {
        self.metrics
    }

    fn next_rand(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Register a document. The authority's copy is the source of truth.
    pub fn add_doc<A: DocumentAdapter>(&mut self, id: DocumentId, doc: A) -> Result<(), Reject> {
        if self.docs.len() >= self.cfg.limits.max_docs || self.docs.contains_key(&id) {
            return Err(Reject::new(RejectCode::TooLarge));
        }
        let limits = self.cfg.limits;
        self.docs.insert(
            id.clone(),
            Box::new(DocAuth {
                id,
                doc,
                seq: 0,
                log: VecDeque::new(),
                members: BTreeSet::new(),
                outcomes: HashMap::new(),
                leases: HashMap::new(),
                limits,
                digest_every: self.cfg.digest_every,
                lease_ttl: limits.lease_ttl_ms,
            }),
        );
        Ok(())
    }

    /// The authority's copy of a document.
    pub fn doc<A: DocumentAdapter>(&self, id: &DocumentId) -> Option<&A> {
        self.docs.get(id)?.as_any().downcast_ref::<DocAuth<A>>().map(|d| &d.doc)
    }
    pub fn doc_state(&self, id: &DocumentId) -> Option<(u64, u64)> {
        self.docs.get(id).map(|d| d.state())
    }
    pub fn participants(&self) -> Vec<(u32, String, Role, bool)> {
        self.peers.iter().map(|(p, s)| (*p, s.name.clone(), s.role, s.conn.is_some())).collect()
    }

    fn finish(&self, ob: Outbox) -> Vec<Out> {
        let mut outs = Vec::with_capacity(ob.len());
        for (pid, f) in ob {
            if let Some(conn) = self.peers.get(&pid).and_then(|p| p.conn) {
                outs.push(Out { conn, lane: f.lane(), bytes: f.to_bytes() });
            }
        }
        outs
    }

    fn send_to_conn(conn: ConnId, f: Frame) -> Out {
        Out { conn, lane: f.lane(), bytes: f.to_bytes() }
    }

    /// A new transport connection.
    pub fn connect(&mut self, conn: ConnId) {
        self.conns.insert(conn, ConnState { pid: None, strikes: 0 });
    }

    /// A connection closed. The participant may resume for `resume_ms`.
    pub fn disconnect(&mut self, conn: ConnId, now: u64) -> Vec<Out> {
        let pid = match self.conns.remove(&conn).and_then(|c| c.pid) {
            Some(p) => p,
            None => return Vec::new(),
        };
        let mut ob = Outbox::new();
        if let Some(p) = self.peers.get_mut(&pid) {
            if p.conn == Some(conn) {
                p.conn = None;
                p.gone_at = Some(now);
                for d in self.docs.values_mut() {
                    if d.is_member(pid) {
                        d.leave(pid, &mut ob);
                    }
                }
            }
        }
        self.finish(ob)
    }

    fn strike(&mut self, conn: ConnId, now: u64, outs: &mut Vec<Out>) {
        self.metrics.malformed += 1;
        let drop_it = match self.conns.get_mut(&conn) {
            Some(c) => {
                c.strikes += 1;
                c.strikes >= self.cfg.limits.max_strikes
            }
            None => false,
        };
        if drop_it {
            outs.push(Self::send_to_conn(conn, Frame::Bye { code: 1 }));
            let more = self.disconnect(conn, now);
            outs.extend(more);
        }
    }

    /// Bytes received from `conn`. Returns everything to send in response.
    pub fn recv(&mut self, conn: ConnId, bytes: &[u8], now: u64) -> Vec<Out> {
        let mut outs = Vec::new();
        if !self.conns.contains_key(&conn) {
            return outs;
        }
        let frame = match Frame::from_bytes(bytes, self.cfg.limits) {
            Ok(f) => f,
            Err(_) => {
                self.strike(conn, now, &mut outs);
                return outs;
            }
        };
        let pid = self.conns.get(&conn).and_then(|c| c.pid);
        match (pid, frame) {
            (_, Frame::Ping { t }) => outs.push(Self::send_to_conn(conn, Frame::Pong { t })),
            (_, Frame::Pong { .. }) => {}
            (None, Frame::Hello { version, name, resume, schemas, auth }) => {
                self.handle_hello(conn, version, name, resume, schemas, auth, now, &mut outs);
            }
            (None, _) => self.strike(conn, now, &mut outs),
            (Some(_), Frame::Hello { .. }) => self.strike(conn, now, &mut outs),
            (Some(pid), f) => {
                let mut ob = Outbox::new();
                let malformed = self.handle_frame(pid, f, now, &mut ob);
                outs = self.finish(ob);
                if malformed {
                    self.strike(conn, now, &mut outs);
                }
            }
        }
        outs
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_hello(
        &mut self,
        conn: ConnId,
        version: u16,
        name: String,
        resume: Option<(u32, u64)>,
        schemas: Vec<(String, u64)>,
        auth: Vec<u8>,
        now: u64,
        outs: &mut Vec<Out>,
    ) {
        let refuse = |r: RefuseReason, d: u32| Self::send_to_conn(conn, Frame::Refuse { reason: r, detail: d });
        if version != VERSION {
            return outs.push(refuse(RefuseReason::BadVersion, VERSION as u32));
        }
        for (i, (cname, fp)) in schemas.iter().enumerate() {
            match self.cfg.schemas.iter().find(|(n, _)| n == cname) {
                Some((_, hfp)) if hfp == fp => {}
                _ => return outs.push(refuse(RefuseReason::SchemaMismatch, i as u32)),
            }
        }
        let role = match self.authn.authenticate(&name, &auth) {
            Ok(r) => r,
            Err(()) => return outs.push(refuse(RefuseReason::AuthFailed, 0)),
        };
        let live_now = self.peers.values().filter(|p| p.conn.is_some()).count();
        let pid = match resume {
            Some((pid, token)) => match self.peers.get_mut(&pid) {
                Some(p) if p.token == token => {
                    let rejoining = p.conn.is_none();
                    if rejoining && live_now >= self.cfg.limits.max_participants {
                        return outs.push(refuse(RefuseReason::Full, 0));
                    }
                    if let Some(old) = p.conn.replace(conn) {
                        if old != conn {
                            outs.push(Self::send_to_conn(old, Frame::Bye { code: 2 }));
                            self.conns.remove(&old);
                        }
                    }
                    p.gone_at = None;
                    pid
                }
                _ => return outs.push(refuse(RefuseReason::BadResume, 0)),
            },
            None => {
                let live = self.peers.values().filter(|p| p.conn.is_some()).count();
                if live >= self.cfg.limits.max_participants || self.peers.len() >= self.cfg.limits.max_participants * 2 {
                    return outs.push(refuse(RefuseReason::Full, 0));
                }
                let pid = self.next_pid;
                self.next_pid += 1;
                let token = self.next_rand();
                let lim = self.cfg.limits;
                self.peers.insert(
                    pid,
                    Peer {
                        name: name.chars().take(64).collect(),
                        role,
                        token,
                        conn: Some(conn),
                        ops: Bucket::new(lim.op_burst, now),
                        pres: Bucket::new(lim.presence_per_second, now),
                        pose: Bucket::new(lim.poses_per_second, now),
                        gone_at: None,
                    },
                );
                pid
            }
        };
        if let Some(c) = self.conns.get_mut(&conn) {
            c.pid = Some(pid);
        }
        let p = &self.peers[&pid];
        outs.push(Self::send_to_conn(
            conn,
            Frame::Welcome { participant: pid, token: p.token, term: self.cfg.term, role: p.role as u8 },
        ));
    }

    /// Handle one frame from an authenticated participant. True if malformed.
    fn handle_frame(&mut self, pid: u32, f: Frame, now: u64, ob: &mut Outbox) -> bool {
        let lim = self.cfg.limits;
        let role = match self.peers.get(&pid) {
            Some(p) => p.role,
            None => return false,
        };
        let actor = Actor { id: ParticipantId(pid), role };
        match f {
            Frame::JoinDoc { doc, last_seq, term } => {
                let term_ok = term == self.cfg.term;
                match self.docs.get_mut(&doc) {
                    Some(d) => {
                        if let Err(reason) = d.join(pid, last_seq, term_ok, ob) {
                            ob.push((pid, Frame::Refuse { reason, detail: 0 }));
                        } else if let Some((data, _)) = self.host_presence.get(&doc) {
                            self.host_presence_counter += 1;
                            ob.push((pid, Frame::Presence { doc, from: 0, counter: self.host_presence_counter, data: data.clone() }));
                        }
                    }
                    None => ob.push((pid, Frame::Leave { doc })),
                }
            }
            Frame::Resync { doc } => {
                if let Some(d) = self.docs.get_mut(&doc) {
                    if d.is_member(pid) {
                        if let Err(reason) = d.join(pid, None, false, ob) {
                            ob.push((pid, Frame::Refuse { reason, detail: 0 }));
                        }
                    }
                }
            }
            Frame::Leave { doc } => {
                if let Some(d) = self.docs.get_mut(&doc) {
                    d.leave(pid, ob);
                }
            }
            Frame::Submit { doc, n, op } => {
                let allowed = self.peers.get_mut(&pid).is_some_and(|p| p.ops.take(now, lim.ops_per_second, lim.op_burst));
                if !allowed {
                    self.metrics.rate_limited += 1;
                    ob.push((pid, Frame::Rejected { doc, n, reject: Reject::new(RejectCode::RateLimited) }));
                    return false;
                }
                match self.docs.get_mut(&doc) {
                    Some(d) => {
                        match d.submit(actor, n, &op, now, ob) {
                            SubmitResult::Accepted => self.metrics.accepted += 1,
                            SubmitResult::Rejected => self.metrics.rejected += 1,
                            SubmitResult::Duplicate => {}
                            SubmitResult::Malformed => {
                                self.metrics.rejected += 1;
                                return true;
                            }
                        }
                    }
                    None => ob.push((pid, Frame::Rejected { doc, n, reject: Reject::new(RejectCode::UnknownDocument) })),
                }
            }
            Frame::LeaseReq { doc, key } => {
                if let Some(d) = self.docs.get_mut(&doc) {
                    d.lease_req(actor, key, now, ob);
                }
            }
            Frame::LeaseRelease { doc, key } => {
                if let Some(d) = self.docs.get_mut(&doc) {
                    d.lease_release(pid, key, ob);
                }
            }
            Frame::Presence { doc, counter, data, .. } => {
                let allowed = self.peers.get_mut(&pid).is_some_and(|p| p.pres.take(now, lim.presence_per_second, lim.presence_per_second));
                if allowed && !data.is_empty() {
                    if let Ok(p) = crate::presence::Presence::from_bytes(&data, lim) {
                        if self.docs.get(&doc).is_some_and(|d| d.is_member(pid)) {
                            self.presences.insert((doc.clone(), pid), p);
                        }
                    }
                    if let Some(d) = self.docs.get(&doc) {
                        d.relay(pid, Frame::Presence { doc, from: pid, counter, data }, ob);
                    }
                }
            }
            Frame::Pose { doc, counter, ts, data, .. } => {
                let allowed = self.peers.get_mut(&pid).is_some_and(|p| p.pose.take(now, lim.poses_per_second, lim.poses_per_second));
                if allowed && role >= Role::Editor && !data.is_empty() {
                    if let Some(d) = self.docs.get(&doc) {
                        if d.is_member(pid) {
                            if self.poses.len() >= MAX_POSES_QUEUED {
                                self.poses.pop_front();
                            }
                            // Not relayed as is: the application re-encodes it for each peer
                            // against that peer's own acknowledged baseline.
                            let _ = counter;
                            self.poses.push_back(PoseIn { doc: doc.clone(), from: pid, ts, data });
                        }
                    }
                }
            }
            Frame::Preview { doc, key, value, .. } => {
                let allowed = self.peers.get_mut(&pid).is_some_and(|p| p.pres.take(now, lim.presence_per_second, lim.presence_per_second));
                if allowed && role >= Role::Editor && key.field != OBJECT_FIELD {
                    if let Some(d) = self.docs.get(&doc) {
                        d.relay(pid, Frame::Preview { doc, from: pid, key, value }, ob);
                    }
                }
            }
            // Frames only the authority sends, or a second handshake: protocol error.
            _ => return true,
        }
        false
    }

    /// Advance time: lease expiry and resume expiry.
    pub fn tick(&mut self, now: u64) -> Vec<Out> {
        let mut ob = Outbox::new();
        for d in self.docs.values_mut() {
            d.tick(now, &mut ob);
        }
        let keepalive = (self.cfg.limits.presence_ttl_ms / 3).max(1);
        for (doc, (data, sent)) in &mut self.host_presence {
            match *sent {
                None => *sent = Some(now),
                Some(at) if now.saturating_sub(at) >= keepalive => {
                    *sent = Some(now);
                    if let Some(d) = self.docs.get(doc) {
                        self.host_presence_counter += 1;
                        d.broadcast_all(Frame::Presence { doc: doc.clone(), from: 0, counter: self.host_presence_counter, data: data.clone() }, &mut ob);
                    }
                }
                Some(_) => {}
            }
        }
        let resume = self.cfg.resume_ms;
        self.peers.retain(|_, p| p.conn.is_some() || p.gone_at.is_none_or(|t| now.saturating_sub(t) < resume));
        self.finish(ob)
    }

    /// An edit made by the authority's own application, as an Admin. Goes
    /// through the same validation and ordering as a remote op.
    pub fn submit_local<A: DocumentAdapter>(&mut self, id: &DocumentId, op: A::Op, now: u64) -> Result<(Vec<Out>, u64), Reject> {
        let d = self.docs.get_mut(id).ok_or(Reject::new(RejectCode::UnknownDocument))?;
        let d = d.as_any_mut().downcast_mut::<DocAuth<A>>().ok_or(Reject::new(RejectCode::Internal))?;
        let mut ob = Outbox::new();
        let raw = op.to_bytes();
        let actor = Actor { id: ParticipantId::HOST, role: Role::Admin };
        let seq = d.accept(actor, 0, op, raw, now, &mut ob, false)?;
        Ok((self.finish(ob), seq))
    }

    /// [`submit_local`](Self::submit_local) for an edit the application already
    /// made to the document (a gizmo drag in the host's own editor): it is
    /// checked and ordered, and told to everyone, but not applied again.
    pub fn submit_local_applied<A: DocumentAdapter>(&mut self, id: &DocumentId, op: A::Op, now: u64) -> Result<(Vec<Out>, u64), Reject> {
        let d = self.docs.get_mut(id).ok_or(Reject::new(RejectCode::UnknownDocument))?;
        let d = d.as_any_mut().downcast_mut::<DocAuth<A>>().ok_or(Reject::new(RejectCode::Internal))?;
        let mut ob = Outbox::new();
        let raw = op.to_bytes();
        let actor = Actor { id: ParticipantId::HOST, role: Role::Admin };
        let seq = d.accept(actor, 0, op, raw, now, &mut ob, true)?;
        Ok((self.finish(ob), seq))
    }

    /// What each member of `doc` last shared about themselves (selection, color).
    pub fn presences(&self, doc: &DocumentId) -> Vec<(u32, &crate::presence::Presence)> {
        let Some(d) = self.docs.get(doc) else { return Vec::new() };
        self.presences.iter().filter(|((id, pid), _)| id == doc && d.is_member(*pid)).map(|((_, pid), p)| (*pid, p)).collect()
    }

    /// Tell every member the state of `doc` as the authority holds it now, so
    /// a member that differs (the authority's world changed without an op)
    /// resyncs. Costs one digest of the document.
    pub fn broadcast_digest(&mut self, doc: &DocumentId) -> Vec<Out> {
        let Some(d) = self.docs.get(doc) else { return Vec::new() };
        let mut ob = Outbox::new();
        d.broadcast_digest(&mut ob);
        self.finish(ob)
    }

    /// Share the authority's own presence with every member of `doc`.
    pub fn set_local_presence(&mut self, doc: &DocumentId, p: &crate::presence::Presence) -> Vec<Out> {
        let Some(d) = self.docs.get(doc) else { return Vec::new() };
        self.host_presence_counter += 1;
        let data = p.to_bytes();
        self.host_presence.insert(doc.clone(), (data.clone(), None));
        let mut ob = Outbox::new();
        d.broadcast_all(Frame::Presence { doc: doc.clone(), from: 0, counter: self.host_presence_counter, data }, &mut ob);
        self.finish(ob)
    }

    /// Pose samples that guests sent since the last call (the host's own
    /// application shows them; they were relayed to the other guests already).
    pub fn take_poses(&mut self) -> Vec<PoseIn> {
        self.poses.drain(..).collect()
    }

    /// Send a pose sample to one member of `doc` (the host's own, or one it
    /// re-encoded for that peer). `from` 0 is the host.
    pub fn send_pose_to(&mut self, doc: &DocumentId, pid: u32, ts: u64, data: Vec<u8>) -> Vec<Out> {
        let Some(d) = self.docs.get(doc) else { return Vec::new() };
        if !d.is_member(pid) {
            return Vec::new();
        }
        self.pose_counter += 1;
        self.finish(vec![(pid, Frame::Pose { doc: doc.clone(), from: 0, counter: self.pose_counter, ts, data })])
    }

    /// Change a participant's role; they are told.
    pub fn set_role(&mut self, pid: u32, role: Role) -> Vec<Out> {
        if let Some(p) = self.peers.get_mut(&pid) {
            p.role = role;
            return self.finish(vec![(pid, Frame::RoleChanged { role: role as u8 })]);
        }
        Vec::new()
    }

    /// Remove a participant now.
    pub fn kick(&mut self, pid: u32, now: u64) -> Vec<Out> {
        let conn = self.peers.get(&pid).and_then(|p| p.conn);
        let mut outs = Vec::new();
        if let Some(c) = conn {
            outs.push(Self::send_to_conn(c, Frame::Bye { code: 3 }));
            outs.extend(self.disconnect(c, now));
        }
        self.peers.remove(&pid);
        outs
    }
}

// `Reader` is used by adapters through `from_bytes`; keep the import honest.
#[allow(dead_code)]
fn _uses(_: &Reader<'_>) {}
