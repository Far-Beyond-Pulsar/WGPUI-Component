//! The participant side of a session: one connection, many documents, each a
//! [`DocReplica`]. Sans-IO like the host: feed it received bytes and a clock,
//! send what `poll` returns.

use crate::codec::DecodeError;
use crate::doc::{Actor, DocumentAdapter};
use crate::ids::{DocumentId, ParticipantId};
use crate::limits::Limits;
use crate::protocol::{Frame, Lane, RefuseReason, VERSION};
use crate::replica::{DocEvent, DocReplica};
use crate::schema::Role;
use std::any::Any;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    Connected { participant: u32, role: Role, term: u64 },
    Refused { reason: RefuseReason, detail: u32 },
    Disconnected,
    RoleChanged(Role),
    /// The authority has no such document, or removed us from it.
    DocUnavailable(DocumentId),
    ProtocolError(DecodeError),
    /// The answer to a [`Client::ping`], with the timestamp it carried.
    Pong(u64),
    Doc(DocumentId, DocEvent),
}

trait ErasedReplica: Send {
    fn on_welcome(&mut self, me: Actor, term: u64) -> Vec<Frame>;
    fn on_frame(&mut self, f: Frame, now: u64);
    fn drain_out(&mut self, now: u64) -> Vec<Frame>;
    fn tick(&mut self, now: u64);
    fn on_disconnect(&mut self);
    fn on_role(&mut self, role: Role);
    fn take_events(&mut self) -> Vec<DocEvent>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<A: DocumentAdapter> ErasedReplica for DocReplica<A> {
    fn on_welcome(&mut self, me: Actor, term: u64) -> Vec<Frame> {
        DocReplica::on_welcome(self, me, term)
    }
    fn on_frame(&mut self, f: Frame, now: u64) {
        DocReplica::on_frame(self, f, now)
    }
    fn drain_out(&mut self, now: u64) -> Vec<Frame> {
        DocReplica::drain_out(self, now)
    }
    fn tick(&mut self, now: u64) {
        DocReplica::tick(self, now)
    }
    fn on_disconnect(&mut self) {
        DocReplica::on_disconnect(self)
    }
    fn on_role(&mut self, role: Role) {
        DocReplica::on_role(self, role)
    }
    fn take_events(&mut self) -> Vec<DocEvent> {
        DocReplica::take_events(self)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    Down,
    /// Hello sent, waiting for Welcome.
    Hello,
    Up,
}

pub struct Client {
    name: String,
    auth: Vec<u8>,
    schemas: Vec<(String, u64)>,
    limits: Limits,
    docs: BTreeMap<DocumentId, Box<dyn ErasedReplica>>,
    link: Link,
    resume: Option<(u32, u64)>,
    role: Role,
    /// Term of the authority we are connected to; 0 before the first Welcome.
    term: u64,
    out: Vec<Frame>,
    events: Vec<ClientEvent>,
}

impl Client {
    pub fn new(name: impl Into<String>, schemas: Vec<(String, u64)>, limits: Limits) -> Self {
        Client {
            name: name.into(),
            auth: Vec::new(),
            schemas,
            limits,
            docs: BTreeMap::new(),
            link: Link::Down,
            resume: None,
            role: Role::Viewer,
            term: 0,
            out: Vec::new(),
            events: Vec::new(),
        }
    }
    pub fn with_auth(mut self, auth: Vec<u8>) -> Self {
        self.auth = auth;
        self
    }

    pub fn participant(&self) -> Option<u32> {
        self.resume.map(|(p, _)| p)
    }
    pub fn role(&self) -> Role {
        self.role
    }
    pub fn is_connected(&self) -> bool {
        self.link == Link::Up
    }
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Open a document. If the session is up it joins at once.
    pub fn add_doc<A: DocumentAdapter>(&mut self, id: DocumentId, doc: A) {
        let mut rep = DocReplica::new(id.clone(), doc, self.limits);
        if self.link == Link::Up {
            if let Some((pid, _)) = self.resume {
                let me = Actor { id: ParticipantId(pid), role: self.role };
                for f in rep.on_welcome(me, self.term) {
                    self.out.push(f);
                }
            }
        }
        self.docs.insert(id, Box::new(rep));
    }
    pub fn remove_doc(&mut self, id: &DocumentId) {
        if self.docs.remove(id).is_some() && self.link == Link::Up {
            self.out.push(Frame::Leave { doc: id.clone() });
        }
    }
    pub fn doc<A: DocumentAdapter>(&self, id: &DocumentId) -> Option<&DocReplica<A>> {
        self.docs.get(id)?.as_any().downcast_ref::<DocReplica<A>>()
    }
    pub fn doc_mut<A: DocumentAdapter>(&mut self, id: &DocumentId) -> Option<&mut DocReplica<A>> {
        self.docs.get_mut(id)?.as_any_mut().downcast_mut::<DocReplica<A>>()
    }
    pub fn doc_ids(&self) -> Vec<DocumentId> {
        self.docs.keys().cloned().collect()
    }

    /// Begin (or resume) a session. Returns the bytes to send first.
    pub fn connect(&mut self) -> Vec<(Lane, Vec<u8>)> {
        self.link = Link::Hello;
        let hello = Frame::Hello {
            version: VERSION,
            name: self.name.clone(),
            resume: self.resume,
            schemas: self.schemas.clone(),
            auth: self.auth.clone(),
        };
        vec![(Lane::Reliable, hello.to_bytes())]
    }

    /// The transport dropped. Local edits keep queueing; `connect` resumes.
    pub fn disconnect(&mut self) {
        if self.link != Link::Down {
            self.link = Link::Down;
            for d in self.docs.values_mut() {
                d.on_disconnect();
            }
            self.out.clear();
            self.events.push(ClientEvent::Disconnected);
        }
    }

    /// Bytes received from the host.
    pub fn recv(&mut self, bytes: &[u8], now: u64) {
        let frame = match Frame::from_bytes(bytes, self.limits) {
            Ok(f) => f,
            Err(e) => return self.events.push(ClientEvent::ProtocolError(e)),
        };
        match frame {
            Frame::Welcome { participant, token, term, role } => {
                if self.link != Link::Hello {
                    return self.events.push(ClientEvent::ProtocolError(DecodeError::Invalid("unexpected welcome")));
                }
                let role = match Role::from_u8(role) {
                    Some(r) => r,
                    None => return self.events.push(ClientEvent::ProtocolError(DecodeError::Invalid("role"))),
                };
                self.resume = Some((participant, token));
                self.role = role;
                self.term = term;
                self.link = Link::Up;
                self.events.push(ClientEvent::Connected { participant, role, term });
                let me = Actor { id: ParticipantId(participant), role };
                for d in self.docs.values_mut() {
                    self.out.extend(d.on_welcome(me, term));
                }
            }
            Frame::Refuse { reason, detail } => {
                self.link = Link::Down;
                if reason == RefuseReason::BadResume {
                    self.resume = None;
                }
                self.events.push(ClientEvent::Refused { reason, detail });
            }
            Frame::Bye { .. } => self.disconnect(),
            Frame::Ping { t } => self.out.push(Frame::Pong { t }),
            Frame::Pong { t } => self.events.push(ClientEvent::Pong(t)),
            Frame::RoleChanged { role } => {
                if let Some(r) = Role::from_u8(role) {
                    self.role = r;
                    for d in self.docs.values_mut() {
                        d.on_role(r);
                    }
                    self.events.push(ClientEvent::RoleChanged(r));
                }
            }
            Frame::Leave { doc } => self.events.push(ClientEvent::DocUnavailable(doc)),
            Frame::JoinDoc { .. } | Frame::Hello { .. } | Frame::Submit { .. } | Frame::Resync { .. } | Frame::LeaseReq { .. } | Frame::LeaseRelease { .. } => {
                self.events.push(ClientEvent::ProtocolError(DecodeError::Invalid("client-bound frame expected")));
            }
            f => {
                let id = match &f {
                    Frame::Joined { doc, .. }
                    | Frame::SnapshotChunk { doc, .. }
                    | Frame::Accepted { doc, .. }
                    | Frame::Rejected { doc, .. }
                    | Frame::LeaseGrant { doc, .. }
                    | Frame::LeaseDeny { doc, .. }
                    | Frame::LeaseFree { doc, .. }
                    | Frame::Digest { doc, .. }
                    | Frame::Presence { doc, .. }
                    | Frame::Preview { doc, .. }
                    | Frame::Pose { doc, .. } => doc.clone(),
                    _ => return,
                };
                if let Some(d) = self.docs.get_mut(&id) {
                    d.on_frame(f, now);
                }
            }
        }
    }

    /// Everything to send now.
    pub fn poll(&mut self, now: u64) -> Vec<(Lane, Vec<u8>)> {
        let mut frames = std::mem::take(&mut self.out);
        if self.link == Link::Up {
            for d in self.docs.values_mut() {
                frames.extend(d.drain_out(now));
            }
        }
        frames.into_iter().map(|f| (f.lane(), f.to_bytes())).collect()
    }

    /// Ask the authority to echo `t` (microseconds on the caller's clock).
    pub fn ping(&mut self, t: u64) {
        if self.link == Link::Up {
            self.out.push(Frame::Ping { t });
        }
    }

    pub fn tick(&mut self, now: u64) {
        for d in self.docs.values_mut() {
            d.tick(now);
        }
    }

    pub fn take_events(&mut self) -> Vec<ClientEvent> {
        let mut ev = std::mem::take(&mut self.events);
        for (id, d) in self.docs.iter_mut() {
            for e in d.take_events() {
                ev.push(ClientEvent::Doc(id.clone(), e));
            }
        }
        ev
    }
}
