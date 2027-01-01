mod dock;
mod invalid_panel;
pub mod lazy_panel;
mod panel;
mod panel_boundary;
mod popout;
mod stack_panel;
mod state;
pub mod tab_drag;
pub mod tab_panel;
mod tiles;

use anyhow::Result;
use gpui::{
    actions, canvas, div, prelude::FluentBuilder, AnyElement, AnyView, AnyWindowHandle, App,
    AppContext, Axis, Bounds, Context, Edges, Entity, EntityId, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, ReadGlobal, Render,
    SharedString, StyleRefinement, Styled, Subscription, UpdateGlobal, WeakEntity, Window,
};
use std::sync::{Arc, OnceLock};

pub use dock::*;
pub use lazy_panel::{
    set_icon_resolver, set_panic_reporter, sleeping_leaf_color, sweep_idle, with_sleeping_badge,
    LazyBuilder, LazyPanel, LazyPrepare, TabLife,
};
pub use panel::*;
pub use popout::{
    live_popouts, open_popout_with, popout_events, reset_popout_decorations,
    set_popout_decorations, DefaultPopoutDecorations, PopoutBuilder, PopoutContent, PopoutContext,
    PopoutDecorations, PopoutEvent, PopoutEvents, PopoutInfo, PopoutSpec,
};
pub use stack_panel::*;
pub use state::*;
pub use tab_drag::{
    all_dock_areas, deposit_panel_into_window, drag_screen_position, find_target_window,
    register_dock_window, set_drag_screen_position, unregister_dock_window, DockAreaInfo,
    DockWindowRegistry,
};
pub use tab_panel::*;
pub use tiles::*;

/// Information about where a panel was popped out from
#[derive(Clone)]
pub struct PanelSource {
    /// The TabPanel the panel came from
    pub tab_panel: WeakEntity<TabPanel>,
    /// The parent window handle
    pub parent_window: AnyWindowHandle,
    /// The index position in the original tab panel (for restoring order)
    pub tab_index: Option<usize>,
}

impl PanelSource {
    /// A source that returns panels to `tab_panel` in `parent_window`, at
    /// `index` (appended when `None`).
    pub fn tab_panel(
        tab_panel: &Entity<TabPanel>,
        parent_window: AnyWindowHandle,
        index: Option<usize>,
    ) -> Self {
        Self {
            tab_panel: tab_panel.downgrade(),
            parent_window,
            tab_index: index,
        }
    }
}

/// Where a [`TabPanel`] sits in a [`DockArea`]; see [`DockArea::tab_groups`].
pub(crate) struct TabGroupLocation {
    pub(crate) placement: DockPlacement,
    pub(crate) path: Vec<usize>,
    pub(crate) tab_panel: Entity<TabPanel>,
}

pub(crate) fn init(cx: &mut App) {
    PanelRegistry::init(cx);
}

actions!(dock, [ToggleZoom, ClosePanel]);

/// What to call a panel in a question about it: its tab's name, else its
/// file's, else its kind.
fn panel_label(panel: &dyn PanelView, cx: &App) -> SharedString {
    panel
        .tab_name(cx)
        .or_else(|| {
            let path = panel.panel_file_path(cx)?;
            Some(path.file_name()?.to_string_lossy().into_owned().into())
        })
        .unwrap_or_else(|| panel.panel_name(cx).into())
}

/// The names of the panels in `dock` with unsaved changes: what closing its
/// window would lose.
pub fn unsaved_panel_names(dock: &DockArea, cx: &App) -> Vec<SharedString> {
    unsaved_panels(dock, cx)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// The panels in `dock` with unsaved changes, each with what to call it.
pub fn unsaved_panels(dock: &DockArea, cx: &App) -> Vec<(SharedString, Arc<dyn PanelView>)> {
    dock.tab_panels(cx)
        .into_iter()
        .flat_map(|(_, tabs)| tabs.read(cx).all_panels())
        .filter(|panel| panel.tab_unsaved(cx))
        .map(|panel| (panel_label(panel.as_ref(), cx), panel.clone()))
        .collect()
}

#[derive(Debug)]
pub enum DockError {
    InvalidPanelType(&'static str),
}

impl std::fmt::Display for DockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DockError::InvalidPanelType(msg) => write!(f, "Invalid panel type: {}", msg),
        }
    }
}

pub enum DockEvent {
    /// The layout of the dock has changed, subscribers this to save the layout.
    ///
    /// This event is emitted when every time the layout of the dock has changed,
    /// So it emits may be too frequently, you may want to debounce the event.
    LayoutChanged,

    /// The drag item drop event.
    DragDrop(AnyDrag),

    /// A panel should be moved to a new window
    MoveToNewWindow(Arc<dyn PanelView>, gpui::Point<Pixels>),
}

/// The main area of the dock.
pub struct DockArea {
    id: SharedString,
    /// The version is used to special the default layout, this is like the `panel_version` in [`Panel`](Panel).
    version: Option<usize>,
    pub(crate) bounds: Bounds<Pixels>,

    /// The center view of the dockarea.
    items: DockItem,

    /// The entity_id of the [`TabPanel`](TabPanel) where each toggle button should be displayed,
    toggle_button_panels: Edges<Option<EntityId>>,

    /// Whether to show the toggle button.
    toggle_button_visible: bool,
    /// The left dock of the dock_area.
    left_dock: Option<Entity<Dock>>,
    /// The bottom dock of the dock_area.
    bottom_dock: Option<Entity<Dock>>,
    /// The right dock of the dock_area.
    right_dock: Option<Entity<Dock>>,
    /// The top zoom view of the dock_area, if any.
    zoom_view: Option<AnyView>,

    /// Lock panels layout, but allow to resize.
    locked: bool,

