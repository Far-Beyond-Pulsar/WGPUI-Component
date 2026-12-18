use std::time::Duration;

use ::collab::text::{TextDoc, TEXT_KEY};
use ::collab::{Client, ClientEvent, DocEvent, DocumentId, Presence};
use gpui::{AnyWindowHandle, Context, Entity, EventEmitter, Subscription, WeakEntity, Window};

use super::hub::{Link, Status};
use super::HubEvent;
use crate::input::{InputEvent, InputState};

struct Bound {
    window: AnyWindowHandle,
    input: WeakEntity<InputState>,
    _sub: Subscription,
    _caret: Subscription,
    focused: bool,
}

/// One participant's session over one shared text document, bound to one
/// multi-line input (a code editor). Typing becomes a minimal splice; other
/// people's edits merge in and the caret stays on its character.
pub struct TextHub {
    client: Client,
    doc: DocumentId,
    link: Box<dyn Link>,
    clock: Box<dyn FnMut() -> u64>,
    color: u32,
    bound: Option<Bound>,
}

impl EventEmitter<HubEvent> for TextHub {}

impl TextHub {
    /// `client` must already hold `doc` as a `TextDoc` (`Client::add_doc`).
    pub fn new(client: Client, doc: DocumentId, link: impl Link, color: u32) -> Self {
        let t = std::time::Instant::now();
        Self {
            client,
            doc,
            link: Box::new(link),
            clock: Box::new(move || t.elapsed().as_millis() as u64),
            color,
            bound: None,
        }
    }

    pub fn with_clock(mut self, clock: impl FnMut() -> u64 + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    fn now(&mut self) -> u64 {
        (self.clock)()
    }

    pub fn text(&self) -> String {
        self.client.doc::<TextDoc>(&self.doc).map(|r| r.doc().text()).unwrap_or_default()
    }

    pub fn status(&self) -> Status {
        let rep = self.client.doc::<TextDoc>(&self.doc);
        Status {
            connected: self.client.is_connected(),
            live: rep.is_some_and(|r| r.is_live()),
            pending: rep.map_or(0, |r| r.pending_len()),
            participants: rep.map_or(0, |r| r.presences().count()),
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Other participants in the document: (participant, color, caret byte offset).
    pub fn peers(&self) -> Vec<(u32, u32, Option<usize>)> {
        let me = self.client.participant();
        self.client
            .doc::<TextDoc>(&self.doc)
            .map(|r| {
                r.presences()
                    .filter(|(p, _)| Some(*p) != me)
                    .map(|(p, pr)| (p, pr.color, pr.caret.map(|c| c.1 as usize)))
                    .collect()
            })
            .unwrap_or_default()
    }

    // ---- transport -------------------------------------------------------------

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        for (lane, bytes) in self.client.connect() {
            self.link.send(lane, bytes);
        }
        self.settle(cx);
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.client.disconnect();
        self.settle(cx);
    }

    /// Bytes arrived. The caret is carried across whatever they change.
    pub fn receive(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let caret = self.caret_anchor(cx);
        let now = self.now();
        self.client.recv(bytes, now);
        self.settle(cx);
        if let Some((input, anchor)) = caret {
            let at = self.client.doc::<TextDoc>(&self.doc).and_then(|r| r.doc().resolve(&anchor));
            if let Some(at) = at {
                input.update(cx, |i, cx| i.set_cursor_offset(at, cx));
            }
        }
    }

    pub fn tick(&mut self, cx: &mut Context<Self>) {
        let now = self.now();
        self.client.tick(now);
        self.settle(cx);
    }

    pub fn run_ticker(&mut self, every: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(every).await;
            if this.update(cx, |hub, cx| hub.tick(cx)).is_err() {
                break;
            }
        })
        .detach();
    }

    fn caret_anchor(&self, cx: &Context<Self>) -> Option<(Entity<InputState>, ::collab::text::Anchor)> {
        let input = self.bound.as_ref()?.input.upgrade()?;
        let at = input.read(cx).cursor();
        let anchor = self.client.doc::<TextDoc>(&self.doc)?.doc().anchor(at)?;
        Some((input, anchor))
    }

    fn flush(&mut self) {
        let now = self.now();
        for (lane, bytes) in self.client.poll(now) {
            self.link.send(lane, bytes);
        }
    }

