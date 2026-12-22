//! Closing tabs with unsaved changes asks first and names what would be lost.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    div, px, size, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, Modifiers, ParentElement as _, Render, SharedString, Styled as _, TestAppContext,
    VisualTestContext, Window,
};
use ui::{
    confirm::Confirmation,
    dock::{unsaved_panel_names, DockArea, DockItem, Panel, PanelEvent, PanelView, TabPanel},
};

struct Page {
    name: &'static str,
    unsaved: bool,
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
        self.name
    }

    fn tab_unsaved(&self, _: &App) -> bool {
        self.unsaved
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

struct Fixture {
    dock: Entity<DockArea>,
    tabs: Entity<TabPanel>,
    cx: VisualTestContext,
}

/// One tab group with `pages` (name, has unsaved changes).
fn open(cx: &mut TestAppContext, pages: &[(&'static str, bool)]) -> Fixture {
    cx.update(ui::init);
    let mut found = None;
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            window.resize(size(px(800.), px(600.)));
            let dock = cx.new(|cx| DockArea::new("test-dock", None, window, cx));
            let weak = dock.downgrade();
            let views: Vec<Arc<dyn PanelView>> = pages
                .iter()
                .map(|&(name, unsaved)| {
                    Arc::new(cx.new(|cx| Page {
                        name,
                        unsaved,
                        focus: cx.focus_handle(),
                    })) as Arc<dyn PanelView>
                })
                .collect();
            let item = DockItem::tabs(views, Some(0), &weak, window, cx);
            if let DockItem::Tabs { view, .. } = &item {
                found = Some((dock.clone(), view.clone()));
            }
            dock.update(cx, |dock, cx| dock.set_center(item, window, cx));
            cx.new(|_| Host { dock })
        })
        .expect("window")
    });
    cx.run_until_parked();
    let (dock, tabs) = found.expect("center tabs");
    let mut fixture = Fixture {
        dock,
        tabs,
        cx: VisualTestContext::from_window(window.into(), cx),
    };
    draw(&mut fixture);
    fixture
}

fn draw(f: &mut Fixture) {
    for _ in 0..2 {
        f.cx.run_until_parked();
        f.cx.update(|window, cx| window.draw(cx).clear());
    }
}

fn names(f: &mut Fixture) -> Vec<&'static str> {
    f.tabs.read_with(&f.cx, |tabs, cx| {
        tabs.all_panels()
            .iter()
            .map(|panel| panel.panel_name(cx))
            .collect()
    })
}

fn close_all(f: &mut Fixture) {
    let tabs = f.tabs.clone();
    tabs.update_in(&mut f.cx, |tabs, window, cx| {
        let panels = tabs.all_panels();
        tabs.close_panels(panels, window, cx)
    });
    draw(f);
}

fn asking(f: &mut Fixture) -> bool {
    f.tabs
        .read_with(&f.cx, |tabs, cx| tabs.is_confirming_close(cx))
}

fn click(f: &mut Fixture, selector: &'static str) {
    let at = f.cx.debug_bounds(selector).expect("button").center();
    f.cx.simulate_click(at, Modifiers::default());
    draw(f);
}

#[gpui::test]
fn saved_tabs_close_without_a_question(cx: &mut TestAppContext) {
    let mut f = open(cx, &[("first", false), ("second", false), ("third", false)]);
    let tabs = f.tabs.clone();
    tabs.update_in(&mut f.cx, |tabs, window, cx| {
        let panels = tabs.all_panels();
        tabs.close_panels(panels[1..].to_vec(), window, cx)
    });
    draw(&mut f);
    assert!(!asking(&mut f));
    assert_eq!(names(&mut f), ["first"]);
}

#[gpui::test]
fn unsaved_tabs_stay_until_the_answer_is_yes(cx: &mut TestAppContext) {
    let mut f = open(cx, &[("first", false), ("second", true), ("third", false)]);
    close_all(&mut f);
    assert!(asking(&mut f));
    assert_eq!(names(&mut f), ["first", "second", "third"]);

    click(&mut f, "confirm-cancel");
    assert!(!asking(&mut f));
    assert_eq!(names(&mut f), ["first", "second", "third"]);

    close_all(&mut f);
    click(&mut f, "confirm-ok");
    assert!(names(&mut f).is_empty());
}

#[gpui::test]
fn close_all_saved_keeps_the_unsaved_ones(cx: &mut TestAppContext) {
    let mut f = open(cx, &[("first", true), ("second", false), ("third", true)]);
    let tabs = f.tabs.clone();
    tabs.update_in(&mut f.cx, |tabs, window, cx| {
        tabs.close_all_saved_tabs(window, cx)
    });
    draw(&mut f);
    assert!(!asking(&mut f));
    assert_eq!(names(&mut f), ["first", "third"]);
}

#[gpui::test]
fn the_dock_names_what_a_window_close_would_lose(cx: &mut TestAppContext) {
    let f = open(cx, &[("first", true), ("second", false), ("third", true)]);
    let lost = f
        .dock
        .read_with(&f.cx, |dock, cx| unsaved_panel_names(dock, cx));
    let lost: Vec<&str> = lost.iter().map(SharedString::as_ref).collect();
    assert_eq!(lost, ["first", "third"]);
}

#[gpui::test]
fn the_question_names_what_is_lost(cx: &mut TestAppContext) {
    cx.update(ui::init);
    let what = Confirmation::discard_unsaved(&["a.physmat".into(), "b.widget".into()]);
    let text = what.text().expect("a message");
    assert!(text.contains("a.physmat, b.widget"), "{text}");
}

#[gpui::test]
fn a_window_question_runs_only_on_yes(cx: &mut TestAppContext) {
    cx.update(ui::init);
    let answers = Rc::new(Cell::new(0));

    struct Blank;
    impl Render for Blank {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .children(ui::Root::render_modal_layer(window, cx))
        }
    }
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            let page = cx.new(|_| Blank);
            cx.new(|cx| ui::Root::new(page.into(), window, cx))
        })
        .expect("window")
    });
    let mut cx = VisualTestContext::from_window(window.into(), cx);

    for (key, expected) in [("escape", 0), ("enter", 1)] {
        let answered = answers.clone();
        cx.update(|window, cx| {
            Confirmation::discard_unsaved(&["level".into()])
                .ask_window(window, cx, move |_, _| answered.set(answered.get() + 1))
        });
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear());
        }
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(answers.get(), expected, "after {key}");
    }
}
