//! Two participants, each with a hub and real inputs in its own window, and a
//! real authority between them, driven by an in-process network.

use std::cell::RefCell;
use std::rc::Rc;

use ::collab::{
    Client, DocumentId, FieldKey, Host, HostConfig, Lane, Limits, ObjectId, OpenAuth, Replicated, Role, StateDoc, Value,
};
use gpui::{AppContext, Entity, TestAppContext, WindowHandle};

use super::{CollabHub, HubEvent, Link};
use crate::input::{InputEvent, InputState};

#[derive(Default, Clone, Debug, PartialEq, Replicated)]
struct Item {
    #[replicate(coalesce(0))]
    name: String,
    #[replicate(min = 0.0, max = 1000.0)]
    count: u32,
    #[replicate]
    ratio: f64,
    #[replicate(lease)]
    slot: u32,
    #[replicate(on_commit)]
    power: u32,
    #[replicate(role = admin)]
    secret: String,
    #[replicate]
    rgb: [f32; 3],
}

const NAME: u16 = 0;
const COUNT: u16 = 1;
const RATIO: u16 = 2;
const SLOT: u16 = 3;
const POWER: u16 = 4;
const SECRET: u16 = 5;
const RGB: u16 = 6;

type Queue = Rc<RefCell<Vec<(Lane, Vec<u8>)>>>;

struct QueueLink(Queue);
impl Link for QueueLink {
    fn send(&mut self, lane: Lane, bytes: Vec<u8>) {
        self.0.borrow_mut().push((lane, bytes));
    }
}

fn doc_id() -> DocumentId {
    DocumentId::new("level", "maps/a.level").unwrap()
}

fn schemas() -> Vec<(String, u64)> {
    vec![(Item::schema().name.to_string(), Item::schema().fingerprint())]
}

struct User {
    conn: u64,
    out: Queue,
    window: WindowHandle<gpui::Empty>,
    hub: Entity<CollabHub>,
    events: Rc<RefCell<Vec<HubEvent>>>,
}

struct Net {
    host: Host,
    users: Vec<User>,
    now: u64,
    clock: Rc<std::cell::Cell<u64>>,
}

