use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, prelude::FluentBuilder, px, relative, rems, size, AnyElement, AnyWindowHandle, App,
    AppContext, Bounds, Context, Corner, DismissEvent, Div, DragMoveEvent, Empty, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement,
    Pixels, Point, ReadGlobal, Render, ScrollHandle, SharedString, StatefulInteractiveElement,
    StyleRefinement, Styled, UpdateGlobal, WeakEntity, Window, WindowBounds, WindowKind,
    WindowOptions,
};
use rust_i18n::t;

use crate::{
    button::{Button, ButtonVariants as _},
    context_menu::{ContextMenu, ContextMenuExt},
    dock::PanelInfo,
    h_flex,
    menu::popup_menu::PopupMenuItem,
    popup_menu::{PopupMenu, PopupMenuExt},
    tab::{Tab, TabBar},
    v_flex, ActiveTheme, AxisExt, IconName, PixelsExt, Placement, Selectable, Sizable,
};

use crate::confirm::{ConfirmHost, Confirmation};

use super::{
    panel_label, ClosePanel, Dock, DockArea, DockItem, DockPlacement, Panel, PanelControl,
    PanelEvent, PanelState, PanelStyle, PanelView, StackPanel, ToggleZoom,
};

pub mod drag_drop;
pub mod render;
pub mod serialization;
pub mod split;

#[derive(Clone)]
pub(crate) struct TabState {
    pub(crate) closable: bool,
    pub(crate) zoomable: Option<PanelControl>,
    pub(crate) draggable: bool,
    pub(crate) droppable: bool,
    pub(crate) active_panel: Option<Arc<dyn PanelView>>,
    pub(crate) channel: DockChannel,
}

/// Drag channel identifier - used to isolate different dock systems
/// Each DockArea should use a unique channel to prevent interference
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DockChannel(pub u32);

impl Default for DockChannel {
    fn default() -> Self {
        DockChannel(0)
    }
}

/// What a dragged tab carries. The dock's drop targets (split zones over a
/// panel, other tab strips) accept it. Start one from outside a tab strip with
/// [`TabPanel::tab_drag`].
#[derive(Clone)]
pub struct DragPanel {
    pub(crate) panel: Arc<dyn PanelView>,
    pub(crate) tab_panel: Entity<TabPanel>,
    pub(crate) source_index: usize,
    pub(crate) drag_start_position: Option<Point<Pixels>>,
    pub(crate) channel: DockChannel,
}

impl DragPanel {
    pub(crate) fn new(
        panel: Arc<dyn PanelView>,
        tab_panel: Entity<TabPanel>,
        channel: DockChannel,
    ) -> Self {
        Self {
            panel,
            tab_panel,
            source_index: 0,
            drag_start_position: None,
            channel,
        }
    }

    pub(crate) fn with_index(mut self, index: usize) -> Self {
        self.source_index = index;
        self
    }

    /// Record where the drag started, as a tab strip's drag does.
    pub fn with_start_position(mut self, position: Point<Pixels>) -> Self {
        self.drag_start_position = Some(position);
        self
    }

    /// The panel being dragged.
    pub fn panel(&self) -> &Arc<dyn PanelView> {
        &self.panel
    }
}

impl Render for DragPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_outside_bounds = self.tab_panel.read(cx).dragging_outside_window;

        div()
            .id("drag-panel")
            .cursor_grab()
            .py_1()
            .px_3()
            .min_w_24()
            .max_w_64()
            .overflow_hidden()
            .whitespace_nowrap()
            .rounded(cx.theme().radius)
            .when(is_outside_bounds, |this| {
                this.border_2()
                    .border_color(cx.theme().accent)
                    .text_color(cx.theme().primary_foreground)
                    .bg(cx.theme().accent)
                    .opacity(0.95)
                    .shadow_2xl()
            })
            .when(!is_outside_bounds, |this| {
                this.border_1()
                    .border_color(cx.theme().border)
                    .text_color(cx.theme().tab_foreground)
                    .bg(cx.theme().tab_active)
                    .opacity(0.8)
                    .shadow_md()
            })
            .child(self.panel.title(window, cx))
    }
}

