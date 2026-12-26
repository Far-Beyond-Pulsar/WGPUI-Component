//! A deterministic network and session simulator. A seed fixes every delay,
//! drop and reorder, so a failing run replays exactly. Used by this crate's
//! tests and by the example app's self-test.

use crate::client::{Client, ClientEvent};
use crate::host::{ConnId, Host};
use crate::ids::DocumentId;
use crate::protocol::Lane;
use crate::statedoc::StateDoc;
use std::collections::VecDeque;

/// xorshift64*: small, fast, reproducible.
#[derive(Clone, Debug)]
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// A number in `0..n` (`n > 0`).
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub fn chance(&mut self, p: f64) -> bool {
        ((self.next() >> 11) as f64 / (1u64 << 53) as f64) < p
    }
}

/// Network conditions.
#[derive(Clone, Copy, Debug)]
pub struct NetCfg {
    /// One-way delay range, milliseconds.
    pub min_delay: u64,
    pub max_delay: u64,
    /// Probability a lossy-lane message is dropped.
    pub drop_lossy: f64,
    /// Probability a lossy-lane message is delivered twice.
    pub dup_lossy: f64,
}

impl Default for NetCfg {
    fn default() -> Self {
        NetCfg { min_delay: 5, max_delay: 40, drop_lossy: 0.2, dup_lossy: 0.1 }
    }
}

struct Msg {
    at: u64,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Dir {
    reliable: VecDeque<Msg>,
    lossy: Vec<Msg>,
    last_reliable: u64,
}

impl Dir {
    fn clear(&mut self) {
        self.reliable.clear();
        self.lossy.clear();
        self.last_reliable = 0;
    }
    fn in_flight(&self) -> usize {
        self.reliable.len() + self.lossy.len()
    }
}

pub struct SimClient {
    pub client: Client,
    conn: ConnId,
    up: bool,
    to_host: Dir,
    to_client: Dir,
}

impl SimClient {
    pub fn is_up(&self) -> bool {
        self.up
    }
}

/// A host and its clients over a simulated network.
pub struct Sim {
    pub host: Host,
    pub clients: Vec<SimClient>,
    pub now: u64,
    pub cfg: NetCfg,
    pub rng: Rng,
    next_conn: ConnId,
    pub events: Vec<(usize, ClientEvent)>,
}

impl Sim {
    pub fn new(host: Host, seed: u64, cfg: NetCfg) -> Self {
        Sim { host, clients: Vec::new(), now: 1, cfg, rng: Rng::new(seed), next_conn: 1, events: Vec::new() }
    }

    /// Add a client (not yet connected). Returns its index.
    pub fn add_client(&mut self, client: Client) -> usize {
        let conn = self.next_conn;
        self.next_conn += 1;
        self.clients.push(SimClient { client, conn, up: false, to_host: Dir::default(), to_client: Dir::default() });
        self.clients.len() - 1
    }

    fn delay(&mut self) -> u64 {
        let c = self.cfg;
        c.min_delay + self.rng.below(c.max_delay - c.min_delay + 1)
    }

    fn send_to_host(&mut self, i: usize, lane: Lane, bytes: Vec<u8>) {
        if !self.clients[i].up {
            return;
        }
        let d = self.delay();
        let cfg = self.cfg;
        let now = self.now;
        match lane {
            Lane::Reliable => {
                let dir = &mut self.clients[i].to_host;
                let at = (now + d).max(dir.last_reliable);
                dir.last_reliable = at;
                dir.reliable.push_back(Msg { at, bytes });
            }
            Lane::Lossy => {
                if self.rng.chance(cfg.drop_lossy) {
                    return;
                }
                let dup = self.rng.chance(cfg.dup_lossy);
                let d2 = self.delay();
                let dir = &mut self.clients[i].to_host;
                if dup {
                    dir.lossy.push(Msg { at: now + d2, bytes: bytes.clone() });
                }
                dir.lossy.push(Msg { at: now + d, bytes });
            }
        }
    }

    fn send_to_client(&mut self, i: usize, lane: Lane, bytes: Vec<u8>) {
        if !self.clients[i].up {
            return;
        }
        let d = self.delay();
        let cfg = self.cfg;
        let now = self.now;
        match lane {
            Lane::Reliable => {
                let dir = &mut self.clients[i].to_client;
                let at = (now + d).max(dir.last_reliable);
                dir.last_reliable = at;
                dir.reliable.push_back(Msg { at, bytes });
            }
            Lane::Lossy => {
                if self.rng.chance(cfg.drop_lossy) {
                    return;
                }
                let dup = self.rng.chance(cfg.dup_lossy);
                let d2 = self.delay();
                let dir = &mut self.clients[i].to_client;
                if dup {
                    dir.lossy.push(Msg { at: now + d2, bytes: bytes.clone() });
                }
                dir.lossy.push(Msg { at: now + d, bytes });
            }
        }
    }

