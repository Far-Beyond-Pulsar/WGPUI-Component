use std::sync::Arc;

use crate::{h_flex, ActiveTheme, Icon, IconName, Selectable, Sizable, Size, StyledExt};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, relative, AnyElement, App, ClickEvent, Div, Edges, ElementId, Hsla,
    InteractiveElement, IntoElement, ParentElement, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement, Styled, Window,
};

#[derive(Debug, Clone, Default, Copy, PartialEq, Eq, Hash)]
pub enum TabVariant {
    #[default]
    Tab,
    Outline,
    Pill,
    Segmented,
    Underline,
    /// The compact strip used inside editors and plugin workspaces: a dark bar,
    /// 12px labels, flat tabs divided by a 1px rule, the active tab on the
    /// page background. `Tab` stays the default (the main engine bar).
    Mini,
}

#[allow(dead_code)]
struct TabStyle {
    borders: Edges<Pixels>,
    border_color: Hsla,
    bg: Hsla,
    fg: Hsla,
    radius: Pixels,
    shadow: bool,
    inner_bg: Hsla,
    inner_radius: Pixels,
}

impl Default for TabStyle {
    fn default() -> Self {
        TabStyle {
            borders: Edges::all(px(0.)),
            border_color: gpui::transparent_white(),
            bg: gpui::transparent_white(),
            fg: gpui::transparent_white(),
            radius: px(0.),
            shadow: false,
            inner_bg: gpui::transparent_white(),
            inner_radius: px(0.),
        }
    }
}

impl TabVariant {
    pub(super) fn height(&self, size: Size) -> Pixels {
        if matches!(self, TabVariant::Mini) {
            return px(26.);
        }
        match size {
            Size::XSmall => match self {
                TabVariant::Underline => px(28.), // Increased from 26
                _ => px(24.),                     // Increased from 20
            },
            Size::Small => match self {
                TabVariant::Underline => px(34.), // Increased from 30
                _ => px(28.),                     // Increased from 24
            },
            Size::Large => match self {
                TabVariant::Underline => px(48.), // Increased from 44
                _ => px(40.),                     // Increased from 36
            },
            _ => match self {
                TabVariant::Underline => px(40.), // Increased from 36
                _ => px(36.),                     // Increased from 32 (default)
            },
        }
    }

    fn inner_height(&self, size: Size) -> Pixels {
        if matches!(self, TabVariant::Mini) {
            return px(26.);
        }
        match size {
            Size::XSmall => match self {
                TabVariant::Tab | TabVariant::Outline | TabVariant::Pill => px(22.), // Increased from 18
                TabVariant::Segmented => px(20.), // Increased from 16
                TabVariant::Underline | TabVariant::Mini => px(24.), // Increased from 20
            },
            Size::Small => match self {
                TabVariant::Tab | TabVariant::Outline | TabVariant::Pill => px(26.), // Increased from 22
                TabVariant::Segmented => px(24.), // Increased from 20
                TabVariant::Underline | TabVariant::Mini => px(26.), // Increased from 22
            },
            Size::Large => match self {
                TabVariant::Tab | TabVariant::Outline | TabVariant::Pill => px(40.), // Increased from 36
                TabVariant::Segmented => px(32.), // Increased from 28
                TabVariant::Underline | TabVariant::Mini => px(36.), // Increased from 32
            },
            _ => match self {
                TabVariant::Tab => px(34.),                        // Increased from 30
                TabVariant::Outline | TabVariant::Pill => px(30.), // Increased from 26
                TabVariant::Segmented => px(28.),                  // Increased from 24
                TabVariant::Underline | TabVariant::Mini => px(30.),                  // Increased from 26
            },
        }
    }

    fn inner_paddings(&self, size: Size) -> Edges<Pixels> {
        if matches!(self, TabVariant::Mini) {
            return Edges { left: px(6.), right: px(6.), top: px(0.), bottom: px(0.) };
        }
        let padding_x = match size {
            Size::XSmall => px(8.),
            Size::Small => px(10.),
            Size::Large => px(16.),
            _ => px(12.),
        };

        let padding_y = match size {
            Size::XSmall => px(2.), // Vertical padding for better balance
            Size::Small => px(3.),
            Size::Large => px(4.),
            _ => px(3.),
        };

        if matches!(self, TabVariant::Underline) {
            Edges {
                left: px(0.),
                right: px(0.),
                ..Default::default()
            }
        } else {
            Edges {
                left: padding_x,
                right: padding_x,
                top: padding_y,
                bottom: padding_y,
            }
        }
    }

