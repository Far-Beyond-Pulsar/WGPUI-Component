use std::{cell::RefCell, rc::Rc};

use gpui::{
    anchored, deferred, div, prelude::FluentBuilder, px, relative, AnyElement, App, Context,
    Corner, DismissEvent, Element, ElementId, Entity, Focusable, GlobalElementId, Hitbox,
    HitboxBehavior, InspectorElementId, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, Position, Stateful, Style, Window,
};

use crate::menu::popup_menu::PopupMenu;

pub trait ContextMenuExt: ParentElement + Sized {
    fn context_menu(
        self,
        f: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.child(ContextMenu::new("context-menu").menu(f))
    }
}

impl<E> ContextMenuExt for Stateful<E> where E: ParentElement {}

/// A context menu that can be shown on right-click.
pub struct ContextMenu {
    id: ElementId,
    menu:
        Option<Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static>>,
    anchor: Corner,
}

impl ContextMenu {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            menu: None,
            anchor: Corner::TopLeft,
        }
    }

    #[must_use]
    pub fn menu<F>(mut self, builder: F) -> Self
    where
        F: Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    {
        self.menu = Some(Box::new(builder));
        self
    }

    fn with_element_state<R>(
        &mut self,
        id: &GlobalElementId,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut Self, &mut ContextMenuState, &mut Window, &mut App) -> R,
    ) -> R {
        window.with_optional_element_state::<ContextMenuState, _>(
            Some(id),
            |element_state, window| {
                let mut element_state = element_state.unwrap().unwrap_or_default();
                let result = f(self, &mut element_state, window, cx);
                (result, Some(element_state))
            },
        )
    }
}

impl IntoElement for ContextMenu {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

struct ContextMenuSharedState {
    menu_view: Option<Entity<PopupMenu>>,
    open: bool,
    position: Point<Pixels>,
}

pub struct ContextMenuState {
    menu_element: Option<AnyElement>,
    shared_state: Rc<RefCell<ContextMenuSharedState>>,
}

impl Default for ContextMenuState {
    fn default() -> Self {
        Self {
            menu_element: None,
            shared_state: Rc::new(RefCell::new(ContextMenuSharedState {
                menu_view: None,
                open: false,
                position: Default::default(),
            })),
        }
    }
}

impl Element for ContextMenu {
    type RequestLayoutState = ContextMenuState;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        // Set the layout style relative to the table view to get same size.
        style.position = Position::Absolute;
        style.flex_grow = 1.0;
        style.flex_shrink = 1.0;
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();

        let anchor = self.anchor;

