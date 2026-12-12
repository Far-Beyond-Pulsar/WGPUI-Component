//! Every panel of a `TabPanel` is told whether it is the displayed tab, also
//! the ones a layout restore never switched to: a panel that is not told it is
//! hidden believes it is shown (a level viewport then keeps drawing).

use std::sync::{Arc, Mutex};

use gpui::{
    div, px, size, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, Window,
};
use ui::dock::{DockArea, DockItem, Panel, PanelEvent, PanelView, TabPanel};

struct Page {
    name: &'static str,
    focus: FocusHandle,
    /// Every `set_active` it heard, in order.
    heard: Arc<Mutex<Vec<bool>>>,
}

impl EventEmitter<PanelEvent> for Page {}

impl Focusable for Page {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Panel for Page {
    fn panel_name(&self) -> &'static str {
        self.name
    }

    fn set_active(&mut self, active: bool, _: &mut Window, _: &mut App) {
        self.heard.lock().unwrap().push(active);
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

struct Host {
    dock: Entity<DockArea>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.dock.clone())
    }
}

type Heard = Vec<Arc<Mutex<Vec<bool>>>>;

/// Three tabs restored with the middle one in front.
fn open(cx: &mut TestAppContext, active: usize) -> (Entity<TabPanel>, Heard) {
    cx.update(ui::init);
    let mut tabs = None;
    let mut heard: Heard = Vec::new();
    cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            window.resize(size(px(800.), px(600.)));
            let dock = cx.new(|cx| DockArea::new("test-dock", None, window, cx));
            let weak = dock.downgrade();
            let mut views: Vec<Arc<dyn PanelView>> = Vec::new();
            for name in ["first", "second", "third"] {
                let log = Arc::new(Mutex::new(Vec::new()));
                heard.push(log.clone());
                let page = cx.new(|cx| Page {
                    name,
                    focus: cx.focus_handle(),
                    heard: log,
                });
                views.push(Arc::new(page));
            }
            let item = DockItem::tabs(views, Some(active), &weak, window, cx);
            if let DockItem::Tabs { view, .. } = &item {
                tabs = Some(view.clone());
            }
            dock.update(cx, |dock, cx| dock.set_center(item, window, cx));
            cx.new(|_| Host { dock })
        })
        .expect("window");
    });
    cx.run_until_parked();
    (tabs.expect("tabs"), heard)
}

fn last(heard: &Heard, ix: usize) -> Option<bool> {
    heard[ix].lock().unwrap().last().copied()
}

#[gpui::test]
fn a_restored_group_tells_every_panel_its_net_state(cx: &mut TestAppContext) {
    let (_tabs, heard) = open(cx, 1);
    assert_eq!(last(&heard, 0), Some(false), "first");
    assert_eq!(last(&heard, 1), Some(true), "second");
    assert_eq!(
        last(&heard, 2),
        Some(false),
        "the last tab was never switched to or from, and must still hear it is hidden"
    );
}

#[gpui::test]
fn switching_tabs_tells_only_the_two_that_changed(cx: &mut TestAppContext) {
    let (tabs, heard) = open(cx, 0);
    let before: Vec<usize> = heard.iter().map(|h| h.lock().unwrap().len()).collect();
    cx.update(|cx| {
        let window = cx.windows()[0];
        window
            .update(cx, |_, window, cx| {
                tabs.update(cx, |tabs, cx| tabs.set_active_tab(2, window, cx));
            })
            .unwrap();
    });
    cx.run_until_parked();
    let after: Vec<usize> = heard.iter().map(|h| h.lock().unwrap().len()).collect();
    assert_eq!(after[1], before[1], "the middle tab heard nothing new");
    assert_eq!(last(&heard, 0), Some(false));
    assert_eq!(last(&heard, 2), Some(true));
}
