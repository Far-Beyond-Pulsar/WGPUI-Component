//! A real, painted UI in a session with a headless participant (who relays, as
//! an authority does).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use ::collab::share::{Node, Outgoing};
use ::collab::{CollabDocument, DocumentRegistry, FieldRef, Merge, Mode, Policy, Value};
use gpui::{
    div, AppContext as _, Context, Entity, EntityInputHandler as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window,
};

use super::{Shared, SharedField};
use crate::input::{InputState, TextInput};
use crate::Root;

fn registry() -> Arc<DocumentRegistry> {
    let mut r = DocumentRegistry::default();
    r.register(CollabDocument::text("script", &["rs"]));
    r.register(
        CollabDocument::fields("material", &["mat"])
            .field("name", Policy::SHARED.merge(Merge::Text))
            .field("count", Policy::SHARED)
            .field("visible", Policy::SHARED)
            .field("title", Policy::SHARED.mode(Mode::PresenceOnly)),
    );
    Arc::new(r)
}

fn script() -> FieldRef {
    FieldRef::text(registry().document_id("main.rs").unwrap())
}

fn material(name: &str) -> FieldRef {
    FieldRef::new(registry().document_id("rock.mat").unwrap(), name)
}

struct Harness {
    inputs: Rc<RefCell<Vec<Entity<InputState>>>>,
    ring: bool,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut column = div().flex().flex_col().size_full();
        for input in self.inputs.borrow().iter() {
            column = column.child(TextInput::new(input));
        }
        if self.ring {
            column = column.child(SharedField::new(material("visible")).child(div().child("x")));
        }
        column
    }
}

struct World<'a> {
    cx: &'a mut VisualTestContext,
    harness: Entity<Harness>,
    inputs: Rc<RefCell<Vec<Entity<InputState>>>>,
    shared: Shared,
    peer: Node,
    wire: Rc<RefCell<Vec<Outgoing>>>,
    clock: Rc<Cell<u64>>,
}

impl<'a> World<'a> {
    fn new(cx: &'a mut TestAppContext) -> Self {
        cx.update(|cx| crate::init(cx));
        let inputs: Rc<RefCell<Vec<Entity<InputState>>>> = Rc::default();
        let mut harness = None;
        let shown = inputs.clone();
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Harness { inputs: shown, ring: false });
            harness = Some(view.clone());
            Root::new(view.into(), window, cx)
        });
        let wire: Rc<RefCell<Vec<Outgoing>>> = Rc::default();
        let clock = Rc::new(Cell::new(1_000));
        let shared = cx.update(|_, cx| {
            let node = Node::new(1, "Ana", 0x3366ff, false, registry());
            let (queue, clock) = (wire.clone(), clock.clone());
            let shared = Shared::start_with_clock(node, move |out| queue.borrow_mut().extend(out), move || clock.get(), cx);
            shared.peer_joined(0, cx);
            shared
        });
        let mut peer = Node::new(0, "Bea", 0xff8800, true, registry());
        peer.add_peer(1, 1_000);
        let mut world = World { cx, harness: harness.unwrap(), inputs, shared, peer, wire, clock };
        world.pump();
        world
    }

    fn now(&self) -> u64 {
        self.clock.get()
    }

    /// Exchange bytes until both sides are silent.
    fn pump(&mut self) {
        for _ in 0..50 {
            self.clock.set(self.clock.get() + 20);
            self.cx.run_until_parked();
            let now = self.now();
            let mine: Vec<Outgoing> = self.wire.borrow_mut().drain(..).collect();
            let quiet = mine.is_empty();
            for o in mine {
                self.peer.receive(1, &o.bytes, now);
            }
            let theirs = self.peer.poll(now);
            let quiet = quiet && theirs.is_empty();
            for o in theirs {
                let shared = self.shared.clone();
                self.cx.update(|_, cx| shared.receive(0, &o.bytes, cx));
            }
            let shared = self.shared.clone();
            self.cx.update(|_, cx| shared.flush(cx));
            self.cx.run_until_parked();
            if quiet && self.wire.borrow().is_empty() {
                break;
            }
        }
    }

    fn redraw(&mut self) {
        self.harness.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }

    fn input(&mut self, field: Option<FieldRef>, value: &str, multi_line: bool) -> Entity<InputState> {
        let value = value.to_string();
        let input = self.cx.update(|window, cx| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                if multi_line {
                    input = input.multi_line().rows(6);
                }
                input.set_value_silent(value, window, cx);
                if let Some(field) = field {
                    input.bind_shared(field, window, cx);
                }
                input
            })
        });
        self.inputs.borrow_mut().push(input.clone());
        self.redraw();
        self.pump();
        input
    }

    fn value(&mut self, input: &Entity<InputState>) -> String {
        self.cx.update(|_, cx| input.read(cx).value().to_string())
    }

    fn cursor(&mut self, input: &Entity<InputState>) -> usize {
        self.cx.update(|_, cx| input.read(cx).cursor())
    }

    fn act(&mut self, input: &Entity<InputState>, f: impl FnOnce(&mut InputState, &mut Window, &mut Context<InputState>)) {
        let input = input.clone();
        self.cx.update(|window, cx| input.update(cx, |i, cx| f(i, window, cx)));
        self.cx.run_until_parked();
    }

    fn type_text(&mut self, input: &Entity<InputState>, text: &str) {
        let text = text.to_string();
        self.act(input, move |i, window, cx| i.replace_text_in_range(None, &text, window, cx));
    }

    fn move_to(&mut self, input: &Entity<InputState>, at: usize) {
        self.act(input, move |i, _, cx| i.set_cursor_offset(at, cx));
    }

    fn focus(&mut self, input: &Entity<InputState>) {
        self.act(input, |i, window, cx| i.focus(window, cx));
        self.redraw();
        self.pump();
    }

    /// The other participant shows the same field.
    fn peer_binds(&mut self, field: &FieldRef, local: &str) {
        let now = self.now();
        self.peer.bind_text(field, local, now);
        self.pump();
    }

    fn peer_edit(&mut self, field: &FieldRef, at: usize, del: usize, ins: &str) {
        assert!(self.peer.edit(field, at, del, ins), "peer edit refused");
        self.pump();
    }
}

