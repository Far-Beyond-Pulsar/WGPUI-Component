//! The focus ring for controls that are not text inputs.

use ::collab::{FieldRef, Sharing};
use gpui::{
    div, prelude::FluentBuilder as _, px, rgb, AnyElement, App, InteractiveElement as _, IntoElement,
    ParentElement, RenderOnce, Styled as _, Window,
};
use smallvec::SmallVec;

use super::Shared;

/// Wrap a checkbox, dropdown, slider, colour well or any other control to show
/// who else is on it: a ring in their colour and their names. Touching the
/// control shares that this participant is there. Without a session, or for a
/// field that is not replicated, the children are returned untouched in a plain
/// box.
///
/// The value itself goes through [`Shared::set_value`] / [`Shared::value`] (or
/// the `bind_*` helpers).
#[derive(IntoElement)]
pub struct SharedField {
    field: FieldRef,
    children: SmallVec<[AnyElement; 1]>,
}

impl SharedField {
    pub fn new(field: FieldRef) -> Self {
        SharedField { field, children: SmallVec::new() }
    }
}

impl ParentElement for SharedField {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for SharedField {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let shared = Shared::get(cx).filter(|s| s.sharing(&self.field) != Sharing::Local);
        let Some(shared) = shared else {
            return div().children(self.children);
        };
        let peers = shared.cursors(&self.field);
        let field = self.field.clone();
        let enter = shared.clone();
        let mine = self.field;
        let leave = shared;
        div()
            .relative()
            .on_any_mouse_down(move |_, _, cx| enter.set_focus(Some(field.clone()), cx))
            .on_mouse_down_out(move |_, _, cx| {
                if leave.focused_field().as_ref() == Some(&mine) {
                    leave.set_focus(None, cx);
                }
            })
            .children(self.children)
            .when_some(peers.first().map(|p| p.color), |el, color| {
                let names = peers.iter().map(|p| &*p.name).collect::<Vec<_>>().join(", ");
                el.child(
                    div()
                        .absolute()
                        .top(px(-3.))
                        .bottom(px(-3.))
                        .left(px(-3.))
                        .right(px(-3.))
                        .border_2()
                        .rounded(px(4.))
                        .border_color(rgb(color)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(-14.))
                        .right(px(0.))
                        .px(px(4.))
                        .rounded(px(3.))
                        .bg(rgb(color))
                        .text_color(gpui::black())
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .whitespace_nowrap()
                        .child(names),
                )
            })
    }
}
