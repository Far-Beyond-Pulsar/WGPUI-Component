//! An input bound to a field of a shared project (`ui::collab::Shared`).
//!
//! Everything here works on the *committed* text: the input's text without the
//! IME's marked (still composing) range. Composition therefore never reaches the
//! others, and their edits apply around it without disturbing it.

use std::ops::Range;

use ::collab::share::splice;
use ::collab::{FieldRef, Sharing};
use gpui::{App, Context, Entity, SharedString, Window};
use ropey::Rope;

use super::caret_hub::RemoteCaret;
use super::{InputState, RopeExt as _};
use crate::collab::Shared;

pub(crate) struct SharedBinding {
    pub(crate) field: FieldRef,
    /// The session this input is registered with; 0 for none.
    pub(crate) session: u64,
    /// The text matches the session's; local edits are sent.
    pub(crate) live: bool,
    /// What the input showed when it asked to join, to carry over what was
    /// typed while waiting.
    pub(crate) base: String,
}

impl InputState {
    /// Show a field of the shared project in this input. That is the whole
    /// opt-in: carets and selections with names, character-level merging,
    /// collaborative undo and IME all follow from the field's declared policy.
    /// An undeclared field stays local, and without a session this only
    /// remembers the field. Masked inputs never take part.
    pub fn bind_shared(&mut self, field: FieldRef, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.as_ref().is_some_and(|b| b.field == field) {
            return;
        }
        self.unbind_shared(cx);
        self.shared = Some(Box::new(SharedBinding { field, session: 0, live: false, base: String::new() }));
        self.shared_attach(window, cx);
        cx.notify();
    }

    pub fn unbind_shared(&mut self, cx: &mut Context<Self>) {
        let Some(binding) = self.shared.take() else { return };
        self.remote_peers.clear();
        if binding.session != 0 {
            // Offsets in the history describe a text others have changed.
            self.history.clear();
            if let Some(shared) = Shared::get(cx) {
                shared.detach(&cx.entity(), &binding.field, cx);
            }
        }
        cx.notify();
    }

    /// The shared field this input shows.
    pub fn shared_field(&self) -> Option<&FieldRef> {
        self.shared.as_ref().map(|b| &b.field)
    }