impl Net {
    fn new(cx: &mut TestAppContext, n: usize) -> Self {
        cx.update(|cx| crate::init(cx));
        let mut host = Host::new(HostConfig::new(schemas()), Box::new(OpenAuth(Role::Editor)));
        host.add_doc(doc_id(), StateDoc::new(vec![Item::schema()])).unwrap();
        let clock: Rc<std::cell::Cell<u64>> = Rc::default();
        let mut users = Vec::new();
        for i in 0..n {
            let out: Queue = Rc::default();
            let mut client = Client::new(format!("user{i}"), schemas(), Limits::default());
            client.add_doc(doc_id(), StateDoc::new(vec![Item::schema()]));
            let link = QueueLink(out.clone());
            let clock = clock.clone();
            let mut hub_slot = None;
            let window = cx.update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    hub_slot = Some(cx.new(|_| CollabHub::new(client, doc_id(), link, 0x10 + i as u32).with_clock(move || clock.get())));
                    cx.new(|_| gpui::Empty)
                })
                .unwrap()
            });
            let hub = hub_slot.unwrap();
            let events: Rc<RefCell<Vec<HubEvent>>> = Rc::default();
            let sink = events.clone();
            cx.update(|cx| {
                cx.subscribe(&hub, move |_, ev: &HubEvent, _| sink.borrow_mut().push(ev.clone())).detach();
            });
            users.push(User { conn: i as u64 + 1, out, window, hub, events });
        }
        let mut net = Net { host, users, now: 0, clock };
        for i in 0..n {
            net.host.connect(net.users[i].conn);
            let hub = net.users[i].hub.clone();
            cx.update(|cx| hub.update(cx, |h, cx| h.connect(cx)));
        }
        net.pump(cx);
        net
    }

    /// Move bytes until nothing is left to move.
    fn pump(&mut self, cx: &mut TestAppContext) {
        for _ in 0..200 {
            self.now += 10;
            self.clock.set(self.now);
            let mut moved = false;
            for i in 0..self.users.len() {
                let msgs: Vec<_> = self.users[i].out.borrow_mut().drain(..).collect();
                for (_, bytes) in msgs {
                    moved = true;
                    let outs = self.host.recv(self.users[i].conn, &bytes, self.now);
                    for o in outs {
                        let Some(j) = self.users.iter().position(|u| u.conn == o.conn) else { continue };
                        let hub = self.users[j].hub.clone();
                        cx.update(|cx| hub.update(cx, |h, cx| h.receive(&o.bytes, cx)));
                    }
                }
            }
            for i in 0..self.users.len() {
                let hub = self.users[i].hub.clone();
                cx.update(|cx| hub.update(cx, |h, cx| h.tick(cx)));
            }
            if !moved && self.users.iter().all(|u| u.out.borrow().is_empty()) {
                break;
            }
        }
    }

    /// A text input in user `i`'s window, bound to `key`.
    fn input(&self, cx: &mut TestAppContext, i: usize, key: FieldKey) -> Entity<InputState> {
        let hub = self.users[i].hub.clone();
        self.users[i]
            .window
            .update(cx, |_, window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx));
                hub.update(cx, |h, cx| {
                    let _ = h.bind(&input, key, window, cx);
                });
                input
            })
            .unwrap()
    }

    fn type_into(&self, cx: &mut TestAppContext, i: usize, input: &Entity<InputState>, text: &str) {
        let text = text.to_string();
        let input = input.clone();
        self.users[i]
            .window
            .update(cx, |_, window, cx| input.update(cx, |s, cx| s.set_value(text, window, cx)))
            .unwrap();
    }

    fn emit(&self, cx: &mut TestAppContext, input: &Entity<InputState>, ev: InputEvent) {
        cx.update(|cx| input.update(cx, |_, cx| cx.emit(ev)));
    }

    fn shown(&self, cx: &mut TestAppContext, input: &Entity<InputState>) -> String {
        cx.update(|cx| input.read(cx).value().to_string())
    }

    fn create(&self, cx: &mut TestAppContext, i: usize, item: &Item) -> ObjectId {
        let hub = self.users[i].hub.clone();
        cx.update(|cx| hub.update(cx, |h, cx| h.create(item, cx))).expect("create")
    }

    fn value(&self, cx: &mut TestAppContext, i: usize, obj: ObjectId, f: u16) -> Option<Value> {
        let hub = self.users[i].hub.clone();
        cx.update(|cx| hub.read(cx).document().field(obj, f).cloned())
    }

    fn events(&self, i: usize) -> Vec<HubEvent> {
        self.users[i].events.borrow().clone()
    }
}

fn key(obj: ObjectId, field: u16) -> FieldKey {
    FieldKey { obj, field }
}

#[gpui::test]
fn typing_in_one_input_shows_in_the_others(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item { name: "start".into(), ..Default::default() });
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, NAME));
    let b = net.input(cx, 1, key(obj, NAME));
    assert_eq!(net.shown(cx, &b), "start");
    net.type_into(cx, 0, &a, "hello");
    net.pump(cx);
    assert_eq!(net.shown(cx, &b), "hello");
    assert_eq!(net.value(cx, 1, obj, NAME), Some(Value::Str("hello".into())));
    assert_eq!(net.value(cx, 0, obj, NAME), Some(Value::Str("hello".into())));
}

#[gpui::test]
fn a_remote_update_is_not_echoed_back(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, NAME));
    let _b = net.input(cx, 1, key(obj, NAME));
    net.type_into(cx, 0, &a, "once");
    net.pump(cx);
    let accepted = net.host.metrics().accepted;
    // Many more rounds: nothing may bounce.
    for _ in 0..5 {
        net.pump(cx);
    }
    assert_eq!(net.host.metrics().accepted, accepted, "an applied remote value must not be sent again");
}

#[gpui::test]
fn the_local_edit_applies_before_the_authority_answers(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, NAME));
    net.type_into(cx, 0, &a, "now");
    // No pump: the author's own document already holds it, and it is pending.
    assert_eq!(net.value(cx, 0, obj, NAME), Some(Value::Str("now".into())));
    let hub = net.users[0].hub.clone();
    assert!(cx.update(|cx| hub.read(cx).status().pending) >= 1);
    net.pump(cx);
    assert_eq!(cx.update(|cx| hub.read(cx).status().pending), 0);
}

