//! Multi-user editing demo: three participants editing one scene object and
//! one text file, in one process, over a simulated network.
//!
//! Two sessions run side by side, the way an editor runs them: a *state*
//! session (the fields of one object) and a *text* session (a source file).
//! Every panel is one participant. Cut a participant's network, type, then
//! reconnect: their edits arrive. Turn on "Rough network" for delay, loss of
//! presence updates and reordering of unrelated messages. Put the cursor in a
//! field in one panel and watch the colored marker appear in the others.
//!
//! Fields demonstrate the policy axes (declared once on the state):
//!   name   realtime, merged last-write
//!   count  number with a range (try 5000: the authority refuses it)
//!   power  sent when you press Enter or leave the field (`on_commit`)
//!   slot   needs a lease: taken when you focus it, held by one user at a time
//!   secret Admin only: an Editor's edit is refused before it leaves
//!
//! Headless check (exits 0 on success, 1 on failure):
//!   cargo run -p ui --features collab --example collab_demo -- --selftest
//!
//! Run it:
//!   cargo run -p ui --features collab --example collab_demo

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::*;
use ui::button::Button;
use ui::collab::proto::text::TextDoc;
use ui::collab::proto::{
    Client, DocumentId, FieldKey, Host, HostConfig, Lane, Limits, ObjectId, OpenAuth, Replicated, Role, StateDoc,
};
use ui::collab::{CollabHub, HubEvent, Link, RemoteFieldMarker, TextHub};
use ui::input::{InputState, TextInput};
use ui::{h_flex, v_flex, ActiveTheme, Root, Sizable as _};

#[derive(Default, Clone, Debug, PartialEq, Replicated)]
struct Item {
    #[replicate(coalesce(30))]
    name: String,
    #[replicate(min = 0.0, max = 1000.0)]
    count: u32,
    #[replicate(on_commit)]
    power: u32,
    #[replicate(lease)]
    slot: u32,
    #[replicate(role = admin)]
    secret: String,
}
const NAME: u16 = 0;
const COUNT: u16 = 1;
const POWER: u16 = 2;
const SLOT: u16 = 3;
const SECRET: u16 = 4;
const FIELDS: [(&str, u16); 5] = [("name", NAME), ("count", COUNT), ("power", POWER), ("slot", SLOT), ("secret", SECRET)];

const USERS: [(&str, u32); 3] = [("Ana", 0xe5484d), ("Ben", 0x3e9cf5), ("Cy", 0x46a758)];

type Queue = Rc<RefCell<Vec<(Lane, Vec<u8>)>>>;
struct QueueLink(Queue);
impl Link for QueueLink {
    fn send(&mut self, lane: Lane, bytes: Vec<u8>) {
        self.0.borrow_mut().push((lane, bytes));
    }
}

fn state_doc() -> DocumentId {
    DocumentId::new("level", "demo/scene.level").unwrap()
}
fn text_doc() -> DocumentId {
    DocumentId::new("code", "demo/main.rs").unwrap()
}
fn schemas() -> Vec<(String, u64)> {
    vec![(Item::schema().name.to_string(), Item::schema().fingerprint())]
}

struct Flight {
    due: u64,
    session: usize,
    /// Which participant the bytes go to; `None` = the authority.
    to: Option<usize>,
    from: usize,
    bytes: Vec<u8>,
}

struct User {
    cut: bool,
    state_q: Queue,
    text_q: Queue,
    state: Entity<CollabHub>,
    text: Entity<TextHub>,
    inputs: Vec<(u16, Entity<InputState>)>,
    editor: Entity<InputState>,
    last_err: Option<String>,
}

struct Demo {
    hosts: [Host; 2],
    users: Vec<User>,
    flights: Vec<Flight>,
    now: u64,
    rough: bool,
    rng: u64,
    obj: Option<ObjectId>,
    clock: Rc<std::cell::Cell<u64>>,
    selftest: Option<SelfTest>,
    last_flight: [Vec<u64>; 2],
}

struct SelfTest {
    step: usize,
    next_at: u64,
    failed: Vec<String>,
}

