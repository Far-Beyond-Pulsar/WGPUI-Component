//! Shared projects end to end: several nodes over a simulated network, relayed
//! through an authority and peer to peer.

#![cfg(feature = "text")]

use std::collections::VecDeque;
use std::sync::Arc;

use collab::share::{Node, ShareEvent, To};
use collab::testkit::Rng;
use collab::{CollabDocument, DocumentRegistry, FieldRef, Lane, Merge, Mode, Policy, Value};

fn registry() -> Arc<DocumentRegistry> {
    let mut r = DocumentRegistry::default();
    r.register(CollabDocument::text("script", &["rs"]));
    r.register(
        CollabDocument::fields("material", &["mat"])
            .field("name", Policy::SHARED.merge(Merge::Text))
            .field("roughness", Policy::SHARED)
            .field("title", Policy::SHARED.mode(Mode::PresenceOnly)),
    );
    Arc::new(r)
}

fn script() -> FieldRef {
    FieldRef::text(registry().document_id("src/main.rs").unwrap())
}

fn material(field: &str) -> FieldRef {
    FieldRef::new(registry().document_id("art/rock.mat").unwrap(), field)
}

struct Packet {
    at: u64,
    from: usize,
    to: usize,
    lane: Lane,
    bytes: Vec<u8>,
}

struct Net {
    nodes: Vec<Node>,
    /// Node 0 relays; otherwise everyone talks to everyone.
    relayed: bool,
    wire: VecDeque<Packet>,
    now: u64,
    rng: Rng,
    delay: u64,
    loss: f64,
    up: Vec<bool>,
    events: Vec<Vec<ShareEvent>>,
    bytes_sent: usize,
}

impl Net {
    fn new(n: usize, relayed: bool, seed: u64) -> Self {
        let nodes = (0..n)
            .map(|i| Node::new(i as u32, format!("user{i}"), 0x100 * i as u32 + 1, relayed && i == 0, registry()))
            .collect();
        let mut net = Net {
            nodes,
            relayed,
            wire: VecDeque::new(),
            now: 1,
            rng: Rng::new(seed),
            delay: 20,
            loss: 0.0,
            up: vec![false; n],
            events: vec![Vec::new(); n],
            bytes_sent: 0,
        };
        for i in 0..n {
            net.join(i);
        }
        net.run(200);
        net
    }

    fn linked(&self, a: usize, b: usize) -> bool {
        a != b && (!self.relayed || a == 0 || b == 0)
    }

    fn join(&mut self, i: usize) {
        self.up[i] = true;
        for j in 0..self.nodes.len() {
            if self.up[j] && self.linked(i, j) {
                let (a, b) = (self.nodes[i].id(), self.nodes[j].id());
                self.nodes[i].add_peer(b, self.now);
                self.nodes[j].add_peer(a, self.now);
            }
        }
    }

    fn cut(&mut self, i: usize) {
        self.up[i] = false;
        self.wire.retain(|p| p.from != i && p.to != i);
        for j in 0..self.nodes.len() {
            if self.linked(i, j) {
                let (a, b) = (self.nodes[i].id(), self.nodes[j].id());
                self.nodes[i].remove_peer(b, self.now);
                self.nodes[j].remove_peer(a, self.now);
            }
        }
    }

    fn step(&mut self) {
        self.now += 1;
        for i in 0..self.nodes.len() {
            if self.now % 50 == 0 {
                self.nodes[i].tick(self.now);
            }
            for out in self.nodes[i].poll(self.now) {
                let targets: Vec<usize> = match out.to {
                    To::All => (0..self.nodes.len()).filter(|&j| self.linked(i, j) && self.up[j]).collect(),
                    To::Peer(p) => vec![p as usize],
                };
                for j in targets {
                    if !self.up[i] || !self.up[j] || (out.lane == Lane::Lossy && self.rng.chance(self.loss)) {
                        continue;
                    }
                    self.bytes_sent += out.bytes.len();
                    // Reordered on purpose, the reliable lane too: nothing may
                    // depend on order.
                    let at = self.now + 1 + self.rng.below(self.delay);
                    self.wire.push_back(Packet { at, from: i, to: j, lane: out.lane, bytes: out.bytes.clone() });
                }
            }
        }
        let now = self.now;
        let mut due = Vec::new();
        self.wire.retain_mut(|p| {
            if p.at <= now {
                due.push(Packet { at: p.at, from: p.from, to: p.to, lane: p.lane, bytes: std::mem::take(&mut p.bytes) });
                false
            } else {
                true
            }
        });
        for p in due {
            let from = self.nodes[p.from].id();
            self.nodes[p.to].receive(from, &p.bytes, now);
            if p.lane == Lane::Lossy && self.rng.chance(0.1) {
                self.nodes[p.to].receive(from, &p.bytes, now);
            }
        }
        for i in 0..self.nodes.len() {
            let events = self.nodes[i].take_events();
            self.events[i].extend(events);
        }
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms {
            self.step();
        }
    }

