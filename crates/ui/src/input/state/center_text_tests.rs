use super::*;
use crate::input::{NumberInput, TextInput};
use gpui::{
    div, point, px, size, AppContext, Context, Entity, IntoElement, ParentElement as _, Pixels,
    Render, Styled as _, TestAppContext, VisualTestContext, Window,
};

struct Fields {
    centered: Entity<InputState>,
    plain: Entity<InputState>,
    number: Entity<InputState>,
}

impl Render for Fields {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(
                div()
                    .w(px(200.))
                    .child(TextInput::new(&self.centered).center_text(true)),
            )
            .child(div().w(px(200.)).child(TextInput::new(&self.plain)))
            .child(NumberInput::new(&self.number).w(px(200.)).center_text())
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
}

/// Left edge of the drawn text, and the width of the text.
fn text_left_and_width(input: &Entity<InputState>, cx: &mut VisualTestContext) -> (Pixels, Pixels) {
    input.read_with(cx, |input, _| {
        let layout = input.last_layout.as_ref().unwrap();
        (
            input.last_bounds.unwrap().origin.x,
            layout.lines[0].size(layout.line_height).width,
        )
    })
}

/// The index a click `x` to the right of the start of the drawn text lands on.
fn index_at(input: &Entity<InputState>, x: Pixels, cx: &mut VisualTestContext) -> usize {
    input.read_with(cx, |input, _| {
        let bounds = input.last_bounds.unwrap();
        input.index_for_mouse_position(point(bounds.origin.x + x, bounds.origin.y + px(1.)))
    })
}

#[gpui::test]
fn centered_text_moves_and_clicks_follow_it(cx: &mut TestAppContext) {
    cx.update(crate::init);
    let (view, cx) = cx.add_window_view(|window, cx| Fields {
        centered: cx.new(|cx| InputState::new(window, cx).default_value("-14")),
        plain: cx.new(|cx| InputState::new(window, cx).default_value("-14")),
        number: cx.new(|cx| InputState::new(window, cx).default_value("-14")),
    });
    cx.simulate_resize(size(px(400.), px(200.)));

    draw(cx);
    let (centered, plain, number) = view.read_with(cx, |view, _| {
        (
            view.centered.clone(),
            view.plain.clone(),
            view.number.clone(),
        )
    });
    let (plain_left, width) = text_left_and_width(&plain, cx);
    let (centered_left, centered_width) = text_left_and_width(&centered, cx);
    assert_eq!(width, centered_width);
    assert!(
        centered_left > plain_left,
        "{centered_left:?} {plain_left:?}"
    );
    assert!(number.read_with(cx, |input, _| input
        .last_layout
        .as_ref()
        .unwrap()
        .center_offset
        .is_some()));

    assert_eq!(index_at(&centered, px(0.), cx), 0);
    assert_eq!(index_at(&centered, -px(20.), cx), 0);
    assert_eq!(index_at(&centered, width, cx), 3);
    assert_eq!(index_at(&centered, width + px(20.), cx), 3);

    // Too long to fit: starts at the left like any other input.
    cx.update(|window, cx| {
        for input in [&centered, &plain] {
            input.update(cx, |input, cx| {
                input.set_value("1234567890".repeat(6), window, cx)
            });
        }
    });
    draw(cx);
    assert!(centered.read_with(cx, |input, _| input
        .last_layout
        .as_ref()
        .unwrap()
        .center_offset
        .is_none()));
}