    /// The panel style, default is [`PanelStyle::Default`](PanelStyle::Default).
    pub(crate) panel_style: PanelStyle,
    /// How this area draws its tab strips; `Tab` (large) unless set.
    pub(crate) tab_variant: crate::tab::TabVariant,

    /// Dock channel - isolates this DockArea from others
    channel: tab_panel::DockChannel,

    _subscriptions: Vec<Subscription>,
}

/// DockItem is a tree structure that represents the layout of the dock.
#[derive(Clone)]
pub enum DockItem {
    /// Split layout
    Split {
        axis: Axis,
        items: Vec<DockItem>,
        sizes: Vec<Option<Pixels>>,
        view: Entity<StackPanel>,
    },
    /// Tab layout
    Tabs {
        items: Vec<Arc<dyn PanelView>>,
        active_ix: usize,
        view: Entity<TabPanel>,
    },
    /// Panel layout
    Panel { view: Arc<dyn PanelView> },
    /// Tiles layout
    Tiles {
        items: Vec<TileItem>,
        view: Entity<Tiles>,
    },
}

impl std::fmt::Debug for DockItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DockItem::Split {
                axis, items, sizes, ..
            } => f
                .debug_struct("Split")
                .field("axis", axis)
                .field("items", &items.len())
                .field("sizes", sizes)
                .finish(),
            DockItem::Tabs {
                items, active_ix, ..
            } => f
                .debug_struct("Tabs")
                .field("items", &items.len())
                .field("active_ix", active_ix)
                .finish(),
            DockItem::Panel { .. } => f.debug_struct("Panel").finish(),
            DockItem::Tiles { .. } => f.debug_struct("Tiles").finish(),
        }
    }
}

impl DockItem {
    /// Create DockItem with split layout, each item of panel have equal size.
    pub fn split(
        axis: Axis,
        items: Vec<DockItem>,
        dock_area: &WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let sizes = vec![None; items.len()];
        Self::split_with_sizes(axis, items, sizes, dock_area, window, cx)
    }

    /// Create DockItem with split layout, each item of panel have specified size.
    ///
    /// Please note that the `items` and `sizes` must have the same length.
    /// Set `None` in `sizes` to make the index of panel have auto size.
    pub fn split_with_sizes(
        axis: Axis,
        items: Vec<DockItem>,
        sizes: Vec<Option<Pixels>>,
        dock_area: &WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let stack_panel = cx.new(|cx| {
            let mut stack_panel = StackPanel::new(axis, window, cx);
            for (i, item) in items.iter().enumerate() {
                let size = sizes.get(i).copied().flatten();
                stack_panel.add_panel(item.view(), size, dock_area.clone(), window, cx)
            }
            stack_panel
        });

        window.defer(cx, {
            let stack_panel = stack_panel.clone();
            let dock_area = dock_area.clone();
            move |window, cx| {
                _ = dock_area.update(cx, |this, cx| {
                    this.subscribe_panel(&stack_panel, window, cx);
                });
            }
        });

        Self::Split {
            axis,
            items,
            sizes,
            view: stack_panel,
        }
    }

    /// Create DockItem with panel layout
    pub fn panel(panel: Arc<dyn PanelView>) -> Self {
        Self::Panel { view: panel }
    }

    /// Create DockItem with tiles layout
    ///
    /// This items and metas should have the same length.
    pub fn tiles(
        items: Vec<DockItem>,
        metas: Vec<impl Into<TileMeta> + Copy>,
        dock_area: &WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        assert!(items.len() == metas.len());

        let tile_panel = cx.new(|cx| {
            let mut tiles = Tiles::new(window, cx);
            for (ix, item) in items.clone().into_iter().enumerate() {
                match item {
                    DockItem::Tabs { view, .. } => {
                        let meta: TileMeta = metas[ix].into();
                        let tile_item =
                            TileItem::new(Arc::new(view), meta.bounds).z_index(meta.z_index);
                        if let Err(e) = tiles.add_item(tile_item, dock_area, window, cx) {
                            tracing::warn!("Failed to add tile item: {}", e);
                        }
                    }
                    DockItem::Panel { view } => {
                        let meta: TileMeta = metas[ix].into();
                        let tile_item =
                            TileItem::new(view.clone(), meta.bounds).z_index(meta.z_index);
                        if let Err(e) = tiles.add_item(tile_item, dock_area, window, cx) {
                            tracing::warn!("Failed to add tile item: {}", e);
                        }
                    }
                    _ => {
                        // Ignore non-tabs items
                    }
                }
            }
            tiles
        });

        window.defer(cx, {
            let tile_panel = tile_panel.clone();
            let dock_area = dock_area.clone();
            move |window, cx| {
                _ = dock_area.update(cx, |this, cx| {
                    this.subscribe_panel(&tile_panel, window, cx);
                    this.subscribe_tiles_item_drop(&tile_panel, window, cx);
                });
            }
        });

        Self::Tiles {
            items: tile_panel.read(cx).panels.clone(),
            view: tile_panel,
        }
    }

    /// Create DockItem with tabs layout, items are displayed as tabs.
    ///
    /// The `active_ix` is the index of the active tab, if `None` the first tab is active.
    pub fn tabs(
        items: Vec<Arc<dyn PanelView>>,
        active_ix: Option<usize>,
        dock_area: &WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut new_items: Vec<Arc<dyn PanelView>> = vec![];
        for item in items.into_iter() {
            new_items.push(item)
        }
        Self::new_tabs(new_items, active_ix, dock_area, window, cx)
    }

    pub fn tab<P: Panel>(
        item: Entity<P>,
        dock_area: &WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        Self::new_tabs(vec![Arc::new(item.clone())], None, dock_area, window, cx)
    }

