//! When another participant's caret changes, the named inputs redraw and a
//! cached view beside them is not rebuilt.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, point, px, size, AnyView, AppContext as _, Context, Entity, IntoElement,
    ParentElement as _, Render, StyleRefinement, Styled as _, TestAppContext, VisualTestContext,
    Window,
};
use ui::input::{CaretHub, CaretSource, Input, InputState};

struct Peers;

impl CaretSource for Peers {
    fn carets(&self, _: &str) -> Vec<(u32, usize)> {
        Vec::new()
    }
    fn set_local(&self, _: &str, _: Option<usize>) {}
}

/// A view holding the named input, or a bystander; counts its renders.
struct Counted {
    renders: Rc<Cell<usize>>,
    input: Option<Entity<InputState>>,
}

impl Render for Counted {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div()
            .size_full()
            .children(self.input.as_ref().map(Input::new))
    }
}

struct Host {
    field: Entity<Counted>,
    bystander: Entity<Counted>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let cached = |entity: &Entity<Counted>| {
            AnyView::from(entity.clone()).cached(StyleRefinement::default().w(px(200.)).h(px(40.)))
        };
        div()
            .size_full()
            .child(cached(&self.field))
            .child(cached(&self.bystander))
    }
}

#[gpui::test]
fn a_change_of_carets_redraws_only_the_named_inputs(cx: &mut TestAppContext) {
    cx.update(ui::init);
    cx.update(|cx| cx.set_global(CaretHub(Arc::new(Peers))));
    let field_renders = Rc::new(Cell::new(0));
    let bystander_renders = Rc::new(Cell::new(0));
    let (f, b) = (field_renders.clone(), bystander_renders.clone());
    let window = cx.update(|cx| {
        cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(400.), px(300.)),
                ))),
                ..Default::default()
            },
            move |window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx));
                input.update(cx, |input, _| input.set_collab_field("Name"));
                let field = cx.new(|_| Counted {
                    renders: f,
                    input: Some(input),
                });
                let bystander = cx.new(|_| Counted {
                    renders: b,
                    input: None,
                });
                cx.new(|_| Host { field, bystander })
            },
        )
        .expect("window")
    });
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let before = (field_renders.get(), bystander_renders.get());

    cx.update(|_, cx| CaretHub::carets_changed(cx));
    cx.run_until_parked();

    assert!(
        field_renders.get() > before.0,
        "the input's view did not redraw"
    );
    assert_eq!(
        bystander_renders.get(),
        before.1,
        "an unrelated view redrew"
    );
}
