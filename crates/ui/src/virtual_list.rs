//! Virtual List for render a large number of differently sized rows/columns.
//!
//! > NOTE: This must ensure each column width or row height.
//!
//! Only visible range are rendered for performance reasons.
//!
//! Inspired by `gpui::uniform_list`.
//! https://github.com/zed-industries/zed/blob/0ae1603610ab6b265bdfbee7b8dbc23c5ab06edc/crates/gpui/src/elements/uniform_list.rs
//!
//! Unlike the `uniform_list`, the each item can have different size.
//!
//! This is useful for more complex layout, for example, a table with different row height.
use std::{
    cell::RefCell,
    ops::{Deref, Range},
    rc::Rc,
};

use gpui::{
    div, point, px, size, Along, AnyElement, App, AvailableSpace, Axis, Bounds, ContentMask,
    Context, DeferredScrollToItem, Div, Element, ElementId, Entity, GlobalElementId, Half, Hitbox,
    InteractiveElement, IntoElement, IsZero as _, ListSizingBehavior, Pixels, Point, Render,
    ScrollHandle, ScrollStrategy, Size, SmoothScrollState, Stateful, StatefulInteractiveElement,
    StyleRefinement, Styled, Window,
};
use smallvec::SmallVec;

use crate::{scroll::ScrollHandleOffsetable, AxisExt, PixelsExt};

struct VirtualListScrollHandleState {
    axis: Axis,
    scroll_to_end: Option<bool>,
    smooth_scroll: SmoothScrollState,
    previous_layout: Option<(ItemSizeLayout, Pixels)>,
    pub deferred_scroll_to_item: Option<DeferredScrollToItem>,
}

#[derive(Clone)]
pub struct VirtualListScrollHandle {
    state: Rc<RefCell<VirtualListScrollHandleState>>,
    base_handle: ScrollHandle,
}

impl From<ScrollHandle> for VirtualListScrollHandle {
    fn from(handle: ScrollHandle) -> Self {
        let mut this = VirtualListScrollHandle::new();
        this.base_handle = handle;
        this
    }
}

impl AsRef<ScrollHandle> for VirtualListScrollHandle {
    fn as_ref(&self) -> &ScrollHandle {
        &self.base_handle
    }
}

impl ScrollHandleOffsetable for VirtualListScrollHandle {
    fn offset(&self) -> Point<Pixels> {
        self.base_handle.offset()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.base_handle.set_offset(offset);
        let mut state = self.state.borrow_mut();
        let axis = state.axis;
        state.smooth_scroll.snap_to(offset.along(axis));
    }

    fn content_size(&self) -> Size<Pixels> {
        self.base_handle.content_size()
    }
}

impl Deref for VirtualListScrollHandle {
    type Target = ScrollHandle;

    fn deref(&self) -> &Self::Target {
        &self.base_handle
    }
}

impl VirtualListScrollHandle {
    pub fn new() -> Self {
        VirtualListScrollHandle {
            state: Rc::new(RefCell::new(VirtualListScrollHandleState {
                axis: Axis::Vertical,
                scroll_to_end: None,
                smooth_scroll: SmoothScrollState::default(),
                previous_layout: None,
                deferred_scroll_to_item: None,
            })),
            base_handle: ScrollHandle::default(),
        }
    }

    pub fn base_handle(&self) -> &ScrollHandle {
        &self.base_handle
    }

    /// Scroll to the item at the given index.
    pub fn scroll_to_item(&self, ix: usize, strategy: ScrollStrategy) {
        self.scroll_to_item_with_offset(ix, strategy, 0);
    }

    /// Scroll to the item at the given index, with an additional offset items.
    fn scroll_to_item_with_offset(&self, ix: usize, strategy: ScrollStrategy, offset: usize) {
        let mut state = self.state.borrow_mut();
        state.scroll_to_end = None;
        state.deferred_scroll_to_item = Some(DeferredScrollToItem {
            item_index: ix,
            strategy,
            offset,
            scroll_strict: false,
        });
    }

    /// Scrolls to the bottom of the list.
    pub fn scroll_to_bottom(&self) {
        self.scroll_to_end(false);
    }

