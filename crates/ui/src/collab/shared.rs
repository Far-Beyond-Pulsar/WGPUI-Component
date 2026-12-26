//! The UI's side of a shared project: one [`Shared`] global per session, around
//! a [`collab::share::Node`](::collab::share::Node).
//!
//! ```ignore
//! // Once, when the session starts. `send` hands bytes to the transport.
//! let node = Node::new(my_id, "Ana", 0x4f9cff, is_authority, registry);
//! let shared = Shared::start(node, move |out| transport.send(out), cx);
//! // As the transport learns things (on the UI thread):
//! shared.peer_joined(id, cx);
//! shared.receive(from, &bytes, cx);
//! shared.peer_left(id, cx);
//! // An editor, when it opens a file and builds its fields:
//! shared.open_document(doc.clone(), cx);
//! input.update(cx, |i, cx| i.bind_shared(FieldRef::new(doc, "name"), window, cx));
//! // Controls that are not text inputs:
//! SharedField::new(FieldRef::new(doc, "visible")).child(checkbox)
//! ```
//!
//! Without a session every one of these costs nothing: bound inputs only
//! remember their field.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ::collab::share::{splice, Node, Outgoing, Peer, PeerCursor, ShareEvent};
use ::collab::{DocumentId, FieldRef, Sharing, Value};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, Hsla,
    Subscription, Task, WeakEntity, Window,
};

use super::hub::{parse, to_text};
use crate::color_picker::{ColorPickerEvent, ColorPickerState};
use crate::input::InputState;
use crate::slider::{SliderEvent, SliderState, SliderValue};

/// How often timers run: expiry, joins, repair, unbinding dropped inputs.
const TICK: Duration = Duration::from_millis(100);

/// Emits every change of the session, for views that show who is where
/// (file badges, tab dots).
pub struct SharedSignal;

impl EventEmitter<ShareEvent> for SharedSignal {}

struct View {
    field: FieldRef,
    input: WeakEntity<InputState>,
    window: AnyWindowHandle,
}

/// A bound control that is not a text input. Returns false once it is gone.
type Apply = Rc<dyn Fn(&Value, &mut App) -> bool>;

type Send = Rc<RefCell<dyn FnMut(Vec<Outgoing>)>>;

struct Inner {
    node: Node,
    views: Vec<View>,
    controls: Vec<(FieldRef, Apply)>,
    /// The input that published the focus.
    focused: Option<EntityId>,
    /// Whether the others' carets and names are shown.
    hidden: (bool, bool),
    /// The project folder documents are named within.
    root: String,
    /// Documents an editor keeps up to date field by field, while it lives.
    models: Vec<(DocumentId, std::rc::Weak<()>)>,
    ticker: Option<Task<()>>,
    flush: Option<Task<()>>,
}

/// The session's handle. Cheap to clone.
#[derive(Clone)]
pub struct Shared {
    id: u64,
    inner: Rc<RefCell<Inner>>,
    send: Send,
    clock: Rc<dyn Fn() -> u64>,
    signal: Entity<SharedSignal>,
    stopped: Rc<Cell<bool>>,
}

impl Global for Shared {}

impl Shared {
    /// Start a session. `send` is called with what to put on the wire.
    pub fn start(node: Node, send: impl FnMut(Vec<Outgoing>) + 'static, cx: &mut App) -> Shared {
        let t = Instant::now();
        Self::start_with_clock(node, send, move || t.elapsed().as_millis() as u64, cx)
    }

    /// As [`start`](Self::start) with a clock in milliseconds (tests, replays).
    pub fn start_with_clock(
        node: Node,
        send: impl FnMut(Vec<Outgoing>) + 'static,
        clock: impl Fn() -> u64 + 'static,
        cx: &mut App,
    ) -> Shared {
        static SESSIONS: AtomicU64 = AtomicU64::new(1);
        let shared = Shared {
            id: SESSIONS.fetch_add(1, Ordering::Relaxed),
            inner: Rc::new(RefCell::new(Inner {
                node,
                views: Vec::new(),
                controls: Vec::new(),
                focused: None,
                hidden: (false, false),
                root: String::new(),
                models: Vec::new(),
                ticker: None,
                flush: None,
            })),
            send: Rc::new(RefCell::new(send)),
            clock: Rc::new(clock),
            signal: cx.new(|_| SharedSignal),
            stopped: Rc::default(),
        };
        let weak = shared.downgrade();
        let ticker = cx.spawn(async move |cx| loop {
            cx.background_executor().timer(TICK).await;
            let Some(shared) = weak.upgrade() else { break };
            let _ = cx.update(|cx| shared.tick(cx));
        });
        shared.inner.borrow_mut().ticker = Some(ticker);
        cx.set_global(shared.clone());
        // Inputs bound before now register as they repaint.
        cx.refresh_windows();
        shared
    }