#[gpui::test]
fn numbers_parse_and_half_typed_numbers_send_nothing(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, RATIO));
    let b = net.input(cx, 1, key(obj, RATIO));
    net.type_into(cx, 0, &a, "1.");
    net.pump(cx);
    assert_eq!(net.value(cx, 1, obj, RATIO), Some(Value::Float(1.0)));
    assert_eq!(net.shown(cx, &a), "1.", "the half-typed text must survive the round trip");
    assert_eq!(net.shown(cx, &b), "1");
    let accepted = net.host.metrics().accepted;
    net.type_into(cx, 0, &a, "-");
    net.type_into(cx, 0, &a, "abc");
    net.pump(cx);
    assert_eq!(net.host.metrics().accepted, accepted, "unparsable text must send nothing");
    assert_eq!(net.value(cx, 1, obj, RATIO), Some(Value::Float(1.0)));
}

#[gpui::test]
fn an_out_of_range_edit_is_rolled_back_and_reported(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item { count: 5, ..Default::default() });
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, COUNT));
    net.type_into(cx, 0, &a, "5000");
    net.pump(cx);
    assert_eq!(net.value(cx, 0, obj, COUNT), Some(Value::UInt(5)));
    assert_eq!(net.shown(cx, &a), "5", "the input must show the value the authority kept");
    assert!(net.events(0).iter().any(|e| matches!(e, HubEvent::Refused { .. } | HubEvent::Rejected { .. })));
    assert_eq!(net.value(cx, 1, obj, COUNT), Some(Value::UInt(5)));
}

#[gpui::test]
fn a_field_above_the_role_is_refused_before_it_leaves(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, SECRET));
    let accepted = net.host.metrics().accepted;
    net.type_into(cx, 0, &a, "let me in");
    net.pump(cx);
    assert_eq!(net.host.metrics().accepted, accepted);
    assert_eq!(net.shown(cx, &a), "");
    assert!(net.events(0).iter().any(|e| matches!(e, HubEvent::Refused { .. })));
}

#[gpui::test]
fn a_lease_field_is_taken_on_focus_and_blocks_the_other_user(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let k = key(obj, SLOT);
    let a = net.input(cx, 0, k);
    let b = net.input(cx, 1, k);
    net.emit(cx, &a, InputEvent::Focus);
    net.pump(cx);
    let pa = cx.update(|cx| net.users[0].hub.read(cx).client().participant()).unwrap();
    assert_eq!(cx.update(|cx| net.users[1].hub.read(cx).lease_holder(k)), Some(pa));
    // B tries to type while A holds it.
    net.emit(cx, &b, InputEvent::Focus);
    net.type_into(cx, 1, &b, "9");
    net.pump(cx);
    assert_eq!(net.value(cx, 0, obj, SLOT), Some(Value::UInt(0)));
    assert_eq!(net.shown(cx, &b), "0");
    // A types, then leaves; B may now edit.
    net.type_into(cx, 0, &a, "4");
    net.pump(cx);
    assert_eq!(net.value(cx, 1, obj, SLOT), Some(Value::UInt(4)));
    net.emit(cx, &a, InputEvent::Blur);
    net.pump(cx);
    assert_eq!(cx.update(|cx| net.users[1].hub.read(cx).lease_holder(k)), None);
    net.emit(cx, &b, InputEvent::Focus);
    net.pump(cx);
    net.type_into(cx, 1, &b, "7");
    net.pump(cx);
    assert_eq!(net.value(cx, 0, obj, SLOT), Some(Value::UInt(7)));
}

#[gpui::test]
fn focus_shows_the_other_user_as_a_colored_marker(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let k = key(obj, NAME);
    let a = net.input(cx, 0, k);
    let _b = net.input(cx, 1, k);
    net.emit(cx, &a, InputEvent::Focus);
    net.pump(cx);
    let peers = cx.update(|cx| net.users[1].hub.read(cx).peers_on(k));
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].1, 0x10);
    // The editor does not list itself.
    assert!(cx.update(|cx| net.users[0].hub.read(cx).peers_on(k)).is_empty());
    net.emit(cx, &a, InputEvent::Blur);
    net.pump(cx);
    assert!(cx.update(|cx| net.users[1].hub.read(cx).peers_on(k)).is_empty());
}

