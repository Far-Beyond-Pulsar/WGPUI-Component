use std::{collections::HashMap, sync::Arc};

use crate::{button::Button, popup_menu::PopupMenu};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, ElementArenaScope, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, Global, Hsla, IntoElement, Render, SharedString, Task, WeakEntity,
    Window,
};

use rust_i18n::t;

use super::{invalid_panel::InvalidPanel, DockArea, PanelInfo, PanelState};

pub enum PanelEvent {
    ZoomIn,
    ZoomOut,
    LayoutChanged,
    TabClosed(EntityId),
    /// Request to move a panel to a new window
    /// Contains the panel to move, desired window position, source tab panel, and original index
    MoveToNewWindow {
        panel: Arc<dyn PanelView>,
        position: gpui::Point<gpui::Pixels>,
        source_tab_panel: WeakEntity<super::TabPanel>,
        source_index: usize,
    },
    /// Tab changed - fired when active tab is switched
    TabChanged {
        active_index: usize,
        previous_index: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelStyle {
    /// Display the TabBar when there are multiple tabs, otherwise display the simple title.
    Default,
    /// Always display the tab bar.
    TabBar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleStyle {
    pub background: Hsla,
    pub foreground: Hsla,
}

#[derive(Clone, Copy, Default)]
pub enum PanelControl {
    Both,
    #[default]
    Menu,
    Toolbar,
}

impl PanelControl {
    #[inline]
    pub fn toolbar_visible(&self) -> bool {
        matches!(self, PanelControl::Both | PanelControl::Toolbar)
    }

    #[inline]
    pub fn menu_visible(&self) -> bool {
        matches!(self, PanelControl::Both | PanelControl::Menu)
    }
}

/// Removes the tab whose panel is asking about its close.
pub type CloseTab = Box<dyn FnOnce(&mut Window, &mut App)>;

/// How a save asked for by [`Panel::save_tab`] ended: `Ok` once what was
/// unsaved is written, else why it is not.
pub type SaveTab = Task<Result<(), String>>;

/// The Panel trait used to define the panel.
#[allow(unused_variables)]
pub trait Panel: EventEmitter<PanelEvent> + Render + Focusable {
    /// The name of the panel used to serialize, deserialize and identify the panel.
    ///
    /// This is used to identify the panel when deserializing the panel.
    /// Once you have defined a panel name, this must not be changed.
    fn panel_name(&self) -> &'static str;

    /// The name of the tab of the panel, default is `None`.
    ///
    /// Used to display in the already collapsed tab panel.
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        None
    }

    /// The icon for the tab of the panel, default is `None`.
    ///
    /// Used to display alongside the tab name for file-based editors.
    fn tab_icon(&self, cx: &App) -> Option<crate::IconName> {
        None
    }

    /// Whether this panel has unsaved changes, default is `false`.
    ///
    /// When true, the tab will display an unsaved indicator.
    fn tab_unsaved(&self, cx: &App) -> bool {
        false
    }

    /// The file path associated with this panel (e.g. the file currently open in the editor).
    ///
    /// Used by AI tooling to know which file a panel is editing without relying on
    /// display strings. Returns `None` for panels that are not file-based.
    fn panel_file_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        None
    }

    /// The title of the panel
    fn title(&self, window: &Window, cx: &App) -> AnyElement {
        SharedString::from(t!("Dock.Unnamed")).into_any_element()
    }

    /// The theme of the panel title, default is `None`.
    fn title_style(&self, cx: &App) -> Option<TitleStyle> {
        None
    }

    /// The suffix of the panel title, default is `None`.
    ///
    /// This is used to add a suffix element to the panel title.
    fn title_suffix(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        None
    }

    /// Whether the panel can be closed, default is `true`.
    ///
    /// This method called in Panel render, we should make sure it is fast.
    fn closable(&self, cx: &App) -> bool {
        true
    }

    /// Return `PanelControl` if the panel is zoomable, default is `PanelControl::Menu`.
    ///
    /// This method called in Panel render, we should make sure it is fast.
    fn zoomable(&self, cx: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    /// Return false to hide panel, true to show panel, default is `true`.
    ///
    /// This method called in Panel render, we should make sure it is fast.
    fn visible(&self, cx: &App) -> bool {
        true
    }

    /// Set active state of the panel.
    ///
    /// This method will be called when the panel is active or inactive.
    ///
    /// The last_active_panel and current_active_panel will be touched when the panel is active.
    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut App) {}

    /// The panel's tab was closed. Not called when it is moved. The entity may
    /// outlive this (the dock's cached items can still hold it), so end here
    /// whatever must not.
    fn on_removed(&mut self, window: &mut Window, cx: &mut App) {}

    /// The user asked to close this tab while [`Self::tab_unsaved`]. Return
    /// `true` to ask them yourself (to offer saving, for one) and call `close`
    /// if the tab is to go. With `false`, the default, the dock asks whether to
    /// discard the changes.
    fn confirm_close(&mut self, close: CloseTab, window: &mut Window, cx: &mut App) -> bool {
        false
    }

    /// Whether [`Self::save_tab`] can write this tab's unsaved changes. With
    /// `false`, the default, a caller that would lose them (quitting, closing
    /// the window) can only offer to discard them.
    fn can_save_tab(&self, cx: &App) -> bool {
        false
    }

    /// Save this tab's unsaved changes, for a caller that waits to hear how it
    /// went before it closes anything. A save that needs an answer from the
    /// person (the file changed on disk) ends in an error and asks in the tab.
    fn save_tab(&mut self, window: &mut Window, cx: &mut App) -> SaveTab {
        Task::ready(Err("this tab cannot be saved from here".into()))
    }

    /// Set zoomed state of the panel.
    ///
    /// This method will be called when the panel is zoomed or unzoomed.
    ///
    /// Only current Panel will touch this method.
    fn set_zoomed(&mut self, zoomed: bool, window: &mut Window, cx: &mut App) {}

    /// The addition popup menu of the panel, default is `None`.
    fn popup_menu(&self, this: PopupMenu, window: &Window, cx: &App) -> PopupMenu {
        this
    }

    /// The addition toolbar buttons of the panel used to show in the right of the title bar, default is `None`.
    fn toolbar_buttons(&self, window: &mut Window, cx: &mut App) -> Option<Vec<Button>> {
        None
    }

    /// Dump the panel, used to serialize the panel.
    fn dump(&self, cx: &App) -> PanelState {
        PanelState::new(self)
    }

    /// For a panel that lives inside another editor (an editor's own inner dock:
    /// the Blueprint graph canvas, the level editor's hierarchy...), the file of
    /// the editor that owns it. The dock adds it to [`Self::dump`] as an owner
    /// marker ([`PanelState::with_owner`]), which lets the layout restore find
    /// this panel again after it was popped out or moved. `None` (the default)
    /// for ordinary panels and for an owner without a file yet.
    fn owner_file(&self, cx: &App) -> Option<std::path::PathBuf> {
        None
    }

    /// Whether the panel has inner padding when the panel is in the tabs layout, default is `true`.
    fn inner_padding(&self, cx: &App) -> bool {
        true
    }

    /// Whether the tab holds a live panel. Only the lazy-tab wrapper is ever
    /// anything but [`TabLife::Awake`].
    fn life(&self) -> super::TabLife {
        super::TabLife::Awake
    }

    /// Drop the live panel if this tab is idle and can be rebuilt from its
    /// saved state. Returns whether it fell asleep.
    fn try_sleep(&mut self, cx: &mut App) -> bool {
        false
    }

    // TODO This is cursed. When we do plugins their tabs will provide ALL RPC data to avoid this conditional garbage
    /// The Discord Rich Presence icon key for this panel type.
    ///
    /// This key corresponds to an image uploaded to your Discord Application's Rich Presence assets.
    /// Default implementation derives the key from the panel name.
    /// Override this to provide a custom icon key for your panel.
    ///
    /// Common keys: "level_edit", "script_edit", "daw_edit", "database", "blueprint", etc.
    fn discord_icon_key(&self, cx: &App) -> &'static str {
        // Default implementation based on panel name
        let name = self.panel_name();
        if name.contains("Level") || name.contains("3D") {
            "level_edit"
        } else if name.contains("Script") || name.contains("Code") {
            "script_edit"
        } else if name.contains("DAW") || name.contains("Audio") {
            "daw_edit"
        } else if name.contains("Database") || name.contains("Table") {
            "database"
        } else if name.contains("Blueprint") {
            "blueprint"
        } else {
            "editor"
        }
    }
}

