//! Drawing the other people in a text input: their selections, their carets,
//! their name labels, and the ring on a field whose value they are setting.
//!
//! An input with nobody else in it costs two field reads per frame.

use std::time::{Duration, Instant};

use gpui::{
    div, fill, point, px, rgb, size, App, AvailableSpace, Bounds, Entity, Hsla, IntoElement,
    MouseMoveEvent, ParentElement as _, Path, Pixels, Point, Styled as _, Window,
};

use super::caret_hub::{glide_x, CaretGlide, RemoteCaret};
use super::element::TextElement;
use super::{CaretHub, InputState, LastLayout};

/// How long a name label stays after its caret last moved.
const LABEL_FOR: Duration = Duration::from_millis(2_500);
/// How near the pointer must be to a caret to show its label.
const HOVER_PAD: Pixels = px(4.);
const SELECTION_ALPHA: f32 = 0.28;

#[derive(Default)]
pub(super) struct Overlay {
    selections: Vec<(Path<Pixels>, Hsla)>,
    carets: Vec<(Bounds<Pixels>, Hsla)>,
}

/// The others in this input, offsets in its own text.
fn gather(state: &InputState, cx: &App) -> Vec<RemoteCaret> {
    let mut peers: Vec<RemoteCaret> = state
        .remote_carets
        .iter()
        .map(|&(color, at)| RemoteCaret { color, name: Default::default(), anchor: at, head: at })
        .collect();
    peers.extend(state.remote_peers.iter().cloned());
    if let (Some(field), Some(hub)) = (&state.collab_field, cx.try_global::<CaretHub>()) {
        peers.extend(hub.0.peers(field));
    }
    #[cfg(feature = "collab")]
    peers.extend(state.shared_peers(cx));
    peers
}

/// Tell the others where this input's caret is, or that it left.
fn publish(entity: &Entity<InputState>, focused: bool, window: &mut Window, cx: &mut App) {
    let state = entity.read(cx);
    if state.masked {
        return;
    }
    if let (Some(field), Some(hub)) = (state.collab_field.clone(), cx.try_global::<CaretHub>().cloned()) {
        if focused {
            let head = state.cursor();
            let range = state.selected_range;
            let anchor = if head == range.start { range.end } else { range.start };
            state.collab_published.set(true);
            hub.0.set_local_selection(&field, Some((anchor, head)));
        } else if state.collab_published.replace(false) {
            hub.0.set_local_selection(&field, None);
        }
    }
    #[cfg(feature = "collab")]
    super::shared_binding::publish(entity, focused, window, cx);
}

/// Where byte `offset` is, relative to the text origin, if its line is laid out.
fn position(layout: &LastLayout, offset: usize) -> Option<Point<Pixels>> {
    let mut start = layout.visible_range_offset.start;
    let mut y = layout.visible_top;
    for line in layout.lines.iter() {
        if offset >= start && offset <= start + line.len() {
            let p = line.position_for_index(offset - start, layout.line_height)?;
            return Some(point(p.x, p.y + y));
        }
        start += line.len() + 1;
        y += line.size(layout.line_height).height;
    }
    None
}

/// Black or white, whichever reads on `color`.
fn on(color: u32) -> u32 {
    let [_, r, g, b] = color.to_be_bytes();
    let luma = 299 * r as u32 + 587 * g as u32 + 114 * b as u32;
    if luma > 150_000 {
        0x000000
    } else {
        0xffffff
    }
}

/// A name label above `anchor_box`, drawn over everything (no clipping).
fn label(name: gpui::SharedString, color: u32, anchor_box: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let mut tag = div()
        .px(px(4.))
        .rounded(px(3.))
        .bg(rgb(color))
        .text_color(rgb(on(color)))
        .text_size(px(10.))
        .line_height(px(14.))
        .whitespace_nowrap()
        .child(name)
        .into_any_element();
    let measured = tag.layout_as_root(AvailableSpace::min_size(), window, cx);
    let view = window.viewport_size();
    let mut at = point(anchor_box.origin.x, anchor_box.origin.y - measured.height);
    if at.y < px(0.) {
        at.y = anchor_box.origin.y + anchor_box.size.height;
    }
    at.x = at.x.min(view.width - measured.width).max(px(0.));
    window.defer_draw(tag, at, 10);
}