    fn settle(&mut self, cx: &mut Context<Self>) {
        self.flush();
        let mut changed = false;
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
                ClientEvent::Doc(_, DocEvent::PresenceChanged(_) | DocEvent::Live) => {}
                _ => changed = true,
            }
        }
        if changed {
            cx.emit(HubEvent::Changed);
        }
        cx.emit(HubEvent::Status);
        self.pull(cx);
        self.show_peers(cx);
        cx.notify();
    }

    /// Draw the others' carets and selections in the bound input.
    fn show_peers(&self, cx: &mut Context<Self>) {
        let Some(input) = self.bound.as_ref().and_then(|b| b.input.upgrade()) else { return };
        let me = self.client.participant();
        let peers = self.client.doc::<TextDoc>(&self.doc).map_or_else(Vec::new, |r| {
            r.presences()
                .filter(|(p, _)| Some(*p) != me)
                .filter_map(|(p, pr)| super::hub::remote_caret(p, pr))
                .collect()
        });
        input.update(cx, |i, cx| i.set_remote_peers(peers, cx));
    }

    /// Share the caret as it moves (the replica paces what goes out).
    fn share_caret(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        if !self.bound.as_ref().is_some_and(|b| b.focused) {
            return;
        }
        let (anchor, head) = input.read(cx).selection();
        let presence = Presence {
            color: self.color,
            focus: Some(TEXT_KEY),
            caret: Some((anchor as u32, head as u32)),
            active: true,
            ..Default::default()
        };
        if let Some(rep) = self.client.doc_mut::<TextDoc>(&self.doc) {
            rep.set_presence(presence);
        }
        self.flush();
    }

    // ---- the input -------------------------------------------------------------

    /// Bind the (multi-line) input. The text shown becomes the document's.
    pub fn bind(&mut self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        let sub = cx.subscribe_in(input, window, |hub, _i, ev: &InputEvent, window, cx| hub.on_input(ev, window, cx));
        let caret = cx.observe(input, |hub, input, cx| hub.share_caret(&input, cx));
        self.bound = Some(Bound {
            window: window.window_handle(),
            input: input.downgrade(),
            _sub: sub,
            _caret: caret,
            focused: false,
        });
        let text = self.text();
        input.update(cx, |i, cx| i.set_value_silent(text, window, cx));
    }

    fn on_input(&mut self, ev: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.bound.as_ref().and_then(|b| b.input.upgrade()) else { return };
        let (shown, cursor) = {
            let s = input.read(cx);
            (s.value().to_string(), s.cursor())
        };
        match ev {
            InputEvent::Focus | InputEvent::Blur => {
                if let Some(b) = self.bound.as_mut() {
                    b.focused = matches!(ev, InputEvent::Focus);
                }
                let focus = matches!(ev, InputEvent::Focus).then_some(TEXT_KEY);
                let caret = focus.map(|_| (cursor as u32, cursor as u32));
                if let Some(rep) = self.client.doc_mut::<TextDoc>(&self.doc) {
                    rep.set_presence(Presence { color: self.color, focus, caret, active: true, ..Default::default() });
                }
            }
            InputEvent::Change => {
                let now = self.now();
                let Some(rep) = self.client.doc_mut::<TextDoc>(&self.doc) else { return };
                let old = rep.doc().text();
                if old == shown {
                    return;
                }
                let (at, del, ins) = splice(&old, &shown);
                let result = rep.doc_mut().edit(at, del, ins).map_err(|r| format!("{r}")).and_then(|op| {
                    rep.local_applied(op, (), now).map(|_| ()).map_err(|e| format!("{e:?}"))
                });
                match result {
                    Ok(()) => {
                        rep.set_presence(Presence {
                            color: self.color,
                            focus: Some(TEXT_KEY),
                            caret: Some((cursor as u32, cursor as u32)),
                            active: true,
                            ..Default::default()
                        });
                    }
                    Err(why) => {
                        // Too long, not connected, or refused: show the real text again.
                        cx.emit(HubEvent::Refused { key: TEXT_KEY, why });
                        input.update(cx, |i, cx| i.set_value_silent(old, window, cx));
                    }
                }
            }
            _ => {}
        }
        self.flush();
        cx.emit(HubEvent::Status);
    }

    fn pull(&mut self, cx: &mut Context<Self>) {
        let Some(b) = &self.bound else { return };
        let Some(input) = b.input.upgrade() else {
            self.bound = None;
            return;
        };
        let text = self.text();
        if input.read(cx).value().as_ref() == text {
            return;
        }
        let window = b.window;
        let _ = window.update(cx, |_, window, cx| input.update(cx, |i, cx| i.set_value_silent(text, window, cx)));
    }
}

/// The smallest single replacement turning `old` into `new`, on character
/// boundaries: (byte offset, bytes removed, text inserted).
pub(crate) fn splice<'a>(old: &str, new: &'a str) -> (usize, usize, &'a str) {
    let mut prefix = 0;
    for ((i, a), b) in old.char_indices().zip(new.chars()) {
        if a != b {
            prefix = i;
            return finish(old, new, prefix);
        }
        prefix = i + a.len_utf8();
    }
    finish(old, new, prefix)
}

fn finish<'a>(old: &str, new: &'a str, prefix: usize) -> (usize, usize, &'a str) {
    let (o, n) = (&old[prefix..], &new[prefix..]);
    let mut suffix = 0;
    for (a, b) in o.chars().rev().zip(n.chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
    }
    (prefix, o.len() - suffix, &n[..n.len() - suffix])
}