    /// The running session.
    pub fn get(cx: &App) -> Option<Shared> {
        cx.try_global::<Shared>().cloned()
    }

    /// End the session. Bound inputs keep their text.
    pub fn stop(cx: &mut App) {
        if !cx.has_global::<Shared>() {
            return;
        }
        let shared = cx.remove_global::<Shared>();
        shared.stopped.set(true);
        let mut inner = shared.inner.borrow_mut();
        inner.ticker = None;
        inner.flush = None;
        inner.views.clear();
        inner.controls.clear();
        drop(inner);
        cx.refresh_windows();
    }

    fn downgrade(&self) -> WeakShared {
        WeakShared {
            id: self.id,
            inner: Rc::downgrade(&self.inner),
            send: self.send.clone(),
            clock: self.clock.clone(),
            signal: self.signal.downgrade(),
            stopped: self.stopped.clone(),
        }
    }

    /// Tells one session from the next.
    pub fn id(&self) -> u64 {
        self.id
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    pub fn signal(&self) -> Entity<SharedSignal> {
        self.signal.clone()
    }

    // ---- transport -----------------------------------------------------------

    pub fn peer_joined(&self, peer: u32, cx: &mut App) {
        let now = self.now();
        self.inner.borrow_mut().node.add_peer(peer, now);
        self.dispatch(&[], cx);
    }

    pub fn peer_left(&self, peer: u32, cx: &mut App) {
        let now = self.now();
        self.inner.borrow_mut().node.remove_peer(peer, now);
        self.dispatch(&[], cx);
    }

    /// Bytes arrived from a peer. Applied to the bound inputs before returning.
    pub fn receive(&self, from: u32, bytes: &[u8], cx: &mut App) {
        let now = self.now();
        // Which views were asked for their carets, to hand them back.
        let mut asked = Vec::new();
        {
            let Inner { node, views, .. } = &mut *self.inner.borrow_mut();
            node.receive_tracked(from, bytes, now, &mut |field| {
                let mut positions = Vec::new();
                for view in views.iter().filter(|v| v.field == *field) {
                    let Some(input) = view.input.upgrade() else { continue };
                    let (anchor, head) = input.read(cx).shared_selection();
                    asked.push(input.entity_id());
                    positions.extend([anchor.min(head), anchor.max(head)]);
                }
                positions
            });
        }
        self.dispatch(&asked, cx);
    }

    // ---- files and who is where ----------------------------------------------

    pub fn open_document(&self, doc: DocumentId, cx: &mut App) {
        self.inner.borrow_mut().node.open_document(doc);
        self.flush(cx);
    }

    pub fn close_document(&self, doc: &DocumentId, cx: &mut App) {
        self.inner.borrow_mut().node.close_document(doc);
        self.flush(cx);
    }

    pub fn peers_in(&self, doc: &DocumentId) -> Vec<Peer> {
        self.inner.borrow().node.peers_in(doc)
    }

    pub fn open_files(&self) -> std::collections::BTreeMap<DocumentId, Vec<Peer>> {
        self.inner.borrow().node.open_files()
    }

    pub fn sharing(&self, field: &FieldRef) -> Sharing {
        self.inner.borrow().node.sharing(field)
    }

    /// Say what this participant is doing in a document (selection, a drag).
    pub fn set_activity(&self, activity: Option<(DocumentId, String)>, cx: &mut App) {
        self.inner.borrow_mut().node.set_activity(activity);
        self.flush(cx);
    }

    /// What the others are doing in `doc`.
    pub fn activities(&self, doc: &DocumentId) -> Vec<(Peer, String)> {
        let inner = self.inner.borrow();
        if inner.hidden.0 {
            return Vec::new();
        }
        let mut activities = inner.node.activities(doc);
        if inner.hidden.1 {
            activities.iter_mut().for_each(|(peer, _)| peer.name = "".into());
        }
        activities
    }

    /// The others focused on `field` (offsets in the session's text).
    pub fn cursors(&self, field: &FieldRef) -> Vec<PeerCursor> {
        let inner = self.inner.borrow();
        let (no_cursors, no_names) = inner.hidden;
        if no_cursors {
            return Vec::new();
        }
        let mut cursors = inner.node.cursors(field);
        if no_names {
            cursors.iter_mut().for_each(|c| c.name = "".into());
        }
        cursors
    }

    /// Show or hide the others' carets and the names beside them.
    pub fn set_display(&self, cursors: bool, names: bool, cx: &mut App) {
        let hidden = (!cursors, !names);
        if std::mem::replace(&mut self.inner.borrow_mut().hidden, hidden) != hidden {
            cx.refresh_windows();
        }
    }

    /// Show this participant to the others in `color` (`0x00RRGGBB`).
    pub fn set_color(&self, color: u32, cx: &mut App) {
        self.inner.borrow_mut().node.set_color(color);
        self.flush(cx);
    }

    /// Say where this participant is, for a control that is not a bound input.
    pub fn set_focus(&self, field: Option<FieldRef>, cx: &mut App) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.focused = None;
            inner.node.set_focus(field.map(|f| (f, 0, 0)));
        }
        self.flush(cx);
    }

    /// The field this participant is focused on.
    pub fn focused_field(&self) -> Option<FieldRef> {
        self.inner.borrow().node.focus().map(|f| f.0.clone())
    }

    /// The document id of `path` in the project at `root`, the same on every
    /// machine. `None` outside the project and for private files.
    pub fn document_at(&self, root: &str, path: &std::path::Path) -> Option<DocumentId> {
        let relative = super::project_relative(root, &path.to_string_lossy())?;
        self.inner.borrow().node.registry().document_id(&relative)
    }

    // ---- texts for editors with their own buffer -------------------------------

    /// Join a shared text (see [`TextBuffer`](super::TextBuffer), which keeps a
    /// buffer in step). `local` becomes the content if nobody else has it.
    /// `None` while joining; [`ShareEvent::Text`] follows.
    pub fn bind_text(&self, field: &FieldRef, local: &str, cx: &mut App) -> Option<String> {
        let now = self.now();
        let text = self.inner.borrow_mut().node.bind_text(field, local, now);
        self.dispatch(&[], cx);
        text
    }

    /// Pairs with [`bind_text`](Self::bind_text).
    pub fn unbind_text(&self, field: &FieldRef, cx: &mut App) {
        self.inner.borrow_mut().node.unbind_text(field);
        self.flush(cx);
    }

    /// Publish a caret (`anchor == head`) or selection, in bytes of the shared
    /// text, for an editor that is not a bound input.
    pub fn set_focus_at(&self, field: FieldRef, anchor: usize, head: usize, cx: &mut App) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.focused = None;
            inner.node.set_focus(Some((field, anchor, head)));
        }
        self.flush(cx);
    }

    /// Leave `field`, if that is where this participant is.
    pub fn clear_focus(&self, field: &FieldRef, cx: &mut App) {
        if self.focused_field().as_ref() == Some(field) {
            self.set_focus(None, cx);
        }
    }

    /// Undo or redo this participant's own edits of a shared text. `false` when
    /// the field is not a live shared text, and the editor's own history applies.
    pub fn undo_text(&self, field: &FieldRef, redo: bool, cx: &mut App) -> bool {
        if self.text(field).is_none() {
            return false;
        }
        if self.undo(field, redo) {
            for (input, _) in self.views_of(field) {
                self.sync_view(&input, None, cx);
            }
            self.emit_text(field, cx);
            self.flush(cx);
        }
        true
    }

    /// Tell subscribers a text changed here, so other views of it follow.
    fn emit_text(&self, field: &FieldRef, cx: &mut App) {
        let event = ShareEvent::Text { field: field.clone(), positions: Vec::new() };
        self.signal.update(cx, |_, cx| cx.emit(event));
    }

    // ---- editor documents ------------------------------------------------------

    /// The project folder of this session.
    pub fn set_project_root(&self, root: impl Into<String>) {
        self.inner.borrow_mut().root = root.into();
    }

    /// The document of a file of the project.
    pub fn document_for(&self, path: &std::path::Path) -> Option<DocumentId> {
        let root = self.inner.borrow().root.clone();
        (!root.is_empty()).then(|| self.document_at(&root, path)).flatten()
    }

    /// Say an editor keeps `doc` up to date itself, for as long as it holds
    /// what is returned.
    pub(crate) fn live_model(&self, doc: DocumentId) -> Rc<()> {
        let held = Rc::new(());
        let mut inner = self.inner.borrow_mut();
        inner.models.retain(|(_, alive)| alive.strong_count() > 0);
        inner.models.push((doc, Rc::downgrade(&held)));
        held
    }

    /// The documents open editors follow themselves.
    pub fn live_models(&self) -> Vec<DocumentId> {
        let inner = self.inner.borrow();
        inner.models.iter().filter(|(_, alive)| alive.strong_count() > 0).map(|(d, _)| d.clone()).collect()
    }

    /// Whether an open editor follows others' changes to `doc` itself.
    pub fn is_live_model(&self, doc: &DocumentId) -> bool {
        self.inner.borrow().models.iter().any(|(d, alive)| d == doc && alive.strong_count() > 0)
    }

    // ---- values ----------------------------------------------------------------

    /// [`Self::set_value`] for many fields, sent together.
    pub fn set_values(&self, values: Vec<(FieldRef, Value)>, cx: &mut App) {
        let now = self.now();
        {
            let mut inner = self.inner.borrow_mut();
            for (field, value) in values {
                inner.node.set_value(&field, value, now);
            }
        }
        self.flush(cx);
    }

    /// Values written in this session to `doc`'s fields under `prefix`.
    pub fn values_of(&self, doc: &DocumentId, prefix: &str) -> Vec<(String, Value)> {
        self.inner.borrow().node.values_of(doc, prefix).collect()
    }

    /// Write a control's value (checkbox, dropdown, colour...).
    pub fn set_value(&self, field: &FieldRef, value: Value, cx: &mut App) -> bool {
        let now = self.now();
        let done = self.inner.borrow_mut().node.set_value(field, value, now);
        self.flush(cx);
        done
    }

    /// The newest value written in this session, if any.
    pub fn value(&self, field: &FieldRef) -> Option<Value> {
        self.inner.borrow().node.value(field).cloned()
    }

    /// Bind a control held as an entity: its events write the field, others'
    /// writes reach it through `write`. Keep the subscription with the control.
    pub fn bind_value<E, Ev>(
        &self,
        field: FieldRef,
        control: &Entity<E>,
        window: &mut Window,
        cx: &mut App,
        read: impl Fn(&Ev) -> Option<Value> + 'static,
        write: impl Fn(&mut E, &Value, &mut Window, &mut Context<E>) + 'static,
    ) -> Subscription
    where
        E: EventEmitter<Ev> + 'static,
        Ev: 'static,
    {
        let weak = control.downgrade();
        let handle = window.window_handle();
        let write = Rc::new(write);
        let apply: Apply = Rc::new(move |value: &Value, cx: &mut App| {
            let Some(control) = weak.upgrade() else { return false };
            // Deferred: the caller may already be inside that window.
            let (write, value) = (write.clone(), value.clone());
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| control.update(cx, |c, cx| write(c, &value, window, cx)));
            });
            true
        });
        if let Some(value) = self.value(&field) {
            apply(&value, cx);
        }
        self.inner.borrow_mut().controls.push((field.clone(), apply));
        let session = self.downgrade();
        cx.subscribe(control, move |_, event: &Ev, cx| {
            let Some(shared) = session.upgrade() else { return };
            if let Some(value) = read(event) {
                shared.set_value(&field, value, cx);
            }
        })
    }

    /// A slider (single value or range).
    pub fn bind_slider(&self, field: FieldRef, slider: &Entity<SliderState>, window: &mut Window, cx: &mut App) -> Subscription {
        self.bind_value(
            field,
            slider,
            window,
            cx,
            |SliderEvent::Change(v)| {
                Some(match v {
                    SliderValue::Single(a) => Value::Float(*a as f64),
                    SliderValue::Range(a, b) => Value::List(vec![Value::Float(*a as f64), Value::Float(*b as f64)]),
                })
            },
            |slider, value, window, cx| {
                let value = match value {
                    Value::Float(a) => SliderValue::Single(*a as f32),
                    Value::List(l) => match l.as_slice() {
                        [Value::Float(a), Value::Float(b)] => SliderValue::Range(*a as f32, *b as f32),
                        _ => return,
                    },
                    _ => return,
                };
                slider.set_value(value, window, cx);
            },
        )
    }

    /// A colour picker; the value travels as `[h, s, l, a]`.
    pub fn bind_color_picker(
        &self,
        field: FieldRef,
        picker: &Entity<ColorPickerState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Subscription {
        self.bind_value(
            field,
            picker,
            window,
            cx,
            |ColorPickerEvent::Change(color)| {
                color.map(|c| Value::List([c.h, c.s, c.l, c.a].map(|x| Value::Float(x as f64)).to_vec()))
            },
            |picker, value, window, cx| {
                let Value::List(l) = value else { return };
                let [Value::Float(h), Value::Float(s), Value::Float(lightness), Value::Float(a)] = l.as_slice() else {
                    return;
                };
                let color = Hsla { h: *h as f32, s: *s as f32, l: *lightness as f32, a: *a as f32 };
                picker.set_value(color, window, cx);
            },
        )
    }

    // ---- bound inputs ------------------------------------------------------------

    pub(crate) fn attach(
        &self,
        input: Entity<InputState>,
        window: AnyWindowHandle,
        field: FieldRef,
        local: String,
        cx: &mut App,
    ) {
        {
            let now = self.now();
            let mut inner = self.inner.borrow_mut();
            if inner.node.sharing(&field) == Sharing::Text {
                inner.node.bind_text(&field, &local, now);
            }
            inner.views.push(View { field, input: input.downgrade(), window });
        }
        let shared = self.clone();
        let input = input.downgrade();
        cx.defer(move |cx| {
            if let Some(input) = input.upgrade() {
                shared.sync_view(&input, None, cx);
            }
            shared.dispatch(&[], cx);
        });
    }

    pub(crate) fn detach(&self, input: &Entity<InputState>, field: &FieldRef, cx: &mut App) {
        {
            let mut inner = self.inner.borrow_mut();
            let id = input.entity_id();
            let before = inner.views.len();
            inner.views.retain(|v| !(v.input.entity_id() == id && v.field == *field));
            if inner.views.len() != before && inner.node.sharing(field) == Sharing::Text {
                inner.node.unbind_text(field);
            }
            if inner.focused == Some(id) {
                inner.focused = None;
                inner.node.set_focus(None);
            }
        }
        self.flush(cx);
    }

    pub(crate) fn resync(&self, input: &Entity<InputState>, cx: &mut App) {
        self.sync_view(input, None, cx);
    }

    /// Bring one input to the session's content, joining it if it was waiting.
    fn sync_view(&self, input: &Entity<InputState>, positions: Option<&[usize]>, cx: &mut App) {
        let field = input.read(cx).shared.as_ref().filter(|b| b.session == self.id).map(|b| b.field.clone());
        let Some(field) = field else { return };
        match self.sharing(&field) {
            Sharing::Text => {
                if self.text(&field).is_none() {
                    return;
                }
                input.update(cx, |s, cx| self.sync_text(s, &field, positions, cx));
            }
            Sharing::Value => {
                let value = self.value(&field);
                input.update(cx, |s, cx| {
                    if let Some(b) = s.shared.as_mut() {
                        b.live = true;
                    }
                    let Some(value) = value else { return };
                    let shown = s.shared_committed();
                    // "1." is the same number as 1: leave what is being typed.
                    let same = match &value {
                        Value::Str(v) => *v == shown,
                        Value::Int(_) => parse(::collab::ValueKind::Int, &shown).as_ref() == Some(&value),
                        Value::UInt(_) => parse(::collab::ValueKind::UInt, &shown).as_ref() == Some(&value),
                        Value::Float(_) => parse(::collab::ValueKind::Float, &shown).as_ref() == Some(&value),
                        _ => return,
                    };
                    if !same {
                        s.shared_apply(&to_text(&value), None, cx);
                    }
                });
            }
            Sharing::Presence => input.update(cx, |s, _| {
                if let Some(b) = s.shared.as_mut() {
                    b.live = true;
                }
            }),
            Sharing::Local => {}
        }
    }

    fn sync_text(&self, s: &mut InputState, field: &FieldRef, positions: Option<&[usize]>, cx: &mut Context<InputState>) {
        let Some(mut text) = self.text(field) else { return };
        let Some(binding) = s.shared.as_mut() else { return };
        if !binding.live {
            binding.live = true;
            let base = std::mem::take(&mut binding.base);
            let typed = s.shared_committed();
            if typed != base && base != text {
                // Typed while joining: carry the change onto what the others have.
                let (at, del, ins) = splice(&base, &typed);
                let (other_at, other_del, other_ins) = splice(&base, &text);
                let at = if at <= other_at {
                    at
                } else {
                    at.saturating_sub(other_del).max(other_at) + other_ins.len()
                };
                let mut at = at.min(text.len());
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                let mut end = (at + del).min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                self.edit(field, at, end - at, ins);
                text = self.text(field).unwrap_or(text);
            } else if typed != base {
                self.replace(field, &typed);
                return;
            }
        }
        s.shared_apply(&text, positions, cx);
    }

    pub(crate) fn sync_others(&self, from: &Entity<InputState>, field: &FieldRef, cx: &mut App) {
        let others: Vec<Entity<InputState>> = self
            .inner
            .borrow()
            .views
            .iter()
            .filter(|v| v.field == *field && v.input.entity_id() != from.entity_id())
            .filter_map(|v| v.input.upgrade())
            .collect();
        for input in others {
            self.sync_view(&input, None, cx);
        }
        self.emit_text(field, cx);
    }

    /// The shared text of a bound field, once live.
    pub fn text(&self, field: &FieldRef) -> Option<String> {
        self.inner.borrow().node.text(field)
    }

    pub(crate) fn edit(&self, field: &FieldRef, at: usize, del: usize, ins: &str) -> bool {
        self.inner.borrow_mut().node.edit(field, at, del, ins)
    }

    pub(crate) fn replace(&self, field: &FieldRef, text: &str) -> bool {
        self.inner.borrow_mut().node.replace(field, text)
    }

    pub(crate) fn undo(&self, field: &FieldRef, redo: bool) -> bool {
        self.inner.borrow_mut().node.undo(field, redo)
    }

    pub(crate) fn write_input(&self, field: &FieldRef, text: String) -> bool {
        let now = self.now();
        self.inner.borrow_mut().node.set_value(field, Value::Str(text), now)
    }

    /// Change a text field from the application, whether or not an input shows
    /// it (a "revert" button, an external tool).
    pub fn replace_text(&self, field: &FieldRef, text: &str, cx: &mut App) -> bool {
        let done = self.replace(field, text);
        let views: Vec<_> = self
            .inner
            .borrow()
            .views
            .iter()
            .filter(|v| v.field == *field)
            .filter_map(|v| v.input.upgrade())
            .collect();
        for input in views {
            self.sync_view(&input, None, cx);
        }
        if done {
            self.emit_text(field, cx);
        }
        self.flush(cx);
        done
    }

    /// The input lost focus.
    pub(crate) fn release_focus(&self, input: EntityId, cx: &mut App) {
        {
            let mut inner = self.inner.borrow_mut();
            if inner.focused != Some(input) {
                return;
            }
            inner.focused = None;
            inner.node.set_focus(None);
        }
        self.flush(cx);
    }

    pub(crate) fn publish(&self, input: &Entity<InputState>, focused: bool, active: bool, cx: &mut App) {
        let state = input.read(cx);
        let Some(field) = state.shared.as_ref().filter(|b| b.session == self.id && b.live).map(|b| b.field.clone())
        else {
            return;
        };
        let selection = state.shared_selection();
        let id = input.entity_id();
        {
            let mut inner = self.inner.borrow_mut();
            // A focused input in a window in the background does not take over.
            if focused && (active || inner.focused.is_none_or(|f| f == id)) {
                inner.focused = Some(id);
                inner.node.set_focus(Some((field, selection.0, selection.1)));
            } else if !focused && inner.focused == Some(id) {
                inner.focused = None;
                inner.node.set_focus(None);
            } else {
                return;
            }
        }
        self.flush(cx);
    }

    // ---- plumbing ----------------------------------------------------------------

    /// Send what is queued, and come back for what is waiting on its pace.
    pub(crate) fn flush(&self, cx: &mut App) {
        if self.stopped.get() {
            return;
        }
        let now = self.now();
        let (out, due, waiting) = {
            let mut inner = self.inner.borrow_mut();
            let out = inner.node.poll(now);
            (out, inner.node.due_in(now), inner.flush.is_some())
        };
        if !out.is_empty() {
            (self.send.borrow_mut())(out);
        }
        let Some(ms) = due.filter(|_| !waiting) else { return };
        let weak = self.downgrade();
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(ms.max(1))).await;
            let Some(shared) = weak.upgrade() else { return };
            let _ = cx.update(|cx| {
                shared.inner.borrow_mut().flush = None;
                shared.flush(cx);
            });
        });
        self.inner.borrow_mut().flush = Some(task);
    }

    /// Act on what the node says changed. `asked` lists, in order, the inputs
    /// whose selections were carried through the change.
    fn dispatch(&self, asked: &[EntityId], cx: &mut App) {
        let events = self.inner.borrow_mut().node.take_events();
        for event in events {
            match &event {
                ShareEvent::Text { field, positions } => {
                    let views: Vec<_> = self.views_of(field);
                    for (input, _) in views {
                        let moved = asked
                            .iter()
                            .position(|id| *id == input.entity_id())
                            .and_then(|i| positions.get(i * 2..i * 2 + 2));
                        self.sync_view(&input, moved, cx);
                    }
                }
                ShareEvent::Value { field } => {
                    for (input, _) in self.views_of(field) {
                        self.sync_view(&input, None, cx);
                    }
                    let controls: Vec<Apply> = self
                        .inner
                        .borrow()
                        .controls
                        .iter()
                        .filter(|c| c.0 == *field)
                        .map(|c| c.1.clone())
                        .collect();
                    if let Some(value) = self.value(field) {
                        for apply in controls {
                            apply(&value, cx);
                        }
                    }
                    cx.refresh_windows();
                }
                // A caret moving repaints only the inputs that draw it.
                ShareEvent::Cursor { field } => {
                    for (input, _) in self.views_of(field) {
                        input.update(cx, |_, cx| cx.notify());
                    }
                }
                // Rare: someone changed field or file.
                ShareEvent::Presence => cx.refresh_windows(),
                // Editors listen for it; nothing else has to redraw.
                ShareEvent::Activity { .. } => {}
            }
            self.signal.update(cx, |_, cx| cx.emit(event));
        }
        self.flush(cx);
    }

    fn views_of(&self, field: &FieldRef) -> Vec<(Entity<InputState>, AnyWindowHandle)> {
        self.inner
            .borrow()
            .views
            .iter()
            .filter(|v| v.field == *field)
            .filter_map(|v| Some((v.input.upgrade()?, v.window)))
            .collect()
    }

    fn tick(&self, cx: &mut App) {
        let now = self.now();
        {
            let mut inner = self.inner.borrow_mut();
            let Inner { node, views, focused, .. } = &mut *inner;
            // Inputs that were dropped take their binding and focus with them.
            views.retain(|v| {
                let alive = v.input.upgrade().is_some();
                if !alive {
                    if node.sharing(&v.field) == Sharing::Text {
                        node.unbind_text(&v.field);
                    }
                    if *focused == Some(v.input.entity_id()) {
                        *focused = None;
                        node.set_focus(None);
                    }
                }
                alive
            });
            node.tick(now);
        }
        self.dispatch(&[], cx);
    }
}

#[derive(Clone)]
struct WeakShared {
    id: u64,
    inner: Weak<RefCell<Inner>>,
    send: Send,
    clock: Rc<dyn Fn() -> u64>,
    signal: WeakEntity<SharedSignal>,
    stopped: Rc<Cell<bool>>,
}

impl WeakShared {
    fn upgrade(&self) -> Option<Shared> {
        Some(Shared {
            id: self.id,
            inner: self.inner.upgrade()?,
            send: self.send.clone(),
            clock: self.clock.clone(),
            signal: self.signal.upgrade()?,
            stopped: self.stopped.clone(),
        })
    }
}