#[gpui::test]
fn typing_merges_both_ways_and_the_caret_stays_with_its_character(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("name");
    w.peer_binds(&f, "rock");
    let input = w.input(Some(f.clone()), "rock", false);
    w.move_to(&input, 4);
    w.type_text(&input, "s");
    w.pump();
    assert_eq!(w.peer.text(&f).as_deref(), Some("rocks"));
    w.peer_edit(&f, 0, 0, "big ");
    assert_eq!(w.value(&input), "big rocks");
    assert_eq!(w.cursor(&input), "big rocks".len());
    w.peer_edit(&f, 0, 4, "");
    assert_eq!((w.value(&input).as_str(), w.cursor(&input)), ("rocks", 5));
}

#[gpui::test]
fn composition_stays_local_and_survives_remote_edits(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("name");
    w.peer_binds(&f, "ab");
    let input = w.input(Some(f.clone()), "ab", false);
    w.move_to(&input, 1);
    w.act(&input, |i, window, cx| i.replace_and_mark_text_in_range(None, "ni", None, window, cx));
    w.pump();
    assert_eq!(w.peer.text(&f).as_deref(), Some("ab"), "preedit leaked");

    w.peer_edit(&f, 0, 0, ">>");
    assert_eq!(w.value(&input), ">>anib");
    let marked = w.cx.update(|window, cx| input.update(cx, |i, cx| i.marked_text_range(window, cx)));
    assert_eq!(marked, Some(3..5));
    w.peer_edit(&f, 4, 0, "!");
    assert_eq!(w.value(&input), ">>anib!");

    w.type_text(&input, "你");
    w.pump();
    assert_eq!(w.value(&input), ">>a你b!");
    assert_eq!(w.peer.text(&f).as_deref(), Some(">>a你b!"));

    // Cancelled composition sends nothing.
    w.act(&input, |i, window, cx| i.replace_and_mark_text_in_range(None, "xx", None, window, cx));
    w.act(&input, |i, window, cx| i.replace_and_mark_text_in_range(None, "", None, window, cx));
    w.pump();
    assert_eq!(w.peer.text(&f).as_deref(), Some(">>a你b!"));
}