    /// Register with the current session, once.
    pub(crate) fn shared_attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        let Some(binding) = self.shared.as_ref() else { return };
        let Some(shared) = Shared::get(cx) else { return };
        if binding.session == shared.id() {
            return;
        }
        let field = binding.field.clone();
        if shared.sharing(&field) == Sharing::Local {
            return;
        }
        let base = self.shared_committed();
        if let Some(b) = self.shared.as_mut() {
            b.session = shared.id();
            b.live = false;
            b.base = base.clone();
        }
        // May be inside a paint: the text is only touched after the frame.
        shared.attach(cx.entity(), window.window_handle(), field, base, cx);
    }

    pub(in crate::input) fn shared_blur(&self, cx: &mut Context<Self>) {
        if let Some(shared) = self.shared.as_ref().and_then(|_| Shared::get(cx)) {
            let id = cx.entity_id();
            cx.defer(move |cx| shared.release_focus(id, cx));
        }
    }

    /// Put the session's content back after a silent application write.
    pub(in crate::input) fn shared_resync(&self, cx: &mut Context<Self>) {
        let Some((shared, field)) = self.live_session(cx) else { return };
        if shared.sharing(&field) != Sharing::Text {
            return;
        }
        let entity = cx.entity();
        cx.defer(move |cx| shared.resync(&entity, cx));
    }

    /// The text others see.
    pub(crate) fn shared_committed(&self) -> String {
        let mut text = self.text.to_string();
        if let Some(mark) = self.ime_marked_range {
            if mark.start <= mark.end && mark.end <= text.len() {
                text.replace_range(mark.start..mark.end, "");
            }
        }
        text
    }

    fn mark(&self) -> (usize, usize) {
        self.ime_marked_range.map_or((usize::MAX, 0), |m| (m.start, m.end - m.start))
    }

    /// An offset in the input's text as an offset in the committed text.
    fn to_committed(&self, at: usize) -> usize {
        let (start, len) = self.mark();
        if at <= start {
            at
        } else {
            at.saturating_sub(len).max(start)
        }
    }

    fn to_input(&self, at: usize) -> usize {
        let (start, len) = self.mark();
        if at <= start {
            at
        } else {
            at + len
        }
    }

    /// The selection in committed offsets: `(anchor, head)`.
    pub(crate) fn shared_selection(&self) -> (usize, usize) {
        let range = self.selected_range;
        let head = self.cursor();
        let anchor = if self.ime_marked_range.is_some() {
            head
        } else if head == range.start {
            range.end
        } else {
            range.start
        };
        (self.to_committed(anchor), self.to_committed(head))
    }

    pub(super) fn shared_peers(&self, cx: &App) -> Vec<RemoteCaret> {
        let Some(binding) = self.shared.as_ref().filter(|b| b.session != 0) else { return Vec::new() };
        let Some(shared) = Shared::get(cx).filter(|s| s.id() == binding.session) else { return Vec::new() };
        shared
            .cursors(&binding.field)
            .into_iter()
            .map(|c| RemoteCaret {
                color: c.color,
                name: SharedString::from(c.name),
                anchor: self.to_input(c.anchor),
                head: self.to_input(c.head),
            })
            .collect()
    }

    /// A field whose whole value is shared (a number), not merged text.
    pub(super) fn shares_value(&self, cx: &App) -> bool {
        self.shared
            .as_ref()
            .zip(Shared::get(cx))
            .is_some_and(|(b, s)| s.sharing(&b.field) == Sharing::Value)
    }

    fn live_session(&self, cx: &App) -> Option<(Shared, FieldRef)> {
        let binding = self.shared.as_ref().filter(|b| b.live)?;
        let shared = Shared::get(cx).filter(|s| s.id() == binding.session)?;
        Some((shared, binding.field.clone()))
    }

    /// The user (or the application, not silently) replaced `range` of a text
    /// `old_len` long with `inserted`.
    pub(crate) fn shared_edited(
        &mut self,
        was_composing: bool,
        range: Range<usize>,
        old_len: usize,
        inserted: &str,
        cx: &mut Context<Self>,
    ) {
        if self.shared.is_none() || !self.emit_change_event {
            return;
        }
        let Some((shared, field)) = self.live_session(cx) else { return };
        let plain = !was_composing
            && self.ime_marked_range.is_none()
            && self.mask_pattern.is_none()
            && !(range.start == 0 && range.end == old_len);
        let sharing = shared.sharing(&field);
        let done = match sharing {
            Sharing::Text if plain => shared.edit(&field, range.start, range.len(), inserted),
            Sharing::Text => shared.replace(&field, &self.shared_committed()),
            Sharing::Value => shared.write_input(&field, self.shared_committed()),
            Sharing::Local | Sharing::Presence => return,
        };
        if !done {
            // Refused (too long): show what the others have.
            if let Some(text) = shared.text(&field) {
                self.shared_apply(&text, None, cx);
            }
        }
        shared.sync_others(&cx.entity(), &field, cx);
        shared.flush(cx);
    }

    /// Undo or redo this participant's own edits of a shared text. `false` when
    /// the input is not one, and its own history applies.
    pub(crate) fn shared_undo(&mut self, redo: bool, cx: &mut Context<Self>) -> bool {
        let Some((shared, field)) = self.live_session(cx) else { return false };
        if shared.sharing(&field) != Sharing::Text {
            return false;
        }
        if shared.undo(&field, redo) {
            if let Some(text) = shared.text(&field) {
                let before = self.shared_committed();
                let (at, _, ins) = splice(&before, &text);
                let end = at + ins.len();
                self.shared_apply(&text, None, cx);
                self.move_to(self.to_input(end), cx);
            }
            shared.sync_others(&cx.entity(), &field, cx);
            shared.flush(cx);
        }
        true
    }

    /// The session's text (or value) for this input. `positions`, when given,
    /// are the selection's ends already moved to the new text.
    pub(crate) fn shared_apply(&mut self, target: &str, positions: Option<&[usize]>, cx: &mut Context<Self>) {
        let target = if self.mode.is_single_line() && target.contains('\n') {
            target.replace('\n', " ")
        } else {
            target.to_string()
        };
        let committed = self.shared_committed();
        if committed == target {
            return;
        }
        let (at, del, ins) = splice(&committed, &target);
        let moved = |p: usize| {
            if p <= at {
                p
            } else if p >= at + del {
                p - del + ins.len()
            } else {
                at + ins.len()
            }
        };
        let (a, h) = (self.to_committed(self.selected_range.start), self.to_committed(self.selected_range.end));
        let (mut start, mut end) = match positions {
            Some([s, e, ..]) => (*s, *e),
            _ => (moved(a), moved(h)),
        };
        start = floor_boundary(&target, start);
        end = floor_boundary(&target, end.max(start));

        let (mark_start, mark_len) = self.mark();
        let new_mark = self.ime_marked_range.map(|_| floor_boundary(&target, moved(mark_start)));
        // Where the document scrolls from, to keep what is on screen in place.
        let above = self.mode.is_multi_line()
            && self
                .last_layout
                .as_ref()
                .is_some_and(|l| at + del < l.visible_range_offset.start);
        let rows = self.text_wrapper.len();

        if mark_len > 0 && at < mark_start && at + del > mark_start {
            // The removal spans the composition: remove around it.
            self.splice_text(mark_start + mark_len..at + del + mark_len, "", cx);
            self.splice_text(at..mark_start, ins, cx);
        } else {
            let from = self.to_input(at);
            let to = if del == 0 { from } else { self.to_input(at + del) };
            self.splice_text(from..to, ins, cx);
        }

        match new_mark {
            Some(m) => {
                self.ime_marked_range = Some((m..m + mark_len).into());
                let caret = (m + mark_len).min(self.text.len());
                self.selected_range = (caret..caret).into();
            }
            None => self.selected_range = (start..end).into(),
        }
        if above {
            let delta = self.text_wrapper.len() as f32 - rows as f32;
            if let Some(line_height) = self.last_layout.as_ref().map(|l| l.line_height) {
                let mut offset = self.scroll_handle.offset();
                offset.y = (offset.y - line_height * delta).min(gpui::px(0.));
                self.scroll_handle.set_offset(offset);
            }
        }
        self.update_preferred_column();
        cx.notify();
    }

    /// Change the text without history, events or completion.
    fn splice_text(&mut self, range: Range<usize>, new_text: &str, cx: &mut Context<Self>) {
        let range = range.start.min(self.text.len())..range.end.min(self.text.len());
        if range.is_empty() && new_text.is_empty() {
            return;
        }
        self.text.replace(range.clone(), new_text);
        if self.show_minimap {
            self.minimap_drag.cache.borrow_mut().invalidate_all();
        }
        if let Some(diagnostics) = self.mode.diagnostics_mut() {
            diagnostics.reset(&self.text)
        }
        self.text_wrapper.update(&self.text, &range, &Rope::from(new_text), cx);
        self.render_revision = self.render_revision.wrapping_add(1);
        #[cfg(not(target_family = "wasm"))]
        self.mode.update_highlighter(&range, &self.text, new_text, true, cx);
        self.mode.update_auto_grow(&self.text_wrapper);
        self.history.clear();
        self.update_search(cx);
    }
}

fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Called while the input is prepainted: register with a session that started
/// after the binding, and share where the caret is.
pub(super) fn publish(entity: &Entity<InputState>, focused: bool, window: &mut Window, cx: &mut App) {
    let state = entity.read(cx);
    let Some(binding) = state.shared.as_ref() else { return };
    let Some(shared) = Shared::get(cx) else { return };
    if binding.session != shared.id() {
        entity.update(cx, |s, cx| s.shared_attach(window, cx));
    }
    shared.publish(entity, focused, window.is_window_active(), cx);
}

impl InputState {
    /// The selection as `(anchor, head)` byte offsets, IME composition apart.
    pub(crate) fn selection(&self) -> (usize, usize) {
        self.shared_selection()
    }
}

/// Internals the session tests (in `ui::collab`) look at.
#[cfg(test)]
impl InputState {
    pub(crate) fn test_select(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.selected_range = range.into();
        self.selection_reversed = false;
        cx.notify();
    }

    pub(crate) fn test_drawn(&self) -> Vec<super::caret_hub::CaretGlide> {
        self.collab_glides.borrow().clone()
    }

    pub(crate) fn test_line_height(&self) -> gpui::Pixels {
        self.last_layout.as_ref().expect("painted").line_height
    }

    pub(crate) fn test_undo(&mut self, redo: bool, cx: &mut Context<Self>) {
        assert!(self.shared_undo(redo, cx), "not a shared text");
    }
}

#[cfg(test)]
impl InputState {
    pub(crate) fn test_remote_peers(&self) -> Vec<RemoteCaret> {
        self.remote_peers.clone()
    }
}