#[gpui::test]
fn an_on_commit_field_is_sent_when_the_user_commits(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let k = key(obj, POWER);
    let a = net.input(cx, 0, k);
    let _b = net.input(cx, 1, k);
    net.type_into(cx, 0, &a, "3");
    net.type_into(cx, 0, &a, "30");
    net.type_into(cx, 0, &a, "300");
    net.pump(cx);
    assert_eq!(net.value(cx, 1, obj, POWER), Some(Value::UInt(0)), "a held field is not sent mid-drag");
    assert_eq!(net.value(cx, 0, obj, POWER), Some(Value::UInt(300)), "the author sees it at once");
    net.emit(cx, &a, InputEvent::PressEnter { secondary: false });
    net.pump(cx);
    assert_eq!(net.value(cx, 1, obj, POWER), Some(Value::UInt(300)));
}

#[gpui::test]
fn a_blur_commits_too(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let k = key(obj, POWER);
    let a = net.input(cx, 0, k);
    net.emit(cx, &a, InputEvent::Focus);
    net.type_into(cx, 0, &a, "12");
    net.emit(cx, &a, InputEvent::Blur);
    net.pump(cx);
    assert_eq!(net.value(cx, 1, obj, POWER), Some(Value::UInt(12)));
}

#[gpui::test]
fn only_scalar_fields_bind_to_a_text_input(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 1);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let hub = net.users[0].hub.clone();
    let result = net.users[0]
        .window
        .update(cx, |_, window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            hub.update(cx, |h, cx| h.bind(&input, key(obj, RGB), window, cx))
        })
        .unwrap();
    assert!(result.is_err());
    let missing = net.users[0]
        .window
        .update(cx, |_, window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            hub.update(cx, |h, cx| h.bind(&input, key(ObjectId { owner: 9, n: 9 }, NAME), window, cx))
        })
        .unwrap();
    assert!(missing.is_err());
}

#[gpui::test]
fn edits_made_while_disconnected_arrive_after_reconnecting(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, NAME));
    let b = net.input(cx, 1, key(obj, NAME));
    // Cut user 0.
    let hub = net.users[0].hub.clone();
    cx.update(|cx| hub.update(cx, |h, cx| h.disconnect(cx)));
    let conn = net.users[0].conn;
    net.host.disconnect(conn, net.now);
    net.users[0].out.borrow_mut().clear();
    net.type_into(cx, 0, &a, "offline");
    net.pump(cx);
    assert_eq!(net.shown(cx, &b), "");
    net.host.connect(conn);
    cx.update(|cx| hub.update(cx, |h, cx| h.connect(cx)));
    net.pump(cx);
    assert_eq!(net.shown(cx, &b), "offline");
    assert_eq!(net.value(cx, 0, obj, NAME), Some(Value::Str("offline".into())));
}

#[gpui::test]
fn two_users_editing_different_fields_both_land(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let a = net.input(cx, 0, key(obj, NAME));
    let b = net.input(cx, 1, key(obj, COUNT));
    net.type_into(cx, 0, &a, "left");
    net.type_into(cx, 1, &b, "42");
    net.pump(cx);
    assert_eq!(net.value(cx, 0, obj, COUNT), Some(Value::UInt(42)));
    assert_eq!(net.value(cx, 1, obj, NAME), Some(Value::Str("left".into())));
}

#[gpui::test]
fn two_users_on_the_same_field_end_on_one_value(cx: &mut TestAppContext) {
    let mut net = Net::new(cx, 2);
    let obj = net.create(cx, 0, &Item::default());
    net.pump(cx);
    let k = key(obj, NAME);
    let a = net.input(cx, 0, k);
    let b = net.input(cx, 1, k);
    net.type_into(cx, 0, &a, "from a");
    net.type_into(cx, 1, &b, "from b");
    net.pump(cx);
    let va = net.value(cx, 0, obj, NAME);
    assert_eq!(va, net.value(cx, 1, obj, NAME));
    let shown = net.shown(cx, &a);
    assert_eq!(shown, net.shown(cx, &b));
    assert_eq!(Some(Value::Str(shown)), va);
}

