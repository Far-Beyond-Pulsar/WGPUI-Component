//! A dock panel that panics while it is drawn costs that panel, not the window.
//!
//! The tab's content is drawn inside [`gpui::panic_boundary`], which puts
//! [`failed`] in its place with a button to try again.
//!
//! **Crashing a panel on purpose.** Start the program with
//! `PULSAR_CRASH_PANEL=<panel>:<phase>:<times>`, where `<panel>` is the
//! panel's name (`properties`), `<phase>` is `layout`, `prepaint` or `paint`,
//! and `<times>` is how many draws of it panic (1 if left out). The first such
//! draws panic, then the panel is whole again. Without the variable nothing is
//! added to the tree.

use std::sync::{
    atomic::{AtomicU32, Ordering},
    LazyLock,
};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, ParentElement as _, Pixels, RetryPanicked,
    SharedString, Styled as _, Window,
};
use rust_i18n::t;

use crate::{button::Button, v_flex, ActiveTheme as _, Icon, IconName, Sizable as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Layout,
    Prepaint,
    Paint,
}

struct Crash {
    panel: String,
    phase: Phase,
    left: AtomicU32,
}

fn parse(spec: &str) -> Option<Crash> {
    let mut parts = spec.split(':');
    let panel = parts.next().filter(|panel| !panel.is_empty())?.to_string();
    let phase = match parts.next()? {
        "layout" => Phase::Layout,
        "prepaint" => Phase::Prepaint,
        "paint" => Phase::Paint,
        _ => return None,
    };
    let times = match parts.next() {
        Some(times) => times.parse().ok()?,
        None => 1,
    };
    Some(Crash {
        panel,
        phase,
        left: AtomicU32::new(times),
    })
}

static CRASH: LazyLock<Option<Crash>> =
    LazyLock::new(|| parse(&std::env::var("PULSAR_CRASH_PANEL").ok()?));

impl Crash {
    fn go_off(&self, at: Phase) {
        if self.phase == at
            && self
                .left
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
        {
            panic!("PULSAR_CRASH_PANEL: {} at {at:?}", self.panel);
        }
    }
}

/// The content of the panel `name`, shown as `id` keeps it: inside a boundary.
pub(crate) fn contain(
    id: impl Into<ElementId>,
    name: &str,
    content: impl IntoElement,
) -> impl IntoElement {
    contain_with(
        id,
        CRASH.as_ref().filter(|crash| crash.panel == name),
        content,
    )
}

fn contain_with(
    id: impl Into<ElementId>,
    crash: Option<&'static Crash>,
    content: impl IntoElement,
) -> impl IntoElement {
    let content = content.into_any_element();
    let content = match crash {
        Some(crash) => CrashOnPurpose { content, crash }.into_any_element(),
        None => content,
    };
    gpui::panic_boundary(id, content).fallback(failed)
}

/// What takes the place of a panel that could not be drawn.
fn failed(message: SharedString, retry: RetryPanicked, _: &mut Window, cx: &mut App) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_3()
        .bg(cx.theme().background)
        .child(Icon::new(IconName::TriangleAlert).text_color(cx.theme().warning))
        .child(
            gpui::div()
                .text_sm()
                .child(t!("Dock.Panel Failed").to_string()),
        )
        .child(
            gpui::div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(message),
        )
        .child(
            gpui::div()
                .debug_selector(|| "retry-panel-button".into())
                .child(
                    Button::new("retry-panel")
                        .small()
                        .label(t!("Dock.Panel Retry").to_string())
                        .on_click(move |_, window, cx| retry(window, cx)),
                ),
        )
        .debug_selector(|| "panel-failed".into())
        .into_any_element()
}

/// A panel's content that panics while the switch has draws left.
struct CrashOnPurpose {
    content: AnyElement,
    crash: &'static Crash,
}

impl IntoElement for CrashOnPurpose {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for CrashOnPurpose {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.crash.go_off(Phase::Layout);
        (self.content.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.content.prepaint(window, cx);
        self.crash.go_off(Phase::Prepaint);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.content.paint(window, cx);
        self.crash.go_off(Phase::Paint);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, sync::Arc};

    // Not `gpui::*`: it has a `test` of its own.
    use gpui::{
        px, size, AppContext as _, Axis, Context, Entity, EventEmitter, FocusHandle, Focusable,
        InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render, Styled as _,
        TestAppContext, Window,
    };

