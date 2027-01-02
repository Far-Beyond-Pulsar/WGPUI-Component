use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, relative, size, AnyElement, App, DefiniteLength, Edges, EdgesRefinement, Entity,
    InteractiveElement as _, IntoElement, IsZero, LayerPolicy, MouseButton, ParentElement as _,
    Pixels, Rems, RenderOnce, StatefulInteractiveElement as _, StyleRefinement, Styled, Window,
};

use crate::button::{Button, ButtonVariants as _};
use crate::indicator::Indicator;
use crate::input::clear_button;
use crate::input::element::{LINE_NUMBER_RIGHT_MARGIN, RIGHT_MARGIN};
use crate::scroll::Scrollbar;
use crate::{h_flex, StyledExt};
use crate::{v_flex, ActiveTheme};
use crate::{IconName, Size};
use crate::{Sizable, StyleSized};
use std::cmp::min;

use super::InputState;

#[derive(IntoElement)]
pub struct TextInput {
    state: Entity<InputState>,
    style: StyleRefinement,
    size: Size,
    prefix: Option<AnyElement>,
    suffix: Option<AnyElement>,
    height: Option<DefiniteLength>,
    appearance: bool,
    cleanable: bool,
    mask_toggle: bool,
    disabled: bool,
    center_text: bool,
    bordered: bool,
    focus_bordered: bool,
    tab_index: isize,
}

impl Sizable for TextInput {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl TextInput {
    /// Create a new [`TextInput`] element bind to the [`InputState`].
    pub fn new(state: &Entity<InputState>) -> Self {
        Self {
            state: state.clone(),
            size: Size::default(),
            style: StyleRefinement::default(),
            prefix: None,
            suffix: None,
            height: None,
            appearance: true,
            cleanable: false,
            mask_toggle: false,
            disabled: false,
            center_text: false,
            bordered: true,
            focus_bordered: true,
            tab_index: 0,
        }
    }

    pub fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.prefix = Some(prefix.into_any_element());
        self
    }

    pub fn suffix(mut self, suffix: impl IntoElement) -> Self {
        self.suffix = Some(suffix.into_any_element());
        self
    }

    /// Set full height of the input (Multi-line only).
    pub fn h_full(mut self) -> Self {
        self.height = Some(relative(1.));
        self
    }

    /// Set height of the input (Multi-line only).
    pub fn h(mut self, height: impl Into<DefiniteLength>) -> Self {
        self.height = Some(height.into());
        self
    }

    /// Set the appearance of the input field, if false the input field will no border, background.
    pub fn appearance(mut self, appearance: bool) -> Self {
        self.appearance = appearance;
        self
    }

    /// Set the bordered for the input, default: true
    pub fn bordered(mut self, bordered: bool) -> Self {
        self.bordered = bordered;
        self
    }

    /// Set focus border for the input, default is true.
    pub fn focus_bordered(mut self, bordered: bool) -> Self {
        self.focus_bordered = bordered;
        self
    }

    /// Set true to show the clear button when the input field is not empty.
    pub fn cleanable(mut self) -> Self {
        self.cleanable = true;
        self
    }

    /// Set to enable toggle button for password mask state.
    pub fn mask_toggle(mut self) -> Self {
        self.mask_toggle = true;
        self
    }

    /// Set to disable the input field.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Center the text of a single-line input while it fits; a longer text
    /// starts at the left and scrolls as usual.
    pub fn center_text(mut self, center: bool) -> Self {
        self.center_text = center;
        self
    }

    /// Set the tab index for the input, default is 0.
    pub fn tab_index(mut self, index: isize) -> Self {
        self.tab_index = index;
        self
    }

    fn render_toggle_mask_button(state: Entity<InputState>) -> impl IntoElement {
        Button::new("toggle-mask")
            .icon(IconName::Eye)
            .xsmall()
            .ghost()
            .tab_stop(false)
            .on_mouse_down(MouseButton::Left, {
                let state = state.clone();
                move |_, window, cx| {
                    state.update(cx, |state, cx| {
                        state.set_masked(false, window, cx);
                    })
                }
            })
            .on_mouse_up(MouseButton::Left, {
                let state = state.clone();
                move |_, window, cx| {
                    state.update(cx, |state, cx| {
                        state.set_masked(true, window, cx);
                    })
                }
            })
    }