impl Demo {
    fn new(selftest: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mk = |_: usize| Host::new(HostConfig::new(schemas()), Box::new(OpenAuth(Role::Editor)));
        let mut h0 = mk(0);
        h0.add_doc(state_doc(), StateDoc::new(vec![Item::schema()])).unwrap();
        let mut h1 = Host::new(HostConfig::new(vec![]), Box::new(OpenAuth(Role::Editor)));
        h1.add_doc(text_doc(), TextDoc::new(1 << 20)).unwrap();
        let clock: Rc<std::cell::Cell<u64>> = Rc::default();
        let mut users = Vec::new();
        for (i, (name, color)) in USERS.iter().enumerate() {
            let (sq, tq): (Queue, Queue) = (Rc::default(), Rc::default());
            let mut c0 = Client::new(*name, schemas(), Limits::default());
            c0.add_doc(state_doc(), StateDoc::new(vec![Item::schema()]));
            let mut c1 = Client::new(*name, vec![], Limits::default());
            c1.add_doc(text_doc(), TextDoc::new(1 << 20));
            let (ck0, ck1) = (clock.clone(), clock.clone());
            let state = cx.new(|_| CollabHub::new(c0, state_doc(), QueueLink(sq.clone()), *color).with_clock(move || ck0.get()));
            let text = cx.new(|_| TextHub::new(c1, text_doc(), QueueLink(tq.clone()), *color).with_clock(move || ck1.get()));
            let editor = cx.new(|cx| InputState::new(window, cx).multi_line().auto_grow(6, 12));
            text.update(cx, |t, cx| t.bind(&editor, window, cx));
            cx.subscribe(&state, move |this: &mut Demo, _, ev: &HubEvent, cx| {
                if let HubEvent::Refused { why, .. } = ev {
                    this.users[i].last_err = Some(format!("refused: {why}"));
                } else if let HubEvent::Rejected { reject } = ev {
                    this.users[i].last_err = Some(format!("authority said no: {reject}"));
                }
                cx.notify();
            })
            .detach();
            users.push(User { cut: false, state_q: sq, text_q: tq, state, text, inputs: Vec::new(), editor, last_err: None });
        }
        let mut d = Demo {
            hosts: [h0, h1],
            users,
            flights: Vec::new(),
            now: 0,
            rough: false,
            rng: 0x9E3779B97F4A7C15,
            obj: None,
            clock,
            selftest: selftest.then(|| SelfTest { step: 0, next_at: 600, failed: Vec::new() }),
            last_flight: [vec![0; 3], vec![0; 3]],
        };
        for i in 0..d.users.len() {
            d.connect_user(i, cx);
        }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            if this.update(cx, |d, cx| d.frame(16, cx)).is_err() {
                break;
            }
        })
        .detach();
        d
    }

    fn rand(&mut self, n: u64) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng % n.max(1)
    }

    fn conn(session: usize, user: usize) -> u64 {
        (session * 100 + user + 1) as u64
    }

    fn connect_user(&mut self, i: usize, cx: &mut Context<Self>) {
        self.users[i].cut = false;
        self.hosts[0].connect(Self::conn(0, i));
        self.hosts[1].connect(Self::conn(1, i));
        let (s, t) = (self.users[i].state.clone(), self.users[i].text.clone());
        s.update(cx, |h, cx| h.connect(cx));
        t.update(cx, |h, cx| h.connect(cx));
    }

    fn cut_user(&mut self, i: usize, cx: &mut Context<Self>) {
        self.users[i].cut = true;
        let (s, t) = (self.users[i].state.clone(), self.users[i].text.clone());
        s.update(cx, |h, cx| h.disconnect(cx));
        t.update(cx, |h, cx| h.disconnect(cx));
        let outs0 = self.hosts[0].disconnect(Self::conn(0, i), self.now);
        let outs1 = self.hosts[1].disconnect(Self::conn(1, i), self.now);
        self.route(0, outs0);
        self.route(1, outs1);
        self.flights.retain(|f| !(f.from == i || f.to == Some(i)));
        self.users[i].state_q.borrow_mut().clear();
        self.users[i].text_q.borrow_mut().clear();
    }

    fn enqueue(&mut self, session: usize, from: usize, to: Option<usize>, lane: Lane, bytes: Vec<u8>) {
        let who = to.unwrap_or(from);
        let (lo, hi, lossy_drop) = if self.rough { (20, 220, 15) } else { (4, 25, 0) };
        if lane == Lane::Lossy && self.rand(100) < lossy_drop {
            return;
        }
        let mut due = self.now + lo + self.rand(hi - lo);
        if lane == Lane::Reliable {
            // Reliable messages on one link stay in order.
            let last = &mut self.last_flight[session][who];
            due = due.max(*last);
            *last = due;
        }
        self.flights.push(Flight { due, session, to, from, bytes });
    }

    fn route(&mut self, session: usize, outs: Vec<ui::collab::proto::Out>) {
        for o in outs {
            let to = (o.conn % 100) as usize - 1;
            if self.users.get(to).is_some_and(|u| !u.cut) {
                self.enqueue(session, to, Some(to), o.lane, o.bytes);
            }
        }
    }

    fn frame(&mut self, dt: u64, cx: &mut Context<Self>) {
        self.now += dt;
        self.clock.set(self.now);
        // Collect what the hubs queued.
        for i in 0..self.users.len() {
            if self.users[i].cut {
                continue;
            }
            let sq: Vec<_> = self.users[i].state_q.borrow_mut().drain(..).collect();
            let tq: Vec<_> = self.users[i].text_q.borrow_mut().drain(..).collect();
            for (lane, b) in sq {
                self.enqueue(0, i, None, lane, b);
            }
            for (lane, b) in tq {
                self.enqueue(1, i, None, lane, b);
            }
        }
        // Deliver what is due.
        let now = self.now;
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.flights).into_iter().partition(|f| f.due <= now);
        self.flights = rest;
        let mut due = due;
        due.sort_by_key(|f| f.due);
        for f in due {
            match f.to {
                None => {
                    if self.users[f.from].cut {
                        continue;
                    }
                    let outs = self.hosts[f.session].recv(Self::conn(f.session, f.from), &f.bytes, now);
                    self.route(f.session, outs);
                }
                Some(u) => {
                    if self.users[u].cut {
                        continue;
                    }
                    if f.session == 0 {
                        let h = self.users[u].state.clone();
                        h.update(cx, |h, cx| h.receive(&f.bytes, cx));
                    } else {
                        let h = self.users[u].text.clone();
                        h.update(cx, |h, cx| h.receive(&f.bytes, cx));
                    }
                }
            }
        }
        for i in 0..self.users.len() {
            if self.users[i].cut {
                continue;
            }
            let (s, t) = (self.users[i].state.clone(), self.users[i].text.clone());
            s.update(cx, |h, cx| h.tick(cx));
            t.update(cx, |h, cx| h.tick(cx));
        }
        for (s, outs) in [(0, self.hosts[0].tick(now)), (1, self.hosts[1].tick(now))] {
            self.route(s, outs);
        }
        self.setup_objects(cx);
        self.run_selftest(cx);
        cx.notify();
    }

    /// The first live participant creates the object.
    fn setup_objects(&mut self, cx: &mut Context<Self>) {
        if self.obj.is_none() {
            let h = self.users[0].state.clone();
            if h.read(cx).status().live {
                let created = h.update(cx, |h, cx| h.create(&Item { name: "lamp".into(), count: 3, ..Default::default() }, cx));
                if let Ok(o) = created {
                    self.obj = Some(o);
                }
            }
        }
        // Inputs need a window: they are built and bound in `render`.
    }
}

