//! Presence: where another participant is looking and what they are touching.
//! It rides the lossy lane, expires if not refreshed, is namespaced by
//! document, and never changes document state or grants authority.

use crate::codec::{DecodeError, Reader, Wire, Writer};
use crate::ids::{FieldKey, ObjectId};

/// Most objects one presence update may list as selected.
pub const MAX_SELECTION: usize = 64;

/// Most bytes of a participant's name.
pub const MAX_NAME: usize = 96;

/// A participant's transient state in one document.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Presence {
    /// Display color, 0xRRGGBB.
    pub color: u32,
    /// A pointer in document space (a 3D viewport pointer, or a 2D canvas one).
    pub pointer: Option<[f32; 3]>,
    /// Selected objects. Personal selection is shared as presence, never stored.
    pub selection: Vec<ObjectId>,
    /// The field the participant has focused.
    pub focus: Option<FieldKey>,
    /// A caret or selection range inside the focused field, as byte offsets.
    pub caret: Option<(u32, u32)>,
    /// Recently active.
    pub active: bool,
    /// Where the participant's view looks from `pointer`: yaw and pitch, radians.
    pub look: Option<[f32; 2]>,
    /// What the others call this participant; empty when not said.
    pub name: String,
}

impl Wire for Presence {
    fn encode(&self, w: &mut Writer) {
        w.u32(self.color);
        match self.pointer {
            Some(p) => {
                w.bool(true);
                for c in p {
                    w.u32(c.to_bits());
                }
            }
            None => w.bool(false),
        }
        w.u32(self.selection.len().min(MAX_SELECTION) as u32);
        for o in self.selection.iter().take(MAX_SELECTION) {
            o.encode(w);
        }
        match self.focus {
            Some(k) => {
                w.bool(true);
                k.encode(w);
            }
            None => w.bool(false),
        }
        match self.caret {
            Some((a, b)) => {
                w.bool(true);
                w.u32(a);
                w.u32(b);
            }
            None => w.bool(false),
        }
        w.bool(self.active);
        match self.look {
            Some(l) => {
                w.bool(true);
                for c in l {
                    w.u32(c.to_bits());
                }
            }
            None => w.bool(false),
        }
        let mut end = self.name.len().min(MAX_NAME);
        while !self.name.is_char_boundary(end) {
            end -= 1;
        }
        w.str(&self.name[..end]);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let color = r.u32()?;
        let pointer = if r.bool()? {
            let mut p = [0f32; 3];
            for c in &mut p {
                *c = f32::from_bits(r.u32()?);
                if !c.is_finite() {
                    return Err(DecodeError::Invalid("pointer"));
                }
            }
            Some(p)
        } else {
            None
        };
        let n = r.count(MAX_SELECTION, 12, "selection")?;
        let mut selection = Vec::with_capacity(n);
        for _ in 0..n {
            selection.push(ObjectId::decode(r)?);
        }
        let focus = if r.bool()? { Some(FieldKey::decode(r)?) } else { None };
        let caret = if r.bool()? { Some((r.u32()?, r.u32()?)) } else { None };
        let active = r.bool()?;
        let look = if r.bool()? {
            let mut l = [0f32; 2];
            for c in &mut l {
                *c = f32::from_bits(r.u32()?);
                if !c.is_finite() {
                    return Err(DecodeError::Invalid("look"));
                }
            }
            Some(l)
        } else {
            None
        };
        let name = r.string(MAX_NAME, "name")?;
        Ok(Presence { color, pointer, selection, focus, caret, active, look, name })
    }
}

/// A kind of presence change, paced on its own. Presence still travels as one
/// small snapshot on the lossy lane; the channels decide *when* a changed
/// part may go out, so a fast camera cannot delay a caret and a caret cannot
/// delay a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// The editor camera: `pointer` and `look`.
    View,
    /// The text caret: `focus` and `caret`.
    Caret,
    /// The selected objects.
    Selection,
    /// `color` and `active`.
    Meta,
}

impl Channel {
    pub const ALL: [Channel; 4] = [Channel::View, Channel::Caret, Channel::Selection, Channel::Meta];

    /// Least time between two sends of this channel, milliseconds: the camera
    /// at about 60 Hz, a caret at about 60 Hz, a selection as soon as the
    /// peer's overall budget allows.
    pub const fn gap_ms(self) -> u64 {
        match self {
            Channel::View => 16,
            Channel::Caret => 16,
            Channel::Selection | Channel::Meta => 0,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    /// Whether `a` and `b` differ in this channel's fields.
    pub fn differs(self, a: &Presence, b: &Presence) -> bool {
        match self {
            Channel::View => a.pointer != b.pointer || a.look != b.look,
            Channel::Caret => a.focus != b.focus || a.caret != b.caret,
            Channel::Selection => a.selection != b.selection,
            Channel::Meta => a.color != b.color || a.active != b.active,
        }
    }

    /// Copy this channel's fields from `src` into `dst`.
    pub fn copy(self, src: &Presence, dst: &mut Presence) {
        match self {
            Channel::View => {
                dst.pointer = src.pointer;
                dst.look = src.look;
            }
            Channel::Caret => {
                dst.focus = src.focus;
                dst.caret = src.caret;
            }
            Channel::Selection => dst.selection = src.selection.clone(),
            Channel::Meta => {
                dst.color = src.color;
                dst.active = src.active;
            }
        }
    }
}

/// What a participant's replica has told the others, and when: decides what
/// the next presence frame carries. Pure and clock-free (the caller passes
/// `now`), so the pacing is testable without a network.
#[derive(Clone, Debug, Default)]
pub struct PresencePacer {
    /// What the others hold now (the last frame sent).
    sent: Option<Presence>,
    sent_at: [u64; 4],
    last_any: u64,
}

impl PresencePacer {
    /// The frame to send now for `latest`, or `None` when nothing is due.
    /// `floor_ms` is the least time between any two frames (the peer's overall
    /// budget); `keepalive_ms` resends an unchanged presence so it does not
    /// expire. Channels not yet due keep the value the others already hold and
    /// go out on a later call: the newest value always wins, nothing queues.
    pub fn next(&mut self, latest: &Presence, now: u64, floor_ms: u64, keepalive_ms: u64) -> Option<Presence> {
        let Some(sent) = &self.sent else {
            self.sent = Some(latest.clone());
            self.sent_at = [now; 4];
            self.last_any = now;
            return Some(latest.clone());
        };
        if now < self.last_any + floor_ms {
            return None;
        }
        let mut out = sent.clone();
        let mut any = false;
        for c in Channel::ALL {
            if c.differs(latest, sent) && now >= self.sent_at[c.index()] + c.gap_ms() {
                c.copy(latest, &mut out);
                self.sent_at[c.index()] = now;
                any = true;
            }
        }
        if !any && now < self.last_any + keepalive_ms {
            return None;
        }
        self.last_any = now;
        self.sent = Some(out.clone());
        Some(out)
    }

    /// Whether `latest` is fully delivered (nothing waits for a channel gap).
    pub fn settled(&self, latest: &Presence) -> bool {
        self.sent.as_ref() == Some(latest)
    }

    /// Whether any frame has been sent (a keepalive can repeat it).
    pub fn has_sent(&self) -> bool {
        self.sent.is_some()
    }

    /// Forget what was sent (a new connection starts from nothing).
    pub fn reset(&mut self) {
        *self = PresencePacer::default();
    }
}