        self.with_element_state(
            id.unwrap(),
            window,
            cx,
            |_, state: &mut ContextMenuState, window, cx| {
                let (position, open) = {
                    let shared_state = state.shared_state.borrow();
                    (shared_state.position, shared_state.open)
                };
                let menu_view = state.shared_state.borrow().menu_view.clone();
                let (menu_element, menu_layout_id) = if open {
                    let has_menu_item = menu_view
                        .as_ref()
                        .map(|menu| !menu.read(cx).is_empty())
                        .unwrap_or(false);

                    if has_menu_item {
                        let mut menu_element = deferred(
                            anchored()
                                .position(position)
                                .snap_to_window_with_margin(px(8.))
                                .anchor(anchor)
                                .when_some(menu_view, |this, menu| {
                                    // Focus the menu, so that can be handle the action.
                                    if !menu.focus_handle(cx).contains_focused(window, cx) {
                                        menu.focus_handle(cx).focus(window, cx);
                                    }

                                    this.child(div().occlude().child(menu.clone()))
                                }),
                        )
                        .with_priority(1)
                        .into_any();

                        let menu_layout_id = menu_element.request_layout(window, cx);
                        (Some(menu_element), Some(menu_layout_id))
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };

                let mut layout_ids = vec![];
                if let Some(menu_layout_id) = menu_layout_id {
                    layout_ids.push(menu_layout_id);
                }

                let layout_id = window.request_layout(style, layout_ids, cx);

                (
                    layout_id,
                    ContextMenuState {
                        menu_element,

                        ..Default::default()
                    },
                )
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: gpui::Bounds<gpui::Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        if let Some(menu_element) = &mut request_layout.menu_element {
            menu_element.prepaint(window, cx);
        }
        hitbox
    }

    fn paint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(menu_element) = &mut request_layout.menu_element {
            menu_element.paint(window, cx);
        }

        let Some(builder) = self.menu.take() else {
            return;
        };
        let hitbox = hitbox.clone();

        self.with_element_state(
            id.unwrap(),
            window,
            cx,
            |_view, state: &mut ContextMenuState, window, _| {
                let shared_state = state.shared_state.clone();
                // Opening and closing change only what this view draws: the
                // menu is part of it. `window.refresh()` here rebuilt every
                // cached view in the window.
                let owner_view = window.current_view();

                // When right mouse click, to build content menu, and show it at the mouse position.
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase.bubble()
                        && event.button == MouseButton::Right
                        && hitbox.is_hovered(window)
                    {
                        let menu = PopupMenu::build(window, cx, |menu, window, cx| {
                            (builder)(menu, window, cx)
                        });
                        if menu.read(cx).is_empty() {
                            return;
                        }
                        cx.stop_propagation();
                        let previous = window.focused(cx);
                        menu.update(cx, |menu, _| menu.give_focus_back_to(previous));

                        {
                            let mut shared_state = shared_state.borrow_mut();
                            shared_state.position = event.position;
                            shared_state.open = true;
                        }

                        window
                            .subscribe(&menu, cx, {
                                let shared_state = shared_state.clone();
                                move |_, _: &DismissEvent, _, cx| {
                                    shared_state.borrow_mut().open = false;
                                    cx.notify(owner_view);
                                }
                            })
                            .detach();

                        shared_state.borrow_mut().menu_view = Some(menu.clone());
                        cx.notify(owner_view);
                    }
                });
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, FocusHandle, Render, Styled, TestAppContext};

    #[derive(Clone, Copy)]
    enum Layout {
        OverlappingMenus,
        EmptyUpperMenu,
        ClippedMenu,
        OccludedMenu,
    }

    struct MenuTestView {
        layout: Layout,
        opened: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Render for MenuTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let opened = self.opened.clone();
            let menu = div()
                .id("lower")
                .absolute()
                .top_0()
                .left_0()
                .size(px(100.))
                .context_menu(move |menu, _, _| {
                    opened.borrow_mut().push("lower");
                    menu.menu_handler("Lower", |_, _| {})
                });
            let root = div().relative().size(px(120.));
            match self.layout {
                Layout::OverlappingMenus | Layout::EmptyUpperMenu => {
                    let opened = self.opened.clone();
                    let empty = matches!(self.layout, Layout::EmptyUpperMenu);
                    root.child(menu).child(
                        div()
                            .id("upper")
                            .absolute()
                            .top_0()
                            .left_0()
                            .size(px(100.))
                            .context_menu(move |menu, _, _| {
                                opened.borrow_mut().push("upper");
                                if empty {
                                    menu
                                } else {
                                    menu.menu_handler("Upper", |_, _| {})
                                }
                            }),
                    )
                }
                Layout::ClippedMenu => {
                    root.child(div().relative().size(px(50.)).overflow_hidden().child(menu))
                }
                Layout::OccludedMenu => root
                    .child(menu)
                    .child(div().absolute().top_0().left_0().size(px(100.)).occlude()),
            }
        }
    }

    fn right_click(cx: &mut TestAppContext, layout: Layout, x: f32) -> Vec<&'static str> {
        cx.update(crate::init);
        let opened = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view(|_, _| MenuTestView {
            layout,
            opened: opened.clone(),
        });
        cx.simulate_mouse_down(
            point(px(x), px(25.)),
            MouseButton::Right,
            Default::default(),
        );
        let result = opened.borrow().clone();
        result
    }

    #[gpui::test]
    fn only_the_topmost_context_menu_opens(cx: &mut TestAppContext) {
        assert_eq!(right_click(cx, Layout::OverlappingMenus, 25.), ["upper"]);
    }

    #[gpui::test]
    fn an_empty_menu_allows_the_underlying_menu_to_open(cx: &mut TestAppContext) {
        assert_eq!(
            right_click(cx, Layout::EmptyUpperMenu, 25.),
            ["upper", "lower"]
        );
    }

    #[gpui::test]
    fn context_menu_respects_clipping(cx: &mut TestAppContext) {
        assert!(right_click(cx, Layout::ClippedMenu, 75.).is_empty());
    }

    #[gpui::test]
    fn context_menu_opens_inside_the_visible_region(cx: &mut TestAppContext) {
        assert_eq!(right_click(cx, Layout::ClippedMenu, 25.), ["lower"]);
    }