    /// Glide to the end of the list using the current layout.
    pub fn scroll_to_bottom_smooth(&self) {
        self.scroll_to_end(true);
    }

    fn scroll_to_end(&self, animate: bool) {
        let mut state = self.state.borrow_mut();
        state.deferred_scroll_to_item = None;
        state.scroll_to_end = Some(animate);
    }
}

/// Create a [`VirtualList`] in vertical direction.
///
/// This is like `uniform_list` in GPUI, but support two axis.
///
/// The `item_sizes` is the size of each column.
///
/// See also [`h_virtual_list`]
#[inline]
pub fn v_virtual_list<R, V>(
    view: Entity<V>,
    id: impl Into<ElementId>,
    item_sizes: Rc<Vec<Size<Pixels>>>,
    f: impl 'static + Fn(&mut V, Range<usize>, &mut Window, &mut Context<V>) -> Vec<R>,
) -> VirtualList
where
    R: IntoElement,
    V: Render,
{
    virtual_list(view, id, Axis::Vertical, item_sizes, f)
}

/// Create a [`VirtualList`] in horizontal direction.
///
/// See also [`v_virtual_list`]
#[inline]
pub fn h_virtual_list<R, V>(
    view: Entity<V>,
    id: impl Into<ElementId>,
    item_sizes: Rc<Vec<Size<Pixels>>>,
    f: impl 'static + Fn(&mut V, Range<usize>, &mut Window, &mut Context<V>) -> Vec<R>,
) -> VirtualList
where
    R: IntoElement,
    V: Render,
{
    virtual_list(view, id, Axis::Horizontal, item_sizes, f)
}

pub(crate) fn virtual_list<R, V>(
    view: Entity<V>,
    id: impl Into<ElementId>,
    axis: Axis,
    item_sizes: Rc<Vec<Size<Pixels>>>,
    f: impl 'static + Fn(&mut V, Range<usize>, &mut Window, &mut Context<V>) -> Vec<R>,
) -> VirtualList
where
    R: IntoElement,
    V: Render,
{
    let id: ElementId = id.into();
    let scroll_handle = VirtualListScrollHandle::new();
    let render_range = move |visible_range, window: &mut Window, cx: &mut App| {
        view.update(cx, |this, cx| {
            f(this, visible_range, window, cx)
                .into_iter()
                .map(|component| component.into_any_element())
                .collect()
        })
    };

    VirtualList {
        id: id.clone(),
        axis,
        base: div()
            .id(id)
            .size_full()
            .overflow_scroll()
            .track_scroll(&scroll_handle),
        scroll_handle,
        items_count: item_sizes.len(),
        item_sizes,
        render_items: Box::new(render_range),
        sizing_behavior: ListSizingBehavior::default(),
        preserve_scroll_anchor: false,
        smooth_scrolling: true,
    }
}

/// VirtualList component for rendering a large number of differently sized items.
pub struct VirtualList {
    id: ElementId,
    axis: Axis,
    base: Stateful<Div>,
    scroll_handle: VirtualListScrollHandle,
    items_count: usize,
    item_sizes: Rc<Vec<Size<Pixels>>>,
    render_items: Box<
        dyn for<'a> Fn(Range<usize>, &'a mut Window, &'a mut App) -> SmallVec<[AnyElement; 64]>,
    >,
    sizing_behavior: ListSizingBehavior,
    preserve_scroll_anchor: bool,
    smooth_scrolling: bool,
}

impl Styled for VirtualList {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl VirtualList {
    pub fn track_scroll(mut self, scroll_handle: &VirtualListScrollHandle) -> Self {
        self.base = self.base.track_scroll(&scroll_handle);
        self.scroll_handle = scroll_handle.clone();
        self
    }

    /// Preserve the leading visible row when item sizes change, or keep the
    /// viewport at the end if it was already there.
    pub fn with_scroll_anchoring(mut self) -> Self {
        self.preserve_scroll_anchor = true;
        self
    }

    /// Set the sizing behavior for the list.
    pub fn with_sizing_behavior(mut self, behavior: ListSizingBehavior) -> Self {
        self.sizing_behavior = behavior;
        self
    }