#[gpui::test]
fn selections_and_names_travel_both_ways_and_are_laid_out(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = script();
    let text = "first line\nsecond line\nthird";
    w.peer_binds(&f, text);
    let input = w.input(Some(f.clone()), text, true);
    w.focus(&input);
    w.act(&input, |i, _, cx| i.test_select(11..17, cx));
    w.redraw();
    w.pump();
    let mine = w.peer.cursors(&f);
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!((&*mine[0].name, mine[0].anchor, mine[0].head), ("Ana", 11, 17));

    w.peer.set_focus(Some((f.clone(), 0, 14)));
    w.pump();
    w.redraw();
    let drawn = w.cx.update(|_, cx| input.read(cx).test_drawn());
    assert_eq!(drawn.len(), 1, "their caret is laid out");
    assert_eq!((&*drawn[0].name, drawn[0].head), ("Bea", 14));
    assert!(drawn[0].y > 0.0, "on the second line: {drawn:?}");

    // Blur takes our caret back.
    w.act(&input, |_, window, _| window.blur());
    w.redraw();
    w.pump();
    assert!(w.peer.cursors(&f).is_empty());
}

#[gpui::test]
fn wrapped_lines_place_a_remote_caret_below_the_wraps(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = script();
    let text = format!("{}\nend", "word ".repeat(400));
    w.peer_binds(&f, &text);
    let input = w.input(Some(f.clone()), &text, true);
    w.peer.set_focus(Some((f.clone(), 1_990, 1_990)));
    w.pump();
    w.redraw();
    let drawn = w.cx.update(|_, cx| input.read(cx).test_drawn());
    let line = w.cx.update(|_, cx| input.read(cx).test_line_height());
    assert_eq!(drawn.len(), 1);
    assert!(drawn[0].y > f32::from(line) * 2.0, "a wrapped position: {drawn:?}");
}

#[gpui::test]
fn undo_in_a_shared_text_takes_back_only_my_typing(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("name");
    w.peer_binds(&f, "base");
    let input = w.input(Some(f.clone()), "base", false);
    w.move_to(&input, 4);
    w.type_text(&input, " mine");
    w.pump();
    w.peer_edit(&f, 0, 0, "their ");
    w.act(&input, |i, _, cx| i.test_undo(false, cx));
    w.pump();
    assert_eq!(w.value(&input), "their base");
    assert_eq!(w.peer.text(&f).as_deref(), Some("their base"));
    w.act(&input, |i, _, cx| i.test_undo(true, cx));
    w.pump();
    assert_eq!(w.peer.text(&f).as_deref(), Some("their base mine"));
}

#[gpui::test]
fn typing_while_joining_is_kept(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("name");
    // The other participant has the field already, and this one never heard.
    let now = w.now();
    w.peer.bind_text(&f, "abc", now);
    w.peer.tick(now + 2_000);
    assert!(w.peer.edit(&f, 0, 0, "X"));
    w.peer.poll(now + 2_000);
    w.clock.set(now + 2_100);
    let input = w.cx.update(|window, cx| {
        cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value_silent("abc", window, cx);
            input.bind_shared(f.clone(), window, cx);
            input
        })
    });
    // Before anything arrives.
    w.act(&input, |i, _, cx| i.set_cursor_offset(3, cx));
    w.type_text(&input, "!");
    w.pump();
    assert_eq!(w.value(&input), "Xabc!");
    assert_eq!(w.peer.text(&f).as_deref(), Some("Xabc!"));
}

#[gpui::test]
fn two_inputs_on_one_field_stay_together_and_model_writes_do_not_override(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("name");
    let a = w.input(Some(f.clone()), "one", false);
    let b = w.input(Some(f.clone()), "one", false);
    w.move_to(&a, 3);
    w.type_text(&a, "!");
    w.pump();
    assert_eq!(w.value(&b), "one!");
    w.act(&b, |i, window, cx| i.set_value_silent("stale model value", window, cx));
    assert_eq!(w.value(&b), "one!");
    // An explicit write is an edit like any other.
    w.act(&b, |i, window, cx| i.set_value("reset", window, cx));
    w.pump();
    assert_eq!(w.value(&a), "reset");
    assert_eq!(w.peer.text(&f).as_deref(), Some("reset"));
}