    /// This method must after the refine_style.
    /// Enhanced with virtual scrolling optimizations for better performance with large text content.
    fn render_editor(
        paddings: EdgesRefinement<DefiniteLength>,
        input_state: &Entity<InputState>,
        state: &InputState,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let base_size = window.text_style().font_size;
        let rem_size = window.rem_size();

        let paddings = Edges {
            left: paddings
                .left
                .map(|v| v.to_pixels(base_size, rem_size))
                .unwrap_or(px(0.)),
            right: paddings
                .right
                .map(|v| v.to_pixels(base_size, rem_size))
                .unwrap_or(px(0.)),
            top: paddings
                .top
                .map(|v| v.to_pixels(base_size, rem_size))
                .unwrap_or(px(0.)),
            bottom: paddings
                .bottom
                .map(|v| v.to_pixels(base_size, rem_size))
                .unwrap_or(px(0.)),
        };

        const MIN_SCROLL_PADDING: Pixels = px(2.0);

        let is_code_editor = state.mode.is_code_editor();
        let native_editor_scroll = state.uses_native_editor_scroll();
        let show_minimap = state.show_minimap && is_code_editor;

        // The old editor translated each visible row itself. That made a
        // wheel tick invalidate, prepaint and record every text primitive.
        // For the one-row-per-line code-editor path the scroll container owns
        // the transform instead: GPUI keeps a texture of the virtual surface
        // and shifts it until its overdraw margin needs a refill.
        let editor_surface: AnyElement = if native_editor_scroll {
            div()
                .id(("code-editor-viewport", input_state.entity_id()))
                .relative()
                .size_full()
                .overflow_scroll()
                .track_scroll(&state.scroll_handle)
                .layer_keyed((
                    "code-editor-document",
                    input_state.entity_id(),
                    state.render_revision(),
                ))
                .layer_with_policy(LayerPolicy {
                    // Enough rows for a normal wheel burst; the virtual text
                    // element still lays out only this bounded range on a
                    // refill, never the whole document.
                    overdraw_margin: size(px(0.), px(320.)),
                    ..Default::default()
                })
                .child(input_state.clone())
                .into_any_element()
        } else {
            input_state.clone().into_any_element()
        };

        v_flex()
            .size_full()
            .children(state.search_panel.clone())
            .child(div().flex_1().child(editor_surface).map(|this| {
                if let Some(last_layout) = state.last_layout.as_ref() {
                    let left = if last_layout.line_number_width.is_zero() {
                        px(0.)
                    } else {
                        paddings.left + last_layout.line_number_width - LINE_NUMBER_RIGHT_MARGIN
                    };

                    let scroll_size = Self::calculate_virtual_scroll_size(
                        &state.scroll_size,
                        left,
                        paddings.right,
                        &last_layout,
                    );

                    let mut container = if is_code_editor {
                        // Code editor: no generic scrollbar — custom ones are painted below.
                        this.relative()
                    } else {
                        // Non-code inputs keep the standard scrollbar.
                        let scrollbar = if !state.soft_wrap {
                            Scrollbar::both(&state.scroll_state, &state.scroll_handle)
                        } else {
                            Scrollbar::vertical(&state.scroll_state, &state.scroll_handle)
                        };
                        this.relative().child(
                            div()
                                .absolute()
                                .top(-paddings.top + MIN_SCROLL_PADDING)
                                .left(left)
                                .right(-paddings.right + MIN_SCROLL_PADDING)
                                .bottom(-paddings.bottom + MIN_SCROLL_PADDING)
                                .child(scrollbar.scroll_size(scroll_size)),
                        )
                    };

                    if is_code_editor {
                        use super::editor_scrollbar::EditorScrollbar;
                        #[cfg(not(target_family = "wasm"))]
                        use super::minimap::Minimap;
                        use super::minimap::MINIMAP_WIDTH;
                        use ropey::LineType;

                        let total_lines = state.text.len_lines(LineType::LF);
                        // scroll_size.height is the authoritative total content height.
                        let content_height = state.scroll_size.height;
                        // input_bounds.size.height is the visible viewport height.
                        let viewport_height = state.input_bounds.size.height;

                        let minimap_w = if show_minimap { MINIMAP_WIDTH } else { px(0.0) };

                        // Custom thin scrollbar (sits to the left of the minimap)
                        container = container.child(EditorScrollbar::new(
                            state.scroll_handle.clone(),
                            content_height,
                            viewport_height,
                            state.editor_scrollbar_drag.clone(),
                            minimap_w,
                        ));

                        // Minimap (only when enabled)
                        #[cfg(not(target_family = "wasm"))]
                        if show_minimap {
                            container = container.child(Minimap::new(
                                state.text.clone(),
                                total_lines,
                                state.scroll_handle.clone(),
                                content_height,
                                viewport_height,
                                last_layout.line_height,
                                state.mode.highlighter_ref(),
                                state.minimap_drag.clone(),
                            ));
                        }
                    }

                    container
                } else {
                    this
                }
            }))
    }

