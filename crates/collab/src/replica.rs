//! A document replica: the local copy a user edits. Edits apply at once
//! (optimistic), travel to the authority, and are confirmed or rolled back.
//!
//! The view is the authority's confirmed state with the pending local ops
//! replayed on top. A remote op arrives in authority order; the replica takes
//! the pending ops off, applies it, and puts them back, so what the user sees
//! converges to what the authority decides without an extra message.

use crate::codec::{fnv64, Reader, Wire, Writer};
use crate::doc::{Actor, DocumentAdapter, Origin, Reject, Touch};
use crate::ids::{DocumentId, FieldKey, ParticipantId};
use crate::limits::Limits;
use crate::presence::Presence;
use crate::protocol::Frame;
use crate::schema::{Merge, Mode, Rate, Role};
use crate::value::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Why a local edit was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalError {
    /// No identity yet: not connected since the document was added.
    NotReady,
    /// Too many unacknowledged ops.
    PendingFull,
    /// The adapter or a local policy check refused the op.
    Rejected(Reject),
    /// Acquire the lease on this field first.
    LeaseRequired(FieldKey),
}

impl From<Reject> for LocalError {
    fn from(r: Reject) -> Self {
        LocalError::Rejected(r)
    }
}

/// What a replica tells the application.
#[derive(Debug, Clone, PartialEq)]
pub enum DocEvent {
    /// Joined and caught up.
    Live,
    /// A remote op was applied. `from` 0 is the authority itself.
    Applied { from: u32, seq: u64 },
    /// One of our ops was confirmed.
    Confirmed { n: u64, seq: u64 },
    /// One of our ops was refused; the view rolled back.
    Rejected { n: u64, reject: Reject },
    /// A pending op no longer applies after another participant's edit.
    Superseded { n: u64 },
    /// A snapshot replaced the state.
    Resynced { seq: u64 },
    /// The authority changed (restart or migration): pending ops were dropped.
    TermChanged { dropped: usize },
    /// The state diverged from the authority and was repaired by resync.
    Desync,
    LeaseGranted(FieldKey),
    LeaseDenied { key: FieldKey, holder: u32 },
    LeaseLost(FieldKey),
    /// Another participant's lease on `key` started or ended.
    LeaseChanged(FieldKey),
    PresenceChanged(u32),
    PreviewChanged(FieldKey),
    /// A pose sample from another participant (lossy, newest wins).
    Pose { from: u32, ts: u64, data: Vec<u8> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Detached,
    /// Sent JoinDoc or Resync, waiting for Joined.
    Joining,
    /// Receiving a snapshot.
    Snapshotting,
    Live,
}

struct Pending<A: DocumentAdapter> {
    n: u64,
    op: A::Op,
    undo: Option<A::Undo>,
    /// The number the authority knows this op by, fixed the first time it is
    /// sent. Numbers rise in send order, so a held or coalescing op cannot be
    /// overtaken by a later one and then refused as stale.
    wire: Option<u64>,
    held: bool,
    /// Plain last-write field: may be merged into an unsent earlier write.
    coalescable: bool,
    dead: bool,
    queued: u64,
    keys: Vec<FieldKey>,
    structural: bool,
    rate: Rate,
}

struct SnapBuf {
    seq: u64,
    total: u32,
    next: u32,
    checksum: u64,
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
struct LeaseInfo {
    holder: u32,
    until: u64,
    last_used: u64,
}

struct UndoEntry<Op> {
    /// The pending op this entry undoes, so a coalesced write keeps one entry.
    n: u64,
    inverse: Op,
}

/// Counters for diagnostics: what the replica has been through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicaStats {
    pub confirmed: u64,
    pub applied_remote: u64,
    pub rejected: u64,
    pub superseded: u64,
    pub resyncs: u64,
    pub desyncs: u64,
    pub term_changes: u64,
    pub lease_denied: u64,
}

/// One document on one participant.
pub struct DocReplica<A: DocumentAdapter> {
    id: DocumentId,
    doc: A,
    me: Option<Actor>,
    limits: Limits,
    state: State,
    applied: u64,
    term: u64,
    my_high: u64,
    pending: VecDeque<Pending<A>>,
    next_n: u64,
    next_wire: u64,
    leases: HashMap<FieldKey, LeaseInfo>,
    snap: Option<SnapBuf>,
    out: Vec<Frame>,
    events: Vec<DocEvent>,
    undo_stack: Vec<UndoEntry<A::Op>>,
    redo_stack: Vec<A::Op>,
    stats: ReplicaStats,
    presences: BTreeMap<u32, (u64, Presence, u64)>,
    previews: HashMap<FieldKey, (u32, Value, u64)>,
    /// The newest presence the application wants shared (latest wins).
    queued_presence: Option<Presence>,
    pose_seen: BTreeMap<u32, u64>,
    pose_counter: u64,
    pacer: crate::presence::PresencePacer,
    presence_counter: u64,
    last_preview: u64,
    now: u64,
}

impl<A: DocumentAdapter> DocReplica<A> {
    pub fn new(id: DocumentId, doc: A, limits: Limits) -> Self {
        DocReplica {
            id,
            doc,
            me: None,
            limits,
            state: State::Detached,
            applied: 0,
            term: 0,
            my_high: 0,
            pending: VecDeque::new(),
            next_n: 1,
            next_wire: 1,
            leases: HashMap::new(),
            snap: None,
            out: Vec::new(),
            events: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            stats: ReplicaStats::default(),
            presences: BTreeMap::new(),
            previews: HashMap::new(),
            queued_presence: None,
            pacer: crate::presence::PresencePacer::default(),
            pose_seen: BTreeMap::new(),
            pose_counter: 0,
            presence_counter: 0,
            last_preview: 0,
            now: 0,
        }
    }