// ---- text documents ----------------------------------------------------------

mod text {
    use super::*;
    use crate::collab::text::splice;
    use crate::collab::TextHub;
    use ::collab::text::TextDoc;

    #[test]
    fn splice_is_the_minimal_replacement() {
        assert_eq!(splice("hello", "hello"), (5, 0, ""));
        assert_eq!(splice("hello", "help"), (3, 2, "p"));
        assert_eq!(splice("", "abc"), (0, 0, "abc"));
        assert_eq!(splice("abc", ""), (0, 3, ""));
        assert_eq!(splice("abcabc", "abcXabc"), (3, 0, "X"));
        assert_eq!(splice("héllo", "héllo!"), (6, 0, "!"));
        // Repeated characters: any valid splice is fine, but it must reproduce `new`.
        for (o, n) in [("aaaa", "aaa"), ("abab", "ababab"), ("✓✓", "✓"), ("é", "e"), ("xéy", "xéçy")] {
            let (at, del, ins) = splice(o, n);
            assert_eq!(format!("{}{}{}", &o[..at], ins, &o[at + del..]), n, "{o} -> {n}");
        }
    }

    fn tdoc() -> DocumentId {
        DocumentId::new("code", "src/lib.rs").unwrap()
    }

    struct TUser {
        conn: u64,
        out: Queue,
        window: WindowHandle<gpui::Empty>,
        hub: Entity<TextHub>,
        input: Entity<InputState>,
    }

    struct TNet {
        host: Host,
        users: Vec<TUser>,
        now: u64,
        clock: Rc<std::cell::Cell<u64>>,
    }

    impl TNet {
        fn new(cx: &mut TestAppContext, n: usize) -> Self {
            cx.update(|cx| crate::init(cx));
            let mut host = Host::new(HostConfig::new(vec![]), Box::new(OpenAuth(Role::Editor)));
            host.add_doc(tdoc(), TextDoc::new(1 << 20)).unwrap();
            let clock: Rc<std::cell::Cell<u64>> = Rc::default();
            let mut users = Vec::new();
            for i in 0..n {
                let out: Queue = Rc::default();
                let mut client = Client::new(format!("u{i}"), vec![], Limits::default());
                client.add_doc(tdoc(), TextDoc::new(1 << 20));
                let link = QueueLink(out.clone());
                let clk = clock.clone();
                let mut slot = None;
                let window = cx.update(|cx| {
                    cx.open_window(Default::default(), |window, cx| {
                        let hub = cx.new(|_| TextHub::new(client, tdoc(), link, 0x20 + i as u32).with_clock(move || clk.get()));
                        let input = cx.new(|cx| InputState::new(window, cx).multi_line());
                        hub.update(cx, |h, cx| h.bind(&input, window, cx));
                        slot = Some((hub, input));
                        cx.new(|_| gpui::Empty)
                    })
                    .unwrap()
                });
                let (hub, input) = slot.unwrap();
                users.push(TUser { conn: i as u64 + 1, out, window, hub, input });
            }
            let mut net = TNet { host, users, now: 0, clock };
            for i in 0..n {
                net.host.connect(net.users[i].conn);
                let hub = net.users[i].hub.clone();
                cx.update(|cx| hub.update(cx, |h, cx| h.connect(cx)));
            }
            net.pump(cx);
            net
        }

        fn pump(&mut self, cx: &mut TestAppContext) {
            for _ in 0..200 {
                self.now += 10;
                self.clock.set(self.now);
                let mut moved = false;
                for i in 0..self.users.len() {
                    let msgs: Vec<_> = self.users[i].out.borrow_mut().drain(..).collect();
                    for (_, bytes) in msgs {
                        moved = true;
                        for o in self.host.recv(self.users[i].conn, &bytes, self.now) {
                            let Some(j) = self.users.iter().position(|u| u.conn == o.conn) else { continue };
                            let hub = self.users[j].hub.clone();
                            cx.update(|cx| hub.update(cx, |h, cx| h.receive(&o.bytes, cx)));
                        }
                    }
                }
                for u in &self.users {
                    let hub = u.hub.clone();
                    cx.update(|cx| hub.update(cx, |h, cx| h.tick(cx)));
                }
                if !moved && self.users.iter().all(|u| u.out.borrow().is_empty()) {
                    break;
                }
            }
        }