    fn route_host_outs(&mut self, outs: Vec<crate::host::Out>) {
        for o in outs {
            if let Some(i) = self.clients.iter().position(|c| c.conn == o.conn) {
                self.send_to_client(i, o.lane, o.bytes);
            }
        }
    }

    /// Connect client `i` (a fresh transport connection each time).
    pub fn connect(&mut self, i: usize) {
        let conn = self.next_conn;
        self.next_conn += 1;
        let c = &mut self.clients[i];
        c.conn = conn;
        c.up = true;
        c.to_host.clear();
        c.to_client.clear();
        self.host.connect(conn);
        let first = self.clients[i].client.connect();
        for (lane, b) in first {
            self.send_to_host(i, lane, b);
        }
    }

    /// Cut client `i`'s connection; in-flight messages are lost.
    pub fn disconnect(&mut self, i: usize) {
        if !self.clients[i].up {
            return;
        }
        let conn = self.clients[i].conn;
        self.clients[i].up = false;
        self.clients[i].to_host.clear();
        self.clients[i].to_client.clear();
        self.clients[i].client.disconnect();
        let outs = self.host.disconnect(conn, self.now);
        self.route_host_outs(outs);
    }

    fn deliver_due(&mut self) {
        for i in 0..self.clients.len() {
            // To the host.
            loop {
                let now = self.now;
                let dir = &mut self.clients[i].to_host;
                let msg = if dir.reliable.front().is_some_and(|m| m.at <= now) {
                    dir.reliable.pop_front()
                } else if let Some(p) = dir.lossy.iter().position(|m| m.at <= now) {
                    Some(dir.lossy.remove(p))
                } else {
                    None
                };
                let Some(m) = msg else { break };
                let conn = self.clients[i].conn;
                let outs = self.host.recv(conn, &m.bytes, self.now);
                self.route_host_outs(outs);
            }
            // To the client.
            loop {
                let now = self.now;
                let dir = &mut self.clients[i].to_client;
                let msg = if dir.reliable.front().is_some_and(|m| m.at <= now) {
                    dir.reliable.pop_front()
                } else if let Some(p) = dir.lossy.iter().position(|m| m.at <= now) {
                    Some(dir.lossy.remove(p))
                } else {
                    None
                };
                let Some(m) = msg else { break };
                self.clients[i].client.recv(&m.bytes, self.now);
            }
        }
    }

    fn pump_clients(&mut self) {
        for i in 0..self.clients.len() {
            self.clients[i].client.tick(self.now);
            let frames = self.clients[i].client.poll(self.now);
            for (lane, b) in frames {
                self.send_to_host(i, lane, b);
            }
            for e in self.clients[i].client.take_events() {
                self.events.push((i, e));
            }
        }
    }

    /// Advance one millisecond.
    pub fn step(&mut self) {
        self.now += 1;
        self.deliver_due();
        let outs = self.host.tick(self.now);
        self.route_host_outs(outs);
        self.pump_clients();
    }

    pub fn run(&mut self, ms: u64) {
        for _ in 0..ms {
            self.step();
        }
    }

    /// True when nothing is in flight and no client has anything to send.
    pub fn quiet(&self) -> bool {
        self.clients.iter().all(|c| c.to_host.in_flight() == 0 && c.to_client.in_flight() == 0)
    }

    /// Step until the network drains and stays drained for `settle` ms.
    pub fn run_until_quiet(&mut self, max_ms: u64) -> bool {
        let mut still = 0;
        for _ in 0..max_ms {
            self.step();
            if self.quiet() {
                still += 1;
                if still > self.cfg.max_delay + 50 {
                    return true;
                }
            } else {
                still = 0;
            }
        }
        false
    }

    /// Every connected client's view of `doc` equals the host's, with nothing
    /// pending. Returns a description of the first difference.
    pub fn check_converged(&self, doc: &DocumentId) -> Result<(), String> {
        let (seq, hash) = self.host.doc_state(doc).ok_or("host has no such document")?;
        for (i, c) in self.clients.iter().enumerate() {
            if !c.up {
                continue;
            }
            let r = c.client.doc::<StateDoc>(doc).ok_or_else(|| format!("client {i} has no {doc}"))?;
            if r.pending_len() != 0 {
                return Err(format!("client {i} still has {} pending", r.pending_len()));
            }
            if r.applied_seq() != seq {
                return Err(format!("client {i} applied {} but host is at {seq}", r.applied_seq()));
            }
            use crate::doc::DocumentAdapter;
            if r.doc().digest() != hash {
                return Err(format!("client {i} digest differs at seq {seq}"));
            }
        }
        Ok(())
    }
}
