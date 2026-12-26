//! Multi-user editing for the input widgets.
//!
//! **A shared project** (every file, any editor): [`Shared`] is the session.
//! An input joins by being bound to a field, and nothing else:
//!
//! ```ignore
//! input.update(cx, |i, cx| i.bind_shared(FieldRef::new(doc, "name"), window, cx));
//! ```
//!
//! The field's declared policy (`collab::document`) decides the rest: a text is
//! merged character by character with others' carets and selections shown by
//! name, a number is shared as a whole with a ring on who is setting it, an
//! undeclared field stays on this machine. [`SharedField`] gives other controls
//! the ring, and [`Shared::set_value`] / `bind_slider` / `bind_color_picker`
//! carry their values. See [`Shared`] for what an app and an editor call.
//!
//! **One document with an authority** (`#[derive(Replicated)]` state):
//!
//! ```ignore
//! hub.update(cx, |hub, cx| hub.bind(&input, key, window, cx));
//! ```
//!
//! Typing becomes an op that applies at once and is confirmed or rolled back by
//! the authority; remote edits arrive as text set silently (no echo); focus and
//! carets become presence; a `Lease` field takes a lease on focus and gives it
//! back on blur; an `OnCommit` field sends when the user leaves it or presses
//! Enter. [`TextHub`] does the same for one multi-line text.
//!
//! **An editor's whole document**: implement [`SharedModel`] and call
//! [`share_model`]; every editor shares its file's fields this way.
//!
//! Enable with the `collab` feature. Without it none of this is compiled.

mod buffer;
mod field;
mod hub;
mod marker;
mod model;
mod shared;
mod text;

pub use buffer::{project_relative, TextBuffer};
pub use field::SharedField;
pub use hub::{CollabHub, HubEvent, Link, Status};
pub use marker::RemoteFieldMarker;
pub use model::{share_model, Change, ModelShare, SharedModel};
pub use ::collab::share::Peer;
pub use shared::{Shared, SharedSignal};
pub use text::TextHub;

/// The protocol crate, for apps that bind through the UI crate only.
pub use ::collab as proto;

#[cfg(test)]
mod shared_tests;
#[cfg(test)]
mod tests;