    fn texts(&self, field: &FieldRef) -> Vec<String> {
        self.nodes.iter().map(|n| n.text(field).unwrap_or_else(|| "<none>".into())).collect()
    }

    fn assert_same(&self, field: &FieldRef) -> String {
        let t = self.texts(field);
        for (i, x) in t.iter().enumerate() {
            if self.up[i] {
                assert_eq!(x, &t[0], "node {i} differs: {t:?}");
            }
        }
        t[0].clone()
    }

    fn open_all(&mut self, field: &FieldRef, content: &str) {
        for i in 0..self.nodes.len() {
            self.nodes[i].bind_text(field, content, self.now);
            self.run(100);
        }
        self.run(2_000);
    }
}

fn both(test: impl Fn(Net)) {
    for relayed in [true, false] {
        test(Net::new(3, relayed, 7 + relayed as u64));
    }
}

#[test]
fn a_file_opened_by_everyone_reads_the_same_once() {
    both(|mut net| {
        let f = script();
        net.open_all(&f, "fn main() {}\n");
        assert_eq!(net.assert_same(&f), "fn main() {}\n");
    });
}

#[test]
fn simultaneous_first_opens_merge_and_do_not_double() {
    both(|mut net| {
        let f = script();
        for n in &mut net.nodes {
            n.bind_text(&f, "same text", net.now);
        }
        net.run(3_000);
        assert_eq!(net.assert_same(&f), "same text");
    });
}

#[test]
fn a_late_joiner_gets_the_edited_text_not_its_own_copy() {
    both(|mut net| {
        let f = script();
        let now = net.now;
        net.nodes[1].bind_text(&f, "abc", now);
        net.run(2_000);
        assert!(net.nodes[1].edit(&f, 3, 0, " edited"));
        net.run(500);
        let now = net.now;
        net.nodes[2].bind_text(&f, "stale local copy", now);
        net.run(2_000);
        assert_eq!(net.nodes[2].text(&f).as_deref(), Some("abc edited"));
    });
}

#[test]
fn everyone_typing_at_once_converges_and_keeps_every_word() {
    for seed in 0..12u64 {
        let mut net = Net::new(3, seed % 2 == 0, seed);
        net.delay = 5 + seed * 7;
        net.loss = 0.2;
        let f = script();
        net.open_all(&f, "start\n");
        let mut words = Vec::new();
        for round in 0..40 {
            let i = net.rng.below(3) as usize;
            let word = format!("[{i}{round}é]");
            let text = net.nodes[i].text(&f).unwrap();
            let mut at = net.rng.below(text.len() as u64 + 1) as usize;
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            // Not inside someone's word, so every word stays whole.
            if let Some(open) = text[..at].rfind('[') {
                if !text[open..at].contains(']') {
                    at = open;
                }
            }
            assert!(net.nodes[i].edit(&f, at, 0, &word));
            words.push(word);
            let pause = net.rng.below(30);
            net.run(pause);
        }
        net.run(3_000);
        let text = net.assert_same(&f);
        let total: usize = words.iter().map(|w| w.len()).sum::<usize>() + "start\n".len();
        assert_eq!(text.len(), total, "seed {seed}: {text}");
    }
}