pub struct TabPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) dock_area: WeakEntity<DockArea>,
    /// The stock_panel can be None, if is None, that means the panels can't be split or move
    pub(crate) stack_panel: Option<WeakEntity<StackPanel>>,
    pub(crate) panels: Vec<Arc<dyn PanelView>>,
    pub(crate) active_ix: usize,
    /// If this is true, the Panel closable will follow the active panel's closable,
    /// otherwise this TabPanel will not able to close
    ///
    /// This is used for Dock to limit the last TabPanel not able to close, see [`super::Dock::new`].
    pub(crate) closable: bool,

    pub(crate) tab_bar_scroll_handle: ScrollHandle,
    pub(crate) zoomed: bool,
    pub(crate) collapsed: bool,
    /// When drag move, will get the placement of the panel to be split
    pub(crate) will_split_placement: Option<Placement>,
    /// Is TabPanel used in Tiles.
    pub(crate) in_tiles: bool,
    /// Track the index where a dragged tab should be inserted for reordering
    pub(crate) pending_reorder_index: Option<usize>,
    /// Track if we're currently dragging outside window bounds
    pub(crate) dragging_outside_window: bool,
    /// Dock channel - isolates this TabPanel to only interact with same-channel drags
    pub(crate) channel: DockChannel,
    /// Track if we're in a valid same-channel drag (set by drag_over predicate)
    pub(crate) in_valid_drag: bool,
    /// Last known drag position in the coordinate space used by WindowBounds.
    /// Updated on every drag-move event; consumed by on_drop for window placement.
    pub(crate) last_drag_screen_pos: Option<Point<Pixels>>,
    /// True once we have fired a live-extraction window for this drag gesture.
    pub(crate) extraction_in_flight: bool,
    /// Handle of the extracted floating window, set inside the creation defer.
    /// None means extraction was requested but the defer hasn't run yet.
    pub(crate) extracted_window: Option<AnyWindowHandle>,
    /// Always draw the tab strip, even with a single tab, and never let the
    /// last remaining tab be closed. Used by the editor's center area so going
    /// between one tab and many does not change how the bar looks.
    pub(crate) persistent_tabs: bool,
    /// Draw no tab strip at all, only the active panel. Used when something
    /// else lists and switches the tabs (the editor's left sidebar).
    pub(crate) tab_bar_hidden: bool,
    pub(crate) tab_preview_decorator:
        Option<Rc<dyn Fn(Arc<dyn PanelView>, AnyElement, &mut Window, &mut App) -> AnyElement>>,
    pub(crate) tab_preview_area_hover: Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>,
    /// What this group last told each panel about being the displayed tab
    /// (see [`Self::schedule_active_sync`]).
    pub(crate) notified_active: HashMap<EntityId, bool>,
    /// A reconcile is queued for this frame.
    pub(crate) active_sync_pending: bool,
    /// Asks before a close loses unsaved changes.
    pub(crate) confirm: ConfirmHost,
}

