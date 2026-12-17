//! Multi-user editing for the input widgets.
//!
//! A replicated field is declared once, on the state (`#[derive(Replicated)]`
//! in the `collab` crate). Binding an input to it is one call:
//!
//! ```ignore
//! hub.update(cx, |hub, cx| hub.bind(&input, key, window, cx));
//! ```
//!
//! The widget needs no replication code of its own: typing becomes an op that
//! applies at once and is confirmed or rolled back by the authority; remote
//! edits arrive as text set silently (no echo); focus becomes presence; a
//! `Lease` field takes a lease on focus and gives it back on blur; an
//! `OnCommit` field sends when the user leaves it or presses Enter.
//!
//! Enable with the `collab` feature. Without it none of this is compiled.

mod hub;
mod marker;
mod text;

pub use hub::{CollabHub, HubEvent, Link, Status};
pub use marker::RemoteFieldMarker;
pub use text::TextHub;

/// The protocol crate, for apps that bind through the UI crate only.
pub use ::collab as proto;

#[cfg(test)]
mod tests;
