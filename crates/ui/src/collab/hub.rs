use std::time::{Duration, Instant};

use ::collab::{
    Client, ClientEvent, DocEvent, DocumentId, FieldKey, Lane, LocalError, Merge, Mode, Presence, Reject,
    StateDoc, StateOp, Value, ValueKind,
};
use gpui::{AnyWindowHandle, Context, EventEmitter, Subscription, Window, Entity, WeakEntity};

use crate::input::{InputEvent, InputState, RemoteCaret};

/// Where a hub's bytes go. A socket, a channel, a test queue.
pub trait Link: 'static {
    fn send(&mut self, lane: Lane, bytes: Vec<u8>);
}

/// What an app may want to react to. Field values need no handling: bound
/// inputs follow the document by themselves.
#[derive(Clone, Debug, PartialEq)]
pub enum HubEvent {
    /// The session state changed (connected, live, role, pending count).
    Status,
    /// Remote or confirmed state reached the document.
    Changed,
    /// The authority refused an edit; the field rolled back.
    Rejected { reject: Reject },
    /// An edit was refused before it left (no lease, wrong role, bad value).
    Refused { key: FieldKey, why: String },
    /// The document had diverged and was repaired from the authority.
    Resynced,
    LeaseLost(FieldKey),
}

/// A summary for a status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub connected: bool,
    pub live: bool,
    pub pending: usize,
    pub participants: usize,
}

struct Binding {
    key: FieldKey,
    kind: ValueKind,
    mode: Mode,
    merge: Merge,
    window: AnyWindowHandle,
    input: WeakEntity<InputState>,
    _sub: Subscription,
    _caret: Subscription,
    focused: bool,
}

/// Owns one participant's session over one state document and binds inputs
/// to its fields.
pub struct CollabHub {
    client: Client,
    doc: DocumentId,
    link: Box<dyn Link>,
    clock: Box<dyn FnMut() -> u64>,
    color: u32,
    next_obj: u64,
    bindings: Vec<Binding>,
}

impl EventEmitter<HubEvent> for CollabHub {}

impl CollabHub {
    /// `client` must already hold `doc` as a `StateDoc` (`Client::add_doc`).
    pub fn new(client: Client, doc: DocumentId, link: impl Link, color: u32) -> Self {
        Self { client, doc, link: Box::new(link), clock: { let t = Instant::now(); Box::new(move || t.elapsed().as_millis() as u64) }, color, next_obj: 1, bindings: Vec::new() }
    }

    fn now(&mut self) -> u64 {
        (self.clock)()
    }