#[test]
fn an_offline_participant_catches_up_on_reconnect_both_ways() {
    both(|mut net| {
        let f = script();
        net.open_all(&f, "0");
        net.cut(2);
        net.run(100);
        assert!(net.nodes[2].edit(&f, 1, 0, "-offline"));
        assert!(net.nodes[1].edit(&f, 0, 0, "online-"));
        net.run(500);
        net.join(2);
        net.run(3_000);
        assert_eq!(net.assert_same(&f), "online-0-offline");
    });
}

#[test]
fn a_remote_edit_carries_the_callers_positions() {
    let mut net = Net::new(2, true, 1);
    let f = script();
    net.open_all(&f, "hello world");
    assert!(net.nodes[0].edit(&f, 0, 0, ">> "));
    net.delay = 1;
    let now = net.now;
    let out = net.nodes[0].poll(now);
    let update = out.iter().find(|o| o.lane == Lane::Reliable).expect("the update");
    net.nodes[1].receive_tracked(0, &update.bytes, now, &mut |_| vec![5, 0, 11]);
    let ev = net.nodes[1].take_events();
    assert!(
        ev.iter().any(|e| matches!(e, ShareEvent::Text { positions, .. } if *positions == vec![8, 0, 14])),
        "{ev:?}"
    );
}

#[test]
fn carets_and_selections_show_with_names_and_follow_the_text() {
    both(|mut net| {
        let f = script();
        net.open_all(&f, "hello world");
        net.nodes[1].set_focus(Some((f.clone(), 6, 11)));
        net.run(200);
        for i in [0, 2] {
            let c = net.nodes[i].cursors(&f);
            assert_eq!(c.len(), 1);
            assert_eq!((c[0].id, &*c[0].name, c[0].anchor, c[0].head), (1, "user1", 6, 11));
        }
        // Text inserted before the selection moves it without a new presence.
        assert!(net.nodes[0].edit(&f, 0, 0, "oh "));
        let c = net.nodes[0].cursors(&f);
        assert_eq!((c[0].anchor, c[0].head), (9, 14));
        net.nodes[1].set_focus(None);
        net.run(200);
        assert!(net.nodes[2].cursors(&f).is_empty());
    });
}

#[test]
fn who_has_a_file_open_is_known_and_goes_away_with_them() {
    both(|mut net| {
        let doc = registry().document_id("art/rock.mat").unwrap();
        net.nodes[1].open_document(doc.clone());
        net.nodes[2].open_document(doc.clone());
        net.run(200);
        let names: Vec<_> = net.nodes[0].peers_in(&doc).iter().map(|p| p.name.to_string()).collect();
        assert_eq!(names, ["user1", "user2"]);
        assert_eq!(net.nodes[2].peers_in(&doc).len(), 1);
        net.nodes[2].close_document(&doc);
        net.run(200);
        assert_eq!(net.nodes[0].peers_in(&doc).len(), 1);
        net.cut(1);
        net.run(200);
        assert!(net.nodes[0].peers_in(&doc).is_empty());
        assert!(net.nodes[0].open_files().is_empty());
    });
}

#[test]
fn values_settle_on_one_and_a_drag_is_paced() {
    both(|mut net| {
        let r = material("roughness");
        let now = net.now;
        assert!(net.nodes[1].set_value(&r, Value::Float(0.25), now));
        assert!(net.nodes[2].set_value(&r, Value::Float(0.75), now));
        net.run(500);
        let v: Vec<_> = net.nodes.iter().map(|n| n.value(&r).cloned()).collect();
        assert!(v.iter().all(|x| *x == v[0] && x.is_some()), "{v:?}");

        let before = net.bytes_sent;
        for i in 0..1_000 {
            let now = net.now;
            net.nodes[1].set_value(&r, Value::Float(i as f64), now);
            net.step();
        }
        net.run(500);
        assert_eq!(net.nodes[2].value(&r), Some(&Value::Float(999.0)));
        // One message per 16 ms per hop at most, not one per write.
        assert!(net.bytes_sent - before < 80 * 2 * 70 * 3, "{}", net.bytes_sent - before);
    });
}