impl Render for Demo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Build and bind each participant's inputs the first time they hold the object.
        if let Some(obj) = self.obj {
            for i in 0..self.users.len() {
                if !self.users[i].inputs.is_empty() || self.users[i].cut {
                    continue;
                }
                let hub = self.users[i].state.clone();
                if !hub.read(cx).document().contains(obj) {
                    continue;
                }
                let mut inputs = Vec::new();
                for (_, f) in FIELDS {
                    let input = cx.new(|cx| InputState::new(window, cx));
                    hub.update(cx, |h, cx| {
                        let _ = h.bind(&input, FieldKey { obj, field: f }, window, cx);
                    });
                    inputs.push((f, input));
                }
                self.users[i].inputs = inputs;
            }
        }
        let theme = cx.theme().clone();
        let weak = cx.entity().downgrade();
        let panels = (0..self.users.len()).map(|i| self.panel(i, &weak, window, cx)).collect::<Vec<_>>();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().child("Three participants, one scene object and one source file."))
                    .child({
                        let w = weak.clone();
                        Button::new("rough")
                            .label(if self.rough { "Rough network: on" } else { "Rough network: off" })
                            .small()
                            .on_click(move |_, _, cx| {
                                w.update(cx, |d, cx| {
                                    d.rough = !d.rough;
                                    cx.notify();
                                })
                                .ok();
                            })
                    }),
            )
            .child(h_flex().flex_1().gap_3().p_3().items_start().children(panels))
    }
}