    fn new_tabs(
        items: Vec<Arc<dyn PanelView>>,
        active_ix: Option<usize>,
        dock_area: &WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let active_ix = active_ix.unwrap_or(0);
        let tab_panel = cx.new(|cx| {
            let channel = dock_area
                .upgrade()
                .map(|d| d.read(cx).channel)
                .unwrap_or_default();
            let mut tab_panel = TabPanel::new(None, dock_area.clone(), channel, window, cx);
            for item in items.iter() {
                tab_panel.add_panel(item.clone(), window, cx)
            }
            tab_panel.active_ix = active_ix;
            // The index was set directly: every panel hears the final answer.
            tab_panel.schedule_active_sync(window, cx);
            tab_panel
        });

        Self::Tabs {
            items,
            active_ix,
            view: tab_panel,
        }
    }

    /// Returns the views of the dock item.
    pub fn view(&self) -> Arc<dyn PanelView> {
        match self {
            Self::Split { view, .. } => Arc::new(view.clone()),
            Self::Tabs { view, .. } => Arc::new(view.clone()),
            Self::Tiles { view, .. } => Arc::new(view.clone()),
            Self::Panel { view, .. } => view.clone(),
        }
    }

    /// Find existing panel in the dock item.
    pub fn find_panel(&self, panel: Arc<dyn PanelView>) -> Option<Arc<dyn PanelView>> {
        match self {
            Self::Split { items, .. } => {
                items.iter().find_map(|item| item.find_panel(panel.clone()))
            }
            Self::Tabs { items, .. } => items.iter().find(|item| *item == &panel).cloned(),
            Self::Panel { view } => Some(view.clone()),
            Self::Tiles { items, .. } => items.iter().find_map(|item| {
                if &item.panel == &panel {
                    Some(item.panel.clone())
                } else {
                    None
                }
            }),
        }
    }

    /// Add a panel to the dock item.
    pub fn add_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        dock_area: &WeakEntity<DockArea>,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        match self {
            Self::Tabs { view, items, .. } => {
                items.push(panel.clone());
                view.update(cx, |tab_panel, cx| {
                    tab_panel.add_panel(panel, window, cx);
                });
            }
            Self::Split { view, items, .. } => {
                // Iter items to add panel to the first tabs
                for item in items.into_iter() {
                    if let DockItem::Tabs { view, .. } = item {
                        view.update(cx, |tab_panel, cx| {
                            tab_panel.add_panel(panel.clone(), window, cx);
                        });
                        return;
                    }
                }

                // Unable to find tabs, create new tabs
                let new_item = Self::tabs(vec![panel.clone()], None, dock_area, window, cx);
                items.push(new_item.clone());
                view.update(cx, |stack_panel, cx| {
                    stack_panel.add_panel(new_item.view(), None, dock_area.clone(), window, cx);
                });
            }
            Self::Tiles { view, items } => {
                let tile_item = TileItem::new(
                    Arc::new(cx.new(|cx| {
                        let channel = dock_area
                            .upgrade()
                            .map(|d| d.read(cx).channel)
                            .unwrap_or_default();
                        let mut tab_panel =
                            TabPanel::new(None, dock_area.clone(), channel, window, cx);
                        tab_panel.add_panel(panel.clone(), window, cx);
                        tab_panel
                    })),
                    bounds.unwrap_or_else(|| TileMeta::default().bounds),
                );

                items.push(tile_item.clone());
                view.update(cx, |tiles, cx| {
                    if let Err(e) = tiles.add_item(tile_item, dock_area, window, cx) {
                        tracing::warn!("Failed to add tile item: {}", e);
                    }
                });
            }
            Self::Panel { .. } => {}
        }
    }

    /// Remove a panel from the dock item.
    pub fn remove_panel(&self, panel: Arc<dyn PanelView>, window: &mut Window, cx: &mut App) {
        match self {
            DockItem::Tabs { view, .. } => {
                view.update(cx, |tab_panel, cx| {
                    tab_panel.remove_panel(panel, window, cx);
                });
            }
            DockItem::Split { items, view, .. } => {
                // For each child item, set collapsed state
                for item in items {
                    item.remove_panel(panel.clone(), window, cx);
                }
                view.update(cx, |split, cx| {
                    split.remove_panel(panel, window, cx);
                });
            }
            DockItem::Tiles { view, .. } => {
                view.update(cx, |tiles, cx| {
                    tiles.remove(panel, window, cx);
                });
            }
            DockItem::Panel { .. } => {}
        }
    }

    /// Drop the handles in `Tabs::items` and `Tiles::items` that their view no
    /// longer shows. `items` is otherwise never read back from the views, so it
    /// would keep a closed panel, and its tasks, alive.
    pub(crate) fn prune(&mut self, cx: &App) {
        match self {
            Self::Tabs { items, view, .. } => {
                let shown = &view.read(cx).panels;
                items.retain(|item| shown.iter().any(|panel| panel.view() == item.view()));
            }
            Self::Split { items, .. } => items.iter_mut().for_each(|item| item.prune(cx)),
            Self::Tiles { items, view } => {
                let shown = &view.read(cx).panels;
                items.retain(|item| {
                    shown
                        .iter()
                        .any(|tile| tile.panel.view() == item.panel.view())
                });
            }
            Self::Panel { .. } => {}
        }
    }

    pub fn set_collapsed(&self, collapsed: bool, window: &mut Window, cx: &mut App) {
        match self {
            DockItem::Tabs { view, .. } => {
                view.update(cx, |tab_panel, cx| {
                    tab_panel.set_collapsed(collapsed, window, cx);
                });
            }
            DockItem::Split { items, .. } => {
                // For each child item, set collapsed state
                for item in items {
                    item.set_collapsed(collapsed, window, cx);
                }
            }
            DockItem::Tiles { .. } => {}
            DockItem::Panel { view } => view.set_active(!collapsed, window, cx),
        }
    }

    /// Recursively traverses to find the left-most and top-most TabPanel.
    pub fn left_top_tab_panel(&self, cx: &App) -> Option<Entity<TabPanel>> {
        match self {
            DockItem::Tabs { view, .. } => Some(view.clone()),
            DockItem::Split { view, .. } => view.read(cx).left_top_tab_panel(true, cx),
            DockItem::Tiles { .. } => None,
            DockItem::Panel { .. } => None,
        }
    }

    /// Recursively traverses to find the right-most and top-most TabPanel.
    pub(crate) fn right_top_tab_panel(&self, cx: &App) -> Option<Entity<TabPanel>> {
        match self {
            DockItem::Tabs { view, .. } => Some(view.clone()),
            DockItem::Split { view, .. } => view.read(cx).right_top_tab_panel(true, cx),
            DockItem::Tiles { .. } => None,
            DockItem::Panel { .. } => None,
        }
    }
}