/// Compute what to draw, and publish this input's own selection. `text` is the
/// bounds the text was laid out in (scrolled), `viewport` what is visible.
pub(super) fn prepaint(
    entity: &Entity<InputState>,
    layout: &LastLayout,
    mut text: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Overlay> {
    let state = entity.read(cx);
    if state.collab_field.is_none()
        && state.remote_carets.is_empty()
        && state.remote_peers.is_empty()
        && !state.in_session(cx)
    {
        return None;
    }
    let focused = state.focus_handle.is_focused(window);
    if state.collab_field.is_some() && cx.has_global::<CaretHub>() {
        CaretHub::watch(entity, cx);
    }
    publish(entity, focused, window, cx);

    let state = entity.read(cx);
    if state.masked {
        return None;
    }
    let peers = gather(state, cx);
    if peers.is_empty() {
        state.collab_glides.borrow_mut().clear();
        state.collab_flag_task.borrow_mut().take();
        return None;
    }

    #[cfg(feature = "collab")]
    if state.shares_value(cx) {
        // Not a text merged by characters: a ring and who is on it.
        let color = peers[0].color;
        let names: Vec<&str> = peers.iter().map(|p| &*p.name).filter(|n| !n.is_empty()).collect();
        let names = names.join(", ");
        let around = Bounds::new(
            viewport.origin - point(px(3.), px(3.)),
            viewport.size + size(px(6.), px(6.)),
        );
        let mut ring = div()
            .w(around.size.width)
            .h(around.size.height)
            .border_2()
            .rounded(px(4.))
            .border_color(rgb(color))
            .into_any_element();
        ring.layout_as_root(AvailableSpace::min_size(), window, cx);
        window.defer_draw(ring, around.origin, 9);
        if !names.is_empty() {
            label(names.into(), color, around, window, cx);
        }
        return None;
    }

    let line_height = layout.line_height;
    let origin = text.origin + point(layout.line_number_width, px(0.));
    let length = state.text.len();
    let now = Instant::now();
    let mouse = window.mouse_position();
    let mut overlay = Overlay::default();
    let mut before = state.collab_glides.borrow().clone();
    let mut next = Vec::with_capacity(peers.len());
    let mut labels = Vec::new();
    let (mut animating, mut moved) = (false, false);

    for peer in peers {
        let (anchor, head) = (peer.anchor.min(length), peer.head.min(length));
        let visible = layout.visible_range_offset.clone();
        let range = anchor.min(head).max(visible.start)..anchor.max(head).min(visible.end);
        if anchor != head && range.start < range.end {
            if let Some(path) = TextElement::layout_match_range(range, layout, &mut text) {
                let color: Hsla = rgb(peer.color).into();
                overlay.selections.push((path, color.opacity(SELECTION_ALPHA)));
            }
        }

        let previous = before
            .iter()
            .position(|g| g.color == peer.color && g.name == peer.name)
            .map(|i| before.swap_remove(i));
        let Some(at) = position(layout, head) else { continue };
        let target = (f32::from(at.x), f32::from(at.y));
        let dt = previous.as_ref().map_or(0.0, |g| now.saturating_duration_since(g.at).as_secs_f32().min(0.1));
        let (x, moving) = glide_x(previous.as_ref().map(|g| (g.x, g.y)), target, dt);
        animating |= moving;
        let moved_at = match &previous {
            Some(g) if g.head == head => g.moved_at,
            _ => {
                moved = true;
                now
            }
        };
        next.push(CaretGlide { color: peer.color, name: peer.name.clone(), head, moved_at, x, y: target.1, at: now });

        let caret = Bounds::new(origin + point(px(x), at.y), size(px(2.), line_height));
        // Out of sight: no caret, and no label floating over other widgets.
        if !viewport.intersects(&caret) {
            continue;
        }
        overlay.carets.push((caret, rgb(peer.color).into()));
        let hovered = Bounds::new(
            caret.origin - point(HOVER_PAD, HOVER_PAD),
            caret.size + size(HOVER_PAD * 2., HOVER_PAD * 2.),
        )
        .contains(&mouse);
        if !peer.name.is_empty() && (hovered || now.saturating_duration_since(moved_at) < LABEL_FOR) {
            labels.push((peer.name, peer.color, caret));
        }
    }
    *state.collab_glides.borrow_mut() = next;

    if moved {
        // One repaint when the labels fade. A new move replaces (cancels) it.
        let weak = entity.downgrade();
        let task = window.spawn(cx, async move |cx| {
            cx.background_executor().timer(LABEL_FOR + Duration::from_millis(20)).await;
            let _ = weak.update(cx, |_, cx| cx.notify());
        });
        *entity.read(cx).collab_flag_task.borrow_mut() = Some(task);
    }
    if animating {
        window.request_animation_frame();
    }
    for (name, color, at) in labels {
        label(name, color, at, window, cx);
    }
    Some(overlay)
}

pub(super) fn paint(entity: &Entity<InputState>, overlay: Overlay, window: &mut Window) {
    for (path, color) in overlay.selections {
        window.paint_path(path, color);
    }
    if overlay.carets.is_empty() {
        return;
    }
    // Repaint when the pointer reaches or leaves a caret, to show its label.
    let near: Vec<Bounds<Pixels>> = overlay
        .carets
        .iter()
        .map(|(b, _)| {
            Bounds::new(b.origin - point(HOVER_PAD, HOVER_PAD), b.size + size(HOVER_PAD * 2., HOVER_PAD * 2.))
        })
        .collect();
    let was = near.iter().any(|b| b.contains(&window.mouse_position()));
    let weak = entity.downgrade();
    window.on_mouse_event(move |ev: &MouseMoveEvent, _, _, cx| {
        if near.iter().any(|b| b.contains(&ev.position)) != was {
            let _ = weak.update(cx, |_, cx| cx.notify());
        }
    });
    for (caret, color) in overlay.carets {
        window.paint_quad(fill(caret, color));
    }
}
