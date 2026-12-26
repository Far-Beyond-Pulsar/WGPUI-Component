//! Project-wide sharing: per-file presence, live text fields and live values,
//! the same whether changes go through an authority or peer to peer.
//!
//! A [`Node`] is one participant. It is sans-IO: give it the peers it talks to,
//! the bytes that arrive and a clock; take the bytes to send with
//! [`Node::poll`] and what changed with [`Node::take_events`].
//!
//! | Session | Peers of a node | `relay` |
//! |---|---|---|
//! | Through the authority, the authority | every guest | `true` |
//! | Through the authority, a guest | the authority | `false` |
//! | Peer to peer | everyone | `false` |
//!
//! Every message is safe to repeat and to reorder, so both arrangements
//! converge: texts are CRDTs (Loro), values are ordered by `(clock, who)`,
//! presence by the sender's sequence number.
//!
//! # What an editor does
//!
//! 1. Register its file type once ([`CollabDocument`](crate::document)).
//! 2. [`open_document`](Node::open_document) when the file is opened and
//!    [`close_document`](Node::close_document) when it is closed, so others see
//!    who is where ([`peers_in`](Node::peers_in)).
//! 3. For each field it shows: [`bind_text`](Node::bind_text) (text fields) or
//!    [`set_value`](Node::set_value)/[`value`](Node::value) (the rest), and
//!    [`set_focus`](Node::set_focus) where the user is. In the UI crate the
//!    input widgets do all of this themselves once bound.
//!
//! Undeclared fields are local: no call on them produces a byte.

mod message;
mod text;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

pub use message::{Focus, Message, PresenceMsg, MAX_MESSAGE, MAX_NAME, MAX_OPEN, MAX_TEXT};
pub use text::splice;

use crate::document::{DocumentRegistry, FieldRef, Sharing};
use crate::ids::DocumentId;
use crate::protocol::Lane;
use crate::value::Value;
use text::TextCrdt;

/// Presence is repeated this often.
const HEARTBEAT_MS: u64 = 2_000;
/// Presence not repeated for this long is gone.
const PRESENCE_TTL_MS: u64 = 8_000;
/// Least time between two presence messages (carets at about 60 Hz).
const PRESENCE_GAP_MS: u64 = 16;
/// Least time between two values of one field (a slider drag at about 60 Hz).
const VALUE_GAP_MS: u64 = 16;
/// How long a joining field waits for someone else's state.
const JOIN_WAIT_MS: u64 = 1_500;
/// How often bound texts ask for anything they missed.
const REPAIR_MS: u64 = 5_000;
/// How long a field nobody has open is kept.
const KEEP_MS: u64 = 15_000;
/// Most fields one node holds.
const MAX_FIELDS: usize = 65_536;

/// Who a message is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    All,
    Peer(u32),
}

/// Bytes to hand to the transport.
#[derive(Clone, Debug)]
pub struct Outgoing {
    pub to: To,
    pub lane: Lane,
    pub bytes: Vec<u8>,
}

/// What changed, for the application.
#[derive(Clone, Debug, PartialEq)]
pub enum ShareEvent {
    /// A shared text changed or became live. `positions` are the offsets the
    /// caller asked to have carried across ([`Node::receive_tracked`]).
    Text { field: FieldRef, positions: Vec<usize> },
    Value { field: FieldRef },
    /// Someone moved their caret or selection within a field.
    Cursor { field: FieldRef },
    /// Someone's open files, focused field or name changed.
    Presence,
    /// What someone is doing in `doc` changed.
    Activity { doc: DocumentId },
}

/// Another participant with a file open.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: u32,
    pub name: Arc<str>,
    pub color: u32,
}

/// Another participant's focus in a field. Offsets are bytes in this node's
/// text; `anchor == head` is a caret, otherwise a selection.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerCursor {
    pub id: u32,
    pub name: Arc<str>,
    pub color: u32,
    pub anchor: usize,
    pub head: usize,
}

enum State {
    /// Waiting to learn whether someone already has the field.
    Joining { local: String, until: u64, waiting: BTreeSet<u32> },
    Live,
}

struct TextField {
    crdt: TextCrdt,
    state: State,
    bound: u32,
    idle_since: u64,
}