        fn type_all(&self, cx: &mut TestAppContext, i: usize, text: &str) {
            let (input, text) = (self.users[i].input.clone(), text.to_string());
            self.users[i].window.update(cx, |_, window, cx| input.update(cx, |s, cx| s.set_value(text, window, cx))).unwrap();
        }

        fn shown(&self, cx: &mut TestAppContext, i: usize) -> String {
            let input = self.users[i].input.clone();
            cx.update(|cx| input.read(cx).value().to_string())
        }

        fn cursor(&self, cx: &mut TestAppContext, i: usize) -> usize {
            let input = self.users[i].input.clone();
            cx.update(|cx| input.read(cx).cursor())
        }
    }

    #[gpui::test]
    fn typing_in_an_editor_shows_in_the_other(cx: &mut TestAppContext) {
        let mut net = TNet::new(cx, 2);
        net.type_all(cx, 0, "fn main() {}");
        net.pump(cx);
        assert_eq!(net.shown(cx, 1), "fn main() {}");
        let hub = net.users[1].hub.clone();
        assert_eq!(cx.update(|cx| hub.read(cx).text()), "fn main() {}");
    }

    #[gpui::test]
    fn two_editors_typing_at_once_keep_both(cx: &mut TestAppContext) {
        let mut net = TNet::new(cx, 2);
        net.type_all(cx, 0, "let x = 1;");
        net.pump(cx);
        net.type_all(cx, 0, "let xa = 1;");
        net.type_all(cx, 1, "let x = 1; // note");
        net.pump(cx);
        let (a, b) = (net.shown(cx, 0), net.shown(cx, 1));
        assert_eq!(a, b);
        assert!(a.contains("xa") && a.contains("// note"), "{a}");
    }

    #[gpui::test]
    fn the_caret_stays_on_its_character_when_someone_types_before_it(cx: &mut TestAppContext) {
        let mut net = TNet::new(cx, 2);
        net.type_all(cx, 0, "hello world");
        net.pump(cx);
        // User 1's caret sits at the end of "hello".
        let input = net.users[1].input.clone();
        cx.update(|cx| input.update(cx, |i, cx| i.set_cursor_offset(5, cx)));
        assert_eq!(net.cursor(cx, 1), 5);
        // User 0 types ">> " at the start.
        net.type_all(cx, 0, ">> hello world");
        net.pump(cx);
        assert_eq!(net.shown(cx, 1), ">> hello world");
        assert_eq!(net.cursor(cx, 1), 8, "the caret must follow the text it was on");
    }

    #[gpui::test]
    fn the_other_users_selection_reaches_a_hub_bound_input_as_it_moves(cx: &mut TestAppContext) {
        let mut net = TNet::new(cx, 2);
        net.type_all(cx, 0, "hello world");
        net.pump(cx);
        let (mine, theirs) = (net.users[0].input.clone(), net.users[1].input.clone());
        cx.update(|cx| mine.update(cx, |_, cx| cx.emit(crate::input::InputEvent::Focus)));
        cx.update(|cx| mine.update(cx, |i, cx| i.set_cursor_offset(5, cx)));
        net.pump(cx);
        let seen = cx.update(|cx| theirs.read(cx).test_remote_peers());
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!((seen[0].anchor, seen[0].head), (5, 5));
        cx.update(|cx| mine.update(cx, |_, cx| cx.emit(crate::input::InputEvent::Blur)));
        net.pump(cx);
        assert!(cx.update(|cx| theirs.read(cx).test_remote_peers()).is_empty());
    }

    #[gpui::test]
    fn deleting_all_text_and_retyping_converges(cx: &mut TestAppContext) {
        let mut net = TNet::new(cx, 2);
        net.type_all(cx, 0, "one two three");
        net.pump(cx);
        net.type_all(cx, 1, "");
        net.pump(cx);
        assert_eq!(net.shown(cx, 0), "");
        net.type_all(cx, 0, "fresh");
        net.pump(cx);
        assert_eq!(net.shown(cx, 1), "fresh");
    }
}