/// The PanelView trait used to define the panel view.
#[allow(unused_variables)]
pub trait PanelView: 'static + Send + Sync {
    fn panel_name(&self, cx: &App) -> &'static str;
    fn panel_id(&self, cx: &App) -> EntityId;
    fn tab_name(&self, cx: &App) -> Option<SharedString>;
    fn tab_icon(&self, cx: &App) -> Option<crate::IconName>;
    fn tab_unsaved(&self, cx: &App) -> bool;
    /// The file path currently open in this panel, if any.
    fn panel_file_path(&self, cx: &App) -> Option<std::path::PathBuf>;
    fn title(&self, window: &Window, cx: &App) -> AnyElement;
    fn title_suffix(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement>;
    fn title_style(&self, cx: &App) -> Option<TitleStyle>;
    fn closable(&self, cx: &App) -> bool;
    fn zoomable(&self, cx: &App) -> Option<PanelControl>;
    fn visible(&self, cx: &App) -> bool;
    fn set_active(&self, active: bool, window: &mut Window, cx: &mut App);
    fn on_removed(&self, window: &mut Window, cx: &mut App) {}
    fn confirm_close(&self, close: CloseTab, window: &mut Window, cx: &mut App) -> bool {
        false
    }
    fn can_save_tab(&self, cx: &App) -> bool {
        false
    }
    fn save_tab(&self, window: &mut Window, cx: &mut App) -> SaveTab {
        Task::ready(Err("this tab cannot be saved from here".into()))
    }
    fn set_zoomed(&self, zoomed: bool, window: &mut Window, cx: &mut App);
    fn popup_menu(&self, menu: PopupMenu, window: &Window, cx: &App) -> PopupMenu;
    fn toolbar_buttons(&self, window: &mut Window, cx: &mut App) -> Option<Vec<Button>>;
    fn view(&self) -> AnyView;
    fn focus_handle(&self, cx: &App) -> FocusHandle;
    fn dump(&self, cx: &App) -> PanelState;
    fn inner_padding(&self, cx: &App) -> bool;
    fn discord_icon_key(&self, cx: &App) -> &'static str;
    fn life(&self, cx: &App) -> super::TabLife;
    fn try_sleep(&self, cx: &mut App) -> bool;
}