    /// Specify for table.
    ///
    /// Table is special, because the `scroll_handle` is based on Table head (That is not a virtual list).
    pub(crate) fn with_scroll_handle(mut self, scroll_handle: &VirtualListScrollHandle) -> Self {
        self.base = div().id(self.id.clone()).size_full();
        // The table header owns this offset and moves together with the list.
        self.smooth_scrolling = false;
        self.scroll_handle = scroll_handle.clone();
        self
    }

    fn scroll_to_deferred_item(
        &self,
        scroll_offset: Point<Pixels>,
        layout: &ItemSizeLayout,
        content_bounds: &Bounds<Pixels>,
        scroll_to_item: DeferredScrollToItem,
    ) -> Point<Pixels> {
        let ix = scroll_to_item.item_index + scroll_to_item.offset;
        let Some(&origin) = layout.origins.get(ix) else {
            return scroll_offset;
        };
        let item_size = layout.sizes[ix];
        let bounds = match self.axis {
            Axis::Horizontal => Bounds {
                origin: point(content_bounds.left() + origin, px(0.)),
                size: size(item_size, content_bounds.size.height),
            },
            Axis::Vertical => Bounds {
                origin: point(px(0.), content_bounds.top() + origin),
                size: size(content_bounds.size.width, item_size),
            },
        };

        let mut scroll_offset = scroll_offset;
        match scroll_to_item.strategy {
            ScrollStrategy::Center => {
                if self.axis.is_vertical() {
                    scroll_offset.y = content_bounds.top() + content_bounds.size.height.half()
                        - bounds.top()
                        - bounds.size.height.half()
                } else {
                    scroll_offset.x = content_bounds.left() + content_bounds.size.width.half()
                        - bounds.left()
                        - bounds.size.width.half()
                }
            }
            _ => {
                // Ref: https://github.com/zed-industries/zed/blob/0d145289e0867a8d5d63e5e1397a5ca69c9d49c3/crates/gpui/src/elements/div.rs#L3026
                if self.axis.is_vertical() {
                    if bounds.top() + scroll_offset.y < content_bounds.top() {
                        scroll_offset.y = content_bounds.top() - bounds.top()
                    } else if bounds.bottom() + scroll_offset.y > content_bounds.bottom() {
                        scroll_offset.y = content_bounds.bottom() - bounds.bottom();
                    }
                } else {
                    if bounds.left() + scroll_offset.x < content_bounds.left() {
                        scroll_offset.x = content_bounds.left() - bounds.left();
                    } else if bounds.right() + scroll_offset.x > content_bounds.right() {
                        scroll_offset.x = content_bounds.right() - bounds.right();
                    }
                }
            }
        }
        scroll_offset
    }
}

/// Frame state used by the [VirtualItem].
pub struct VirtualListFrameState {
    /// Visible items to be painted.
    items: SmallVec<[AnyElement; 32]>,
    size_layout: ItemSizeLayout,
}

#[derive(Default, Clone)]
pub struct ItemSizeLayout {
    items_sizes: Rc<Vec<Size<Pixels>>>,
    content_size: Size<Pixels>,
    sizes: Rc<[Pixels]>,
    origins: Rc<[Pixels]>,
    last_layout_bounds: Bounds<Pixels>,
}

/// Translate the current offset between layouts of the same ordered rows.
fn anchored_offset(
    offset: Pixels,
    previous: &ItemSizeLayout,
    current: &ItemSizeLayout,
    previous_viewport: Pixels,
    current_viewport: Pixels,
    axis: Axis,
) -> Pixels {
    let previous_end = (previous.content_size.along(axis) - previous_viewport).max(px(0.));
    if -offset + px(0.5) >= previous_end {
        return (current_viewport - current.content_size.along(axis)).min(px(0.));
    }
    reanchor_row(offset, previous, current)
}

fn reanchor_row(offset: Pixels, previous: &ItemSizeLayout, current: &ItemSizeLayout) -> Pixels {
    if offset >= px(0.) || Rc::ptr_eq(&previous.origins, &current.origins) {
        return offset;
    }

    let leading_edge = -offset;
    let row = row_at_offset(&previous.origins, leading_edge);
    let Some((&old_origin, &new_origin)) = previous.origins.get(row).zip(current.origins.get(row))
    else {
        return offset;
    };
    let inset = (leading_edge - old_origin).min(current.sizes[row]);
    -(new_origin + inset)
}

fn row_at_offset(origins: &[Pixels], offset: Pixels) -> usize {
    // Each row ends at the next row's origin. Skip zero-height rows at the edge.
    let later_origins = origins.get(1..).unwrap_or_default();
    later_origins.partition_point(|origin| *origin <= offset)
}

impl IntoElement for VirtualList {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for VirtualList {
    type RequestLayoutState = VirtualListFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        // Persist the scroll handle across frames using element state.
        // Without this, a new VirtualListScrollHandle is created every frame in
        // the `virtual_list` constructor, losing the scroll offset on each frame.
        if let Some(global_id) = global_id {
            let key = global_id.clone();
            let persisted = window.with_element_state(
                &key,
                |state: Option<VirtualListScrollHandle>, _window| {
                    if let Some(handle) = state {
                        (handle.clone(), handle)
                    } else {
                        (self.scroll_handle.clone(), self.scroll_handle.clone())
                    }
                },
            );
            self.scroll_handle = persisted;
            // Rebuild the base div so its tracked_scroll_handle points to the
            // persisted handle rather than the ephemeral one from the constructor.
            self.base = div()
                .id(self.id.clone())
                .size_full()
                .overflow_scroll()
                .track_scroll(&self.scroll_handle);
        }