struct ValueSlot {
    value: Value,
    clock: u64,
    who: u32,
    sent_at: u64,
    unsent: bool,
    idle_since: u64,
}

struct Remote {
    msg: PresenceMsg,
    name: Arc<str>,
    seen: u64,
}

/// One participant in a shared project.
pub struct Node {
    id: u32,
    name: String,
    color: u32,
    relay: bool,
    registry: Arc<DocumentRegistry>,
    peers: BTreeSet<u32>,
    texts: HashMap<FieldRef, TextField>,
    values: HashMap<FieldRef, ValueSlot>,
    remotes: BTreeMap<u32, Remote>,
    opened: BTreeMap<DocumentId, u32>,
    focus: Option<(FieldRef, usize, usize)>,
    activity: Option<(DocumentId, String)>,
    clock: u64,
    seq: u64,
    presence_at: u64,
    presence_due: bool,
    presence_urgent: bool,
    repair_at: u64,
    out: Vec<Outgoing>,
    events: Vec<ShareEvent>,
}

impl Node {
    /// `id` is unique in the session (the authority is 0 by convention).
    /// `relay` is true for the node that forwards between the others.
    pub fn new(id: u32, name: impl Into<String>, color: u32, relay: bool, registry: Arc<DocumentRegistry>) -> Self {
        let mut name = name.into();
        while name.len() > MAX_NAME {
            name.pop();
        }
        Node {
            id,
            name,
            color,
            relay,
            registry,
            peers: BTreeSet::new(),
            texts: HashMap::new(),
            values: HashMap::new(),
            remotes: BTreeMap::new(),
            opened: BTreeMap::new(),
            focus: None,
            activity: None,
            clock: 0,
            seq: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_millis() as u64),
            presence_at: 0,
            presence_due: false,
            presence_urgent: false,
            repair_at: 0,
            out: Vec::new(),
            events: Vec::new(),
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn color(&self) -> u32 {
        self.color
    }

    pub fn registry(&self) -> &DocumentRegistry {
        &self.registry
    }

    // ---- peers -----------------------------------------------------------

    /// A transport connection to `peer` is up (again).
    pub fn add_peer(&mut self, peer: u32, now: u64) {
        if peer == self.id || !self.peers.insert(peer) {
            return;
        }
        for (field, t) in &self.texts {
            let joining = matches!(t.state, State::Joining { .. });
            let msg = Message::Need { field: field.clone(), version: t.crdt.version(), joining };
            self.out.push(Outgoing { to: To::Peer(peer), lane: Lane::Reliable, bytes: msg.to_bytes() });
        }
        for (field, v) in &self.values {
            let msg = Message::Value { field: field.clone(), value: v.value.clone(), clock: v.clock, who: v.who };
            self.out.push(Outgoing { to: To::Peer(peer), lane: Lane::Reliable, bytes: msg.to_bytes() });
        }
        if self.relay {
            let known: Vec<PresenceMsg> = self.remotes.values().map(|r| r.msg.clone()).collect();
            for p in known {
                self.send(To::Peer(peer), Lane::Reliable, &Message::Presence(p));
            }
        }
        let mine = self.presence();
        self.send(To::Peer(peer), Lane::Reliable, &Message::Presence(mine));
        self.presence_at = now;
    }

    /// The connection to `peer` is gone.
    pub fn remove_peer(&mut self, peer: u32, now: u64) {
        if !self.peers.remove(&peer) {
            return;
        }
        for t in self.texts.values_mut() {
            if let State::Joining { waiting, .. } = &mut t.state {
                waiting.remove(&peer);
            }
        }
        if self.relay {
            self.forget_participant(peer);
            self.send(To::All, Lane::Reliable, &Message::Bye { who: peer });
        } else if self.peers.is_empty() {
            // Nobody left to relay for anyone.
            let all: Vec<u32> = self.remotes.keys().copied().collect();
            for who in all {
                self.forget_participant(who);
            }
        } else {
            self.forget_participant(peer);
        }
        self.tick(now);
    }

    fn forget_participant(&mut self, who: u32) {
        if self.remotes.remove(&who).is_some() {
            self.events.push(ShareEvent::Presence);
        }
    }

    // ---- files -------------------------------------------------------------

    /// This participant opened a file (counted: open and close pair up).
    pub fn open_document(&mut self, doc: DocumentId) {
        let n = self.opened.entry(doc).or_insert(0);
        *n += 1;
        if *n == 1 {
            self.presence_changed(true);
        }
    }

    pub fn close_document(&mut self, doc: &DocumentId) {
        let Some(n) = self.opened.get_mut(doc) else { return };
        *n -= 1;
        if *n == 0 {
            self.opened.remove(doc);
            if self.activity.as_ref().is_some_and(|a| a.0 == *doc) {
                self.activity = None;
            }
            if self.focus.as_ref().is_some_and(|f| f.0.doc == *doc) {
                self.focus = None;
            }
            self.presence_changed(true);
        }
    }

    /// The files this participant has open, bound fields' files included.
    fn open_set(&self) -> Vec<DocumentId> {
        let mut set: BTreeSet<&DocumentId> = self.opened.keys().collect();
        set.extend(self.texts.iter().filter(|(_, t)| t.bound > 0).map(|(f, _)| &f.doc));
        set.into_iter().take(MAX_OPEN).cloned().collect()
    }

    /// The others who have `doc` open.
    pub fn peers_in(&self, doc: &DocumentId) -> Vec<Peer> {
        self.remotes
            .iter()
            .filter(|(_, r)| r.msg.open.contains(doc))
            .map(|(id, r)| Peer { id: *id, name: r.name.clone(), color: r.msg.color })
            .collect()
    }

    /// Every file someone else has open, with who.
    pub fn open_files(&self) -> BTreeMap<DocumentId, Vec<Peer>> {
        let mut out: BTreeMap<DocumentId, Vec<Peer>> = BTreeMap::new();
        for (id, r) in &self.remotes {
            for d in &r.msg.open {
                out.entry(d.clone()).or_default().push(Peer { id: *id, name: r.name.clone(), color: r.msg.color });
            }
        }
        out
    }

    // ---- text fields -------------------------------------------------------

    pub fn sharing(&self, field: &FieldRef) -> Sharing {
        self.registry.sharing(field)
    }

    /// Show a shared text. `local` is what this machine has; it becomes the
    /// field's content if nobody else has the field yet. Returns the text to
    /// show now, or `None` while still joining, when the field is not a shared
    /// text, or when it is too long to share. Pair with [`unbind_text`](Self::unbind_text).
    pub fn bind_text(&mut self, field: &FieldRef, local: &str, now: u64) -> Option<String> {
        if self.sharing(field) != Sharing::Text || local.len() > MAX_TEXT {
            return None;
        }
        if !self.texts.contains_key(field) {
            if self.texts.len() >= MAX_FIELDS {
                return None;
            }
            let empty = TextField { crdt: TextCrdt::new(), state: State::Live, bound: 0, idle_since: now };
            self.texts.insert(field.clone(), empty);
        }
        let waiting = self.peers.clone();
        let t = self.texts.get_mut(field)?;
        t.bound += 1;
        let first = t.bound == 1;
        if first {
            self.presence_due = true;
            self.presence_urgent = true;
        }
        if t.crdt.exists() || matches!(t.state, State::Joining { .. }) {
            return matches!(t.state, State::Live).then(|| t.crdt.text());
        }
        t.state = State::Joining { local: local.to_string(), until: now + JOIN_WAIT_MS, waiting };
        let need = Message::Need { field: field.clone(), version: t.crdt.version(), joining: true };
        if self.peers.is_empty() {
            self.go_live(field, false);
            return self.text(field);
        }
        self.send(To::All, Lane::Reliable, &need);
        None
    }

    pub fn unbind_text(&mut self, field: &FieldRef) {
        let Some(t) = self.texts.get_mut(field) else { return };
        t.bound = t.bound.saturating_sub(1);
        if t.bound == 0 {
            if self.focus.as_ref().is_some_and(|f| f.0 == *field) {
                self.focus = None;
            }
            self.presence_changed(true);
        }
    }

    /// The shared text, once live.
    pub fn text(&self, field: &FieldRef) -> Option<String> {
        let t = self.texts.get(field)?;
        (matches!(t.state, State::Live) && t.crdt.exists()).then(|| t.crdt.text())
    }

    pub fn is_live(&self, field: &FieldRef) -> bool {
        self.texts.get(field).is_some_and(|t| matches!(t.state, State::Live) && t.crdt.exists())
    }

    /// Replace `del` bytes at `at` with `ins`. Applies here at once and queues
    /// the operation. `false` when refused (not live, off a boundary, too long).
    pub fn edit(&mut self, field: &FieldRef, at: usize, del: usize, ins: &str) -> bool {
        let Some(t) = self.texts.get_mut(field) else { return false };
        if !matches!(t.state, State::Live) {
            return false;
        }
        let Some(update) = t.crdt.splice(at, del, ins) else { return false };
        self.send(To::All, Lane::Reliable, &Message::Update { field: field.clone(), update });
        true
    }

    /// Make the field read `new`, sending only the part that differs.
    pub fn replace(&mut self, field: &FieldRef, new: &str) -> bool {
        let Some(old) = self.text(field) else { return false };
        if old == new {
            return true;
        }
        let (at, del, ins) = text::splice(&old, new);
        self.edit(field, at, del, ins)
    }

    /// Take back (`redo`: put back) this participant's last edit of the field.
    pub fn undo(&mut self, field: &FieldRef, redo: bool) -> bool {
        let Some(t) = self.texts.get_mut(field) else { return false };
        let Some(update) = t.crdt.undo(redo) else { return false };
        self.send(To::All, Lane::Reliable, &Message::Update { field: field.clone(), update });
        true
    }

    fn go_live(&mut self, field: &FieldRef, received: bool) {
        let Some(t) = self.texts.get_mut(field) else { return };
        let State::Joining { local, .. } = std::mem::replace(&mut t.state, State::Live) else { return };
        if !received && !t.crdt.exists() {
            let salt = format!("{}#{}", field.doc, field.path);
            if let Some(ops) = text::seed(&salt, &local) {
                let _ = t.crdt.import(&ops);
                self.send(To::All, Lane::Reliable, &Message::Update { field: field.clone(), update: ops });
            }
        }
        self.events.push(ShareEvent::Text { field: field.clone(), positions: Vec::new() });
    }

    // ---- values ------------------------------------------------------------

    /// Write a whole value. `false` when the field's policy does not share
    /// values.
    pub fn set_value(&mut self, field: &FieldRef, value: Value, now: u64) -> bool {
        if self.sharing(field) != Sharing::Value {
            return false;
        }
        if !self.values.contains_key(field) && self.values.len() >= MAX_FIELDS {
            return false;
        }
        if self.values.get(field).is_some_and(|v| v.value == value) {
            return true;
        }
        self.clock += 1;
        let slot = ValueSlot { value, clock: self.clock, who: self.id, sent_at: 0, unsent: true, idle_since: now };
        let sent_at = self.values.get(field).map_or(0, |v| v.sent_at);
        self.values.insert(field.clone(), ValueSlot { sent_at, ..slot });
        self.flush_values(now);
        true
    }

    /// The newest value written in this session; `None` when nobody wrote one
    /// (the editor's own copy stands).
    pub fn value(&self, field: &FieldRef) -> Option<&Value> {
        self.values.get(field).map(|v| &v.value)
    }

    /// Every value written in this session to a field of `doc` under `prefix`,
    /// by the rest of its path.
    pub fn values_of<'a>(&'a self, doc: &'a DocumentId, prefix: &'a str) -> impl Iterator<Item = (String, Value)> + 'a {
        self.values.iter().filter(move |(f, _)| f.doc == *doc).filter_map(move |(f, v)| {
            f.path.strip_prefix(prefix).map(|rest| (rest.to_string(), v.value.clone()))
        })
    }

    fn flush_values(&mut self, now: u64) {
        for (field, v) in self.values.iter_mut() {
            if !v.unsent || now < v.sent_at + VALUE_GAP_MS {
                continue;
            }
            v.unsent = false;
            v.sent_at = now;
            if !self.peers.is_empty() {
                let msg = Message::Value { field: field.clone(), value: v.value.clone(), clock: v.clock, who: v.who };
                self.out.push(Outgoing { to: To::All, lane: Lane::Reliable, bytes: msg.to_bytes() });
            }
        }
    }

    // ---- focus -------------------------------------------------------------

    /// Show this participant in another colour.
    pub fn set_color(&mut self, color: u32) {
        if self.color != color {
            self.color = color;
            self.presence_changed(true);
        }
    }

    /// Where this participant is: a field and, in a text, the selection
    /// (`anchor`, `head` in bytes). Local fields are never published.
    pub fn set_focus(&mut self, focus: Option<(FieldRef, usize, usize)>) {
        let focus = focus.filter(|f| self.sharing(&f.0) != Sharing::Local);
        if self.focus != focus {
            self.focus = focus;
            self.presence_changed(false);
        }
    }

    pub fn focus(&self) -> Option<&(FieldRef, usize, usize)> {
        self.focus.as_ref()
    }

    /// The others focused on `field`.
    pub fn cursors(&self, field: &FieldRef) -> Vec<PeerCursor> {
        let text = self.texts.get(field).filter(|t| matches!(t.state, State::Live));
        self.remotes
            .iter()
            .filter_map(|(id, r)| {
                let f = r.msg.focus.as_ref().filter(|f| f.field == *field)?;
                let at = |id: &[u8], offset: u32| {
                    text.and_then(|t| t.crdt.resolve(id)).unwrap_or(offset as usize)
                };
                Some(PeerCursor {
                    id: *id,
                    name: r.name.clone(),
                    color: r.msg.color,
                    anchor: at(&f.anchor_id, f.anchor),
                    head: at(&f.head_id, f.head),
                })
            })
            .collect()
    }

    /// What this participant is doing in a document; `None` when nothing.
    /// The newest wins, at the pace of carets.
    pub fn set_activity(&mut self, activity: Option<(DocumentId, String)>) {
        let activity = activity.filter(|a| a.1.len() <= message::MAX_ACTIVITY);
        if self.activity != activity {
            self.activity = activity;
            self.presence_changed(false);
        }
    }

    /// What the others are doing in `doc`.
    pub fn activities(&self, doc: &DocumentId) -> Vec<(Peer, String)> {
        self.remotes
            .iter()
            .filter_map(|(id, r)| {
                let (_, what) = r.msg.activity.as_ref().filter(|a| a.0 == *doc)?;
                Some((Peer { id: *id, name: r.name.clone(), color: r.msg.color }, what.clone()))
            })
            .collect()
    }

    fn presence_changed(&mut self, urgent: bool) {
        self.presence_due = true;
        self.presence_urgent |= urgent;
    }

    fn presence(&mut self) -> PresenceMsg {
        self.seq += 1;
        let focus = self.focus.as_ref().map(|(field, anchor, head)| {
            let text = self.texts.get(field);
            let id = |at: usize| text.map(|t| t.crdt.anchor(at)).unwrap_or_default();
            Focus {
                field: field.clone(),
                anchor: *anchor as u32,
                head: *head as u32,
                anchor_id: id(*anchor),
                head_id: id(*head),
            }
        });
        PresenceMsg {
            who: self.id,
            seq: self.seq,
            color: self.color,
            name: self.name.clone(),
            open: self.open_set(),
            focus,
            activity: self.activity.clone(),
        }
    }

    fn flush_presence(&mut self, now: u64) {
        let heartbeat = now >= self.presence_at + HEARTBEAT_MS;
        if self.peers.is_empty() || !(heartbeat || self.presence_due && now >= self.presence_at + PRESENCE_GAP_MS) {
            return;
        }
        let lane = if self.presence_urgent { Lane::Reliable } else { Lane::Lossy };
        let msg = Message::Presence(self.presence());
        self.send(To::All, lane, &msg);
        self.presence_at = now;
        self.presence_due = false;
        self.presence_urgent = false;
    }

    // ---- wire --------------------------------------------------------------

    fn send(&mut self, to: To, lane: Lane, msg: &Message) {
        let nobody = match to {
            To::All => self.peers.is_empty(),
            To::Peer(p) => !self.peers.contains(&p),
        };
        if !nobody {
            self.out.push(Outgoing { to, lane, bytes: msg.to_bytes() });
        }
    }

    fn relay_from(&mut self, from: u32, lane: Lane, bytes: &[u8]) {
        if !self.relay {
            return;
        }
        for &p in self.peers.iter().filter(|&&p| p != from) {
            self.out.push(Outgoing { to: To::Peer(p), lane, bytes: bytes.to_vec() });
        }
    }

    /// Bytes arrived from `from`. Bytes that do not decode are ignored.
    pub fn receive(&mut self, from: u32, bytes: &[u8], now: u64) {
        self.receive_tracked(from, bytes, now, &mut |_| Vec::new());
    }

    /// As [`receive`](Self::receive). Before a text changes, `positions` is asked
    /// for the caller's offsets in it (its caret and selection); the event
    /// carries them moved to the new text.
    pub fn receive_tracked(
        &mut self,
        from: u32,
        bytes: &[u8],
        now: u64,
        positions: &mut dyn FnMut(&FieldRef) -> Vec<usize>,
    ) {
        if !self.peers.contains(&from) {
            return;
        }
        let Ok(msg) = Message::from_bytes(bytes) else { return };
        match msg {
            Message::Update { field, update } => self.on_update(from, field, &update, bytes, now, positions),
            Message::Need { field, version, joining } => {
                let have = self.texts.get(&field).filter(|t| matches!(t.state, State::Live));
                match have.and_then(|t| t.crdt.missing_from(&version)) {
                    Some(update) => self.send(To::Peer(from), Lane::Reliable, &Message::Update { field, update }),
                    None if joining => self.send(To::Peer(from), Lane::Reliable, &Message::Lacks { field }),
                    None => {}
                }
            }
            Message::Lacks { field } => {
                let Some(t) = self.texts.get_mut(&field) else { return };
                let State::Joining { waiting, .. } = &mut t.state else { return };
                waiting.remove(&from);
                if waiting.is_empty() {
                    self.go_live(&field, false);
                }
            }
            Message::Value { field, value, clock, who } => {
                if self.sharing(&field) != Sharing::Value || who == self.id {
                    return;
                }
                self.clock = self.clock.max(clock);
                let newer = self.values.get(&field).is_none_or(|v| (clock, who) > (v.clock, v.who));
                if !newer || (self.values.len() >= MAX_FIELDS && !self.values.contains_key(&field)) {
                    return;
                }
                let changed = self.values.get(&field).is_none_or(|v| v.value != value);
                let sent_at = self.values.get(&field).map_or(0, |v| v.sent_at);
                self.values.insert(field.clone(), ValueSlot { value, clock, who, sent_at, unsent: false, idle_since: now });
                self.relay_from(from, Lane::Reliable, bytes);
                if changed {
                    self.events.push(ShareEvent::Value { field });
                }
            }
            Message::Presence(msg) => {
                if msg.who == self.id {
                    return;
                }
                let old = self.remotes.get(&msg.who);
                if old.is_some_and(|r| r.msg.seq >= msg.seq) {
                    return;
                }
                let field_of = |f: &Option<Focus>| f.as_ref().map(|f| f.field.clone());
                let changed = old.is_none_or(|r| {
                    field_of(&r.msg.focus) != field_of(&msg.focus)
                        || r.msg.open != msg.open
                        || r.msg.name != msg.name
                        || r.msg.color != msg.color
                });
                let moved = old.is_some_and(|r| r.msg.focus != msg.focus);
                let moved_in = field_of(&msg.focus).filter(|_| !changed && moved);
                let before = old.and_then(|r| r.msg.activity.as_ref());
                let acted: Vec<DocumentId> = if before == msg.activity.as_ref() {
                    Vec::new()
                } else {
                    let mut docs: Vec<DocumentId> = before.into_iter().chain(msg.activity.as_ref()).map(|a| a.0.clone()).collect();
                    docs.dedup();
                    docs
                };
                let name: Arc<str> = msg.name.as_str().into();
                self.remotes.insert(msg.who, Remote { msg, name, seen: now });
                self.relay_from(from, Lane::Lossy, bytes);
                if changed {
                    self.events.push(ShareEvent::Presence);
                } else if let Some(field) = moved_in {
                    self.events.push(ShareEvent::Cursor { field });
                }
                self.events.extend(acted.into_iter().map(|doc| ShareEvent::Activity { doc }));
            }
            Message::Bye { who } => {
                self.relay_from(from, Lane::Reliable, bytes);
                self.forget_participant(who);
            }
        }
    }

    fn on_update(
        &mut self,
        from: u32,
        field: FieldRef,
        update: &[u8],
        bytes: &[u8],
        now: u64,
        positions: &mut dyn FnMut(&FieldRef) -> Vec<usize>,
    ) {
        if self.sharing(&field) != Sharing::Text {
            return;
        }
        if !self.texts.contains_key(&field) {
            // Keep what others do in fields not shown here: the relay serves
            // late joiners, and a peer may open the field next.
            if self.texts.len() >= MAX_FIELDS {
                return;
            }
            let field_state = TextField { crdt: TextCrdt::new(), state: State::Live, bound: 0, idle_since: now };
            self.texts.insert(field.clone(), field_state);
        }
        let Some(t) = self.texts.get_mut(&field) else { return };
        let live = matches!(t.state, State::Live);
        let before = live.then(|| t.crdt.text());
        let tracked = if live { t.crdt.track(&positions(&field)) } else { Vec::new() };
        let Ok(new) = t.crdt.import(update) else { return };
        // Forwarded even when it waits for operations still on their way.
        self.relay_from(from, Lane::Reliable, bytes);
        let Some(t) = self.texts.get_mut(&field) else { return };
        if !new {
            return;
        }
        t.idle_since = now;
        if live {
            if before.as_deref() != Some(t.crdt.text().as_str()) {
                let positions = t.crdt.moved(&tracked);
                self.events.push(ShareEvent::Text { field: field.clone(), positions });
            }
        } else if t.crdt.exists() {
            self.go_live(&field, true);
        }
    }

    // ---- time --------------------------------------------------------------

    /// Run timers. A few times a second is enough; local edits need no tick to
    /// be sent.
    pub fn tick(&mut self, now: u64) {
        let expired: Vec<u32> = self
            .remotes
            .iter()
            .filter(|(_, r)| now.saturating_sub(r.seen) > PRESENCE_TTL_MS)
            .map(|(id, _)| *id)
            .collect();
        for who in expired {
            self.forget_participant(who);
        }

        let overdue: Vec<FieldRef> = self
            .texts
            .iter()
            .filter(|(_, t)| matches!(&t.state, State::Joining { until, waiting, .. } if now >= *until || waiting.is_empty()))
            .map(|(f, _)| f.clone())
            .collect();
        for field in overdue {
            self.go_live(&field, false);
        }

        if now >= self.repair_at {
            self.repair_at = now + REPAIR_MS;
            let asks: Vec<Message> = self
                .texts
                .iter()
                .filter(|(_, t)| t.bound > 0 && matches!(t.state, State::Live))
                .map(|(f, t)| Message::Need { field: f.clone(), version: t.crdt.version(), joining: false })
                .collect();
            for m in asks {
                self.send(To::All, Lane::Reliable, &m);
            }
            self.evict(now);
        }
        self.flush_values(now);
    }

    /// Drop fields of files nobody has open any more.
    fn evict(&mut self, now: u64) {
        let mut open: BTreeSet<DocumentId> = self.open_set().into_iter().collect();
        open.extend(self.remotes.values().flat_map(|r| r.msg.open.iter().cloned()));
        self.texts.retain(|f, t| {
            if t.bound > 0 || open.contains(&f.doc) {
                t.idle_since = now;
            }
            now.saturating_sub(t.idle_since) < KEEP_MS
        });
        self.values.retain(|f, v| {
            if open.contains(&f.doc) {
                v.idle_since = now;
            }
            now.saturating_sub(v.idle_since) < KEEP_MS
        });
    }

    /// The bytes to send now.
    pub fn poll(&mut self, now: u64) -> Vec<Outgoing> {
        self.flush_values(now);
        self.flush_presence(now);
        std::mem::take(&mut self.out)
    }

    /// Milliseconds until [`poll`](Self::poll) has something that is only
    /// waiting for its pace (a caret or a value), if anything is.
    pub fn due_in(&self, now: u64) -> Option<u64> {
        if self.peers.is_empty() {
            return None;
        }
        let presence = self.presence_due.then(|| (self.presence_at + PRESENCE_GAP_MS).saturating_sub(now));
        let value = self.values.values().filter(|v| v.unsent).map(|v| (v.sent_at + VALUE_GAP_MS).saturating_sub(now)).min();
        presence.into_iter().chain(value).min()
    }

    pub fn take_events(&mut self) -> Vec<ShareEvent> {
        std::mem::take(&mut self.events)
    }
}
