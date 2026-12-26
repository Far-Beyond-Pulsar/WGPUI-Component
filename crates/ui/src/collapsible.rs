use gpui::{
    div, prelude::FluentBuilder as _, AnyElement, App, ElementId, InteractiveElement as _,
    IntoElement, ParentElement, RenderOnce, StyleRefinement, Styled, Window,
};

use crate::StyledExt;

/// An interactive element which expands/collapses.
#[derive(IntoElement)]
pub struct Collapsible {
    style: StyleRefinement,
    keep_mounted_id: Option<ElementId>,
    open: bool,
    children: Vec<AnyElement>,
    content: Vec<AnyElement>,
}

impl Collapsible {
    /// Creates a new `Collapsible` instance.
    pub fn new() -> Self {
        Self {
            style: StyleRefinement::default(),
            keep_mounted_id: None,
            open: false,
            children: Vec::new(),
            content: Vec::new(),
        }
    }

    /// Sets whether the collapsible is open. default is false.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Keeps the content mounted under a stable identity while closed, clipped
    /// to zero height, so element state inside it survives. The open and close
    /// are not animated.
    pub fn motion_id(mut self, id: impl Into<ElementId>) -> Self {
        self.keep_mounted_id = Some(id.into());
        self
    }

    /// Sets the content of the collapsible.
    ///
    /// If `open` is false, content will be hidden.
    pub fn content(mut self, content: impl IntoElement) -> Self {
        self.content.push(content.into_any_element());
        self
    }
}

impl Styled for Collapsible {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for Collapsible {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Collapsible {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let open = self.open;
        let content = self.content;

        div()
            .v_flex()
            .children(self.children)
            .map(|this| match self.keep_mounted_id {
                Some(id) => this.child(
                    div()
                        .id(id)
                        .when(!open, |content| content.h_0().overflow_hidden())
                        .children(content),
                ),
                None if open => this.children(content),
                None => this,
            })
            .refine_style(&self.style)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{div, px, Context, InteractiveElement as _, Render, TestAppContext};

    use super::*;

    struct Harness(bool);

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Collapsible::new()
                .open(self.0)
                .child(
                    div()
                        .debug_selector(|| "collapsible-trigger".into())
                        .size(px(10.)),
                )
                .content(
                    div()
                        .debug_selector(|| "collapsible-content".into())
                        .size(px(10.)),
                )
        }
    }

    #[gpui::test]
    fn facade_preserves_vertical_layout_and_visibility(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Harness(true));
        cx.update(|window, cx| window.draw(cx).clear());
        let trigger = cx.debug_bounds("collapsible-trigger").unwrap();
        let content = cx.debug_bounds("collapsible-content").unwrap();
        assert!(trigger.origin.y < content.origin.y);

        let (_, cx) = cx.add_window_view(|_, _| Harness(false));
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("collapsible-trigger").is_some());
        assert!(cx.debug_bounds("collapsible-content").is_none());
    }

    #[gpui::test]
    fn motion_id_keeps_closed_content_mounted(cx: &mut TestAppContext) {
        struct MountedHarness;

        impl Render for MountedHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                Collapsible::new()
                    .motion_id("details-motion")
                    .open(false)
                    .content(
                        div()
                            .debug_selector(|| "motion-content".into())
                            .size(px(10.)),
                    )
            }
        }

        let (_, cx) = cx.add_window_view(|_, _| MountedHarness);
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("motion-content").is_some());
    }
}