        let rem_size = window.rem_size();
        let font_size = window.text_style().font_size.to_pixels(rem_size);
        let mut size_layout = ItemSizeLayout::default();

        let layout_id = self.base.interactivity().request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, cx| {
                size_layout = window.with_element_state(
                    global_id.unwrap(),
                    |state: Option<ItemSizeLayout>, _window| {
                        let mut state = state.unwrap_or(ItemSizeLayout::default());

                        // Including the gap between items for calculate the item size
                        let gap = style
                            .gap
                            .along(self.axis)
                            .to_pixels(font_size.into(), rem_size);

                        if state.items_sizes != self.item_sizes {
                            state.items_sizes = self.item_sizes.clone();
                            // Prepare each item's size by axis
                            state.sizes = self
                                .item_sizes
                                .iter()
                                .enumerate()
                                .map(|(i, size)| {
                                    let size = size.along(self.axis);
                                    if i + 1 == self.items_count {
                                        size
                                    } else {
                                        size + gap
                                    }
                                })
                                .collect();

                            // Prepare each item's origin by axis
                            state.origins = state
                                .sizes
                                .iter()
                                .scan(px(0.), |cumulative, size| match self.axis {
                                    Axis::Horizontal => {
                                        let x = *cumulative;
                                        *cumulative += *size;
                                        Some(x)
                                    }
                                    Axis::Vertical => {
                                        let y = *cumulative;
                                        *cumulative += *size;
                                        Some(y)
                                    }
                                })
                                .collect();

                            state.content_size = if self.axis.is_horizontal() {
                                Size {
                                    width: px(state
                                        .sizes
                                        .iter()
                                        .map(|size| size.as_f32())
                                        .sum::<f32>()),
                                    height: state
                                        .items_sizes
                                        .get(0)
                                        .map_or(px(0.), |size| size.height),
                                }
                            } else {
                                Size {
                                    width: state
                                        .items_sizes
                                        .get(0)
                                        .map_or(px(0.), |size| size.width),
                                    height: px(state
                                        .sizes
                                        .iter()
                                        .map(|size| size.as_f32())
                                        .sum::<f32>()),
                                }
                            };
                        }

                        (state.clone(), state)
                    },
                );

                let axis = self.axis;
                let layout_id =
                    match self.sizing_behavior {
                        ListSizingBehavior::Infer => {
                            window.with_text_style(style.text_style().cloned(), |window| {
                                let size_layout = size_layout.clone();

                                window.request_measured_layout(style, {
                                    move |known_dimensions, available_space, _, _| {
                                        let mut size = Size::default();
                                        if axis.is_horizontal() {
                                            size.width = known_dimensions.width.unwrap_or(
                                                match available_space.width {
                                                    AvailableSpace::Definite(x) => x,
                                                    AvailableSpace::MinContent
                                                    | AvailableSpace::MaxContent => {
                                                        size_layout.content_size.width
                                                    }
                                                },
                                            );
                                            size.height = known_dimensions.width.unwrap_or(
                                                match available_space.height {
                                                    AvailableSpace::Definite(x) => x,
                                                    AvailableSpace::MinContent
                                                    | AvailableSpace::MaxContent => {
                                                        size_layout.content_size.height
                                                    }
                                                },
                                            );
                                        } else {
                                            size.width = known_dimensions.width.unwrap_or(
                                                match available_space.width {
                                                    AvailableSpace::Definite(x) => x,
                                                    AvailableSpace::MinContent
                                                    | AvailableSpace::MaxContent => {
                                                        size_layout.content_size.width
                                                    }
                                                },
                                            );
                                            size.height = known_dimensions.height.unwrap_or(
                                                match available_space.height {
                                                    AvailableSpace::Definite(x) => x,
                                                    AvailableSpace::MinContent
                                                    | AvailableSpace::MaxContent => {
                                                        size_layout.content_size.height
                                                    }
                                                },
                                            );
                                        }

                                        size
                                    }
                                })
                            })
                        }
                        ListSizingBehavior::Auto => window
                            .with_text_style(style.text_style().cloned(), |window| {
                                window.request_layout(style, None, cx)
                            }),
                    };

                layout_id
            },
        );