impl<T: Panel> PanelView for Entity<T> {
    fn panel_name(&self, cx: &App) -> &'static str {
        self.read(cx).panel_name()
    }

    fn panel_id(&self, _: &App) -> EntityId {
        self.entity_id()
    }

    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        self.read(cx).tab_name(cx)
    }

    fn tab_icon(&self, cx: &App) -> Option<crate::IconName> {
        self.read(cx).tab_icon(cx)
    }

    fn tab_unsaved(&self, cx: &App) -> bool {
        self.read(cx).tab_unsaved(cx)
    }

    fn panel_file_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        self.read(cx).panel_file_path(cx)
    }

    fn title(&self, window: &Window, cx: &App) -> AnyElement {
        // `Entity<T>: PanelView` is monomorphized wherever `T: Panel` is
        // satisfied — for a plugin-defined `T`, that's inside the plugin's
        // own DLL, which links its own separate copy of `gpui`/`ui` and
        // therefore has its own separate `CURRENT_ELEMENT_ARENA`
        // thread-local. Unlike `Render::render`, `PanelView::title` is
        // called directly through this vtable rather than through the
        // `Entity<V>: Element` path that enters the scope automatically, so
        // any panel whose `title()` builds an element (most do) would
        // otherwise panic with "element arena not active" the moment a
        // plugin-implemented panel's tab gets a title bar. Entering it here,
        // once, protects every `Panel` impl — host or plugin — without each
        // one needing to remember to do it itself.
        let _arena_scope = ElementArenaScope::enter(cx.element_arena());
        self.read(cx).title(window, cx)
    }

    fn title_suffix(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let _arena_scope = ElementArenaScope::enter(cx.element_arena());
        self.update(cx, |this, cx| this.title_suffix(window, cx))
    }

    fn title_style(&self, cx: &App) -> Option<TitleStyle> {
        self.read(cx).title_style(cx)
    }

    fn closable(&self, cx: &App) -> bool {
        self.read(cx).closable(cx)
    }

    fn zoomable(&self, cx: &App) -> Option<PanelControl> {
        self.read(cx).zoomable(cx)
    }

    fn visible(&self, cx: &App) -> bool {
        self.read(cx).visible(cx)
    }

    fn set_active(&self, active: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| {
            this.set_active(active, window, cx);
        })
    }

    fn on_removed(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.on_removed(window, cx))
    }

    fn confirm_close(&self, close: CloseTab, window: &mut Window, cx: &mut App) -> bool {
        self.update(cx, |this, cx| this.confirm_close(close, window, cx))
    }

    fn can_save_tab(&self, cx: &App) -> bool {
        self.read(cx).can_save_tab(cx)
    }

    fn save_tab(&self, window: &mut Window, cx: &mut App) -> SaveTab {
        self.update(cx, |this, cx| this.save_tab(window, cx))
    }

    fn set_zoomed(&self, zoomed: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| {
            this.set_zoomed(zoomed, window, cx);
        })
    }

    fn popup_menu(&self, menu: PopupMenu, window: &Window, cx: &App) -> PopupMenu {
        self.read(cx).popup_menu(menu, window, cx)
    }

    fn toolbar_buttons(&self, window: &mut Window, cx: &mut App) -> Option<Vec<Button>> {
        self.update(cx, |this, cx| this.toolbar_buttons(window, cx))
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }

    fn dump(&self, cx: &App) -> PanelState {
        let panel = self.read(cx);
        let state = panel.dump(cx);
        // An owned panel names its owner without every `dump()` repeating it.
        match panel.owner_file(cx) {
            Some(owner) if state.owner().is_none() => {
                state.with_owner(owner.to_string_lossy().into_owned(), 0)
            }
            _ => state,
        }
    }

    fn life(&self, cx: &App) -> super::TabLife {
        self.read(cx).life()
    }

    fn try_sleep(&self, cx: &mut App) -> bool {
        self.update(cx, |this, cx| {
            let slept = this.try_sleep(cx);
            if slept {
                cx.notify();
            }
            slept
        })
    }

    fn inner_padding(&self, cx: &App) -> bool {
        self.read(cx).inner_padding(cx)
    }

    fn discord_icon_key(&self, cx: &App) -> &'static str {
        self.read(cx).discord_icon_key(cx)
    }
}

