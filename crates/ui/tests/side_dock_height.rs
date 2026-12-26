//! A side dock keeps its height when the dock area sits in a flex column whose
//! height comes from the flex layout, and the other side's saved split adds up
//! to exactly that height.

use std::sync::Arc;

use gpui::{
    div, px, size, App, AppContext as _, Axis, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window,
};
use ui::dock::{DockArea, DockItem, Panel, PanelEvent, PanelView};

struct Page {
    name: &'static str,
    focus: FocusHandle,
}

impl EventEmitter<PanelEvent> for Page {}

impl Focusable for Page {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Panel for Page {
    fn panel_name(&self) -> &'static str {
        "Page"
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let name = self.name;
        div().size_full().debug_selector(move || name.to_string())
    }
}

/// An editor tab: a toolbar, then the dock area in what is left.
struct Host(Entity<DockArea>, u8);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let dock = self.0.clone();
        let tab = div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().h(px(32.)).flex_none());
        match self.1 {
            0 => tab.child(dock),
            1 => tab.child(div().flex_1().child(dock)),
            2 => tab.child(div().flex_1().flex().flex_col().child(dock)),
            3 => tab.child(div().flex_1().min_h_0().child(dock)),
            _ => tab.child(div().flex_1().min_h_0().flex().flex_col().child(dock)),
        }
    }
}

fn page(name: &'static str, cx: &mut App) -> Vec<Arc<dyn PanelView>> {
    vec![Arc::new(cx.new(|cx| Page {
        name,
        focus: cx.focus_handle(),
    }))]
}

#[gpui::test]
fn a_side_dock_with_one_tab_group_has_height(cx: &mut TestAppContext) {
    cx.update(ui::init);
    let mut failures = Vec::new();
    for variant in 0..5 {
        check(cx, variant, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn check(cx: &mut TestAppContext, variant: u8, failures: &mut Vec<String>) {
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            window.resize(size(px(1200.), px(758.)));
            let dock = cx.new(|cx| DockArea::new("test-dock", None, window, cx));
            let weak = dock.downgrade();
            let top = DockItem::tabs(page("top", cx), None, &weak, window, cx);
            let bottom = DockItem::tabs(page("bottom", cx), None, &weak, window, cx);
            // 446 + 280 is all of the 726 under the toolbar.
            let left = DockItem::split_with_sizes(
                Axis::Vertical,
                vec![top, bottom],
                vec![Some(px(446.)), Some(px(280.))],
                &weak,
                window,
                cx,
            );
            let center = DockItem::tabs(page("center", cx), None, &weak, window, cx);
            let right = DockItem::tabs(page("right", cx), None, &weak, window, cx);
            dock.update(cx, |dock, cx| {
                dock.set_center(center, window, cx);
                dock.set_left_dock(left, Some(px(300.)), true, window, cx);
                dock.set_right_dock(right, Some(px(300.)), true, window, cx);
            });
            cx.new(|_| Host(dock, variant))
        })
        .expect("window")
    });
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    // The first frame, as a restored layout is first shown.
    for frame in 0..3 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear());
        for name in ["center", "right"] {
            let bounds = cx.debug_bounds(name);
            if !bounds.is_some_and(|bounds| bounds.size.height > px(600.)) {
                failures.push(format!(
                    "variant {variant}, frame {frame}: {name} is {bounds:?}"
                ));
            }
        }
    }
}