#[gpui::test]
fn rebinding_an_input_moves_it_to_the_other_field(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let (name, path) = (material("name"), script());
    w.peer_binds(&name, "one");
    w.peer_binds(&path, "two");
    let input = w.input(Some(name.clone()), "one", false);
    let to = path.clone();
    // The order an inspector uses when the selected object changes.
    w.act(&input, move |i, window, cx| {
        i.set_value_silent("two", window, cx);
        i.bind_shared(to, window, cx);
    });
    w.pump();
    assert_eq!(w.value(&input), "two");
    w.peer_edit(&name, 0, 0, "changed ");
    assert_eq!(w.value(&input), "two");
    assert_eq!(w.peer.text(&path).as_deref(), Some("two"));
}

#[gpui::test]
fn numbers_share_whole_values_and_controls_show_who_is_there(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("count");
    let input = w.input(Some(f.clone()), "1", false);
    w.move_to(&input, 1);
    w.type_text(&input, "2");
    w.pump();
    assert_eq!(w.peer.value(&f), Some(&Value::Str("12".into())));
    let now = w.now();
    assert!(w.peer.set_value(&f, Value::Int(40), now));
    w.pump();
    assert_eq!(w.value(&input), "40");
    w.peer.set_focus(Some((f.clone(), 0, 0)));
    w.pump();
    w.redraw();
    assert_eq!(w.shared.cursors(&f).len(), 1);

    let visible = material("visible");
    w.harness.update(w.cx, |h, _| h.ring = true);
    w.peer.set_focus(Some((visible.clone(), 0, 0)));
    let now = w.now();
    w.peer.set_value(&visible, Value::Bool(true), now);
    w.pump();
    w.redraw();
    assert_eq!(w.shared.value(&visible), Some(Value::Bool(true)));
    assert_eq!(w.shared.cursors(&visible)[0].name.as_ref(), "Bea");
}

#[gpui::test]
fn a_bound_slider_follows_and_leads(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("count");
    let shared = w.shared.clone();
    let (slider, _sub) = w.cx.update(|window, cx| {
        let slider = cx.new(|_| crate::slider::SliderState::new().min(0.).max(10.));
        let sub = shared.bind_slider(f.clone(), &slider, window, cx);
        (slider, sub)
    });
    w.cx.update(|_, cx| {
        slider.update(cx, |_, cx| cx.emit(crate::slider::SliderEvent::Change(3.0f32.into())))
    });
    w.pump();
    assert_eq!(w.peer.value(&f), Some(&Value::Float(3.0)));
    let now = w.now();
    w.peer.set_value(&f, Value::Float(7.0), now);
    w.pump();
    let shown = w.cx.update(|_, cx| slider.read(cx).value());
    assert_eq!(shown, crate::slider::SliderValue::Single(7.0));
}

#[gpui::test]
fn local_and_masked_inputs_say_nothing(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let local = w.input(Some(material("scroll")), "private", false);
    let masked = w.cx.update(|window, cx| {
        cx.new(|cx| {
            let mut input = InputState::new(window, cx).masked(true);
            input.bind_shared(material("name"), window, cx);
            input
        })
    });
    w.inputs.borrow_mut().push(masked.clone());
    w.redraw();
    w.pump();
    for input in [&local, &masked] {
        w.focus(input);
        w.type_text(input, "secret");
        w.redraw();
    }
    w.clock.set(w.now() + 100);
    w.cx.run_until_parked();
    let shared = w.shared.clone();
    w.cx.update(|_, cx| shared.flush(cx));
    for o in w.wire.borrow().iter() {
        let text = String::from_utf8_lossy(&o.bytes).into_owned();
        assert!(!text.contains("secret") && !text.contains("private"), "leaked: {text}");
        assert!(!text.contains("scroll"), "a local field was named: {text}");
    }
    assert!(w.peer.cursors(&material("scroll")).is_empty());
}