    /// Calculate virtual scroll size with optimizations for large text content.
    /// This method reduces the computational overhead for scroll calculations.
    fn calculate_virtual_scroll_size(
        base_scroll_size: &gpui::Size<Pixels>,
        left_offset: Pixels,
        right_padding: Pixels,
        _last_layout: &super::LastLayout,
    ) -> gpui::Size<Pixels> {
        gpui::Size {
            width: base_scroll_size.width - left_offset + right_padding + RIGHT_MARGIN,
            // Virtualization changes what is painted, never the document's
            // scroll extent. Scaling this by the visible range made the thumb
            // and wheel clamp jump as the viewport moved through large files.
            height: base_scroll_size.height,
        }
    }

    /// Virtual scrolling buffer zone calculation.
    /// Returns the optimal number of lines to render outside the visible area
    /// for smoother scrolling experience.
    fn calculate_buffer_zone(visible_lines: usize, total_lines: usize) -> usize {
        match visible_lines {
            0..=10 => 2,                    // Small viewports: minimal buffer
            11..=50 => 5,                   // Medium viewports: moderate buffer
            51..=100 => 10,                 // Large viewports: larger buffer
            _ => min(20, total_lines / 10), // Very large viewports: adaptive buffer
        }
    }
}

impl Styled for TextInput {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for TextInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        const LINE_HEIGHT: Rems = Rems(1.25);

        // Use monospace font for text editor (when multi-line with code)
        // This provides better readability for code and consistent character width
        let font = gpui::Font {
            family: "JetBrainsMono-Regular".into(),
            weight: gpui::FontWeight::default(),
            style: gpui::FontStyle::Normal,
            features: gpui::FontFeatures::default(),
            fallbacks: None,
        };

        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
        let scale = window.scoped_rem_scale();

        let fixed_height = self.height.is_some();
        self.state.update(cx, |state, cx| {
            if state.text_wrapper.set_font(font, font_size, cx) {
                state.line_cache.borrow_mut().clear();
                state.render_revision = state.render_revision.wrapping_add(1);
            }
            state.disabled = self.disabled;
            state.center_text = self.center_text;
            state.fixed_height = fixed_height;
        });

        let state = self.state.read(cx);
        let native_editor_scroll = state.uses_native_editor_scroll();
        let focused = state.focus_handle.is_focused(window);
        let gap_x = scale * match self.size {
            Size::Small => px(4.),
            Size::Large => px(8.),
            _ => px(4.),
        };

        let bg = if state.disabled {
            cx.theme().muted
        } else {
            if state.mode.is_code_editor() {
                cx.theme()
                    .highlight_theme
                    .style
                    .editor_background
                    .unwrap_or(cx.theme().background)
            } else {
                cx.theme().background
            }
        };

        let prefix = self.prefix;
        let suffix = self.suffix;
        let show_clear_button =
            self.cleanable && !state.loading && state.text.len() > 0 && state.mode.is_single_line();
        let has_suffix = suffix.is_some() || state.loading || self.mask_toggle || show_clear_button;