    /// Replace the wall clock (milliseconds). For tests and replays.
    pub fn with_clock(mut self, clock: impl FnMut() -> u64 + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn document(&self) -> &StateDoc {
        self.client.doc::<StateDoc>(&self.doc).map(|r| r.doc()).expect("hub document")
    }

    pub fn status(&self) -> Status {
        let rep = self.client.doc::<StateDoc>(&self.doc);
        Status {
            connected: self.client.is_connected(),
            live: rep.is_some_and(|r| r.is_live()),
            pending: rep.map_or(0, |r| r.pending_len()),
            participants: rep.map_or(0, |r| r.presences().count()),
        }
    }

    // ---- transport -------------------------------------------------------------

    /// Open the session. Call once the link is up.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        for (lane, bytes) in self.client.connect() {
            self.link.send(lane, bytes);
        }
        self.settle(cx);
    }

    /// The link dropped.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.client.disconnect();
        self.settle(cx);
    }

    /// Bytes arrived from the authority.
    pub fn receive(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let now = self.now();
        self.client.recv(bytes, now);
        self.settle(cx);
    }

    /// Run timers (coalescing, leases, presence). Call a few times a second;
    /// `run_ticker` does it for you.
    pub fn tick(&mut self, cx: &mut Context<Self>) {
        let now = self.now();
        self.client.tick(now);
        self.settle(cx);
    }

    /// Tick on a timer for as long as the hub lives.
    pub fn run_ticker(&mut self, every: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(every).await;
            if this.update(cx, |hub, cx| hub.tick(cx)).is_err() {
                break;
            }
        })
        .detach();
    }

    fn flush(&mut self) {
        let now = self.now();
        for (lane, bytes) in self.client.poll(now) {
            self.link.send(lane, bytes);
        }
    }

    /// After anything that may have changed the document: send what is due,
    /// tell the app, and bring the bound inputs up to date.
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.flush();
        let mut changed = false;
        let mut status = false;
        for ev in self.client.take_events() {
            match ev {
                ClientEvent::Doc(_, DocEvent::Rejected { reject, .. }) => {
                    changed = true;
                    cx.emit(HubEvent::Rejected { reject });
                }
                ClientEvent::Doc(_, DocEvent::Resynced { .. } | DocEvent::Desync) => {
                    changed = true;
                    cx.emit(HubEvent::Resynced);
                }
                ClientEvent::Doc(_, DocEvent::LeaseLost(k)) => cx.emit(HubEvent::LeaseLost(k)),
                ClientEvent::Doc(_, DocEvent::Live) => status = true,
                ClientEvent::Doc(_, DocEvent::PresenceChanged(_)) => status = true,
                ClientEvent::Doc(..) => changed = true,
                _ => status = true,
            }
        }
        if changed {
            cx.emit(HubEvent::Changed);
        }
        if status || changed {
            cx.emit(HubEvent::Status);
        }
        self.pull(cx);
        cx.notify();
    }

    /// Take back this participant's last edit.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let now = self.now();
        let Some(rep) = self.client.doc_mut::<StateDoc>(&self.doc) else { return };
        if let Err(e) = rep.undo(now) {
            cx.emit(HubEvent::Refused { key: FieldKey { obj: ::collab::ObjectId { owner: 0, n: 0 }, field: 0 }, why: describe(&e) });
        }
        self.settle(cx);
    }

    /// Re-apply what [`undo`](Self::undo) took back.
    pub fn redo(&mut self, cx: &mut Context<Self>) {
        let now = self.now();
        let Some(rep) = self.client.doc_mut::<StateDoc>(&self.doc) else { return };
        if let Err(e) = rep.redo(now) {
            cx.emit(HubEvent::Refused { key: FieldKey { obj: ::collab::ObjectId { owner: 0, n: 0 }, field: 0 }, why: describe(&e) });
        }
        self.settle(cx);
    }

    // ---- objects -----------------------------------------------------------

    /// Create an object owned by this participant. Its id is (me, counter), so
    /// no id is ever rewritten after the authority answers.
    pub fn create<T: ::collab::Replicated>(&mut self, value: &T, cx: &mut Context<Self>) -> Result<::collab::ObjectId, LocalError> {
        let me = self.client.participant().ok_or(LocalError::NotReady)?;
        let obj = ::collab::ObjectId { owner: me, n: self.next_obj };
        let now = self.now();
        let rep = self.client.doc_mut::<StateDoc>(&self.doc).ok_or(LocalError::NotReady)?;
        let op = rep.doc().create_op(obj, value).ok_or(LocalError::NotReady)?;
        rep.local(op, now)?;
        self.next_obj += 1;
        self.settle(cx);
        Ok(obj)
    }

    /// Apply any state op (delete, batch, set-union add) as this participant.
    pub fn edit(&mut self, op: StateOp, cx: &mut Context<Self>) -> Result<u64, LocalError> {
        let now = self.now();
        let rep = self.client.doc_mut::<StateDoc>(&self.doc).ok_or(LocalError::NotReady)?;
        let n = rep.local(op, now)?;
        self.settle(cx);
        Ok(n)
    }

    // ---- inputs ----------------------------------------------------------------

    /// Bind `input` to the document field `key`. The field kind, range, merge
    /// and rate come from the state's declaration; nothing is repeated here.
    /// Only scalar fields (numbers and strings) bind to a text input.
    pub fn bind(
        &mut self,
        input: &Entity<InputState>,
        key: FieldKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let doc = self.document();
        let class = doc.class_of(key.obj).ok_or("no such object")?;
        let desc = class.fields.get(key.field as usize).ok_or("no such field")?;
        let kind = desc.kind;
        if !matches!(kind, ValueKind::Int | ValueKind::UInt | ValueKind::Float | ValueKind::Str) {
            return Err(format!("field `{}` is not a scalar a text input can show", desc.name));
        }
        let (mode, merge) = (desc.policy.mode, desc.policy.merge);
        let sub = cx.subscribe_in(input, window, move |hub, _input, ev: &InputEvent, window, cx| {
            hub.on_input(key, ev, window, cx);
        });
        let caret = cx.observe(input, move |hub, input, cx| hub.share_caret(key, &input, cx));
        self.bindings.push(Binding {
            key,
            kind,
            mode,
            merge,
            window: window.window_handle(),
            input: input.downgrade(),
            _sub: sub,
            _caret: caret,
            focused: false,
        });
        if let Some(v) = self.document().field(key.obj, key.field).cloned() {
            let text = to_text(&v);
            input.update(cx, |i, cx| i.set_value_silent(text, window, cx));
        }
        Ok(())
    }

    /// Remove every binding of `key`.
    pub fn unbind(&mut self, key: FieldKey) {
        self.bindings.retain(|b| b.key != key);
    }

    fn on_input(&mut self, key: FieldKey, ev: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.bindings.iter().position(|b| b.key == key) else { return };
        let (kind, mode, merge) = (self.bindings[idx].kind, self.bindings[idx].mode, self.bindings[idx].merge);
        match ev {
            InputEvent::Focus => self.bindings[idx].focused = true,
            InputEvent::Blur => self.bindings[idx].focused = false,
            _ => {}
        }
        let now = self.now();
        match ev {
            InputEvent::Focus => {
                if let Some(rep) = self.client.doc_mut::<StateDoc>(&self.doc) {
                    if mode == Mode::Lease {
                        let _ = rep.acquire_lease(key);
                    }
                    rep.set_presence(Presence {
                        color: self.color,
                        focus: Some(key),
                        active: true,
                        ..Default::default()
                    });
                }
            }
            InputEvent::Blur => {
                if let Some(rep) = self.client.doc_mut::<StateDoc>(&self.doc) {
                    rep.commit(key);
                    if mode == Mode::Lease {
                        rep.release_lease(key);
                    }
                    rep.set_presence(Presence { color: self.color, focus: None, active: true, ..Default::default() });
                }
            }
            InputEvent::PressEnter { .. } => {
                if let Some(rep) = self.client.doc_mut::<StateDoc>(&self.doc) {
                    rep.commit(key);
                }
            }
            InputEvent::Change => {
                let text = self.bindings[idx].input.upgrade().map(|i| i.read(cx).value().to_string());
                let Some(text) = text else { return };
                // An unparsable number is the user mid-typing: leave it, send nothing.
                let Some(value) = parse(kind, &text) else { return };
                let _ = merge; // text merging is the Loro adapter's job (P5)
                let current = self.document().field(key.obj, key.field).cloned();
                if current.as_ref() == Some(&value) {
                    return;
                }
                let result = match self.client.doc_mut::<StateDoc>(&self.doc) {
                    Some(rep) => rep.local(StateOp::set(key.obj, key.field, value), now),
                    None => return,
                };
                if let Err(e) = result {
                    // Nothing left the machine and nothing changed: show the real value.
                    cx.emit(HubEvent::Refused { key, why: describe(&e) });
                    if let (Some(v), Some(i)) = (current, self.bindings[idx].input.upgrade()) {
                        let text = to_text(&v);
                        i.update(cx, |i, cx| i.set_value_silent(text, window, cx));
                    }
                }
            }
            _ => {}
        }
        self.flush();
        cx.emit(HubEvent::Status);
    }

    /// Bring every bound input to the document's value.
    fn pull(&mut self, cx: &mut Context<Self>) {
        let mut updates: Vec<(AnyWindowHandle, WeakEntity<InputState>, String)> = Vec::new();
        for b in &self.bindings {
            let Some(v) = self.document().field(b.key.obj, b.key.field) else { continue };
            let Some(input) = b.input.upgrade() else { continue };
            let shown = input.read(cx).value();
            // "1." is the same number as 1: do not rewrite what the user is typing.
            if parse(b.kind, &shown).as_ref() == Some(v) {
                continue;
            }
            updates.push((b.window, b.input.clone(), to_text(v)));
        }
        for (window, input, text) in updates {
            let _ = window.update(cx, |_, window, cx| {
                if let Some(i) = input.upgrade() {
                    i.update(cx, |i, cx| i.set_value_silent(text, window, cx));
                }
            });
        }
        self.bindings.retain(|b| b.input.upgrade().is_some());
        self.show_peers(cx);
    }

    /// Draw the others' carets in every bound input.
    fn show_peers(&self, cx: &mut Context<Self>) {
        let me = self.client.participant();
        for b in &self.bindings {
            let Some(input) = b.input.upgrade() else { continue };
            let peers = self.client.doc::<StateDoc>(&self.doc).map_or_else(Vec::new, |r| {
                r.presences()
                    .filter(|(p, pr)| Some(*p) != me && pr.focus == Some(b.key))
                    .filter_map(|(p, pr)| remote_caret(p, pr))
                    .collect()
            });
            input.update(cx, |i, cx| i.set_remote_peers(peers, cx));
        }
    }

    fn share_caret(&mut self, key: FieldKey, input: &Entity<InputState>, cx: &mut Context<Self>) {
        if !self.bindings.iter().any(|b| b.key == key && b.focused) {
            return;
        }
        let (anchor, head) = input.read(cx).selection();
        let presence = Presence {
            color: self.color,
            focus: Some(key),
            caret: Some((anchor as u32, head as u32)),
            active: true,
            ..Default::default()
        };
        if let Some(rep) = self.client.doc_mut::<StateDoc>(&self.doc) {
            rep.set_presence(presence);
        }
        self.flush();
    }

    // ---- presence --------------------------------------------------------------

    /// Other participants who have `key` focused: (participant, 0xRRGGBB).
    pub fn peers_on(&self, key: FieldKey) -> Vec<(u32, u32)> {
        let me = self.client.participant();
        self.client
            .doc::<StateDoc>(&self.doc)
            .map(|r| {
                r.presences()
                    .filter(|(p, pr)| Some(*p) != me && pr.focus == Some(key))
                    .map(|(p, pr)| (p, pr.color))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Who holds the lease on `key`, if anyone.
    pub fn lease_holder(&self, key: FieldKey) -> Option<u32> {
        self.client.doc::<StateDoc>(&self.doc).and_then(|r| r.lease_holder(&key))
    }
}

/// Another participant's caret as an input draws it. The authority names no
/// one in this session kind, so they are numbered.
pub(crate) fn remote_caret(who: u32, presence: &Presence) -> Option<RemoteCaret> {
    let (anchor, head) = presence.caret?;
    Some(RemoteCaret {
        color: presence.color,
        name: format!("Participant {who}").into(),
        anchor: anchor as usize,
        head: head as usize,
    })
}

fn describe(e: &LocalError) -> String {
    match e {
        LocalError::NotReady => "not connected yet".into(),
        LocalError::PendingFull => "too many unconfirmed edits".into(),
        LocalError::Rejected(r) => format!("refused: {:?}", r.code),
        LocalError::LeaseRequired(_) => "another user is editing this field".into(),
    }
}

pub(crate) fn to_text(v: &Value) -> String {
    match v {
        Value::Str(s) => s.clone(),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn parse(kind: ValueKind, text: &str) -> Option<Value> {
    let t = text.trim();
    match kind {
        ValueKind::Str => Some(Value::Str(text.to_string())),
        ValueKind::Int => t.parse::<i64>().ok().map(Value::Int),
        ValueKind::UInt => t.parse::<u64>().ok().map(Value::UInt),
        ValueKind::Float => t.parse::<f64>().ok().filter(|f| f.is_finite()).map(Value::Float),
        _ => None,
    }
}