impl Demo {
    fn panel(&mut self, i: usize, weak: &WeakEntity<Demo>, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (name, color) = USERS[i];
        let st = self.users[i].state.read(cx).status();
        let ts = self.users[i].text.read(cx).status();
        let pstats = self
            .users[i]
            .state
            .read(cx)
            .client()
            .doc::<StateDoc>(&state_doc())
            .map(|r| r.stats())
            .unwrap_or_default();
        let cut = self.users[i].cut;
        let mut col = v_flex()
            .flex_1()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(rgb(color))
            .rounded_md()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().size(px(10.)).rounded_full().bg(rgb(color)))
                    .child(div().font_weight(FontWeight::BOLD).child(name))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(if cut {
                        "network cut".to_string()
                    } else if st.live {
                        format!("live · {} pending · {} confirmed", st.pending, pstats.confirmed)
                    } else {
                        "connecting".to_string()
                    })),
            );
        if let Some(obj) = self.obj {
            for (idx, (label, field)) in FIELDS.iter().enumerate() {
                let Some((_, input)) = self.users[i].inputs.get(idx).cloned() else { continue };
                let key = FieldKey { obj, field: *field };
                col = col.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().w(px(56.)).text_sm().child(*label))
                        .child(div().flex_1().child(TextInput::new(&input).small()))
                        .child(RemoteFieldMarker::new(&self.users[i].state, key)),
                );
            }
        }
        if let Some(e) = &self.users[i].last_err {
            col = col.child(div().text_xs().text_color(theme.danger).child(e.clone()));
        }
        let w1 = weak.clone();
        let w2 = weak.clone();
        let w3 = weak.clone();
        let w4 = weak.clone();
        col.child(
            h_flex()
                .gap_1()
                .child(Button::new(("cut", i)).label(if cut { "Reconnect" } else { "Cut network" }).small().on_click(move |_, _, cx| {
                    w1.update(cx, |d, cx| {
                        if d.users[i].cut {
                            d.connect_user(i, cx);
                        } else {
                            d.cut_user(i, cx);
                        }
                    })
                    .ok();
                }))
                .child(Button::new(("undo", i)).label("Undo").small().on_click(move |_, _, cx| {
                    w2.update(cx, |d, cx| {
                        let h = d.users[i].state.clone();
                        h.update(cx, |h, cx| h.undo(cx));
                    })
                    .ok();
                }))
                .child(Button::new(("redo", i)).label("Redo").small().on_click(move |_, _, cx| {
                    w3.update(cx, |d, cx| {
                        let h = d.users[i].state.clone();
                        h.update(cx, |h, cx| h.redo(cx));
                    })
                    .ok();
                }))
                .child(Button::new(("clr", i)).label("Clear message").small().on_click(move |_, _, cx| {
                    w4.update(cx, |d, cx| {
                        d.users[i].last_err = None;
                        cx.notify();
                    })
                    .ok();
                })),
        )
        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
            "source file · {}{}",
            if ts.live { "live" } else { "offline" },
            if ts.pending > 0 { format!(" · {} pending", ts.pending) } else { String::new() }
        )))
        .child(TextInput::new(&self.users[i].editor).h(px(200.)))
    }
}

// ---- headless self test ---------------------------------------------------------

impl Demo {
    fn shown(&self, cx: &App, user: usize, field: u16) -> Option<String> {
        let idx = FIELDS.iter().position(|(_, f)| *f == field)?;
        self.users[user].inputs.get(idx).map(|(_, i)| i.read(cx).value().to_string())
    }

    fn type_in(&mut self, user: usize, field: u16, text: &str, cx: &mut Context<Self>) {
        let idx = FIELDS.iter().position(|(_, f)| *f == field).unwrap();
        let Some((_, input)) = self.users[user].inputs.get(idx).cloned() else { return };
        let text = text.to_string();
        cx.defer(move |cx| {
            let Some(w) = cx.windows().first().copied() else { return };
            let _ = w.update(cx, |_, window, cx| input.update(cx, |s, cx| s.set_value(text, window, cx)));
        });
    }

    fn expect(&mut self, ok: bool, what: &str) {
        if let Some(t) = &mut self.selftest {
            if !ok {
                t.failed.push(what.to_string());
            }
        }
        eprintln!("  [{}] {what}", if ok { "ok" } else { "FAIL" });
    }