    pub fn id(&self) -> &DocumentId {
        &self.id
    }
    /// The view: confirmed state plus pending local ops.
    pub fn doc(&self) -> &A {
        &self.doc
    }
    /// The document, for an adapter whose own edit call already changed it and
    /// hands back the op to send (`local_applied`). Do not apply ops through it.
    pub fn doc_mut(&mut self) -> &mut A {
        &mut self.doc
    }
    pub fn applied_seq(&self) -> u64 {
        self.applied
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
    pub fn is_live(&self) -> bool {
        self.state == State::Live
    }
    pub fn me(&self) -> Option<Actor> {
        self.me
    }
    pub fn take_events(&mut self) -> Vec<DocEvent> {
        std::mem::take(&mut self.events)
    }
    /// Pending op numbers, oldest first (for tests and the sync indicator).
    pub fn pending_ids(&self) -> Vec<u64> {
        self.pending.iter().map(|p| p.n).collect()
    }
    /// Fields with a pending local edit; the UI marks these "not yet synced".
    pub fn is_field_pending(&self, key: &FieldKey) -> bool {
        self.pending.iter().any(|p| p.keys.contains(key) && !p.dead)
    }

    // ---- local edits -------------------------------------------------------

    /// Apply an edit locally at once and queue it for the authority. It can
    /// be taken back with [`undo`](Self::undo).
    pub fn local(&mut self, op: A::Op, now: u64) -> Result<u64, LocalError> {
        let (n, inverse) = self.local_op(op, now)?;
        self.record_undo(n, inverse);
        Ok(n)
    }

    fn local_op(&mut self, op: A::Op, now: u64) -> Result<(u64, Option<A::Op>), LocalError> {
        self.now = now.max(self.now);
        let me = self.me.ok_or(LocalError::NotReady)?;
        if self.pending.len() >= self.limits.max_pending {
            return Err(LocalError::PendingFull);
        }
        let mut touches = Vec::new();
        self.doc.touched(&op, &mut touches)?;
        self.preflight(me, &touches)?;
        let undo = self.doc.apply(&op, me, Origin::Local)?;
        let inverse = self.doc.inverse(&op, &undo);
        Ok((self.queue(op, undo, &touches), inverse))
    }

    fn record_undo(&mut self, n: u64, inverse: Option<A::Op>) {
        self.redo_stack.clear();
        let Some(inverse) = inverse else { return };
        // A write merged into an unsent one keeps the older entry: it already
        // restores the value from before both.
        if self.undo_stack.last().is_some_and(|e| e.n == n) {
            return;
        }
        self.undo_stack.push(UndoEntry { n, inverse });
        let cap = self.limits.max_undo.max(1);
        if self.undo_stack.len() > cap {
            self.undo_stack.remove(0);
        }
    }

    /// Take back this participant's last edit (never anyone else's). Returns
    /// false when there is nothing to undo. If the inverse no longer applies
    /// (the object was deleted meanwhile) the entry is dropped and the error
    /// returned.
    pub fn undo(&mut self, now: u64) -> Result<bool, LocalError> {
        let Some(e) = self.undo_stack.pop() else { return Ok(false) };
        match self.local_op(e.inverse.clone(), now) {
            Ok((_, redo)) => {
                if let Some(r) = redo {
                    self.redo_stack.push(r);
                }
                Ok(true)
            }
            // Not now (no lease yet, queue full, not connected): keep it for later.
            Err(err) if !matches!(err, LocalError::Rejected(_)) => {
                self.undo_stack.push(e);
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    /// Re-apply the edit [`undo`](Self::undo) took back.
    pub fn redo(&mut self, now: u64) -> Result<bool, LocalError> {
        let Some(op) = self.redo_stack.pop() else { return Ok(false) };
        match self.local_op(op.clone(), now) {
            Ok((n, inverse)) => {
                if let Some(inverse) = inverse {
                    self.undo_stack.push(UndoEntry { n, inverse });
                }
                Ok(true)
            }
            Err(err) if !matches!(err, LocalError::Rejected(_)) => {
                self.redo_stack.push(op);
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn stats(&self) -> ReplicaStats {
        self.stats
    }

    fn ev(&mut self, e: DocEvent) {
        match &e {
            DocEvent::Confirmed { .. } => self.stats.confirmed += 1,
            DocEvent::Applied { .. } => self.stats.applied_remote += 1,
            DocEvent::Rejected { .. } => self.stats.rejected += 1,
            DocEvent::Superseded { .. } => self.stats.superseded += 1,
            DocEvent::Resynced { .. } => self.stats.resyncs += 1,
            DocEvent::Desync => self.stats.desyncs += 1,
            DocEvent::TermChanged { .. } => self.stats.term_changes += 1,
            DocEvent::LeaseDenied { .. } => self.stats.lease_denied += 1,
            _ => {}
        }
        self.events.push(e);
    }

    /// Queue an op whose effect the application already applied to the doc
    /// (a gizmo drag that wrote straight to the scene). `undo` takes it back, and
    /// the step joins this participant's undo history like [`local`](Self::local).
    pub fn local_applied(&mut self, op: A::Op, undo: A::Undo, now: u64) -> Result<u64, LocalError> {
        self.local_applied_with(op, undo, now, true)
    }

    /// [`Self::local_applied`] for a change that is shared but is not a step
    /// of its own: a stream of states on the way to an edit that is recorded
    /// when it ends (a drag), or a write nobody described to the editor.
    /// Nothing is added to this participant's undo history.
    pub fn local_applied_streaming(&mut self, op: A::Op, undo: A::Undo, now: u64) -> Result<u64, LocalError> {
        self.local_applied_with(op, undo, now, false)
    }

    fn local_applied_with(&mut self, op: A::Op, undo: A::Undo, now: u64, undoable: bool) -> Result<u64, LocalError> {
        self.now = now.max(self.now);
        let me = match self.me {
            Some(m) => m,
            None => {
                self.doc.revert(undo);
                return Err(LocalError::NotReady);
            }
        };
        if self.pending.len() >= self.limits.max_pending {
            self.doc.revert(undo);
            return Err(LocalError::PendingFull);
        }
        let mut touches = Vec::new();
        if let Err(e) = self.doc.touched(&op, &mut touches).map_err(LocalError::from).and_then(|_| self.preflight(me, &touches)) {
            self.doc.revert(undo);
            return Err(e);
        }
        let inverse = if undoable { self.doc.inverse(&op, &undo) } else { None };
        let n = self.queue(op, undo, &touches);
        if undoable {
            self.record_undo(n, inverse);
        }
        Ok(n)
    }

    fn preflight(&self, me: Actor, touches: &[Touch]) -> Result<(), LocalError> {
        use crate::doc::RejectCode as C;
        for t in touches {
            if me.role < t.policy.min_role {
                return Err(Reject::with(C::Unauthorized, t.key.field as u32).into());
            }
            if t.structural {
                continue;
            }
            match t.policy.mode {
                Mode::Local | Mode::PresenceOnly => return Err(Reject::with(C::NotReplicated, t.key.field as u32).into()),
                Mode::HostOnly if me.role < Role::Admin => return Err(Reject::with(C::HostOnly, t.key.field as u32).into()),
                Mode::Lease => match self.leases.get(&t.key) {
                    Some(l) if l.holder == me.id.0 && l.until > self.now => {}
                    Some(l) if l.until > self.now => return Err(Reject::with(C::LeaseHeld, l.holder).into()),
                    _ => return Err(LocalError::LeaseRequired(t.key)),
                },
                _ => {}
            }
        }
        Ok(())
    }

    fn queue(&mut self, op: A::Op, undo: A::Undo, touches: &[Touch]) -> u64 {
        let keys: Vec<FieldKey> = touches.iter().filter(|t| !t.structural).map(|t| t.key).collect();
        let structural = touches.iter().any(|t| t.structural);
        let rate = if !structural && keys.len() == 1 {
            touches.iter().find(|t| !t.structural).map_or(Rate::Realtime, |t| t.policy.rate)
        } else {
            Rate::Realtime
        };
        for k in &keys {
            if let Some(l) = self.leases.get_mut(k) {
                l.last_used = self.now;
            }
        }
        // Only a plain overwrite may be merged: a custom merge or set-union field
        // needs every write sent so the authority combines them as we did.
        let coalescable = !structural
            && keys.len() == 1
            && touches.iter().find(|t| !t.structural).is_some_and(|t| t.policy.merge == Merge::LastWrite);
        if !A::COMMUTATIVE && coalescable {
            let key = keys[0];
            // The last pending op that touches this field at all, whatever else it touches.
            let last = self.pending.iter().rposition(|p| p.keys.contains(&key));
            if let Some(i) = last {
                let clean_after = self.pending.iter().skip(i + 1).all(|p| !p.structural);
                let p = &mut self.pending[i];
                // Never rewrite an op the authority may already have seen.
                if p.wire.is_none() && !p.dead && p.coalescable && p.keys.len() == 1 && clean_after {
                    if let Some(m) = A::coalesce(&p.op, &op) {
                        p.op = m;
                        return p.n;
                    }
                }
            }
        }
        let n = self.next_n;
        self.next_n += 1;
        let held = rate == Rate::OnCommit;
        self.pending.push_back(Pending {
            n,
            op,
            undo: Some(undo),
            wire: None,
            held,
            coalescable,
            dead: false,
            queued: self.now,
            keys,
            structural,
            rate,
        });
        n
    }

    /// Release the ops held back for an `OnCommit` field so they send.
    pub fn commit(&mut self, key: FieldKey) {
        for p in self.pending.iter_mut() {
            if p.keys.len() == 1 && p.keys[0] == key {
                p.held = false;
            }
        }
    }

    /// Drop the held ops of an `OnCommit` field (the drag was cancelled) and
    /// restore the view.
    pub fn cancel(&mut self, key: FieldKey) {
        if A::COMMUTATIVE {
            return;
        }
        let any = self.pending.iter().any(|p| p.held && p.keys.len() == 1 && p.keys[0] == key);
        if !any {
            return;
        }
        self.revert_all();
        self.pending.retain(|p| !(p.held && p.keys.len() == 1 && p.keys[0] == key));
        self.replay_all();
    }

    // ---- leases ------------------------------------------------------------

    pub fn acquire_lease(&mut self, key: FieldKey) -> Result<(), LocalError> {
        if self.state != State::Live {
            return Err(LocalError::NotReady);
        }
        self.out.push(Frame::LeaseReq { doc: self.id.clone(), key });
        Ok(())
    }
    pub fn release_lease(&mut self, key: FieldKey) {
        if self.leases.get(&key).is_some_and(|l| Some(l.holder) == self.me.map(|m| m.id.0)) {
            self.leases.remove(&key);
            if self.state == State::Live {
                self.out.push(Frame::LeaseRelease { doc: self.id.clone(), key });
            }
        }
    }
    /// Who holds the lease on `key`, as last announced.
    pub fn lease_holder(&self, key: &FieldKey) -> Option<u32> {
        self.leases.get(key).filter(|l| l.until > self.now).map(|l| l.holder)
    }
    pub fn holds_lease(&self, key: &FieldKey) -> bool {
        self.me.is_some_and(|m| self.lease_holder(key) == Some(m.id.0))
    }

    // ---- presence and previews --------------------------------------------

    /// Send a pose sample now (lossy; dropped unless live).
    pub fn send_pose(&mut self, ts: u64, data: Vec<u8>) {
        if self.state != State::Live {
            return;
        }
        let Some(me) = self.me else { return };
        self.pose_counter += 1;
        self.out.push(Frame::Pose { doc: self.id.clone(), from: me.id.0, counter: self.pose_counter, ts, data });
    }

    pub fn set_presence(&mut self, p: Presence) {
        self.queued_presence = Some(p);
    }
    pub fn presences(&self) -> impl Iterator<Item = (u32, &Presence)> {
        self.presences.iter().map(|(k, (_, p, _))| (*k, p))
    }
    /// Send a lossy preview of an uncommitted value (a drag in progress).
    pub fn preview(&mut self, key: FieldKey, value: Value, now: u64) {
        self.now = now.max(self.now);
        let gap = 1000 / self.limits.presence_per_second.max(1) as u64;
        if self.state == State::Live && now >= self.last_preview + gap {
            self.last_preview = now;
            if let Some(me) = self.me {
                self.out.push(Frame::Preview { doc: self.id.clone(), from: me.id.0, key, value });
            }
        }
    }
    pub fn preview_of(&self, key: &FieldKey) -> Option<(u32, &Value)> {
        self.previews.get(key).map(|(f, v, _)| (*f, v))
    }

    // ---- connection lifecycle ---------------------------------------------

    /// The session connected (or reconnected) and knows who we are.
    pub fn on_welcome(&mut self, me: Actor, term: u64) -> Vec<Frame> {
        self.me = Some(me);
        let mut last = if self.applied > 0 || self.state != State::Detached { Some(self.applied) } else { None };
        if self.term != 0 && self.term != term {
            // A different authority: our history and our unconfirmed ops mean nothing to it.
            let dropped = self.pending.len();
            self.revert_all();
            self.pending.clear();
            self.applied = 0;
            last = None;
            self.ev(DocEvent::TermChanged { dropped });
        }
        self.term = term;
        self.state = State::Joining;
        self.snap = None;
        let mut frames = vec![Frame::JoinDoc { doc: self.id.clone(), last_seq: last, term }];
        // Resend, in wire order, every op the authority may already know (so it
        // can repeat its verdict, even for an op we have since given up on)...
        let mut known: Vec<usize> = (0..self.pending.len()).filter(|&i| self.pending[i].wire.is_some()).collect();
        known.sort_by_key(|&i| self.pending[i].wire);
        for i in known {
            let p = &self.pending[i];
            frames.push(Frame::Submit { doc: self.id.clone(), n: p.wire.unwrap_or(0), op: p.op.to_bytes() });
        }
        // ...then number and send the ones never sent.
        let id = self.id.clone();
        for p in self.pending.iter_mut() {
            if p.wire.is_none() && !p.held && !p.dead {
                let w = self.next_wire;
                self.next_wire += 1;
                p.wire = Some(w);
                frames.push(Frame::Submit { doc: id.clone(), n: w, op: p.op.to_bytes() });
            }
        }
        frames
    }

    pub fn on_role(&mut self, role: Role) {
        if let Some(m) = self.me.as_mut() {
            m.role = role;
        }
    }

    pub fn on_disconnect(&mut self) {
        self.state = State::Detached;
        self.snap = None;
        self.presences.clear();
        self.pacer.reset();
        self.previews.clear();
        self.out.clear();
        let mine: Vec<FieldKey> = self.leases.keys().copied().collect();
        for k in mine {
            if self.holds_lease(&k) {
                self.ev(DocEvent::LeaseLost(k));
            }
        }
        self.leases.clear();
    }

    // ---- time --------------------------------------------------------------

    /// Frames to send now. Call after local edits and on a timer.
    pub fn drain_out(&mut self, now: u64) -> Vec<Frame> {
        self.now = now.max(self.now);
        if self.state == State::Detached {
            return Vec::new();
        }
        if self.state != State::Live {
            // Joining or receiving a snapshot: only control frames (a resync request) go out.
            return std::mem::take(&mut self.out);
        }
        for p in self.pending.iter_mut() {
            if p.wire.is_some() || p.held || p.dead {
                continue;
            }
            let due = match p.rate {
                Rate::Coalesce(ms) => self.now >= p.queued + ms as u64,
                _ => true,
            };
            if due {
                let w = self.next_wire;
                self.next_wire += 1;
                p.wire = Some(w);
                self.out.push(Frame::Submit { doc: self.id.clone(), n: w, op: p.op.to_bytes() });
            }
        }
        // Renew leases still in use.
        let ttl = self.limits.lease_ttl_ms;
        let me = self.me.map(|m| m.id.0);
        let renew: Vec<FieldKey> = self
            .leases
            .iter()
            .filter(|(_, l)| Some(l.holder) == me && l.until > self.now && l.until - self.now < ttl / 2 && self.now - l.last_used < ttl)
            .map(|(k, _)| *k)
            .collect();
        for k in renew {
            self.out.push(Frame::LeaseReq { doc: self.id.clone(), key: k });
        }
        // Presence: each channel (camera, caret, selection) is paced on its own
        // and the newest value wins; an idle presence is repeated before it expires.
        if let (Some(latest), Some(me)) = (&self.queued_presence, self.me) {
            let floor = 1000 / self.limits.presence_per_second.max(1) as u64;
            let keepalive = (self.limits.presence_ttl_ms / 3).max(1);
            if let Some(p) = self.pacer.next(latest, self.now, floor, keepalive) {
                self.presence_counter += 1;
                self.out.push(Frame::Presence { doc: self.id.clone(), from: me.id.0, counter: self.presence_counter, data: p.to_bytes() });
            }
        }
        std::mem::take(&mut self.out)
    }

    /// Expire remote presence, previews and stale leases.
    pub fn tick(&mut self, now: u64) {
        self.now = now.max(self.now);
        let ttl = self.limits.presence_ttl_ms;
        let n = self.now;
        let gone: Vec<u32> = self.presences.iter().filter(|(_, (_, _, t))| n.saturating_sub(*t) > ttl).map(|(p, _)| *p).collect();
        for p in gone {
            self.presences.remove(&p);
            self.ev(DocEvent::PresenceChanged(p));
        }
        self.previews.retain(|_, (_, _, t)| n.saturating_sub(*t) <= ttl);
        let me = self.me.map(|m| m.id.0);
        let dead: Vec<FieldKey> = self.leases.iter().filter(|(_, l)| l.until <= n).map(|(k, _)| *k).collect();
        for k in dead {
            if let Some(l) = self.leases.remove(&k) {
                if Some(l.holder) == me {
                    self.ev(DocEvent::LeaseLost(k));
                }
            }
        }
    }

    // ---- incoming ----------------------------------------------------------

    pub fn on_frame(&mut self, f: Frame, now: u64) {
        self.now = now.max(self.now);
        match f {
            Frame::Joined { seq, snapshot, my_high, .. } => {
                self.my_high = my_high;
                if snapshot {
                    self.state = State::Snapshotting;
                    self.snap = None;
                    self.applied = self.applied.min(seq);
                } else {
                    self.state = State::Live;
                    self.ev(DocEvent::Live);
                }
            }
            Frame::SnapshotChunk { seq, index, total, checksum, data, .. } => self.on_chunk(seq, index, total, checksum, data),
            Frame::Accepted { seq, from, n, op, .. } => self.on_accepted(seq, from, n, &op),
            Frame::Rejected { n, reject, .. } => self.on_rejected(n, reject),
            Frame::LeaseGrant { key, holder, ttl_ms, .. } => {
                let mine = Some(holder) == self.me.map(|m| m.id.0);
                let last_used = self.leases.get(&key).map_or(self.now, |l| l.last_used);
                self.leases.insert(key, LeaseInfo { holder, until: self.now + ttl_ms, last_used });
                self.ev(if mine { DocEvent::LeaseGranted(key) } else { DocEvent::LeaseChanged(key) });
            }
            Frame::LeaseDeny { key, holder, .. } => self.ev(DocEvent::LeaseDenied { key, holder }),
            Frame::LeaseFree { key, .. } => {
                if let Some(l) = self.leases.remove(&key) {
                    if Some(l.holder) == self.me.map(|m| m.id.0) {
                        self.ev(DocEvent::LeaseLost(key));
                    } else {
                        self.ev(DocEvent::LeaseChanged(key));
                    }
                }
            }
            Frame::Digest { seq, hash, .. } => {
                if self.state == State::Live && self.applied == seq && self.pending.is_empty() && self.doc.digest() != hash {
                    self.ev(DocEvent::Desync);
                    self.request_resync();
                }
            }
            Frame::Presence { from, counter, data, .. } => {
                if Some(from) == self.me.map(|m| m.id.0) {
                    return;
                }
                if data.is_empty() {
                    if self.presences.remove(&from).is_some() {
                        self.ev(DocEvent::PresenceChanged(from));
                    }
                    return;
                }
                if self.presences.get(&from).is_some_and(|(c, _, _)| counter <= *c) {
                    return; // an older update arrived late
                }
                if let Ok(p) = Presence::from_bytes(&data, self.limits) {
                    self.presences.insert(from, (counter, p, self.now));
                    self.ev(DocEvent::PresenceChanged(from));
                }
            }
            Frame::Pose { from, counter, ts, data, .. } => {
                if Some(from) == self.me.map(|m| m.id.0) || self.state != State::Live {
                    return;
                }
                if self.pose_seen.get(&from).is_some_and(|c| counter <= *c) {
                    return; // an older sample arrived late
                }
                self.pose_seen.insert(from, counter);
                self.ev(DocEvent::Pose { from, ts, data });
            }
            Frame::Preview { from, key, value, .. } => {
                #[allow(clippy::collapsible_match)]
                if Some(from) != self.me.map(|m| m.id.0) && value.is_finite() {
                    self.previews.insert(key, (from, value, self.now));
                    self.ev(DocEvent::PreviewChanged(key));
                }
            }
            _ => {}
        }
    }

    fn request_resync(&mut self) {
        self.state = State::Joining;
        self.snap = None;
        self.out.push(Frame::Resync { doc: self.id.clone() });
    }

    fn on_chunk(&mut self, seq: u64, index: u32, total: u32, checksum: u64, data: Vec<u8>) {
        if self.state != State::Snapshotting {
            return;
        }
        let max = self.limits.max_snapshot;
        let buf = match self.snap.take() {
            None if index == 0 => SnapBuf { seq, total, next: 0, checksum, data: Vec::new() },
            Some(b) if b.seq == seq && b.total == total && b.checksum == checksum => b,
            _ => return self.request_resync(),
        };
        let mut buf = buf;
        if index != buf.next || buf.data.len().saturating_add(data.len()) > max {
            return self.request_resync();
        }
        buf.data.extend_from_slice(&data);
        buf.next += 1;
        if buf.next < buf.total {
            self.snap = Some(buf);
            return;
        }
        if fnv64(&buf.data) != buf.checksum {
            return self.request_resync();
        }
        let mut r = Reader::new(&buf.data, self.limits);
        // Pending undos refer to the state about to be replaced.
        for p in self.pending.iter_mut() {
            p.undo = None;
        }
        if self.doc.restore_from(&mut r).is_err() || r.remaining() != 0 {
            return self.request_resync();
        }
        let high = self.my_high;
        let mut resolved = Vec::new();
        self.pending.retain(|p| {
            if p.wire.is_some_and(|w| w <= high) {
                resolved.push(p.n);
                false
            } else {
                true
            }
        });
        for n in resolved {
            self.ev(DocEvent::Superseded { n });
        }
        self.applied = buf.seq;
        if A::COMMUTATIVE {
            // The snapshot replaced the text; our unconfirmed edits are not in it
            // yet. Applying a CRDT update twice is harmless, so put them back.
            if let Some(me) = self.me {
                for p in self.pending.iter().filter(|p| !p.dead) {
                    let _ = self.doc.apply(&p.op, me, Origin::Local);
                }
            }
        } else {
            self.replay_all();
        }
        self.state = State::Live;
        self.ev(DocEvent::Resynced { seq: buf.seq });
        self.ev(DocEvent::Live);
    }

    fn remote_actor(from: u32) -> Actor {
        Actor { id: ParticipantId(from), role: Role::Admin }
    }

    fn on_accepted(&mut self, seq: u64, from: u32, n: u64, op_bytes: &[u8]) {
        if self.state != State::Live {
            return;
        }
        if seq <= self.applied {
            return;
        }
        if seq != self.applied + 1 {
            return self.request_resync();
        }
        let mine = Some(from) == self.me.map(|m| m.id.0);
        if mine {
            let idx = match self.pending.iter().position(|p| p.wire == Some(n)) {
                Some(i) if !self.pending[i].dead => i,
                // Accepted an op we gave up on, or one we do not hold: we diverged.
                _ => return self.request_resync(),
            };
            let local = self.pending[idx].n;
            if idx == 0 || A::COMMUTATIVE {
                // The view already holds it in the right place.
                self.pending.remove(idx);
            } else {
                // A later op was sent first (the earlier one was held back), so the
                // authority ordered ours ahead of those before it: re-order the view.
                let op = self.pending[idx].op.clone();
                self.revert_all();
                self.pending.remove(idx);
                if self.doc.apply(&op, Self::remote_actor(from), Origin::Remote).is_err() {
                    self.replay_all();
                    self.ev(DocEvent::Desync);
                    return self.request_resync();
                }
                self.replay_all();
            }
            self.applied = seq;
            self.ev(DocEvent::Confirmed { n: local, seq });
            return;
        }
        let op = match A::Op::from_bytes(op_bytes, self.limits) {
            Ok(o) => o,
            Err(_) => return self.request_resync(),
        };
        if A::COMMUTATIVE {
            if self.doc.apply(&op, Self::remote_actor(from), Origin::Remote).is_err() {
                return self.request_resync();
            }
        } else {
            self.revert_all();
            let ok = self.doc.apply(&op, Self::remote_actor(from), Origin::Remote).is_ok();
            if !ok {
                // The authority accepted something we cannot apply: we diverged.
                self.replay_all();
                self.ev(DocEvent::Desync);
                return self.request_resync();
            }
            self.replay_all();
        }
        self.applied = seq;
        self.ev(DocEvent::Applied { from, seq });
    }

    fn on_rejected(&mut self, n: u64, reject: Reject) {
        let idx = match self.pending.iter().position(|p| p.wire == Some(n)) {
            Some(i) => i,
            None => return,
        };
        let local = self.pending[idx].n;
        if A::COMMUTATIVE {
            self.pending.remove(idx);
            self.ev(DocEvent::Rejected { n: local, reject });
            return self.request_resync();
        }
        self.revert_all();
        self.pending.remove(idx);
        self.replay_all();
        self.ev(DocEvent::Rejected { n: local, reject });
    }

    fn revert_all(&mut self) {
        if A::COMMUTATIVE {
            return;
        }
        for p in self.pending.iter_mut().rev() {
            if let Some(u) = p.undo.take() {
                self.doc.revert(u);
            }
        }
    }

    fn replay_all(&mut self) {
        if A::COMMUTATIVE {
            return;
        }
        let me = match self.me {
            Some(m) => m,
            None => return,
        };
        let mut drop_idx = Vec::new();
        let mut superseded = Vec::new();
        for (i, p) in self.pending.iter_mut().enumerate() {
            if p.dead {
                continue;
            }
            match self.doc.apply(&p.op, me, Origin::Local) {
                Ok(u) => p.undo = Some(u),
                Err(_) => {
                    p.undo = None;
                    superseded.push(p.n);
                    if p.wire.is_some() {
                        p.dead = true; // keep it to match the authority's verdict
                    } else {
                        drop_idx.push(i);
                    }
                }
            }
        }
        for i in drop_idx.into_iter().rev() {
            self.pending.remove(i);
        }
        for n in superseded {
            self.ev(DocEvent::Superseded { n });
        }
    }

    /// Whether a snapshot is being received.
    pub fn is_syncing(&self) -> bool {
        matches!(self.state, State::Joining | State::Snapshotting)
    }
}

// Presence needs `Writer` only through `Wire`; silence the unused import on some cfgs.
#[allow(dead_code)]
fn _w(_: &Writer) {}