impl From<&dyn PanelView> for AnyView {
    fn from(handle: &dyn PanelView) -> Self {
        handle.view()
    }
}

impl<T: Panel> From<&dyn PanelView> for Entity<T> {
    fn from(value: &dyn PanelView) -> Self {
        value.view().downcast::<T>().unwrap()
    }
}

impl PartialEq for dyn PanelView {
    fn eq(&self, other: &Self) -> bool {
        self.view() == other.view()
    }
}

pub struct PanelRegistry {
    pub(super) items: HashMap<
        String,
        Arc<
            dyn Fn(
                WeakEntity<DockArea>,
                &PanelState,
                &PanelInfo,
                &mut Window,
                &mut App,
            ) -> Box<dyn PanelView>,
        >,
    >,
}
impl PanelRegistry {
    /// Initialize the panel registry.
    pub(crate) fn init(cx: &mut App) {
        if let None = cx.try_global::<PanelRegistry>() {
            cx.set_global(PanelRegistry::new());
        }
    }

    pub fn new() -> Self {
        Self {
            items: HashMap::new(),
        }
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<PanelRegistry>()
    }

    pub fn global_mut(cx: &mut App) -> &mut Self {
        cx.global_mut::<PanelRegistry>()
    }

    /// Build a panel by name.
    ///
    /// If not registered, return InvalidPanel.
    pub fn build_panel(
        panel_name: &str,
        dock_area: WeakEntity<DockArea>,
        panel_state: &PanelState,
        panel_info: &PanelInfo,
        window: &mut Window,
        cx: &mut App,
    ) -> Box<dyn PanelView> {
        if let Some(view) = Self::global(cx)
            .items
            .get(panel_name)
            .cloned()
            .map(|f| f(dock_area, panel_state, panel_info, window, cx))
        {
            return view;
        } else {
            // Show an invalid panel if the panel is not registered.
            Box::new(cx.new(|cx| InvalidPanel::new(&panel_name, panel_state.clone(), window, cx)))
        }
    }
}
impl Global for PanelRegistry {}

/// Register the Panel init by panel_name to global registry.
pub fn register_panel<F>(cx: &mut App, panel_name: &str, deserialize: F)
where
    F: Fn(
            WeakEntity<DockArea>,
            &PanelState,
            &PanelInfo,
            &mut Window,
            &mut App,
        ) -> Box<dyn PanelView>
        + 'static,
{
    PanelRegistry::init(cx);
    PanelRegistry::global_mut(cx)
        .items
        .insert(panel_name.to_string(), Arc::new(deserialize));
}