impl DockArea {
    pub fn new(
        id: impl Into<SharedString>,
        version: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_channel(id, version, tab_panel::DockChannel::default(), window, cx)
    }

    pub fn new_with_channel(
        id: impl Into<SharedString>,
        version: Option<usize>,
        channel: tab_panel::DockChannel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let stack_panel = cx.new(|cx| StackPanel::new(Axis::Horizontal, window, cx));

        let dock_item = DockItem::Split {
            axis: Axis::Horizontal,
            items: vec![],
            sizes: vec![],
            view: stack_panel.clone(),
        };

        let mut this = Self {
            id: id.into(),
            version,
            bounds: Bounds::default(),
            items: dock_item,
            zoom_view: None,
            toggle_button_panels: Edges::default(),
            toggle_button_visible: true,
            left_dock: None,
            right_dock: None,
            bottom_dock: None,
            locked: false,
            panel_style: PanelStyle::Default,
            tab_variant: crate::tab::TabVariant::default(),
            channel,
            _subscriptions: vec![],
        };

        this.subscribe_panel(&stack_panel, window, cx);

        // Register with the global window registry so cross-window drags work.
        let weak_self = cx.entity().downgrade();
        let window_handle = window.window_handle();
        tab_drag::register_dock_window(window_handle, weak_self.clone(), channel, cx);
        tab_drag::track_dock_area(window_handle, weak_self, cx);

        this
    }

    /// Return the bounds of the dock area.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    /// Return the items of the dock area.
    pub fn items(&self) -> &DockItem {
        &self.items
    }

    /// Every [`TabPanel`] currently in the center and the docks, each with the
    /// placement it lives in, found by walking the live panel tree (so it
    /// reflects splits made by dragging, unlike a cached [`DockItem`]).
    pub fn tab_panels(&self, cx: &App) -> Vec<(DockPlacement, Entity<TabPanel>)> {
        self.tab_groups(cx)
            .into_iter()
            .map(|group| (group.placement, group.tab_panel))
            .collect()
    }

    /// Like [`Self::tab_panels`], with each group's tree path (child indices
    /// from its dock's root panel; stack children and tile indices).
    pub(crate) fn tab_groups(&self, cx: &App) -> Vec<TabGroupLocation> {
        fn walk(
            view: Arc<dyn PanelView>,
            placement: DockPlacement,
            path: &mut Vec<usize>,
            out: &mut Vec<TabGroupLocation>,
            cx: &App,
        ) {
            let view = view.view();
            match view.downcast::<StackPanel>() {
                Ok(stack) => {
                    for (ix, child) in stack.read(cx).panels.iter().enumerate() {
                        path.push(ix);
                        walk(child.clone(), placement, path, out, cx);
                        path.pop();
                    }
                }
                Err(view) => match view.downcast::<TabPanel>() {
                    Ok(tabs) => out.push(TabGroupLocation {
                        placement,
                        path: path.clone(),
                        tab_panel: tabs,
                    }),
                    Err(view) => {
                        if let Ok(tiles) = view.downcast::<Tiles>() {
                            for (ix, item) in tiles.read(cx).panels.iter().enumerate() {
                                path.push(ix);
                                walk(item.panel.clone(), placement, path, out, cx);
                                path.pop();
                            }
                        }
                    }
                },
            }
        }

        let mut out = Vec::new();
        walk(
            self.items.view(),
            DockPlacement::Center,
            &mut Vec::new(),
            &mut out,
            cx,
        );
        for (placement, dock) in [
            (DockPlacement::Left, &self.left_dock),
            (DockPlacement::Bottom, &self.bottom_dock),
            (DockPlacement::Right, &self.right_dock),
        ] {
            if let Some(dock) = dock {
                walk(
                    dock.read(cx).panel.view(),
                    placement,
                    &mut Vec::new(),
                    &mut out,
                    cx,
                );
            }
        }
        out
    }

    /// Subscribe to the tiles item drag item drop event
    fn subscribe_tiles_item_drop(
        &mut self,
        tile_panel: &Entity<Tiles>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._subscriptions
            .push(cx.subscribe(tile_panel, move |_, _, evt: &DragDrop, cx| {
                let item = evt.0.clone();
                cx.emit(DockEvent::DragDrop(item));
            }));
    }

    /// Set the panel style of the dock area.
    pub fn panel_style(mut self, style: PanelStyle) -> Self {
        self.panel_style = style;
        self
    }

    /// Draw this area's tab strips with `variant` (default `Tab`). Editors and
    /// plugin workspaces pass `TabVariant::Mini`; the main engine bar stays large.
    pub fn tab_variant(mut self, variant: crate::tab::TabVariant) -> Self {
        self.tab_variant = variant;
        self
    }