    fn run_selftest(&mut self, cx: &mut Context<Self>) {
        let Some(t) = &self.selftest else { return };
        if self.now < t.next_at {
            return;
        }
        let step = t.step;
        let mut wait = 900;
        match step {
            0 => {
                let live = (0..3).all(|i| self.users[i].state.read(cx).status().live && self.users[i].text.read(cx).status().live);
                self.expect(live, "all three participants are live in both sessions");
                self.expect(self.obj.is_some() && (0..3).all(|i| !self.users[i].inputs.is_empty()), "everyone holds the object and has bound inputs");
                self.type_in(0, NAME, "desk lamp", cx);
            }
            1 => {
                let ok = (0..3).all(|i| self.shown(cx, i, NAME).as_deref() == Some("desk lamp"));
                self.expect(ok, "typing a name in Ana's panel shows in Ben's and Cy's");
                self.type_in(1, COUNT, "5000", cx);
            }
            2 => {
                let ok = (0..3).all(|i| self.shown(cx, i, COUNT).as_deref() == Some("3"));
                self.expect(ok, "an out-of-range count is refused and every panel keeps 3");
                self.type_in(2, SECRET, "let me in", cx);
            }
            3 => {
                let refused = self.users[2].last_err.is_some() && self.shown(cx, 2, SECRET).as_deref() == Some("");
                self.expect(refused, "an Editor's edit of an Admin-only field is refused and rolled back");
                self.cut_user(1, cx);
                self.type_in(1, NAME, "offline edit", cx);
            }
            4 => {
                let ok = self.shown(cx, 0, NAME).as_deref() == Some("desk lamp");
                self.expect(ok, "while Ben is cut, others do not see his edit");
                self.connect_user(1, cx);
                wait = 1500;
            }
            5 => {
                let ok = (0..3).all(|i| self.shown(cx, i, NAME).as_deref() == Some("offline edit"));
                self.expect(ok, "after Ben reconnects his edit reaches everyone");
                self.rough = true;
                let editors: Vec<_> = (0..3).map(|i| self.users[i].editor.clone()).collect();
                cx.defer(move |cx| {
                    let Some(w) = cx.windows().first().copied() else { return };
                    let _ = w.update(cx, |_, window, cx| {
                        editors[0].update(cx, |s, cx| s.set_value("fn main() {\n}\n", window, cx));
                    });
                });
                wait = 2500;
            }
            6 => {
                let a = self.users[0].editor.read(cx).value().to_string();
                self.expect((0..3).all(|i| self.users[i].editor.read(cx).value().as_ref() == a) && a.contains("fn main"), "the source text reaches everyone over the rough network");
                let editors: Vec<_> = (0..3).map(|i| self.users[i].editor.clone()).collect();
                cx.defer(move |cx| {
                    let Some(w) = cx.windows().first().copied() else { return };
                    let _ = w.update(cx, |_, window, cx| {
                        editors[0].update(cx, |s, cx| s.set_value("// ana\nfn main() {\n}\n", window, cx));
                        editors[2].update(cx, |s, cx| s.set_value("fn main() {\n    run();\n}\n", window, cx));
                    });
                });
                wait = 3500;
            }
            7 => {
                let a = self.users[0].editor.read(cx).value().to_string();
                let same = (0..3).all(|i| self.users[i].editor.read(cx).value().as_ref() == a);
                self.expect(same, "Ana and Cy typed at once; all three copies are identical");
                self.expect(a.contains("// ana") && a.contains("run();"), "both users' words survived the merge");
                let failed = self.selftest.as_ref().map(|t| t.failed.clone()).unwrap_or_default();
                if failed.is_empty() {
                    eprintln!("SELFTEST OK");
                    std::process::exit(0);
                }
                eprintln!("SELFTEST FAILED: {} check(s)", failed.len());
                std::process::exit(1);
            }
            _ => {}
        }
        if let Some(t) = &mut self.selftest {
            t.step += 1;
            t.next_at = self.now + wait;
            if self.now > 90_000 {
                eprintln!("SELFTEST FAILED: timed out at step {}", t.step);
                std::process::exit(1);
            }
        }
    }
}

fn main() {
    env_logger::init();
    let selftest = std::env::args().any(|a| a == "--selftest");
    Application::new().run(move |cx| {
        ui::init(cx);
        ui::Theme::change(ui::ThemeMode::Dark, None, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds { origin: Point::default(), size: size(px(1280.), px(760.)) })),
                titlebar: Some(TitlebarOptions { title: Some("Collaboration demo".into()), ..Default::default() }),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| Demo::new(selftest, window, cx));
                cx.new(|cx| Root::new(view.into(), window, cx))
            },
        )
        .unwrap();
        cx.activate(true);
    });
}