#[gpui::test]
fn a_dropped_input_leaves_and_a_stopped_session_leaves_the_text(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = material("name");
    let input = w.input(Some(f.clone()), "kept", false);
    w.focus(&input);
    assert_eq!(w.peer.cursors(&f).len(), 1);
    let id = f.doc.clone();
    assert_eq!(w.peer.peers_in(&id).len(), 1);
    w.act(&input, |_, window, _| window.blur());
    w.pump();
    assert!(w.peer.cursors(&f).is_empty(), "blur releases at once");
    w.inputs.borrow_mut().clear();

    // Never painted, so nothing in the headless window keeps it alive.
    let other = script();
    let unseen = w.cx.update(|window, cx| {
        cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.bind_shared(other.clone(), window, cx);
            input
        })
    });
    w.pump();
    assert_eq!(w.peer.peers_in(&other.doc).len(), 1);
    let weak = unseen.downgrade();
    drop(unseen);
    w.cx.run_until_parked();
    w.cx.update(|_, _| {});
    assert!(weak.upgrade().is_none(), "still alive");
    w.cx.executor().advance_clock(std::time::Duration::from_millis(300));
    w.pump();
    assert!(w.peer.peers_in(&other.doc).is_empty());
    let _ = (input, id);

    let input = w.input(Some(f.clone()), "kept", false);
    w.cx.update(|_, cx| Shared::stop(cx));
    w.wire.borrow_mut().clear();
    w.move_to(&input, 4);
    w.type_text(&input, "!");
    assert_eq!(w.value(&input), "kept!");
    assert!(w.wire.borrow().is_empty());
}

#[gpui::test]
fn a_remote_edit_above_the_view_does_not_move_what_is_on_screen(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = script();
    let text: String = (0..300).map(|i| format!("line {i}\n")).collect();
    w.peer_binds(&f, &text);
    let input = w.input(Some(f.clone()), &text, true);
    let line = w.cx.update(|_, cx| input.read(cx).test_line_height());
    w.act(&input, move |i, _, cx| i.set_scroll_offset(gpui::point(gpui::px(0.), -line * 100.), cx));
    w.redraw();
    let before = w.cx.update(|_, cx| input.read(cx).get_scroll_offset());
    w.peer_edit(&f, 0, 0, "new\nnew\n");
    w.redraw();
    let after = w.cx.update(|_, cx| input.read(cx).get_scroll_offset());
    assert_eq!(before.y - after.y, line * 2.);
    assert_eq!(w.value(&input).lines().count(), 302);
}

#[gpui::test]
fn a_buffer_of_its_own_merges_sends_and_never_echoes(cx: &mut TestAppContext) {
    let mut w = World::new(cx);
    let f = script();
    w.peer_binds(&f, "one\ntwo\n");
    let shared = w.shared.clone();
    let mut buffer = w.cx.update(|_, cx| super::TextBuffer::open(&shared, f.clone(), "old\n", cx)).unwrap();
    w.pump();
    // Joining: the session's content wins over an untouched buffer.
    let mut text = w.cx.update(|_, cx| buffer.sync(&shared, "old\n", cx)).unwrap();
    assert_eq!(text, "one\ntwo\n");
    // Both sides type before either hears of the other.
    assert!(w.peer.edit(&f, 0, 0, ">"));
    text.push_str("three\n");
    assert_eq!(w.cx.update(|_, cx| buffer.sync(&shared, &text, cx)), None);
    w.pump();
    let merged = w.cx.update(|_, cx| buffer.sync(&shared, &text, cx)).unwrap();
    assert_eq!(merged, ">one\ntwo\nthree\n");
    assert_eq!(w.peer.text(&f).as_deref(), Some(merged.as_str()));
    assert_eq!(w.cx.update(|_, cx| buffer.sync(&shared, &merged, cx)), None);
    // A selection is published with its offsets.
    w.cx.update(|_, cx| shared.set_focus_at(f.clone(), 1, 4, cx));
    w.pump();
    let cursor = w.peer.cursors(&f).remove(0);
    assert_eq!((cursor.anchor, cursor.head), (1, 4));
    w.cx.update(|_, cx| buffer.close(&shared, cx));
}
