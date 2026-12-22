//! Panel-scoped confirmation prompts (`ui::confirm`).

use std::{cell::Cell, rc::Rc};

use gpui::{point, size, Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext};

use gpui::{
    div, px, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, Styled as _, Window,
};
use ui::{
    button::ButtonVariant,
    confirm::{ConfirmHost, Confirmation},
};

struct Panel {
    confirm: ConfirmHost,
    focus: FocusHandle,
    keys: usize,
    clicks: usize,
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, _, _, _| this.keys += 1))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.clicks += 1),
            );
        self.confirm.wrap(content)
    }
}

/// Two editors side by side, 400 by 600 each.
struct Shell {
    panels: Vec<Entity<Panel>>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().flex().size_full().children(
            self.panels
                .iter()
                .map(|panel| div().w(px(400.)).h_full().child(panel.clone())),
        )
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    cx.update(|window, cx| window.draw(cx).clear());
}

fn open_window(cx: &mut TestAppContext) -> (Entity<Shell>, &mut VisualTestContext) {
    cx.update(ui::init);
    let (shell, cx) = cx.add_window_view(|_, cx| Shell {
        panels: (0..2)
            .map(|_| {
                cx.new(|cx| Panel {
                    confirm: ConfirmHost::new(cx),
                    focus: cx.focus_handle(),
                    keys: 0,
                    clicks: 0,
                })
            })
            .collect(),
    });
    cx.simulate_resize(size(px(800.), px(600.)));
    draw(cx);
    (shell, cx)
}

fn panel(shell: &Entity<Shell>, ix: usize, cx: &mut VisualTestContext) -> Entity<Panel> {
    shell.read_with(cx, |shell, _| shell.panels[ix].clone())
}

/// Focus the panel, then ask; `answers` counts confirmations.
fn ask(panel: &Entity<Panel>, answers: &Rc<Cell<usize>>, cx: &mut VisualTestContext) -> bool {
    let answers = answers.clone();
    let asked = panel.update_in(cx, |panel, window, cx| {
        if !panel.confirm.is_open(cx) {
            window.focus(&panel.focus, cx);
        }
        let what = Confirmation::new("Delete?")
            .message("Gone for good.")
            .danger();
        panel.confirm.ask(what, window, cx, move |_, _, _| {
            answers.set(answers.get() + 1)
        })
    });
    draw(cx);
    asked
}

fn open_and_focused(panel: &Entity<Panel>, cx: &mut VisualTestContext) -> (bool, bool) {
    panel.update_in(cx, |panel, window, cx| {
        (panel.confirm.is_open(cx), panel.focus.is_focused(window))
    })
}

#[gpui::test]
fn enter_confirms_and_focus_returns(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let left = panel(&shell, 0, cx);
    let answers = Rc::new(Cell::new(0));
    assert!(ask(&left, &answers, cx));
    assert_eq!(open_and_focused(&left, cx), (true, false));

    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!(answers.get(), 1);
    assert_eq!(open_and_focused(&left, cx), (false, true));
}

#[gpui::test]
fn escape_cancels_and_focus_returns(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let left = panel(&shell, 0, cx);
    let answers = Rc::new(Cell::new(0));
    ask(&left, &answers, cx);

    cx.simulate_keystrokes("escape");
    draw(cx);
    assert_eq!(answers.get(), 0);
    assert_eq!(open_and_focused(&left, cx), (false, true));
}

#[gpui::test]
fn the_prompt_covers_only_the_panel_that_asked(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let (left, right) = (panel(&shell, 0, cx), panel(&shell, 1, cx));
    ask(&left, &Rc::default(), cx);

    let covered: Bounds<Pixels> = cx.debug_bounds("confirm-backdrop").unwrap();
    assert_eq!(covered.origin, point(px(0.), px(0.)));
    assert_eq!(covered.size, size(px(400.), px(600.)));

    cx.simulate_click(point(px(10.), px(10.)), Modifiers::default());
    cx.simulate_click(point(px(600.), px(10.)), Modifiers::default());
    assert_eq!(left.read_with(cx, |p, _| p.clicks), 0);
    assert_eq!(right.read_with(cx, |p, _| p.clicks), 1);
}

#[gpui::test]
fn keys_at_the_prompt_do_not_reach_the_panel(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let left = panel(&shell, 0, cx);
    ask(&left, &Rc::default(), cx);

    cx.simulate_keystrokes("delete");
    assert_eq!(left.read_with(cx, |p, _| p.keys), 0);
}

#[gpui::test]
fn a_panel_shows_one_prompt_at_a_time(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let left = panel(&shell, 0, cx);
    let (first, second) = (Rc::default(), Rc::default());
    assert!(ask(&left, &first, cx));
    assert!(!ask(&left, &second, cx));

    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!((first.get(), second.get()), (1, 0));
    assert!(ask(&left, &second, cx));
}

#[gpui::test]
fn the_buttons_answer(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let left = panel(&shell, 0, cx);
    let answers = Rc::new(Cell::new(0));
    for (button, expected) in [("confirm-cancel", 0), ("confirm-ok", 1)] {
        ask(&left, &answers, cx);
        let at = cx.debug_bounds(button).unwrap().center();
        cx.simulate_click(at, Modifiers::default());
        draw(cx);
        assert_eq!(answers.get(), expected);
        assert_eq!(open_and_focused(&left, cx), (false, true));
    }
}

#[gpui::test]
fn closing_the_panel_drops_the_prompt(cx: &mut TestAppContext) {
    let (shell, cx) = open_window(cx);
    let answers = Rc::new(Cell::new(0));
    let left = panel(&shell, 0, cx);
    ask(&left, &answers, cx);
    let gone = left.downgrade();
    drop(left);
    shell.update(cx, |shell, cx| {
        shell.panels.remove(0);
        cx.notify();
    });
    draw(cx);

    assert!(
        gone.upgrade().is_none(),
        "the prompt must not keep its panel"
    );
    assert!(cx.debug_bounds("confirm-backdrop").is_none());
    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!(answers.get(), 0);
}

#[test]
fn a_destructive_action_is_drawn_as_one() {
    assert!(Confirmation::new("a").ok_variant() == ButtonVariant::Primary);
    assert!(Confirmation::new("a").danger().ok_variant() == ButtonVariant::Danger);
}