        (
            layout_id,
            VirtualListFrameState {
                items: SmallVec::new(),
                size_layout,
            },
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        layout.size_layout.last_layout_bounds = bounds;

        let style = self
            .base
            .interactivity()
            .compute_style(global_id, None, window, cx);
        let border_widths = style.border_widths.to_pixels(window.rem_size());
        let paddings = style
            .padding
            .to_pixels(bounds.size.into(), window.rem_size());

        let item_sizes = &layout.size_layout.sizes;
        let item_origins = &layout.size_layout.origins;

        let content_bounds = Bounds::from_corners(
            bounds.origin
                + point(
                    border_widths.left + paddings.left,
                    border_widths.top + paddings.top,
                ),
            bounds.bottom_right()
                - point(
                    border_widths.right + paddings.right,
                    border_widths.bottom + paddings.bottom,
                ),
        );

        let axis = self.axis;
        let viewport = content_bounds.size.along(axis);
        let end = (viewport - layout.size_layout.content_size.along(axis)).min(px(0.));
        let mut logical_offset = self.scroll_handle.offset();
        let (visual, needs_frame) = {
            let mut state = self.scroll_handle.state.borrow_mut();
            state.axis = axis;
            let previous = state.previous_layout.take();
            if self.preserve_scroll_anchor {
                state.previous_layout = Some((layout.size_layout.clone(), viewport));
            }

            let mut snap = !self.smooth_scrolling;
            let target = if let Some(animate) = state.scroll_to_end.take() {
                snap |= !animate;
                end
            } else if let Some(request) = state.deferred_scroll_to_item.take() {
                snap = true;
                logical_offset = self.scroll_to_deferred_item(
                    logical_offset,
                    &layout.size_layout,
                    &content_bounds,
                    request,
                );
                logical_offset.along(axis)
            } else if let Some((previous, previous_viewport)) = previous {
                // Shift the visible position for layout corrections before easing
                // toward any outstanding user scroll or new bottom position.
                state.smooth_scroll.visual_offset = reanchor_row(
                    state.smooth_scroll.current(),
                    &previous,
                    &layout.size_layout,
                );
                anchored_offset(
                    logical_offset.along(axis),
                    &previous,
                    &layout.size_layout,
                    previous_viewport,
                    viewport,
                    axis,
                )
            } else {
                logical_offset.along(axis)
            }
            .clamp(end, px(0.));

            match axis {
                Axis::Horizontal => logical_offset.x = target,
                Axis::Vertical => logical_offset.y = target,
            }
            if snap {
                state.smooth_scroll.snap_to(target);
            } else {
                if !state.smooth_scroll.animating {
                    state.smooth_scroll.target_offset = state.smooth_scroll.current();
                }
                state.smooth_scroll.set_target(target);
                state.smooth_scroll.clamp(end, px(0.));
            }
            let needs_frame = state.smooth_scroll.update();
            (state.smooth_scroll.current(), needs_frame)
        };

        if logical_offset != self.scroll_handle.offset() {
            self.scroll_handle.base_handle.set_offset(logical_offset);
        }
        if needs_frame {
            window.request_animation_frame();
            cx.notify(window.current_view());
        }
        let scroll_offset = match axis {
            Axis::Horizontal => point(visual, px(0.)),
            Axis::Vertical => point(px(0.), visual),
        };

        self.base.interactivity().prepaint(
            global_id,
            inspector_id,
            bounds,
            layout.size_layout.content_size,
            window,
            cx,
            |_style, _, hitbox, window, cx| {
                if self.items_count > 0 {
                    let leading_padding = match axis {
                        Axis::Horizontal => paddings.left,
                        Axis::Vertical => paddings.top,
                    };
                    let leading_edge = -(visual + leading_padding);
                    let trailing_edge = viewport - visual;
                    let first = row_at_offset(item_origins, leading_edge);
                    let last =
                        (row_at_offset(item_origins, trailing_edge) + 2).min(self.items_count);
                    let visible_range = first..last;

                    let items = (self.render_items)(visible_range.clone(), window, cx);

                    let content_mask = ContentMask { bounds };
                    window.with_content_mask(Some(content_mask), |window| {
                        for (mut item, ix) in items.into_iter().zip(visible_range.clone()) {
                            let item_origin = match self.axis {
                                Axis::Horizontal => {
                                    content_bounds.origin
                                        + point(item_origins[ix] + scroll_offset.x, scroll_offset.y)
                                }
                                Axis::Vertical => {
                                    content_bounds.origin
                                        + point(scroll_offset.x, item_origins[ix] + scroll_offset.y)
                                }
                            };

                            let available_space = match self.axis {
                                Axis::Horizontal => size(
                                    AvailableSpace::Definite(item_sizes[ix]),
                                    AvailableSpace::Definite(content_bounds.size.height),
                                ),
                                Axis::Vertical => size(
                                    AvailableSpace::Definite(content_bounds.size.width),
                                    AvailableSpace::Definite(item_sizes[ix]),
                                ),
                            };

                            item.layout_as_root(available_space, window, cx);
                            item.prepaint_at(item_origin, window, cx);
                            layout.items.push(item);
                        }
                    });
                }

                hitbox
            },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.base.interactivity().paint(
            global_id,
            inspector_id,
            bounds,
            hitbox.as_ref(),
            window,
            cx,
            |_, window, cx| {
                for item in &mut layout.items {
                    item.paint(window, cx);
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(heights: &[f32]) -> ItemSizeLayout {
        let mut end = 0.;
        let origins = heights
            .iter()
            .map(|height| {
                let origin = px(end);
                end += height;
                origin
            })
            .collect();
        ItemSizeLayout {
            origins,
            sizes: heights.iter().copied().map(px).collect(),
            content_size: size(px(0.), px(end)),
            ..Default::default()
        }
    }

    #[test]
    fn measured_rows_above_the_viewport_keep_the_same_visible_row_and_inset() {
        let previous = rows(&[0., 40., 90., 200.]);
        let current = rows(&[0., 115., 90., 200.]);
        assert_eq!(
            anchored_offset(
                -px(60.),
                &previous,
                &current,
                px(90.),
                px(90.),
                Axis::Vertical
            ),
            -px(135.)
        );
    }

    #[test]
    fn bottom_follow_uses_the_new_viewport_and_content_extents() {
        let previous = rows(&[40., 200.]);
        let current = rows(&[40., 280.]);
        assert_eq!(
            anchored_offset(
                -px(140.),
                &previous,
                &current,
                px(100.),
                px(80.),
                Axis::Vertical
            ),
            -px(240.)
        );
        // The visual position can stay anchored while it glides to the new end.
        assert_eq!(reanchor_row(-px(140.), &previous, &current), -px(140.));
    }

    #[test]
    fn row_lookup_handles_exact_boundaries_and_hidden_rows() {
        let layout = rows(&[0., 20., 0., 40.]);
        assert_eq!(row_at_offset(&layout.origins, px(0.)), 1);
        assert_eq!(row_at_offset(&layout.origins, px(20.)), 3);
    }
}
