use std::{ops::Range, rc::Rc};

use gpui::{
    div, prelude::FluentBuilder, px, App, ElementId, InteractiveElement as _, IntoElement,
    ParentElement, RenderOnce, SharedString, StyleRefinement, Styled, Window,
};
use rust_i18n::t;

use crate::{
    button::{Button, ButtonVariants},
    h_flex,
    icon::IconName,
    menu::{DropdownMenu as _, PopupMenuItem},
    Disableable, Icon, Sizable, Size, StyledExt as _,
};

/// A visible destination in the pagination control.
#[derive(Debug, Clone, Eq, PartialEq)]
enum PageItem {
    Page(usize),
    Ellipsis(Range<usize>),
}

type PageChangeHandler = Rc<dyn Fn(&usize, &mut Window, &mut App)>;

/// The page arithmetic and change guards shared by every button.
#[derive(Clone)]
struct PaginationState {
    current_page: usize,
    total_pages: usize,
    visible_pages: usize,
    disabled: bool,
    on_change: Option<PageChangeHandler>,
}

impl PaginationState {
    fn previous_page(&self) -> Option<usize> {
        (!self.disabled && self.current_page > 1).then(|| self.current_page - 1)
    }

    fn next_page(&self) -> Option<usize> {
        (!self.disabled && self.current_page < self.total_pages).then(|| self.current_page + 1)
    }

    fn request_page(&self, page: usize, window: &mut Window, cx: &mut App) {
        if self.disabled || page == self.current_page || !(1..=self.total_pages).contains(&page) {
            return;
        }

        if let Some(on_change) = &self.on_change {
            on_change(&page, window, cx);
        }
    }

    fn items(&self) -> Vec<PageItem> {
        calculate_items(self.current_page, self.total_pages, self.visible_pages)
    }
}

fn calculate_items(current: usize, total: usize, max_visible: usize) -> Vec<PageItem> {
    if total <= 1 {
        return vec![];
    }

    let max_visible = max_visible.max(5);
    if total <= max_visible {
        return (1..=total).map(PageItem::Page).collect();
    }

    let mut pages = vec![PageItem::Page(1)];
    let side_pages = (max_visible - 3) / 2;
    let start = if current <= side_pages + 1 {
        2
    } else if current > total - side_pages - 1 {
        total - side_pages - 1
    } else {
        current - side_pages
    };

    if start > 2 {
        pages.push(PageItem::Ellipsis(2..start));
    }

    let end = if current >= total - side_pages {
        total - 1
    } else if current <= side_pages + 1 {
        side_pages + 2
    } else {
        current + side_pages
    };

    pages.extend((start..=end).map(PageItem::Page));
    if end < total - 1 {
        pages.push(PageItem::Ellipsis(end + 1..total));
    }
    pages.push(PageItem::Page(total));
    pages
}

/// Pagination with page navigation, next and previous links.
#[derive(IntoElement)]
pub struct Pagination {
    id: ElementId,
    style: StyleRefinement,
    size: Size,
    current_page: usize,
    total_pages: usize,
    disabled: bool,
    compact: bool,
    visible_pages: usize,
    on_click: Option<Rc<dyn Fn(&usize, &mut Window, &mut App)>>,
}

impl Pagination {
    /// Create a new Pagination component with the given ID.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            size: Size::default(),
            current_page: 1,
            total_pages: 1,
            visible_pages: 5,
            disabled: false,
            compact: false,
            on_click: None,
        }
    }

    /// Set the current page number (1-based).
    ///
    /// The value will be clamped between 1 and total_pages when total_pages is set.
    pub fn current_page(mut self, page: usize) -> Self {
        self.current_page = page.max(1);
        self
    }

    /// Set the total number of pages.
    pub fn total_pages(mut self, pages: usize) -> Self {
        self.total_pages = pages.max(1);
        if self.current_page > self.total_pages {
            self.current_page = self.total_pages;
        }
        self
    }

    /// Set the handler for page change (when clicking on page numbers, prev, or next).
    ///
    /// This handler receives the new page number to navigate to.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// Pagination::new("my-pagination")
    ///     .current_page(current_page)
    ///     .total_pages(total_pages)
    ///     .on_click(|page, _, cx| {
    ///         // Handle page change
    ///     })
    /// ```
    pub fn on_click(mut self, handler: impl Fn(&usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// Set to display as compact style.
    ///
    /// If true, only the prev, next buttons with only icon.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// Set viewable maximum number of page buttons, default
    pub fn visible_pages(mut self, max: usize) -> Self {
        self.visible_pages = max;
        self
    }

    fn render_nav_button(&self, state: &PaginationState, is_prev: bool) -> Button {
        let (id, label) = if is_prev {
            ("prev", t!("Pagination.previous"))
        } else {
            ("next", t!("Pagination.next"))
        };
        let label = SharedString::from(label.to_string());
        let icon = move || {
            if is_prev {
                IconName::ChevronLeft
            } else {
                IconName::ChevronRight
            }
        };

        let target_page = if is_prev {
            state.previous_page()
        } else {
            state.next_page()
        };

        Button::new(id)
            .ghost()
            .compact()
            .with_size(self.size)
            .disabled(target_page.is_none())
            .tooltip(label.clone())
            .when(self.compact, |this| this.icon(icon()))
            .when(!self.compact, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .flex_nowrap()
                        .when(is_prev, |this| this.flex_row_reverse())
                        .child(label)
                        .child(Icon::new(icon())),
                )
            })
            .when_some(
                target_page.filter(|_| state.on_change.is_some()),
                |this, target_page| {
                    let state = state.clone();
                    this.on_click(move |_, window, cx| {
                        state.request_page(target_page, window, cx);
                    })
                },
            )
    }
}

