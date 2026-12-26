//! A closed tab is released, not kept alive by the dock's own panel list.

use std::sync::Arc;

use gpui::{
    div, px, size, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext,
    WeakEntity, Window,
};
use ui::dock::{DockArea, DockItem, DockPlacement, Panel, PanelEvent, PanelView, TabPanel};

struct Page(FocusHandle);

impl EventEmitter<PanelEvent> for Page {}

impl Focusable for Page {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.0.clone()
    }
}

impl Panel for Page {
    fn panel_name(&self) -> &'static str {
        "Page"
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

struct Host(Entity<DockArea>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear());
    }
}

/// Close the first of two tabs, in the center or in the left dock.
fn close_one(cx: &mut TestAppContext, placement: DockPlacement) {
    cx.update(ui::init);
    let mut found: Option<(Entity<TabPanel>, WeakEntity<Page>, WeakEntity<Page>)> = None;
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            window.resize(size(px(800.), px(600.)));
            let dock = cx.new(|cx| DockArea::new("test-dock", None, window, cx));
            let weak = dock.downgrade();
            let closed = cx.new(|cx| Page(cx.focus_handle()));
            let kept = cx.new(|cx| Page(cx.focus_handle()));
            let views: Vec<Arc<dyn PanelView>> =
                vec![Arc::new(closed.clone()), Arc::new(kept.clone())];
            let item = DockItem::tabs(views, Some(0), &weak, window, cx);
            if let DockItem::Tabs { view, .. } = &item {
                found = Some((view.clone(), closed.downgrade(), kept.downgrade()));
            }
            dock.update(cx, |dock, cx| match placement {
                DockPlacement::Left => dock.set_left_dock(item, None, true, window, cx),
                _ => dock.set_center(item, window, cx),
            });
            cx.new(|_| Host(dock))
        })
        .expect("window")
    });
    let (tabs, closed, kept) = found.expect("tabs");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    draw(&mut cx);

    tabs.update_in(&mut cx, |tabs, window, cx| {
        let first = tabs.all_panels()[0].clone();
        tabs.remove_panel(first, window, cx);
    });
    draw(&mut cx);

    assert!(
        closed.upgrade().is_none(),
        "the closed panel is still alive"
    );
    assert!(kept.upgrade().is_some());
}

#[gpui::test]
fn closing_a_center_tab_releases_the_panel(cx: &mut TestAppContext) {
    close_one(cx, DockPlacement::Center);
}

#[gpui::test]
fn closing_a_dock_tab_releases_the_panel(cx: &mut TestAppContext) {
    close_one(cx, DockPlacement::Left);
}