        div()
            .id(("input", self.state.entity_id()))
            .flex()
            .key_context(crate::input::CONTEXT)
            .track_focus(&state.focus_handle.clone())
            .tab_index(self.tab_index)
            .when(!state.disabled, |this| {
                this.on_action(window.listener_for(&self.state, InputState::backspace))
                    .on_action(window.listener_for(&self.state, InputState::delete))
                    .on_action(
                        window.listener_for(&self.state, InputState::delete_to_beginning_of_line),
                    )
                    .on_action(window.listener_for(&self.state, InputState::delete_to_end_of_line))
                    .on_action(window.listener_for(&self.state, InputState::delete_previous_word))
                    .on_action(window.listener_for(&self.state, InputState::delete_next_word))
                    .on_action(window.listener_for(&self.state, InputState::enter))
                    .on_action(window.listener_for(&self.state, InputState::escape))
                    .on_action(window.listener_for(&self.state, InputState::paste))
                    .on_action(window.listener_for(&self.state, InputState::cut))
                    .on_action(window.listener_for(&self.state, InputState::undo))
                    .on_action(window.listener_for(&self.state, InputState::redo))
                    .when(state.mode.is_multi_line(), |this| {
                        this.on_action(window.listener_for(&self.state, InputState::indent_inline))
                            .on_action(window.listener_for(&self.state, InputState::outdent_inline))
                            .on_action(window.listener_for(&self.state, InputState::indent_block))
                            .on_action(window.listener_for(&self.state, InputState::outdent_block))
                    })
                    .on_action(
                        window.listener_for(&self.state, InputState::on_action_toggle_code_actions),
                    )
            })
            .on_action(window.listener_for(&self.state, InputState::left))
            .on_action(window.listener_for(&self.state, InputState::right))
            .on_action(window.listener_for(&self.state, InputState::select_left))
            .on_action(window.listener_for(&self.state, InputState::select_right))
            .when(state.mode.is_multi_line(), |this| {
                this.on_action(window.listener_for(&self.state, InputState::up))
                    .on_action(window.listener_for(&self.state, InputState::down))
                    .on_action(window.listener_for(&self.state, InputState::select_up))
                    .on_action(window.listener_for(&self.state, InputState::select_down))
                    .on_action(window.listener_for(&self.state, InputState::page_up))
                    .on_action(window.listener_for(&self.state, InputState::page_down))
                    .on_action(
                        window.listener_for(&self.state, InputState::on_action_go_to_definition),
                    )
            })
            .on_action(window.listener_for(&self.state, InputState::select_all))
            .on_action(window.listener_for(&self.state, InputState::select_to_start_of_line))
            .on_action(window.listener_for(&self.state, InputState::select_to_end_of_line))
            .on_action(window.listener_for(&self.state, InputState::select_to_previous_word))
            .on_action(window.listener_for(&self.state, InputState::select_to_next_word))
            .on_action(window.listener_for(&self.state, InputState::home))
            .on_action(window.listener_for(&self.state, InputState::end))
            .on_action(window.listener_for(&self.state, InputState::move_to_start))
            .on_action(window.listener_for(&self.state, InputState::move_to_end))
            .on_action(window.listener_for(&self.state, InputState::move_to_previous_word))
            .on_action(window.listener_for(&self.state, InputState::move_to_next_word))
            .on_action(window.listener_for(&self.state, InputState::select_to_start))
            .on_action(window.listener_for(&self.state, InputState::select_to_end))
            .on_action(window.listener_for(&self.state, InputState::show_character_palette))
            .on_action(window.listener_for(&self.state, InputState::copy))
            .on_action(window.listener_for(&self.state, InputState::on_action_search))
            .on_key_down(window.listener_for(&self.state, InputState::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&self.state, InputState::on_mouse_down),
            )
            .on_mouse_down(
                MouseButton::Right,
                window.listener_for(&self.state, InputState::on_mouse_down),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&self.state, InputState::on_mouse_up),
            )
            .on_mouse_up(
                MouseButton::Right,
                window.listener_for(&self.state, InputState::on_mouse_up),
            )
            .on_mouse_move(window.listener_for(&self.state, InputState::on_mouse_move))
            // The compositor-backed editor viewport owns wheel input. Keeping
            // the legacy handler here as well would apply every delta twice
            // and would notify the entire editor view on every tick.
            .when(!native_editor_scroll, |this| {
                this.on_scroll_wheel(window.listener_for(&self.state, InputState::on_scroll_wheel))
            })
            .size_full()
            .line_height(LINE_HEIGHT)
            .input_px(self.size)
            .input_py(self.size)
            .input_h(self.size)
            .when(scale != 1.0, |this| {
                this.h(self.size.control_height() * scale)
                    .px(self.size.input_px() * scale)
                    .py(self.size.input_py() * scale)
            })
            .cursor_text()
            .text_size(font_size)
            .items_center()
            .when(state.mode.is_multi_line(), |this| {
                this.h_auto()
                    .when_some(self.height, |this, height| this.h(height))
            })
            .when(self.appearance, |this| {
                this.bg(bg)
                    .rounded(cx.theme().radius)
                    .when(self.bordered, |this| {
                        this.border_color(cx.theme().input)
                            .border_1()
                            .when(cx.theme().shadow, |this| this.shadow_xs())
                            .when(focused && self.focus_bordered, |this| {
                                this.focused_border(cx)
                            })
                    })
            })
            .items_center()
            .gap(gap_x)
            .refine_style(&self.style)
            .children(prefix)
            .when(state.mode.is_multi_line(), |mut this| {
                let paddings = this.style().padding.clone();
                this.child(Self::render_editor(
                    paddings,
                    &self.state,
                    &state,
                    window,
                    cx,
                ))
            })
            .when(!state.mode.is_multi_line(), |this| {
                this.child(self.state.clone())
            })
            .when(has_suffix, |this| {
                this.pr(self.size.input_px() / 2.).child(
                    h_flex()
                        .id("suffix")
                        .gap(gap_x)
                        .when(self.appearance, |this| this.bg(bg))
                        .items_center()
                        .when(state.loading, |this| {
                            this.child(Indicator::new().color(cx.theme().muted_foreground))
                        })
                        .when(self.mask_toggle, |this| {
                            this.child(Self::render_toggle_mask_button(self.state.clone()))
                        })
                        .when(show_clear_button, |this| {
                            this.child(clear_button(cx).on_click({
                                let state = self.state.clone();
                                move |_, window, cx| {
                                    state.update(cx, |state, cx| {
                                        state.clean(window, cx);
                                        state.focus(window, cx);
                                    })
                                }
                            }))
                        })
                        .children(suffix),
                )
            })
    }
}