impl Disableable for Pagination {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Sizable for Pagination {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl Styled for Pagination {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Pagination {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let total_pages = self.total_pages.max(1);
        let state = PaginationState {
            current_page: self.current_page.clamp(1, total_pages),
            total_pages,
            visible_pages: self.visible_pages.max(5),
            disabled: self.disabled,
            on_change: self.on_click.clone(),
        };
        let page_numbers = (!self.compact).then(|| state.items()).unwrap_or_default();

        let current_page = state.current_page;
        let is_disabled = self.disabled;
        let item_state = state.clone();

        div()
            .id(self.id.clone())
            .h_flex()
            .px_2()
            .py_2()
            .gap_1()
            .items_center()
            .refine_style(&self.style)
            .child(self.render_nav_button(&state, true))
            .children({
                page_numbers.into_iter().map(|item| match item {
                    PageItem::Page(page) => {
                        let is_selected = page == current_page;

                        Button::new(page)
                            .with_size(self.size)
                            .map(|this| {
                                if is_selected {
                                    this.outline()
                                } else {
                                    this.ghost()
                                }
                            })
                            .label(page.to_string())
                            .compact()
                            .disabled(is_disabled)
                            .when(!is_selected && item_state.on_change.is_some(), |this| {
                                let state = item_state.clone();
                                this.on_click(move |_, window, cx| {
                                    state.request_page(page, window, cx);
                                })
                            })
                            .into_any_element()
                    }
                    PageItem::Ellipsis(range) => Button::new(SharedString::from(format!(
                        "ellipsis-{}-{}",
                        range.start, range.end
                    )))
                    .ghost()
                    .with_size(self.size)
                    .compact()
                    .disabled(self.disabled)
                    .icon(IconName::Ellipsis)
                    .popup_menu({
                        let state = item_state.clone();
                        move |mut menu, _, _| {
                            for page in range.clone() {
                                menu = menu.item(
                                    PopupMenuItem::new(format!("{}", page))
                                        .checked(page == current_page)
                                        .on_click({
                                            let state = state.clone();
                                            move |_, window, cx| {
                                                state.request_page(page, window, cx);
                                            }
                                        }),
                                )
                            }

                            menu.min_w(px(55.)).max_h(px(240.)).scrollable()
                        }
                    })
                    .into_any_element(),
                })
            })
            .child(self.render_nav_button(&state, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(current_page: usize, total_pages: usize) -> PaginationState {
        PaginationState {
            current_page,
            total_pages,
            visible_pages: 7,
            disabled: false,
            on_change: None,
        }
    }

    #[test]
    fn navigation_stops_at_both_boundaries() {
        assert_eq!(state(1, 1).previous_page(), None);
        assert_eq!(state(1, 1).next_page(), None);
        assert_eq!(state(10, 10).previous_page(), Some(9));
        assert_eq!(state(10, 10).next_page(), None);
    }

    #[test]
    fn creates_pages_and_ellipsis_ranges() {
        assert_eq!(
            state(5, 10).items(),
            vec![
                PageItem::Page(1),
                PageItem::Ellipsis(2..3),
                PageItem::Page(3),
                PageItem::Page(4),
                PageItem::Page(5),
                PageItem::Page(6),
                PageItem::Page(7),
                PageItem::Ellipsis(8..10),
                PageItem::Page(10),
            ]
        );
    }
}
