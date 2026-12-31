//! Other people's carets in text inputs, for a shared editing session.
//!
//! An input names itself with [`InputState::set_collab_field`]; the app
//! installs one [`CaretHub`] as a global. While the input is painted it asks
//! the hub for the other people's carets in that field (drawn in their
//! colors) and tells it where its own caret is while it has focus. Nothing
//! happens for an input without a field name or an app without a hub.
//!
//! When the others' carets change the app calls [`CaretHub::carets_changed`],
//! which redraws the named inputs and nothing else.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{App, Entity, EntityId, Global, SharedString, WeakEntity};

use super::InputState;

/// What the app knows about the others' carets.
pub trait CaretSource: Send + Sync {
    /// The others' carets in `field`: `(0xRRGGBB color, byte offset)`.
    fn carets(&self, field: &str) -> Vec<(u32, usize)>;
    /// This participant's caret in `field` (`None` when it left the field).
    fn set_local(&self, field: &str, caret: Option<usize>);

    /// The others in `field` with their names and selections. The default
    /// gives the bare carets of [`carets`](Self::carets).
    fn peers(&self, field: &str) -> Vec<RemoteCaret> {
        self.carets(field)
            .into_iter()
            .map(|(color, at)| RemoteCaret { color, name: SharedString::default(), anchor: at, head: at })
            .collect()
    }

    /// This participant's selection `(anchor, head)` in `field`. The default
    /// reports only the caret.
    fn set_local_selection(&self, field: &str, selection: Option<(usize, usize)>) {
        self.set_local(field, selection.map(|s| s.1));
    }
}

/// Another participant in a text: a caret, or a selection when `anchor` and
/// `head` differ (byte offsets). An empty name draws no label.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteCaret {
    pub color: u32,
    pub name: SharedString,
    pub anchor: usize,
    pub head: usize,
}

/// The installed source (`cx.set_global(CaretHub(..))`).
#[derive(Clone)]
pub struct CaretHub(pub Arc<dyn CaretSource>);

impl Global for CaretHub {}

/// The named inputs that have been painted while a hub was installed.
#[derive(Default)]
struct CaretFields(HashMap<EntityId, WeakEntity<InputState>>);

impl Global for CaretFields {}

impl CaretHub {
    /// Redraw the named inputs: the others' carets changed.
    pub fn carets_changed(cx: &mut App) {
        let Some(fields) = cx.try_global::<CaretFields>() else {
            return;
        };
        let fields: Vec<_> = fields.0.values().filter_map(WeakEntity::upgrade).collect();
        cx.global_mut::<CaretFields>()
            .0
            .retain(|_, field| field.upgrade().is_some());
        for field in fields {
            field.update(cx, |_, cx| cx.notify());
        }
    }

    pub(super) fn watch(input: &Entity<InputState>, cx: &mut App) {
        let id = input.entity_id();
        if !cx
            .try_global::<CaretFields>()
            .is_some_and(|fields| fields.0.contains_key(&id))
        {
            cx.default_global::<CaretFields>()
                .0
                .insert(id, input.downgrade());
        }
    }
}

/// How long another person's caret takes to cover most of a move, seconds.
const CARET_GLIDE: f32 = 0.045;

/// Where one remote caret is drawn, so a jump of the caret becomes a short
/// slide instead of a step. Positions are in the text's own coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct CaretGlide {
    pub color: u32,
    pub name: SharedString,
    /// The offset drawn, and when it last changed (the label shows for a while).
    pub head: usize,
    pub moved_at: std::time::Instant,
    pub x: f32,
    pub y: f32,
    pub at: std::time::Instant,
}

/// Move `shown` toward `target` over `dt` seconds (exponential, so it
/// is frame-rate independent). A different line, or a first sighting,
/// lands at once. Returns the new x and whether it is still moving.
pub fn glide_x(shown: Option<(f32, f32)>, target: (f32, f32), dt: f32) -> (f32, bool) {
    let Some((x, y)) = shown else { return (target.0, false) };
    if (y - target.1).abs() > 0.5 {
        return (target.0, false);
    }
    let k = 1.0 - (-dt.max(0.0) / CARET_GLIDE).exp();
    let nx = x + (target.0 - x) * k;
    if (target.0 - nx).abs() < 0.4 {
        (target.0, false)
    } else {
        (nx, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_caret_and_a_line_change_land_at_once() {
        assert_eq!(glide_x(None, (40.0, 0.0), 0.016), (40.0, false));
        assert_eq!(glide_x(Some((10.0, 0.0)), (40.0, 20.0), 0.016), (40.0, false));
    }

    #[test]
    fn a_move_on_the_line_slides_and_arrives_without_overshoot() {
        let mut x = 10.0;
        let mut moving = true;
        let mut frames = 0;
        let mut prev = x;
        while moving {
            let (nx, m) = glide_x(Some((x, 0.0)), (60.0, 0.0), 1.0 / 60.0);
            assert!(nx >= prev && nx <= 60.0);
            prev = nx;
            x = nx;
            moving = m;
            frames += 1;
            assert!(frames < 60);
        }
        assert_eq!(x, 60.0);
        assert!(frames > 2, "it took {frames} frames: a slide, not a step");
        // No time, no motion.
        assert_eq!(glide_x(Some((10.0, 0.0)), (60.0, 0.0), 0.0), (10.0, true));
    }
}