    fn inner_margins(&self, size: Size) -> Edges<Pixels> {
        if matches!(self, TabVariant::Mini) {
            return Edges::all(px(0.));
        }
        match size {
            Size::XSmall => match self {
                TabVariant::Underline => Edges {
                    top: px(1.),
                    bottom: px(2.),
                    ..Default::default()
                },
                _ => Edges::all(px(0.)),
            },
            Size::Small => match self {
                TabVariant::Underline => Edges {
                    top: px(2.),
                    bottom: px(3.),
                    ..Default::default()
                },
                _ => Edges::all(px(0.)),
            },
            Size::Large => match self {
                TabVariant::Underline => Edges {
                    top: px(5.),
                    bottom: px(6.),
                    ..Default::default()
                },
                _ => Edges::all(px(0.)),
            },
            _ => match self {
                TabVariant::Underline => Edges {
                    top: px(3.),
                    bottom: px(4.),
                    ..Default::default()
                },
                _ => Edges::all(px(0.)),
            },
        }
    }

    fn normal(&self, cx: &App) -> TabStyle {
        match self {
            TabVariant::Mini => TabStyle {
                fg: cx.theme().muted_foreground,
                bg: cx.theme().transparent,
                borders: Edges { right: px(1.), ..Default::default() },
                border_color: cx.theme().border,
                ..Default::default()
            },
            TabVariant::Tab => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.55), // Quiet when inactive
                bg: cx.theme().transparent,
                borders: Edges {
                    top: px(1.),
                    left: px(1.),
                    right: px(1.),
                    bottom: px(0.),
                },
                border_color: cx.theme().border,
                radius: px(0.),
                ..Default::default()
            },
            TabVariant::Outline => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.7),
                bg: cx.theme().transparent,
                borders: Edges::all(px(1.)),
                border_color: cx.theme().border.opacity(0.5),
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Pill => TabStyle {
                fg: cx.theme().foreground.opacity(0.7),
                bg: cx.theme().transparent,
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Segmented => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.7),
                bg: cx.theme().transparent,
                inner_radius: cx.theme().radius,
                ..Default::default()
            },
            TabVariant::Underline => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.7),
                bg: cx.theme().transparent,
                radius: px(0.),
                inner_bg: cx.theme().transparent,
                inner_radius: cx.theme().radius,
                borders: Edges {
                    bottom: px(2.),
                    ..Default::default()
                },
                border_color: cx.theme().transparent,
                ..Default::default()
            },
        }
    }

    fn hovered(&self, selected: bool, cx: &App) -> TabStyle {
        match self {
            TabVariant::Mini => TabStyle {
                fg: cx.theme().foreground,
                bg: if selected { cx.theme().background } else { cx.theme().foreground.opacity(0.04) },
                borders: Edges { right: px(1.), ..Default::default() },
                border_color: cx.theme().border,
                ..Default::default()
            },
            TabVariant::Tab => TabStyle {
                fg: if selected {
                    cx.theme().tab_active_foreground
                } else {
                    cx.theme().tab_foreground.opacity(0.85) // Brighten on hover
                },
                bg: if selected {
                    cx.theme().foreground.opacity(0.07)
                } else {
                    cx.theme().foreground.opacity(0.05) // Barely-there hover wash
                },
                borders: Edges {
                    top: px(1.),
                    left: px(1.),
                    right: px(1.),
                    bottom: px(0.),
                },
                border_color: cx.theme().border,
                radius: px(0.),
                ..Default::default()
            },
            TabVariant::Outline => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.9),
                bg: cx.theme().secondary_hover.opacity(0.3),
                borders: Edges::all(px(1.)),
                border_color: cx.theme().border.opacity(0.8),
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Pill => TabStyle {
                fg: cx.theme().tab_foreground,
                bg: cx.theme().secondary.opacity(0.4),
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Segmented => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.9),
                bg: cx.theme().transparent,
                inner_bg: if selected {
                    cx.theme().background
                } else {
                    cx.theme().muted.opacity(0.2) // Subtle hover effect
                },
                inner_radius: cx.theme().radius,
                ..Default::default()
            },
            TabVariant::Underline => TabStyle {
                fg: cx.theme().tab_foreground.opacity(0.9),
                bg: cx.theme().transparent,
                radius: px(0.),
                inner_bg: cx.theme().muted.opacity(0.15), // Subtle hover effect
                inner_radius: cx.theme().radius,
                borders: Edges {
                    bottom: px(2.),
                    ..Default::default()
                },
                border_color: cx.theme().border.opacity(0.4),
                ..Default::default()
            },
        }
    }

    fn selected(&self, cx: &App) -> TabStyle {
        match self {
            TabVariant::Mini => TabStyle {
                fg: cx.theme().foreground,
                bg: cx.theme().background,
                borders: Edges { right: px(1.), ..Default::default() },
                border_color: cx.theme().border,
                ..Default::default()
            },
            TabVariant::Tab => TabStyle {
                fg: cx.theme().tab_active_foreground,
                bg: cx.theme().foreground.opacity(0.07), // lighter than the black bar
                borders: Edges {
                    top: px(1.),
                    left: px(1.),
                    right: px(1.),
                    bottom: px(0.), // open at the bottom: merges with the content
                },
                border_color: cx.theme().border,
                radius: px(0.),
                shadow: false,
                ..Default::default()
            },
            TabVariant::Outline => TabStyle {
                fg: cx.theme().primary,
                bg: cx.theme().transparent,
                borders: Edges::all(px(1.5)),
                border_color: cx.theme().primary,
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Pill => TabStyle {
                fg: cx.theme().primary_foreground,
                bg: cx.theme().primary,
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Segmented => TabStyle {
                fg: cx.theme().tab_active_foreground,
                bg: cx.theme().transparent,
                inner_radius: cx.theme().radius,
                inner_bg: cx.theme().background,
                shadow: true,
                ..Default::default()
            },
            TabVariant::Underline => TabStyle {
                fg: cx.theme().tab_active_foreground,
                bg: cx.theme().transparent,
                borders: Edges {
                    bottom: px(2.),
                    ..Default::default()
                },
                border_color: cx.theme().primary,
                ..Default::default()
            },
        }
    }

    fn disabled(&self, selected: bool, cx: &App) -> TabStyle {
        match self {
            TabVariant::Mini => TabStyle {
                fg: cx.theme().muted_foreground.opacity(0.5),
                bg: if selected { cx.theme().background } else { cx.theme().transparent },
                borders: Edges { right: px(1.), ..Default::default() },
                border_color: cx.theme().border,
                ..Default::default()
            },
            TabVariant::Tab => TabStyle {
                fg: cx.theme().muted_foreground.opacity(0.5),
                bg: cx.theme().transparent,
                border_color: if selected {
                    cx.theme().border.opacity(0.3)
                } else {
                    cx.theme().transparent
                },
                borders: Edges {
                    top: px(1.),
                    left: px(1.),
                    right: px(1.),
                    ..Default::default()
                },
                ..Default::default()
            },
            TabVariant::Outline => TabStyle {
                fg: cx.theme().muted_foreground.opacity(0.5),
                bg: cx.theme().transparent,
                borders: Edges::all(px(1.)),
                border_color: cx.theme().border.opacity(0.3),
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Pill => TabStyle {
                fg: cx.theme().muted_foreground.opacity(0.5),
                bg: if selected {
                    cx.theme().primary.opacity(0.3)
                } else {
                    cx.theme().transparent
                },
                radius: px(99.),
                ..Default::default()
            },
            TabVariant::Segmented => TabStyle {
                fg: cx.theme().muted_foreground.opacity(0.5),
                bg: cx.theme().tab_bar,
                inner_bg: if selected {
                    cx.theme().background.opacity(0.5)
                } else {
                    cx.theme().transparent
                },
                inner_radius: cx.theme().radius,
                ..Default::default()
            },
            TabVariant::Underline => TabStyle {
                fg: cx.theme().muted_foreground.opacity(0.5),
                bg: cx.theme().transparent,
                radius: cx.theme().radius,
                border_color: if selected {
                    cx.theme().border.opacity(0.3)
                } else {
                    cx.theme().transparent
                },
                borders: Edges {
                    bottom: px(2.),
                    ..Default::default()
                },
                ..Default::default()
            },
        }
    }
}

#[derive(IntoElement)]
pub struct Tab {
    id: ElementId,
    base: Div,
    pub(super) label: Option<SharedString>,
    icon: Option<Icon>,
    prefix: Option<AnyElement>,
    suffix: Option<AnyElement>,
    children: Vec<AnyElement>,
    variant: TabVariant,
    size: Size,
    pub(super) disabled: bool,
    pub(super) selected: bool,
    pub(super) unsaved: bool,
    sleeping: bool,
    on_click: Option<Arc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    element_wrapper: Option<Arc<dyn Fn(AnyElement, &mut Window, &mut App) -> AnyElement + 'static>>,
}

impl From<&'static str> for Tab {
    fn from(label: &'static str) -> Self {
        let label = SharedString::from(label);
        Self::new(label)
    }
}

impl From<String> for Tab {
    fn from(label: String) -> Self {
        let label = SharedString::from(label);
        Self::new(label)
    }
}

impl From<SharedString> for Tab {
    fn from(label: SharedString) -> Self {
        Self::new(label)
    }
}

impl From<Icon> for Tab {
    fn from(icon: Icon) -> Self {
        Self::icon(icon)
    }
}

impl From<IconName> for Tab {
    fn from(icon_name: IconName) -> Self {
        Self::icon(Icon::new(icon_name))
    }
}

impl Default for Tab {
    fn default() -> Self {
        Self {
            id: ElementId::Integer(0),
            base: div(),
            label: None,
            icon: None,
            children: Vec::new(),
            disabled: false,
            selected: false,
            unsaved: false,
            sleeping: false,
            prefix: None,
            suffix: None,
            variant: TabVariant::default(),
            size: Size::default(),
            on_click: None,
            element_wrapper: None,
        }
    }
}

impl Tab {
    /// Create a new tab with a label.
    pub fn new(label: impl Into<SharedString>) -> Self {
        let mut this = Self::default();
        this.label = Some(label.into());
        this
    }

    /// Create an empty tab.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Create a Icon tab.
    pub fn icon(icon: impl Into<Icon>) -> Self {
        let mut this = Self::default();
        this.icon = Some(icon.into());
        this
    }

    /// Set id to the tab.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    /// Set Tab Variant.
    pub fn with_variant(mut self, variant: TabVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Set the icon for the tab.
    pub fn with_icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Use Pill variant.
    pub fn pill(mut self) -> Self {
        self.variant = TabVariant::Pill;
        self
    }

    /// Use outline variant.
    pub fn outline(mut self) -> Self {
        self.variant = TabVariant::Outline;
        self
    }

    /// Use Segmented variant.
    pub fn segmented(mut self) -> Self {
        self.variant = TabVariant::Segmented;
        self
    }

    /// Use Underline variant.
    pub fn underline(mut self) -> Self {
        self.variant = TabVariant::Underline;
        self
    }

    /// Use the compact Mini variant.
    pub fn mini(mut self) -> Self {
        self.variant = TabVariant::Mini;
        self
    }

    /// Set the left side of the tab
    pub fn prefix(mut self, prefix: impl Into<AnyElement>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    /// Set the right side of the tab
    pub fn suffix(mut self, suffix: impl Into<AnyElement>) -> Self {
        self.suffix = Some(suffix.into());
        self
    }

    /// Set disabled state to the tab
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Set unsaved state to the tab (shows unsaved indicator)
    pub fn unsaved(mut self, unsaved: bool) -> Self {
        self.unsaved = unsaved;
        self
    }

    /// Mark the tab as sleeping: its content is not loaded. Drawn in italics,
    /// slightly greyer, with a leaf in place of its icon.
    pub fn sleeping(mut self, sleeping: bool) -> Self {
        self.sleeping = sleeping;
        self
    }

    /// Set the click handler for the tab.
    pub fn on_click(
        mut self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Arc::new(on_click));
        self
    }

    /// Wrap this fully styled tab element during rendering.
    pub fn wrap_element(
        mut self,
        wrapper: impl Fn(AnyElement, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.element_wrapper = Some(Arc::new(wrapper));
        self
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Selectable for Tab {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for Tab {}

impl Styled for Tab {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.base.style()
    }
}

impl Sizable for Tab {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for Tab {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let element_wrapper = self.element_wrapper.clone();
        let mut tab_style = if self.selected {
            self.variant.selected(cx)
        } else {
            self.variant.normal(cx)
        };
        let mut hover_style = self.variant.hovered(self.selected, cx);
        if self.disabled {
            tab_style = self.variant.disabled(self.selected, cx);
            hover_style = self.variant.disabled(self.selected, cx);
        }
        let inner_paddings = self.variant.inner_paddings(self.size);
        let inner_margins = self.variant.inner_margins(self.size);
        let inner_height = self.variant.inner_height(self.size);
        let height = self.variant.height(self.size);

        // Modern tab styling: rounded top corners only (Chrome/VS Code/UE5 style)
        let is_tab_variant = matches!(self.variant, TabVariant::Tab | TabVariant::Mini);
        let top_radius = if self.variant == TabVariant::Mini {
            px(5.)
        } else if is_tab_variant {
            px(8.)
        } else {
            tab_style.radius
        };

        let base = self
            .base
            .id(self.id)
            .flex()
            .flex_wrap()
            .gap_1()
            .items_center()
            .flex_shrink_0()
            .overflow_hidden()
            .h(height)
            .overflow_hidden()
            .text_color(if self.sleeping {
                tab_style.fg.opacity(0.6)
            } else {
                tab_style.fg
            })
            .when(self.sleeping, |this| this.italic())
            .map(|this| match self.size {
                _ if self.variant == TabVariant::Mini => this.text_xs(),
                Size::XSmall => this.text_xs(),
                Size::Large => this.text_base(),
                _ => this.text_sm(),
            })
            .bg(tab_style.bg)
            .border_l(tab_style.borders.left)
            .border_r(tab_style.borders.right)
            .border_t(tab_style.borders.top)
            .border_b(tab_style.borders.bottom)
            .border_color(tab_style.border_color);

        // Apply top-only rounding for Tab variant
        let base = if is_tab_variant {
            base.rounded_tl(top_radius).rounded_tr(top_radius)
        } else {
            base.rounded(tab_style.radius)
        };

        let element = base.when(!self.selected && !self.disabled, |this| {
            this.hover(|this| {
                let hover_base = this
                    .text_color(hover_style.fg)
                    .bg(hover_style.bg)
                    .border_l(hover_style.borders.left)
                    .border_r(hover_style.borders.right)
                    .border_t(hover_style.borders.top)
                    .border_b(hover_style.borders.bottom)
                    .border_color(hover_style.border_color);

                if is_tab_variant {
                    hover_base.rounded_tl(top_radius).rounded_tr(top_radius)
                } else {
                    hover_base
                }
            })
        })
        .when_some(self.prefix, |this, prefix| this.child(prefix))
        .child(
            h_flex()
                .h(inner_height)
                .line_height(relative(1.))
                .items_center()
                .justify_center()
                .overflow_hidden()
                .margins(inner_margins)
                .flex_shrink_0()
                .paddings(inner_paddings)
                .gap(match self.size {
                    Size::XSmall => px(4.),
                    Size::Small => px(6.),
                    Size::Large => px(8.),
                    _ => px(6.),
                })
                .when_some(
                    self.icon
                        .or_else(|| self.sleeping.then(|| IconName::Page.into())),
                    |this, icon| {
                        let icon = icon.map(|this| match self.size {
                            Size::XSmall => this.size_2p5(),
                            Size::Small => this.size_3p5(),
                            Size::Large => this.size_4(),
                            _ => this.size_3p5(),
                        });
                        if self.sleeping {
                            this.child(crate::dock::with_sleeping_badge(icon, px(9.)))
                        } else {
                            this.child(icon)
                        }
                    },
                )
                .when_some(self.label, |this, label| this.child(label))
                .when(self.unsaved, |this| {
                    // Show unsaved indicator: a small dot with warning color
                    this.child(
                        div()
                            .w_1p5()
                            .h_1p5()
                            .rounded_full()
                            .bg(cx.theme().warning)
                            .flex_shrink_0(),
                    )
                })
                .children(self.children)
                .bg(tab_style.inner_bg)
                .rounded(tab_style.inner_radius)
                .when(tab_style.shadow, |this| this.shadow_xs())
                .hover(|this| {
                    this.bg(hover_style.inner_bg)
                        .rounded(hover_style.inner_radius)
                }),
        )
        .when_some(self.suffix, |this, suffix| this.child(suffix))
        .when(!self.disabled, |this| {
            this.when_some(self.on_click.clone(), |this, on_click| {
                this.on_click(move |event, window, cx| on_click(event, window, cx))
            })
        });

        if let Some(wrapper) = element_wrapper {
            wrapper(element.into_any_element(), window, cx)
        } else {
            element.into_any_element()
        }
    }
}