    use super::{parse, Phase};
    use crate::dock::{DockArea, DockItem, Panel, PanelEvent, PanelView};

    struct Probe {
        name: &'static str,
        broken: Rc<Cell<bool>>,
        focus: FocusHandle,
    }

    impl EventEmitter<PanelEvent> for Probe {}

    impl Focusable for Probe {
        fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Panel for Probe {
        fn panel_name(&self) -> &'static str {
            self.name
        }
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            assert!(!self.broken.get(), "{} is broken", self.name);
            let name = self.name;
            gpui::div().size_full().debug_selector(move || name.into())
        }
    }

    #[gpui::test]
    fn a_broken_panel_leaves_the_others_and_can_be_tried_again(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let broken = Rc::new(Cell::new(false));
        let mut panels: Vec<Entity<Probe>> = Vec::new();
        let flag = broken.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let dock = cx.new(|cx| DockArea::new("test-dock", None, window, cx));
            let weak = dock.downgrade();
            let items = ["left", "right"]
                .into_iter()
                .map(|name| {
                    let broken = if name == "left" {
                        flag.clone()
                    } else {
                        Default::default()
                    };
                    let panel = cx.new(|cx| Probe {
                        name,
                        broken,
                        focus: cx.focus_handle(),
                    });
                    panels.push(panel.clone());
                    DockItem::tabs(
                        vec![Arc::new(panel) as Arc<dyn PanelView>],
                        Some(0),
                        &weak,
                        window,
                        cx,
                    )
                })
                .collect();
            let split = DockItem::split_with_sizes(
                Axis::Horizontal,
                items,
                vec![Some(px(400.)), Some(px(400.))],
                &weak,
                window,
                cx,
            );
            dock.update(cx, |dock, cx| dock.set_center(split, window, cx));
            Host(dock)
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("left").is_some());
        assert!(cx.debug_bounds("panel-failed").is_none());

        broken.set(true);
        panels[0].update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let failed = cx.debug_bounds("panel-failed").expect("the fallback");
        assert!(failed.size.width > px(100.) && failed.size.height > px(100.));
        assert!(
            cx.debug_bounds("right").is_some(),
            "the other panel is there"
        );

        broken.set(false);
        let again = cx.debug_bounds("retry-panel-button").expect("a button");
        cx.simulate_click(again.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("panel-failed").is_none());
        let left = cx.debug_bounds("left").expect("drawn again");
        assert!(left.size.width > px(100.) && left.size.height > px(100.));
    }

    struct Switched(&'static super::Crash);

    impl Render for Switched {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let content = gpui::div().size_full().debug_selector(|| "content".into());
            gpui::div()
                .size_full()
                .child(super::contain_with("switched", Some(self.0), content))
        }
    }

    #[gpui::test]
    fn the_switch_crashes_each_phase_as_often_as_it_says(cx: &mut TestAppContext) {
        cx.update(crate::init);
        for phase in ["layout", "prepaint", "paint"] {
            let crash = Box::leak(Box::new(parse(&format!("x:{phase}:2")).unwrap()));
            let (view, cx) = cx.add_window_view(|_, _| Switched(crash));
            cx.run_until_parked();
            for draw in 0..2 {
                let failed = cx.debug_bounds("panel-failed");
                assert!(failed.is_some(), "{phase} {draw}");
                let again = cx.debug_bounds("retry-panel-button").expect("a button");
                cx.simulate_click(again.center(), Modifiers::default());
                cx.run_until_parked();
                view.update(cx, |_, cx| cx.notify());
                cx.run_until_parked();
            }
            assert!(cx.debug_bounds("panel-failed").is_none(), "{phase}");
            assert!(cx.debug_bounds("content").is_some(), "{phase}");
        }
    }

    struct Host(Entity<DockArea>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div().size_full().child(self.0.clone())
        }
    }

    #[test]
    fn the_switch_names_a_panel_a_phase_and_a_count() {
        let crash = parse("properties:paint:2").expect("a switch");
        assert_eq!(crash.panel, "properties");
        assert_eq!(crash.phase, Phase::Paint);
        assert_eq!(crash.left.into_inner(), 2);
        assert_eq!(
            parse("Level Editor:layout")
                .expect("once")
                .left
                .into_inner(),
            1
        );
        for bad in ["", "properties", "properties:later", ":paint", "a:paint:x"] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
    }
}
