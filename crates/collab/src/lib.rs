//! Collaboration core: replication policy, an optimistic replica, an
//! authority, and a bounded wire protocol, with no GUI, renderer or database
//! dependency. Everything is sans-IO: state machines that take bytes and a
//! clock and return bytes, so they run the same over a socket, a data channel
//! or the deterministic simulator in [`testkit`].
//!
//! See `.agents/MULTIUSER_EDITING_PLAN.md` in the engine repository.

extern crate self as collab;

pub mod client;
pub mod codec;
pub mod doc;
pub mod document;
pub mod host;
pub mod ids;
pub mod limits;
pub mod presence;
pub mod protocol;
pub mod replica;
pub mod schema;
#[cfg(feature = "text")]
pub mod share;
pub mod statedoc;
pub mod testkit;
#[cfg(feature = "text")]
pub mod text;
pub mod value;

pub use client::{Client, ClientEvent};
pub use codec::{DecodeError, Reader, Wire, Writer};
pub use document::{CollabDocument, DocumentRegistry, FieldRef, Sharing};
pub use doc::{Actor, DocumentAdapter, Origin, Reject, RejectCode, Touch};
pub use host::{Authenticator, ConnId, Host, HostConfig, OpenAuth, Out};
pub use ids::{DocumentId, FieldKey, IdError, ObjectId, ParticipantId};
pub use limits::Limits;
pub use presence::Presence;
pub use protocol::{Frame, Lane, RefuseReason};
pub use replica::{DocEvent, DocReplica, LocalError, ReplicaStats};
pub use collab_derive::Replicated;
pub use schema::{ClassSchema, FieldDesc, Merge, Mode, Policy, Rate, Replicated, Role, UndoPolicy};
pub use statedoc::{StateDoc, StateOp};
pub use value::{Field, FieldError, Value, ValueKind};