    /// Set the tab variant on a live area.
    pub fn set_tab_variant(&mut self, variant: crate::tab::TabVariant, cx: &mut Context<Self>) {
        if self.tab_variant != variant {
            self.tab_variant = variant;
            cx.notify();
        }
    }

    /// Set version of the dock area.
    pub fn set_version(&mut self, version: usize, _: &mut Window, cx: &mut Context<Self>) {
        self.version = Some(version);
        cx.notify();
    }

    /// The the DockItem as the center of the dock area.
    ///
    /// This is used to render at the Center of the DockArea.
    pub fn set_center(&mut self, item: DockItem, window: &mut Window, cx: &mut Context<Self>) {
        self.subscribe_item(&item, window, cx);
        self.items = item;
        cx.notify();
    }

    /// Add `panel` to the centre TabPanel of this DockArea.
    ///
    /// Used by the cross-window drop system: when a tab is dragged from window A
    /// and released over window B, we call this on window B's DockArea.
    pub fn add_panel_to_center(
        &mut self,
        panel: Arc<dyn PanelView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.items {
            DockItem::Tabs { view, .. } => {
                let view = view.clone();
                view.update(cx, |tp, cx| tp.add_panel(panel, window, cx));
            }
            DockItem::Split { .. } => {
                if let Some(tab_panel) = self.items.left_top_tab_panel(cx) {
                    tab_panel.update(cx, |tp, cx| tp.add_panel(panel, window, cx));
                }
            }
            _ => {}
        }
    }

    pub fn set_left_dock(
        &mut self,
        panel: DockItem,
        size: Option<Pixels>,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subscribe_item(&panel, window, cx);
        let weak_self = cx.entity().downgrade();
        let channel = self.channel;
        self.left_dock = Some(cx.new(|cx| {
            let mut dock = Dock::left(weak_self.clone(), channel, window, cx);
            if let Some(size) = size {
                dock.set_size(size, window, cx);
            }
            dock.set_panel(panel, window, cx);
            dock.set_open(open, window, cx);
            dock
        }));
    }

    pub fn set_bottom_dock(
        &mut self,
        panel: DockItem,
        size: Option<Pixels>,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subscribe_item(&panel, window, cx);
        let weak_self = cx.entity().downgrade();
        let channel = self.channel;
        self.bottom_dock = Some(cx.new(|cx| {
            let mut dock = Dock::bottom(weak_self.clone(), channel, window, cx);
            if let Some(size) = size {
                dock.set_size(size, window, cx);
            }
            dock.set_panel(panel, window, cx);
            dock.set_open(open, window, cx);
            dock
        }));
    }

    pub fn set_right_dock(
        &mut self,
        panel: DockItem,
        size: Option<Pixels>,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subscribe_item(&panel, window, cx);
        let channel = self.channel;
        let weak_self = cx.entity().downgrade();
        self.right_dock = Some(cx.new(|cx| {
            let mut dock = Dock::right(weak_self.clone(), channel, window, cx);
            if let Some(size) = size {
                dock.set_size(size, window, cx);
            }
            dock.set_panel(panel, window, cx);
            dock.set_open(open, window, cx);
            dock
        }));
    }

    /// Set locked state of the dock area, if locked, the dock area cannot be split or move, but allows to resize panels.
    pub fn set_locked(&mut self, locked: bool, _window: &mut Window, _cx: &mut App) {
        self.locked = locked;
    }

    /// Determine if the dock area is locked.
    #[inline]
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Determine if the dock area has a dock at the given placement.
    pub fn has_dock(&self, placement: DockPlacement) -> bool {
        match placement {
            DockPlacement::Left => self.left_dock.is_some(),
            DockPlacement::Bottom => self.bottom_dock.is_some(),
            DockPlacement::Right => self.right_dock.is_some(),
            DockPlacement::Center => false,
        }
    }

    /// Determine if the dock at the given placement is open.
    pub fn is_dock_open(&self, placement: DockPlacement, cx: &App) -> bool {
        match placement {
            DockPlacement::Left => self
                .left_dock
                .as_ref()
                .map(|dock| dock.read(cx).is_open())
                .unwrap_or(false),
            DockPlacement::Bottom => self
                .bottom_dock
                .as_ref()
                .map(|dock| dock.read(cx).is_open())
                .unwrap_or(false),
            DockPlacement::Right => self
                .right_dock
                .as_ref()
                .map(|dock| dock.read(cx).is_open())
                .unwrap_or(false),
            DockPlacement::Center => false,
        }
    }

    /// Set the dock at the given placement to be open or closed.
    ///
    /// Only the left, bottom, right dock can be toggled.
    pub fn set_dock_collapsible(
        &mut self,
        collapsible_edges: Edges<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(left_dock) = self.left_dock.as_ref() {
            left_dock.update(cx, |dock, cx| {
                dock.set_collapsible(collapsible_edges.left, window, cx);
            });
        }

        if let Some(bottom_dock) = self.bottom_dock.as_ref() {
            bottom_dock.update(cx, |dock, cx| {
                dock.set_collapsible(collapsible_edges.bottom, window, cx);
            });
        }

        if let Some(right_dock) = self.right_dock.as_ref() {
            right_dock.update(cx, |dock, cx| {
                dock.set_collapsible(collapsible_edges.right, window, cx);
            });
        }
    }

    /// Determine if the dock at the given placement is collapsible.
    pub fn is_dock_collapsible(&self, placement: DockPlacement, cx: &App) -> bool {
        match placement {
            DockPlacement::Left => self
                .left_dock
                .as_ref()
                .map(|dock| dock.read(cx).collapsible)
                .unwrap_or(false),
            DockPlacement::Bottom => self
                .bottom_dock
                .as_ref()
                .map(|dock| dock.read(cx).collapsible)
                .unwrap_or(false),
            DockPlacement::Right => self
                .right_dock
                .as_ref()
                .map(|dock| dock.read(cx).collapsible)
                .unwrap_or(false),
            DockPlacement::Center => false,
        }
    }

