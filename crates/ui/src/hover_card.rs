use std::rc::Rc;

use gpui::{
    anchored, canvas, deferred, div, point, prelude::FluentBuilder as _, px, Anchor, AnyElement,
    App, Bounds, Context, Corner, ElementId, Half as _, InteractiveElement as _, IntoElement,
    ParentElement, Pixels, Point, RenderOnce, StatefulInteractiveElement as _, StyleRefinement,
    Styled, Task, Window,
};
use instant::Duration;

use crate::{ActiveTheme as _, StyledExt as _};

type ContentBuilder = Rc<
    dyn Fn(&mut HoverCardState, &mut Window, &mut Context<HoverCardState>) -> AnyElement + 'static,
>;
type OpenChangeHandler = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

/// A hover card element that displays content when hovering over a trigger element.
///
/// Similar to Popover but triggered by mouse hover instead of click, with configurable delays
/// for showing and hiding the content. On iOS and Android, tapping the trigger
/// toggles the card and tapping outside dismisses it; hover delays are ignored.
#[derive(IntoElement)]
pub struct HoverCard {
    id: ElementId,
    style: StyleRefinement,
    anchor: Anchor,
    trigger: Option<AnyElement>,
    content: Option<ContentBuilder>,
    children: Vec<AnyElement>,
    open_delay: Duration,
    close_delay: Duration,
    appearance: bool,
    on_open_change: Option<OpenChangeHandler>,
}

impl HoverCard {
    /// Create a new HoverCard.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            anchor: Anchor::TopCenter,
            trigger: None,
            content: None,
            children: vec![],
            open_delay: Duration::from_secs_f64(0.6),
            close_delay: Duration::from_secs_f64(0.3),
            appearance: true,
            on_open_change: None,
        }
    }

    /// Set which point of the card is attached to the trigger, default is
    /// [`Anchor::TopCenter`] (the card opens below, centered).
    pub fn anchor(mut self, anchor: impl Into<Anchor>) -> Self {
        self.anchor = anchor.into();
        self
    }

    /// Set the trigger element of the hover card.
    pub fn trigger<T>(mut self, trigger: T) -> Self
    where
        T: IntoElement + 'static,
    {
        self.trigger = Some(trigger.into_any_element());
        self
    }

    /// Set the content builder of the hover card.
    pub fn content<F, E>(mut self, content: F) -> Self
    where
        F: Fn(&mut HoverCardState, &mut Window, &mut Context<HoverCardState>) -> E + 'static,
        E: IntoElement + 'static,
    {
        self.content = Some(Rc::new(move |state, window, cx| {
            content(state, window, cx).into_any_element()
        }));
        self
    }

    /// Set the delay before showing the hover card, default is 600ms.
    pub fn open_delay(mut self, duration: Duration) -> Self {
        self.open_delay = duration;
        self
    }

    /// Set the delay before hiding the hover card, default is 300ms.
    pub fn close_delay(mut self, duration: Duration) -> Self {
        self.close_delay = duration;
        self
    }

    /// Set whether to apply default appearance styles, default is `true`.
    pub fn appearance(mut self, appearance: bool) -> Self {
        self.appearance = appearance;
        self
    }

    /// Set a callback to be called when the open state changes.
    pub fn on_open_change<F>(mut self, callback: F) -> Self
    where
        F: Fn(&bool, &mut Window, &mut App) + 'static,
    {
        self.on_open_change = Some(Rc::new(callback));
        self
    }
}

impl Styled for HoverCard {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for HoverCard {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

/// State exposed to a [`HoverCard::content`] builder.
pub struct HoverCardState {
    open: bool,
    open_delay: Duration,
    close_delay: Duration,
    on_open_change: Option<OpenChangeHandler>,
    task: Option<Task<()>>,
    epoch: usize,
    is_hovering_trigger: bool,
    is_hovering_content: bool,
    trigger_bounds: Bounds<Pixels>,
}

impl HoverCardState {
    fn new() -> Self {
        Self {
            open: false,
            open_delay: Duration::ZERO,
            close_delay: Duration::ZERO,
            on_open_change: None,
            task: None,
            epoch: 0,
            is_hovering_trigger: false,
            is_hovering_content: false,
            trigger_bounds: Bounds::default(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn schedule(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel();
        let epoch = self.epoch;
        let delay = if open {
            self.open_delay
        } else {
            self.close_delay
        };
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |state, window, cx| {
                let hovered = state.is_hovering_trigger || state.is_hovering_content;
                if state.epoch == epoch && (open || !hovered) {
                    state.set_open(open, window, cx);
                }
            });
        }));
    }

    fn cancel(&mut self) {
        self.epoch += 1;
        self.task = None;
    }

    fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.open == open {
            return;
        }

        self.open = open;
        cx.notify();
        // Announced from here rather than from the element, because the delay
        // timers outlive the `HoverCard` that carried the handler.
        if let Some(on_open_change) = self.on_open_change.clone() {
            on_open_change(&open, window, cx);
        }
    }

    fn on_trigger_hover(&mut self, hovering: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_hovering_trigger = hovering;
        if hovering {
            self.schedule(true, window, cx);
        } else if !self.is_hovering_content {
            self.schedule(false, window, cx);
        }
    }

    fn on_content_hover(&mut self, hovering: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_hovering_content = hovering;
        if hovering {
            self.cancel();
        } else if !self.is_hovering_trigger {
            self.schedule(false, window, cx);
        }
    }
}