    #[gpui::test]
    fn context_menu_does_not_open_behind_an_occluding_element(cx: &mut TestAppContext) {
        assert!(right_click(cx, Layout::OccludedMenu, 25.).is_empty());
    }

    /// A panel with a list that has a menu, a field in the panel, and a field
    /// outside of it.
    struct FocusTestView {
        panel: FocusHandle,
        inside: FocusHandle,
        outside: FocusHandle,
        /// Whether the entry of the menu focuses the field outside.
        moves: bool,
        /// What had the focus when the entry of the menu ran.
        at_handler: Rc<RefCell<Option<FocusHandle>>>,
    }

    impl Render for FocusTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (moves, outside) = (self.moves, self.outside.clone());
            let at_handler = self.at_handler.clone();
            let entry = move |window: &mut Window, cx: &mut App| {
                *at_handler.borrow_mut() = window.focused(cx);
                if moves {
                    outside.focus(window, cx);
                }
            };
            let list =
                div()
                    .id("list")
                    .size(px(100.))
                    .relative()
                    .context_menu(move |menu, window, cx| {
                        let entry = entry.clone();
                        menu.menu_handler("Remove", entry.clone()).submenu(
                            "More",
                            window,
                            cx,
                            move |menu, _, _| menu.menu_handler("Remove all", entry.clone()),
                        )
                    });
            let panel = div()
                .track_focus(&self.panel)
                .child(list)
                .child(div().track_focus(&self.inside).size(px(10.)));
            div()
                .child(panel)
                .child(div().track_focus(&self.outside).size(px(10.)))
        }
    }

    /// Opens the menu with the focus on `before`, presses `keys`, and says what
    /// has the focus then and had it when the entry ran.
    fn focus_after(
        cx: &mut TestAppContext,
        keys: &str,
        moves: bool,
        before: impl Fn(&FocusTestView) -> Option<FocusHandle>,
    ) -> (Option<&'static str>, Option<&'static str>) {
        cx.update(crate::init);
        let (view, cx) = cx.add_window_view(|_, cx| FocusTestView {
            panel: cx.focus_handle(),
            inside: cx.focus_handle(),
            outside: cx.focus_handle(),
            moves,
            at_handler: Default::default(),
        });
        cx.update(|window, cx| {
            if let Some(handle) = before(view.read(cx)) {
                handle.focus(window, cx);
            }
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(
            point(px(25.), px(25.)),
            MouseButton::Right,
            Default::default(),
        );
        cx.run_until_parked();
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        cx.update(|window, cx| {
            let view = view.read(cx);
            let name = |handle: Option<FocusHandle>| {
                let handle = handle?;
                let known = [
                    (&view.panel, "panel"),
                    (&view.inside, "inside"),
                    (&view.outside, "outside"),
                ];
                let known = known.into_iter().find(|(own, _)| **own == handle);
                Some(known.map_or("the menu", |(_, name)| name))
            };
            (
                name(window.focused(cx)),
                name(view.at_handler.borrow().clone()),
            )
        })
    }

    #[gpui::test]
    fn a_closed_menu_leaves_the_focus_in_its_panel(cx: &mut TestAppContext) {
        let to_panel = (Some("panel"), Some("panel"));
        assert_eq!(focus_after(cx, "down enter", false, |_| None), to_panel);
        let outside = |view: &FocusTestView| Some(view.outside.clone());
        assert_eq!(focus_after(cx, "down enter", false, outside), to_panel);
        assert_eq!(
            focus_after(cx, "escape", false, |_| None),
            (Some("panel"), None)
        );
    }

    #[gpui::test]
    fn a_closed_menu_gives_the_focus_back_inside_its_panel(cx: &mut TestAppContext) {
        let inside = |view: &FocusTestView| Some(view.inside.clone());
        let kept = (Some("inside"), Some("inside"));
        assert_eq!(focus_after(cx, "down enter", false, inside), kept);
        assert_eq!(
            focus_after(cx, "down down right enter", false, inside),
            kept,
            "from a submenu too"
        );
    }

    #[gpui::test]
    fn a_closed_menu_leaves_the_focus_where_its_entry_put_it(cx: &mut TestAppContext) {
        assert_eq!(
            focus_after(cx, "down enter", true, |_| None),
            (Some("outside"), Some("panel"))
        );
    }
}