    /// Toggle the dock at the given placement.
    pub fn toggle_dock(
        &self,
        placement: DockPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dock = match placement {
            DockPlacement::Left => &self.left_dock,
            DockPlacement::Bottom => &self.bottom_dock,
            DockPlacement::Right => &self.right_dock,
            DockPlacement::Center => return,
        };

        if let Some(dock) = dock {
            dock.update(cx, |view, cx| {
                view.toggle_open(window, cx);
            })
        }
    }

    /// Set the visibility of the toggle button.
    pub fn set_toggle_button_visible(&mut self, visible: bool, _: &mut Context<Self>) {
        self.toggle_button_visible = visible;
    }

    /// Get mutable access to the root items DockItem
    pub fn items_mut(&mut self) -> &mut DockItem {
        &mut self.items
    }

    /// Add a panel item to the dock area at the given placement.
    pub fn add_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        placement: DockPlacement,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak_self = cx.entity().downgrade();
        match placement {
            DockPlacement::Left => {
                if let Some(dock) = self.left_dock.as_ref() {
                    dock.update(cx, |dock, cx| dock.add_panel(panel, window, cx))
                } else {
                    self.set_left_dock(
                        DockItem::tabs(vec![panel], None, &weak_self, window, cx),
                        None,
                        true,
                        window,
                        cx,
                    );
                }
            }
            DockPlacement::Bottom => {
                if let Some(dock) = self.bottom_dock.as_ref() {
                    dock.update(cx, |dock, cx| dock.add_panel(panel, window, cx))
                } else {
                    self.set_bottom_dock(
                        DockItem::tabs(vec![panel], None, &weak_self, window, cx),
                        None,
                        true,
                        window,
                        cx,
                    );
                }
            }
            DockPlacement::Right => {
                if let Some(dock) = self.right_dock.as_ref() {
                    dock.update(cx, |dock, cx| dock.add_panel(panel, window, cx))
                } else {
                    self.set_right_dock(
                        DockItem::tabs(vec![panel], None, &weak_self, window, cx),
                        None,
                        true,
                        window,
                        cx,
                    );
                }
            }
            DockPlacement::Center => {
                self.items
                    .add_panel(panel, &cx.entity().downgrade(), bounds, window, cx);
            }
        }
    }

    /// Remove panel from the DockArea at the given placement.
    pub fn remove_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        placement: DockPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match placement {
            DockPlacement::Left => {
                if let Some(dock) = self.left_dock.as_mut() {
                    dock.update(cx, |dock, cx| {
                        dock.remove_panel(panel, window, cx);
                    });
                }
            }
            DockPlacement::Right => {
                if let Some(dock) = self.right_dock.as_mut() {
                    dock.update(cx, |dock, cx| {
                        dock.remove_panel(panel, window, cx);
                    });
                }
            }
            DockPlacement::Bottom => {
                if let Some(dock) = self.bottom_dock.as_mut() {
                    dock.update(cx, |dock, cx| {
                        dock.remove_panel(panel, window, cx);
                    });
                }
            }
            DockPlacement::Center => {
                self.items.remove_panel(panel, window, cx);
            }
        }
        cx.notify();
    }

    /// [`DockItem::prune`] the center and every dock.
    pub(crate) fn prune_items(&mut self, cx: &mut Context<Self>) {
        self.items.prune(cx);
        for dock in [&self.left_dock, &self.right_dock, &self.bottom_dock]
            .into_iter()
            .flatten()
        {
            dock.update(cx, |dock, cx| dock.panel.prune(cx));
        }
    }

    /// Remove a panel from all docks.
    pub fn remove_panel_from_all_docks(
        &mut self,
        panel: Arc<dyn PanelView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remove_panel(panel.clone(), DockPlacement::Center, window, cx);
        self.remove_panel(panel.clone(), DockPlacement::Left, window, cx);
        self.remove_panel(panel.clone(), DockPlacement::Right, window, cx);
        self.remove_panel(panel.clone(), DockPlacement::Bottom, window, cx);
    }

    /// Replace `this` dock area's layout with `state` (see [DockArea::dump]).
    /// Docks `state` has no entry for are kept.
    pub fn load(
        this: &Entity<Self>,
        state: DockAreaState,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        // The items are built outside an update of `this`: building tabs reads
        // the dock area (its channel), which an update would have leased.
        let weak = this.downgrade();
        let left_dock = state
            .left_dock
            .map(|dock| dock.to_dock(weak.clone(), window, cx));
        let right_dock = state
            .right_dock
            .map(|dock| dock.to_dock(weak.clone(), window, cx));
        let bottom_dock = state
            .bottom_dock
            .map(|dock| dock.to_dock(weak.clone(), window, cx));
        let center = state.center.to_item(weak, window, cx);

        // Subscribed like `set_center` and the `set_*_dock`s do; without it,
        // layout changes in the loaded panels never reach the dock area
        // (#1017).
        let mut loaded = vec![center.clone()];
        for dock in [&left_dock, &right_dock, &bottom_dock]
            .into_iter()
            .flatten()
        {
            loaded.push(dock.read(cx).panel.clone());
        }
        this.update(cx, |this, cx| {
            this.version = state.version;
            if left_dock.is_some() {
                this.left_dock = left_dock;
            }
            if right_dock.is_some() {
                this.right_dock = right_dock;
            }
            if bottom_dock.is_some() {
                this.bottom_dock = bottom_dock;
            }
            this.items = center;
            // The old zoom view belongs to the replaced tree.
            this.zoom_view = None;
            for item in &loaded {
                this.subscribe_item(item, window, cx);
            }
            if let Some(zoomed) = &state.zoomed {
                this.apply_zoomed(zoomed, window, cx);
            }
            cx.notify();
        });
        Ok(())
    }

    /// Dump the dock panels layout to PanelState.
    ///
    /// See also [DockArea::load].
    pub fn dump(&self, cx: &App) -> DockAreaState {
        let root = self.items.view();
        let center = root.dump(cx);

        let left_dock = self
            .left_dock
            .as_ref()
            .map(|dock| DockState::new(dock.clone(), cx));
        let right_dock = self
            .right_dock
            .as_ref()
            .map(|dock| DockState::new(dock.clone(), cx));
        let bottom_dock = self
            .bottom_dock
            .as_ref()
            .map(|dock| DockState::new(dock.clone(), cx));

        DockAreaState {
            version: self.version,
            center,
            left_dock,
            right_dock,
            bottom_dock,
            zoomed: self.dump_zoomed(cx),
        }
    }

    /// The state naming the currently zoomed group, if any.
    fn dump_zoomed(&self, cx: &App) -> Option<ZoomedState> {
        let zoom_view = self.zoom_view.clone()?;
        let tab_panel = zoom_view.downcast::<TabPanel>().ok()?;
        let group = self
            .tab_groups(cx)
            .into_iter()
            .find(|group| group.tab_panel == tab_panel)?;
        let active = tab_panel.read(cx).active_panel(cx)?;
        let mut panel = active.dump(cx);
        panel.children.clear();
        // Same fallback `TabPanel::dump` applies to its children.
        if panel.file().is_none() {
            if let Some(path) = active.panel_file_path(cx) {
                panel = panel.with_file(path.to_string_lossy().into_owned());
            }
        }
        Some(ZoomedState {
            panel,
            placement: group.placement,
            path: group.path,
        })
    }

    /// Zoom the group `zoomed` names (see [`DockArea::dump`]): the group whose
    /// active panel matches its identity, else the group at its tree path.
    /// Returns whether a group was found; if not, nothing changes.
    pub fn apply_zoomed(
        &mut self,
        zoomed: &ZoomedState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let groups = self.tab_groups(cx);
        let at_path = |group: &TabGroupLocation| {
            group.placement == zoomed.placement && group.path == zoomed.path
        };
        let matches_identity = |group: &TabGroupLocation| {
            group
                .tab_panel
                .read(cx)
                .active_panel(cx)
                .map(|active| {
                    let mut state = active.dump(cx);
                    if state.file().is_none() {
                        if let Some(path) = active.panel_file_path(cx) {
                            state = state.with_file(path.to_string_lossy().into_owned());
                        }
                    }
                    zoomed.panel.same_identity(&state)
                })
                .unwrap_or(false)
        };
        let found = groups
            .iter()
            .find(|g| matches_identity(g) && at_path(g))
            .or_else(|| groups.iter().find(|g| matches_identity(g)))
            .or_else(|| groups.iter().find(|g| at_path(g)))
            .map(|g| g.tab_panel.clone());
        let Some(tab_panel) = found else {
            return false;
        };
        // What toggling zoom on the group does, minus the event round trip.
        tab_panel.update(cx, |tab_panel, cx| {
            tab_panel.zoomed = true;
            tab_panel.set_zoomed(true, window, cx);
        });
        self.set_zoomed_in(tab_panel, window, cx);
        true
    }

    /// Subscribe event on the panels
    #[allow(clippy::only_used_in_recursion)]
    fn subscribe_item(&mut self, item: &DockItem, window: &mut Window, cx: &mut Context<Self>) {
        match item {
            DockItem::Split { items, view, .. } => {
                for item in items {
                    self.subscribe_item(item, window, cx);
                }

                self._subscriptions.push(cx.subscribe_in(
                    view,
                    window,
                    move |_, _, event, window, cx| match event {
                        PanelEvent::LayoutChanged => {
                            cx.emit(DockEvent::LayoutChanged);
                        }
                        _ => {}
                    },
                ));
            }
            DockItem::Tabs { view, .. } => {
                // Root-level Tabs items aren't inside a StackPanel, so we subscribe directly
                // here.  This is what makes the pop-out button work for centre dock items.
                self.subscribe_panel(view, window, cx);
            }
            DockItem::Tiles { .. } => {
                // We subscribe to the tab panel event in Tiles's [`add_item`](Tiles::add_item)
            }
            DockItem::Panel { .. } => {
                // Not supported
            }
        }
    }

    /// Subscribe zoom event on the panel
    pub(crate) fn subscribe_panel<P: Panel>(
        &mut self,
        view: &Entity<P>,
        window: &mut Window,
        cx: &mut Context<DockArea>,
    ) {
        let subscription =
            cx.subscribe_in(
                view,
                window,
                move |_, panel, event, window, cx| match event {
                    PanelEvent::ZoomIn => {
                        let panel = panel.clone();
                        cx.spawn_in(window, async move |view, window| {
                            _ = view.update_in(window, |view, window, cx| {
                                view.set_zoomed_in(panel, window, cx);
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    PanelEvent::ZoomOut => cx
                        .spawn_in(window, async move |view, window| {
                            _ = view.update_in(window, |view, window, cx| {
                                view.set_zoomed_out(window, cx);
                            });
                        })
                        .detach(),
                    PanelEvent::LayoutChanged => {
                        cx.emit(DockEvent::LayoutChanged);
                    }
                    PanelEvent::TabClosed(_) => {
                        // Do nothing for TabClosed
                    }
                    PanelEvent::MoveToNewWindow {
                        panel,
                        position,
                        source_tab_panel,
                        source_index,
                    } => {
                        tracing::trace!("[DOCK_AREA] Received MoveToNewWindow from TabPanel");
                        tracing::trace!("[DOCK_AREA] Source index: {}", source_index);
                        let parent_window_handle = window.window_handle();

                        let source = PanelSource {
                            tab_panel: source_tab_panel.clone(),
                            parent_window: parent_window_handle.into(),
                            tab_index: Some(*source_index),
                        };

                        // Detach first, then create the popout window. Rendering the same panel
                        // in two tab trees at once can fail in practice.
                        let popout_panel = panel.clone();
                        let popout_position = *position;
                        let popout_source = source.clone();

                        if let Some(source_panel) = source_tab_panel.upgrade() {
                            let panel_to_detach = panel.clone();
                            window.defer(cx, move |window, cx| {
                                _ = source_panel.update(cx, |view, cx| {
                                    tracing::trace!("[DOCK_AREA] Detaching panel from source before popout creation");
                                    view.detach_panel(panel_to_detach.clone(), window, cx);
                                    view.remove_self_if_empty(window, cx);
                                });

                                popout::open_popout_window(
                                    popout_panel.clone(),
                                    popout::origin_under_cursor(popout_position),
                                    DockChannel::default(),
                                    Some(popout_source.clone()),
                                    None,
                                    cx,
                                );
                            });
                        } else {
                            tracing::warn!("[DOCK_AREA] Source tab panel missing during popout; creating detached window directly");
                            popout::open_popout_window(
                                popout_panel,
                                popout::origin_under_cursor(popout_position),
                                DockChannel::default(),
                                Some(popout_source),
                                None,
                                cx,
                            );
                        }
                    }
                    PanelEvent::TabChanged { .. } => {
                        // Do nothing for TabChanged
                    }
                },
            );

        self._subscriptions.push(subscription);
    }

    /// Returns the ID of the dock area.
    pub fn id(&self) -> SharedString {
        self.id.clone()
    }

    pub fn set_zoomed_in<P: Panel>(
        &mut self,
        panel: Entity<P>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.zoom_view = Some(panel.into());
        // Zoom is part of the persisted layout, so it counts as a layout change.
        cx.emit(DockEvent::LayoutChanged);
        cx.notify();
    }

    pub fn set_zoomed_out(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_view = None;
        cx.emit(DockEvent::LayoutChanged);
        cx.notify();
    }

    fn render_items(&self, _window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        match &self.items {
            DockItem::Split { view, .. } => view.clone().into_any_element(),
            DockItem::Tabs { view, .. } => view.clone().into_any_element(),
            DockItem::Tiles { view, .. } => view.clone().into_any_element(),
            // `Split`/`Tabs`/`Tiles` all bottom out in `TabPanel::render_active_panel`,
            // which already wraps a tab's active content in `.cached()` — a
            // retained layer keyed by the panel's own entity id, eligible for
            // rasterization once it crosses `LayerPolicy::rasterize_above`
            // (`docs/retained-layers.md` §3.3/Phase 11, wgpui side). A bare
            // `DockItem::Panel` — no tab wrapper — skipped that entirely, so a
            // single-panel centre dock never got a retained layer at all.
            // `Dock::render` (the left/right/bottom sibling to this) already
            // gets this right for exactly the same case; mirror it here.
            DockItem::Panel { view, .. } => view
                .clone()
                .view()
                .cached(StyleRefinement::default().absolute().size_full())
                .into_any_element(),
        }
    }

    pub fn update_toggle_button_tab_panels(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        // Left toggle button
        self.toggle_button_panels.left = self
            .items
            .left_top_tab_panel(cx)
            .map(|view| view.entity_id());

        // Right toggle button
        self.toggle_button_panels.right = self
            .items
            .right_top_tab_panel(cx)
            .map(|view| view.entity_id());

        // Bottom toggle button
        self.toggle_button_panels.bottom = self
            .bottom_dock
            .as_ref()
            .and_then(|dock| dock.read(cx).panel.left_top_tab_panel(cx))
            .map(|view| view.entity_id());
    }
}

impl EventEmitter<DockEvent> for DockArea {}
impl Render for DockArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Store bounds directly - we already have mutable access via &mut self
        let bounds_setter = cx.entity().downgrade();

        div()
            .id("dock-area")
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, cx| {
                        // Defer bounds update to avoid nested entity access
                        if let Some(view) = bounds_setter.upgrade() {
                            cx.defer(move |cx| {
                                _ = view.update(cx, |r, _| r.bounds = bounds);
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .map(|this| {
                if let Some(zoom_view) = self.zoom_view.clone() {
                    this.child(zoom_view)
                } else {
                    match &self.items {
                        DockItem::Tiles { view, .. } => {
                            // render tiles
                            this.child(view.clone())
                        }
                        _ => {
                            // render dock
                            // Out of flow, so that the row is never sized by
                            // its contents. A first pass by contents that came
                            // out at exactly the available height left a side
                            // dock with one tab group at the height 0 it had
                            // there.
                            this.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .flex_row()
                                    // Left dock
                                    .when_some(self.left_dock.clone(), |this, dock| {
                                        this.child(div().flex().flex_none().child(dock))
                                    })
                                    // Center
                                    .child(
                                        div()
                                            .flex()
                                            .flex_1()
                                            .flex_col()
                                            .overflow_hidden()
                                            // Top center
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .overflow_hidden()
                                                    .child(self.render_items(window, cx)),
                                            )
                                            // Bottom Dock
                                            .when_some(self.bottom_dock.clone(), |this, dock| {
                                                this.child(dock)
                                            }),
                                    )
                                    // Right Dock
                                    .when_some(self.right_dock.clone(), |this, dock| {
                                        this.child(div().flex().flex_none().child(dock))
                                    }),
                            )
                        }
                    }
                }
            })
    }
}