#[test]
fn local_fields_never_leave_the_machine() {
    both(|mut net| {
        let secret = material("scroll_offset");
        let other = FieldRef::new(registry().document_id("notes.md").unwrap(), "text");
        net.run(3_000);
        let before = net.bytes_sent;
        let now = net.now;
        assert!(!net.nodes[1].set_value(&secret, Value::Float(3.0), now));
        assert!(net.nodes[1].bind_text(&other, "private", now).is_none());
        assert!(!net.nodes[1].edit(&other, 0, 0, "x"));
        net.nodes[1].set_focus(Some((secret.clone(), 0, 0)));
        assert!(net.nodes[1].focus().is_none());
        assert!(net.nodes[1].poll(net.now).is_empty());
        // Nothing but heartbeats.
        assert_eq!(net.bytes_sent, before);
    });
}

#[test]
fn a_presence_only_field_shows_focus_and_carries_no_value() {
    let mut net = Net::new(2, true, 3);
    let t = material("title");
    let now = net.now;
    assert!(!net.nodes[0].set_value(&t, Value::Str("x".into()), now));
    assert!(net.nodes[0].bind_text(&t, "x", now).is_none());
    net.nodes[0].set_focus(Some((t.clone(), 1, 1)));
    net.run(200);
    assert_eq!(net.nodes[1].cursors(&t).len(), 1);
}

#[test]
fn undo_takes_back_only_your_own_typing_everywhere() {
    both(|mut net| {
        let f = material("name");
        net.open_all(&f, "rock");
        assert!(net.nodes[1].edit(&f, 4, 0, " mossy"));
        net.run(300);
        assert!(net.nodes[2].edit(&f, 0, 0, "big "));
        net.run(300);
        assert!(net.nodes[1].undo(&f, false));
        net.run(300);
        assert_eq!(net.assert_same(&f), "big rock");
        assert!(net.nodes[1].undo(&f, true));
        net.run(300);
        assert_eq!(net.assert_same(&f), "big rock mossy");
    });
}

#[test]
fn a_field_nobody_has_open_is_forgotten_and_reseeds_from_the_file() {
    both(|mut net| {
        let f = script();
        net.open_all(&f, "v1");
        for n in &mut net.nodes {
            n.unbind_text(&f);
        }
        net.run(30_000);
        assert!(net.nodes.iter().all(|n| n.text(&f).is_none()));
        let now = net.now;
        net.nodes[1].bind_text(&f, "v2 from disk", now);
        net.run(2_000);
        assert_eq!(net.nodes[1].text(&f).as_deref(), Some("v2 from disk"));
    });
}

#[test]
fn alone_in_the_session_a_field_is_live_at_once_and_sends_nothing() {
    let mut n = Node::new(0, "me", 1, true, registry());
    assert_eq!(n.bind_text(&script(), "x", 0).as_deref(), Some("x"));
    assert!(n.edit(&script(), 1, 0, "y"));
    assert!(n.poll(100).is_empty());
}

#[test]
fn junk_from_a_peer_or_bytes_from_a_stranger_change_nothing() {
    let mut net = Net::new(2, true, 5);
    let f = script();
    net.open_all(&f, "safe");
    let mut rng = Rng::new(99);
    for len in 0..300 {
        let junk: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        net.nodes[0].receive(1, &junk, net.now);
        let mut tagged = junk;
        tagged.insert(0, (len % 6) as u8 + 1);
        net.nodes[0].receive(1, &tagged, net.now);
    }
    net.nodes[0].receive(42, &[1, 2, 3], net.now);
    net.run(200);
    assert_eq!(net.assert_same(&f), "safe");
}

#[test]
fn what_someone_is_doing_reaches_everyone_and_goes_when_they_close_the_file() {
    both(|mut net| {
        let doc = material("name").doc;
        for node in &mut net.nodes {
            node.open_document(doc.clone());
        }
        net.run(200);
        let last = net.nodes.len() - 1;
        net.nodes[last].set_activity(Some((doc.clone(), "dragging".into())));
        net.run(200);
        for node in &net.nodes[..last] {
            let seen = node.activities(&doc);
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].1, "dragging");
        }
        assert!(net.events[0].contains(&ShareEvent::Activity { doc: doc.clone() }));

        net.nodes[last].close_document(&doc);
        net.run(200);
        assert!(net.nodes[..last].iter().all(|n| n.activities(&doc).is_empty()));
    });
}