/// The window point the card is attached to, the card corner placed there, and
/// whether the card is centered horizontally on that point.
fn placement(anchor: Anchor, trigger: Bounds<Pixels>) -> (Point<Pixels>, Corner, bool) {
    let center_x = trigger.origin.x + trigger.size.width.half();
    let top = trigger.origin.y;
    let bottom = trigger.origin.y + trigger.size.height;
    let left = trigger.origin.x;
    let right = trigger.origin.x + trigger.size.width;

    match anchor {
        Anchor::TopLeft | Anchor::CenterLeft => (point(left, bottom), Corner::TopLeft, false),
        Anchor::TopRight | Anchor::CenterRight => (point(right, bottom), Corner::TopRight, false),
        Anchor::TopCenter | Anchor::Center => (point(center_x, bottom), Corner::TopLeft, true),
        Anchor::BottomLeft => (point(left, top), Corner::BottomLeft, false),
        Anchor::BottomRight => (point(right, top), Corner::BottomRight, false),
        Anchor::BottomCenter => (point(center_x, top), Corner::BottomLeft, true),
    }
}

impl RenderOnce for HoverCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(trigger) = self.trigger else {
            return div().id("empty").into_any_element();
        };

        let tap_to_open = cfg!(any(target_os = "ios", target_os = "android"));
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| HoverCardState::new());
        state.update(cx, |state, _| {
            state.open_delay = self.open_delay;
            state.close_delay = self.close_delay;
            state.on_open_change = self.on_open_change;
        });
        let open = state.read(cx).is_open();

        let bounds_state = state.clone();
        let trigger = div()
            .id("trigger")
            .relative()
            .child(trigger)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        bounds_state.update(cx, |state, _| state.trigger_bounds = bounds)
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .when(tap_to_open, |trigger| {
                trigger.on_click(window.listener_for(&state, move |state, _, window, cx| {
                    state.cancel();
                    // Toggle the state rendered by this trigger even if outside
                    // dismissal handles the same release first.
                    state.set_open(!open, window, cx);
                }))
            })
            .when(!tap_to_open, |trigger| {
                trigger.on_hover(window.listener_for(
                    &state,
                    |state, hovered: &bool, window, cx| {
                        state.on_trigger_hover(*hovered, window, cx)
                    },
                ))
            });

        let root = div()
            .id(self.id)
            .flex()
            .flex_col()
            .items_start()
            .child(trigger);

        if !open {
            return root.into_any_element();
        }
        let Some(content) = self.content else {
            return root.into_any_element();
        };

        let hover = window.listener_for(&state, |state, hovered: &bool, window, cx| {
            state.on_content_hover(*hovered, window, cx)
        });
        let dismiss = window.listener_for(&state, |state, _, window, cx| {
            state.cancel();
            state.set_open(false, window, cx);
        });
        let content = state.update(cx, |state, cx| content(state, window, cx));
        let (position, corner, centered) = placement(self.anchor, state.read(cx).trigger_bounds);

        let theme = cx.theme();
        let card = div()
            .id("card")
            .occlude()
            .flex_shrink_0()
            .when(self.appearance, |card| {
                card.bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    .shadow_lg()
                    .p_3()
            })
            .when(tap_to_open, |card| {
                card.on_mouse_up_out(gpui::MouseButton::Left, dismiss)
            })
            .when(!tap_to_open, |card| card.on_hover(hover))
            .child(content)
            .children(self.children)
            .refine_style(&self.style);

        root.child(deferred(
            anchored()
                .snap_to_window_with_margin(px(8.))
                .anchor(corner)
                .position(position)
                .child(
                    // A zero-width centering box lets the card straddle the
                    // attachment point without knowing its width.
                    div()
                        .flex()
                        .when(centered, |this| this.w_0().justify_center())
                        .child(card),
                ),
        ))
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::{Context, Render, TestAppContext};

    use super::*;

    #[derive(Default)]
    struct Harness {
        open_changes: Rc<RefCell<Vec<bool>>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let delay = Duration::from_millis(100);
            let open_changes = self.open_changes.clone();
            HoverCard::new("hover-card")
                .open_delay(delay)
                .close_delay(delay)
                .on_open_change(move |open, _, _| open_changes.borrow_mut().push(*open))
                .trigger(
                    div()
                        .debug_selector(|| "hover-card-trigger".into())
                        .size(px(20.)),
                )
                .content(|_, _, _| {
                    div()
                        .debug_selector(|| "hover-card-content".into())
                        .size(px(10.))
                })
        }
    }

    #[gpui::test]
    fn hover_card_opens_and_closes_after_its_delays(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(crate::Theme::default()));
        let delay = Duration::from_millis(100);
        let open_changes = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view({
            let open_changes = open_changes.clone();
            move |_, _| Harness { open_changes }
        });
        cx.update(|window, cx| window.draw(cx).clear());

        cx.simulate_mouse_move(point(px(10.), px(10.)), None, gpui::Modifiers::default());
        assert_eq!(*open_changes.borrow(), Vec::<bool>::new());

        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear();
            window.draw(cx).clear();
        });
        assert!(cx.debug_bounds("hover-card-content").is_some());
        assert_eq!(*open_changes.borrow(), vec![true]);

        cx.simulate_mouse_move(point(px(100.), px(100.)), None, gpui::Modifiers::default());
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("hover-card-content").is_none());
        assert_eq!(*open_changes.borrow(), vec![true, false]);
    }
}