impl TabPanel {
    pub fn new(
        stack_panel: Option<WeakEntity<StackPanel>>,
        dock_area: WeakEntity<DockArea>,
        channel: DockChannel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            dock_area,
            stack_panel,
            panels: Vec::new(),
            active_ix: 0,
            tab_bar_scroll_handle: ScrollHandle::new(),
            will_split_placement: None,
            zoomed: false,
            collapsed: false,
            closable: true,
            in_tiles: false,
            pending_reorder_index: None,
            dragging_outside_window: false,
            channel,
            in_valid_drag: false,
            last_drag_screen_pos: None,
            extraction_in_flight: false,
            extracted_window: None,
            persistent_tabs: false,
            tab_bar_hidden: false,
            tab_preview_decorator: None,
            tab_preview_area_hover: None,
            notified_active: HashMap::new(),
            active_sync_pending: false,
            confirm: ConfirmHost::new(cx),
        }
    }

    /// Install editor-provided tab preview behavior for this tab strip.
    pub fn set_tab_preview_callbacks(
        &mut self,
        decorate_tab: impl Fn(Arc<dyn PanelView>, AnyElement, &mut Window, &mut App) -> AnyElement
            + 'static,
        hover_area: impl Fn(bool, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.tab_preview_decorator = Some(Rc::new(decorate_tab));
        self.tab_preview_area_hover = Some(Rc::new(hover_area));
        cx.notify();
    }

    /// Keep the tab strip (and the last tab) permanently; see the field docs.
    pub fn set_persistent_tabs(&mut self, persistent: bool, cx: &mut Context<Self>) {
        self.persistent_tabs = persistent;
        cx.notify();
    }

    /// Hide or show the tab strip; see the field docs. The panels, the active
    /// tab and every tab action keep working while it is hidden.
    pub fn set_tab_bar_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        if self.tab_bar_hidden != hidden {
            self.tab_bar_hidden = hidden;
            cx.notify();
        }
    }

    /// A drag of the tab at `ix`, as dragging it in the tab strip would start.
    /// Lets something other than the strip (a sidebar listing the tabs) drag a
    /// tab into a split or another tab group. `None` when there is no such tab.
    pub fn tab_drag(this: &Entity<Self>, ix: usize, cx: &App) -> Option<DragPanel> {
        let tabs = this.read(cx);
        let panel = tabs.panels.get(ix)?.clone();
        Some(DragPanel::new(panel, this.clone(), tabs.channel).with_index(ix))
    }

    /// Whether the tab strip is hidden; see [`Self::set_tab_bar_hidden`].
    pub fn tab_bar_hidden(&self) -> bool {
        self.tab_bar_hidden
    }

    /// Returns the index of the panel with the given entity_id, or None if not found.
    pub fn index_of_panel_by_entity_id(&self, entity_id: gpui::EntityId) -> Option<usize> {
        self.panels
            .iter()
            .position(|p| p.view().entity_id() == entity_id)
    }

    /// Mark the TabPanel as being used in Tiles.
    pub(super) fn set_in_tiles(&mut self, in_tiles: bool) {
        self.in_tiles = in_tiles;
    }

    pub(super) fn set_parent(&mut self, view: WeakEntity<StackPanel>) {
        self.stack_panel = Some(view);
    }

    /// Return current active_panel View
    pub fn active_panel(&self, cx: &App) -> Option<Arc<dyn PanelView>> {
        let panel = self
            .panels
            .get(self.active_ix)
            .or_else(|| self.panels.last());

        if let Some(panel) = panel {
            if panel.visible(cx) {
                Some(panel.clone())
            } else {
                // Return the first visible panel
                self.visible_panels(cx).next()
            }
        } else {
            None
        }
    }

    /// Returns all open panels in this tab strip, including inactive ones.
    pub fn all_panels(&self) -> Vec<Arc<dyn PanelView>> {
        self.panels.clone()
    }

    /// Returns the currently active tab index if there is at least one open panel.
    pub fn active_tab_index(&self) -> Option<usize> {
        if self.panels.is_empty() {
            None
        } else {
            Some(self.active_ix.min(self.panels.len() - 1))
        }
    }

    /// Queue one reconcile for this frame that tells every panel whether it is
    /// the displayed tab, delivering only what changed since this group last
    /// told it. The net state is read when the reconcile runs, so several
    /// changes in one frame (a layout restore adds every tab, then picks the
    /// active one) deliver one coherent answer. A panel never told anything
    /// is told its first state, true or false: it starts out believing
    /// nothing, and a viewport that thinks it is shown draws.
    pub(crate) fn schedule_active_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_sync_pending {
            return;
        }
        self.active_sync_pending = true;
        cx.spawn_in(window, async move |view, cx| {
            _ = cx.update(|window, cx| {
                let Ok(changes) = view.update(cx, |view, _| view.reconcile_active()) else {
                    return;
                };
                // Outside the group's update, so a handler may call back into it.
                for (panel, active) in changes {
                    panel.set_active(active, window, cx);
                }
            });
        })
        .detach();
    }

    /// The deliveries this group owes, deactivations first.
    pub(crate) fn reconcile_active(&mut self) -> Vec<(Arc<dyn PanelView>, bool)> {
        self.active_sync_pending = false;
        let displayed = match self.collapsed || self.panels.is_empty() {
            true => None,
            false => Some(self.active_ix.min(self.panels.len() - 1)),
        };
        let mut live = HashMap::with_capacity(self.panels.len());
        let mut off = Vec::new();
        let mut on = Vec::new();
        for (ix, panel) in self.panels.iter().enumerate() {
            let id = panel.view().entity_id();
            let want = displayed == Some(ix);
            live.insert(id, want);
            if self.notified_active.get(&id) != Some(&want) {
                if want {
                    on.push((panel.clone(), true));
                } else {
                    off.push((panel.clone(), false));
                }
            }
        }
        // A panel that left the group is forgotten: arriving elsewhere (or
        // back) it is told its state again.
        self.notified_active = live;
        off.extend(on);
        off
    }

    /// Public method to set the active tab by index.
    pub fn set_active_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix == self.active_ix {
            return;
        }

        let last_active_ix = self.active_ix;

        self.active_ix = ix;
        self.tab_bar_scroll_handle.scroll_to_item(ix);
        self.focus_active_panel(window, cx);

        self.schedule_active_sync(window, cx);

        cx.emit(PanelEvent::LayoutChanged);
        cx.emit(PanelEvent::TabChanged {
            active_index: ix,
            previous_index: Some(last_active_ix),
        });
        cx.notify();
    }

    /// Add a panel to the end of the tabs
    pub fn add_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_panel_with_active(panel, true, window, cx);
    }

    pub(crate) fn add_panel_with_active(
        &mut self,
        panel: Arc<dyn PanelView>,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        assert_ne!(
            panel.panel_name(cx),
            "StackPanel",
            "can not allows add `StackPanel` to `TabPanel`"
        );

        if self
            .panels
            .iter()
            .any(|p| p.view().entity_id() == panel.view().entity_id())
        {
            return;
        }

        self.panels.push(panel);
        if active {
            self.set_active_tab(self.panels.len() - 1, window, cx);
        }
        // A first panel, or one that is not shown, still has to be told.
        self.schedule_active_sync(window, cx);
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    pub fn insert_panel_at(
        &mut self,
        panel: Arc<dyn PanelView>,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .panels
            .iter()
            .any(|p| p.view().entity_id() == panel.view().entity_id())
        {
            return;
        }

        self.panels.insert(ix, panel);
        self.set_active_tab(ix, window, cx);
        // Inserted at the shown index, the shown tab is another panel.
        self.schedule_active_sync(window, cx);
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
    }

    /// Remove a panel from the tab panel
    pub fn remove_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity_id = panel.view().entity_id();
        if self.panels.iter().any(|p| p.view() == panel.view()) {
            panel.on_removed(window, cx);
        }
        self.detach_panel(panel, window, cx);
        self.remove_self_if_empty(window, cx);
        cx.emit(PanelEvent::TabClosed(entity_id));
        cx.emit(PanelEvent::ZoomOut);
        cx.emit(PanelEvent::LayoutChanged);
    }

    /// Close all tabs except the specified one
    pub fn close_other_tabs(
        &mut self,
        keep_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keep_index >= self.panels.len() {
            return;
        }

        let panels_to_remove: Vec<_> = self
            .panels
            .iter()
            .enumerate()
            .filter(|(i, p)| *i != keep_index && p.closable(cx))
            .map(|(_, p)| p.clone())
            .collect();

        self.close_panels(panels_to_remove, window, cx);
    }

    /// Close all tabs to the left of the specified index
    pub fn close_tabs_to_left(
        &mut self,
        from_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from_index == 0 || from_index >= self.panels.len() {
            return;
        }

        let panels_to_remove: Vec<_> = self
            .panels
            .iter()
            .take(from_index)
            .filter(|p| p.closable(cx))
            .cloned()
            .collect();

        self.close_panels(panels_to_remove, window, cx);
    }

    /// Close all tabs to the right of the specified index
    pub fn close_tabs_to_right(
        &mut self,
        from_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from_index >= self.panels.len() {
            return;
        }

        let panels_to_remove: Vec<_> = self
            .panels
            .iter()
            .skip(from_index + 1)
            .filter(|p| p.closable(cx))
            .cloned()
            .collect();

        self.close_panels(panels_to_remove, window, cx);
    }

    /// Close all tabs that are saved (don't have unsaved changes)
    pub fn close_all_saved_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panels_to_remove: Vec<_> = self
            .panels
            .iter()
            .filter(|p| p.closable(cx) && !p.tab_unsaved(cx))
            .cloned()
            .collect();

        self.close_panels(panels_to_remove, window, cx);
    }

    /// Close `panels` because the user asked to. A panel with unsaved changes
    /// may ask for itself ([`Panel::confirm_close`]). For the others that have
    /// some, ask first, naming them, and close none of the rest until the
    /// answer is yes. [`Self::remove_panel`] is the unasked removal, for code.
    pub fn close_panels(
        &mut self,
        panels: Vec<Arc<dyn PanelView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut panels = panels;
        panels.retain(|panel| {
            if !panel.tab_unsaved(cx) {
                return true;
            }
            let group = cx.weak_entity();
            let closing = panel.clone();
            let close: super::CloseTab = Box::new(move |window, cx| {
                // The group is gone when its last tab went another way.
                let _ = group.update(cx, |group, cx| {
                    group.remove_closed(vec![closing], window, cx)
                });
            });
            !panel.confirm_close(close, window, cx)
        });
        let unsaved: Vec<SharedString> = panels
            .iter()
            .filter(|panel| panel.tab_unsaved(cx))
            .map(|panel| panel_label(panel.as_ref(), cx))
            .collect();
        if unsaved.is_empty() {
            self.remove_closed(panels, window, cx);
            return;
        }
        let what = Confirmation::discard_unsaved(&unsaved);
        let asked = self.confirm.ask(what, window, cx, move |this, window, cx| {
            this.remove_closed(panels, window, cx)
        });
        if asked {
            cx.notify();
        }
    }

    /// Whether this group is asking about a close.
    pub fn is_confirming_close(&self, cx: &App) -> bool {
        self.confirm.is_open(cx)
    }

    fn remove_closed(
        &mut self,
        panels: Vec<Arc<dyn PanelView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for panel in panels {
            // It may have gone while the question was open.
            let view = panel.view();
            if self.panels.iter().any(|p| p.view() == view) {
                self.remove_panel(panel, window, cx);
            }
        }

        // A tile with nothing left is removed from the DockArea.
        if self.panels.is_empty() && self.in_tiles {
            let tab_panel = Arc::new(cx.entity());
            window.defer(cx, {
                let dock_area = self.dock_area.clone();
                move |window, cx| {
                    _ = dock_area.update(cx, |this, cx| {
                        this.remove_panel_from_all_docks(tab_panel, window, cx);
                        // The tile itself is gone only now.
                        this.prune_items(cx);
                    });
                }
            });
        }
    }

    /// Take `panel` out of this tab panel so it can be shown elsewhere (what
    /// dragging a tab out into a pop-out does): the panel is detached without
    /// being closed, and the tab panel removes itself from its stack if that
    /// left it empty. `false` (and nothing changes) if the panel is not here.
    pub fn take_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = panel.view().entity_id();
        if !self.panels.iter().any(|p| p.view().entity_id() == id) {
            return false;
        }
        self.detach_panel(panel, window, cx);
        self.remove_self_if_empty(window, cx);
        cx.emit(PanelEvent::LayoutChanged);
        cx.notify();
        true
    }

    pub(crate) fn detach_panel(
        &mut self,
        panel: Arc<dyn PanelView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel_view = panel.view();
        let removed_ix = self.panels.iter().position(|p| p.view() == panel_view);
        let Some(removed_ix) = removed_ix else {
            return;
        };

        self.panels.remove(removed_ix);
        self.forget_detached_panels(window, cx);

        if self.panels.is_empty() {
            self.active_ix = 0;
            return;
        }

        // Closing a tab before the active one shifts the active index left.
        if removed_ix < self.active_ix {
            self.active_ix -= 1;
            return;
        }

        // If the active tab was closed, prefer the previously selected neighbor.
        if removed_ix == self.active_ix {
            let fallback_ix = removed_ix.saturating_sub(1).min(self.panels.len() - 1);
            self.active_ix = fallback_ix;
            self.focus_active_panel(window, cx);
            self.schedule_active_sync(window, cx);

            cx.emit(PanelEvent::TabChanged {
                active_index: self.active_ix,
                previous_index: None,
            });
            cx.notify();
            return;
        }

        if self.active_ix >= self.panels.len() {
            self.active_ix = self.panels.len() - 1;
            self.schedule_active_sync(window, cx);
        }
    }

    /// Have the dock area drop its own handles to panels no longer in their
    /// group, so a closed panel is released. Deferred: the dock area, a dock
    /// or this group may be updating now.
    fn forget_detached_panels(&self, window: &mut Window, cx: &mut Context<Self>) {
        let dock_area = self.dock_area.clone();
        window.defer(cx, move |_, cx| {
            _ = dock_area.update(cx, |dock_area, cx| dock_area.prune_items(cx));
        });
    }

    /// Check to remove self from the parent StackPanel, if there is no panel left
    pub(crate) fn remove_self_if_empty(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.panels.is_empty() {
            return;
        }

        let tab_view = cx.entity().clone();
        if let Some(stack_panel) = self.stack_panel.as_ref() {
            _ = stack_panel.update(cx, |view, cx| {
                view.remove_panel(Arc::new(tab_view), window, cx);
            });
        }
    }

    pub(super) fn set_collapsed(
        &mut self,
        collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.collapsed = collapsed;
        self.schedule_active_sync(window, cx);
        cx.notify();
    }

    pub(crate) fn is_locked(&self, cx: &App) -> bool {
        let Some(dock_area) = self.dock_area.upgrade() else {
            return true;
        };

        if dock_area.read(cx).is_locked() {
            return true;
        }

        if self.zoomed {
            return true;
        }

        self.stack_panel.is_none()
    }

    /// Return true if self or parent only have last panel.
    pub(crate) fn is_last_panel(&self, cx: &App) -> bool {
        if let Some(parent) = &self.stack_panel {
            if let Some(stack_panel) = parent.upgrade() {
                if !stack_panel.read(cx).is_last_panel(cx) {
                    return false;
                }
            }
        }

        self.panels.len() <= 1
    }

    /// Return all visible panels
    pub(crate) fn visible_panels<'a>(
        &'a self,
        cx: &'a App,
    ) -> impl Iterator<Item = Arc<dyn PanelView>> + 'a {
        self.panels.iter().filter_map(|panel| {
            if panel.visible(cx) {
                Some(panel.clone())
            } else {
                None
            }
        })
    }

    /// Return true if the tab panel is draggable.
    pub(crate) fn draggable(&self, cx: &App) -> bool {
        let Some(dock_area) = self.dock_area.upgrade() else {
            return false;
        };

        if dock_area.read(cx).is_locked() {
            return false;
        }

        if self.zoomed {
            return false;
        }

        if let Some(parent) = &self.stack_panel {
            if let Some(stack_panel) = parent.upgrade() {
                if stack_panel.read(cx).is_last_panel(cx) && self.panels.len() <= 1 {
                    return false;
                }
            }
        }

        true
    }

    /// Return true if the tab panel is droppable.
    pub(crate) fn droppable(&self, cx: &App) -> bool {
        let Some(dock_area) = self.dock_area.upgrade() else {
            return false;
        };

        if dock_area.read(cx).is_locked() {
            return false;
        }

        if self.zoomed {
            return false;
        }

        true
    }

    pub(crate) fn focus_active_panel(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active_panel) = self.active_panel(cx) {
            active_panel.focus_handle(cx).focus(window, cx);
        }
    }

    pub(crate) fn on_action_toggle_zoom(
        &mut self,
        _: &ToggleZoom,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.zoomable(cx).is_none() {
            return;
        }

        if !self.zoomed {
            cx.emit(PanelEvent::ZoomIn)
        } else {
            cx.emit(PanelEvent::ZoomOut)
        }
        self.zoomed = !self.zoomed;

        cx.spawn_in(window, {
            let zoomed = self.zoomed;
            async move |view, cx| {
                _ = cx.update(|window, cx| {
                    _ = view.update(cx, |view, cx| {
                        view.set_zoomed(zoomed, window, cx);
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn on_action_close_panel(
        &mut self,
        _: &ClosePanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.active_panel(cx) {
            self.close_panels(vec![panel], window, cx);
        }
    }

    // Bind actions to the tab panel, only when the tab panel is not collapsed.
    pub(crate) fn bind_actions(&self, cx: &mut Context<Self>) -> Div {
        v_flex().when(!self.collapsed, |this| {
            this.on_action(cx.listener(Self::on_action_toggle_zoom))
                .on_action(cx.listener(Self::on_action_close_panel))
        })
    }
}

impl Focusable for TabPanel {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        if let Some(prompt) = self.confirm.focus_handle(cx) {
            prompt
        } else if let Some(active_panel) = self.active_panel(cx) {
            active_panel.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}
impl EventEmitter<DismissEvent> for TabPanel {}
impl EventEmitter<PanelEvent> for TabPanel {}
