use crate::{
    drawer::Drawer,
    input::InputState,
    modal::Modal,
    notification::{Notification, NotificationHistoryEntry, NotificationList},
    window_border, ActiveTheme, Placement,
};
use gpui::{
    actions, canvas, div, prelude::FluentBuilder as _, AnyView, App, AppContext, Context,
    DefiniteLength, Entity, FocusHandle, InteractiveElement, IntoElement, KeyBinding,
    ParentElement as _, Render, SharedString, Styled, Window,
};
use std::{any::TypeId, rc::Rc};

actions!(root, [Tab, TabPrev]);

const CONTENT: &str = "Root";

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", Tab, Some(CONTENT)),
        KeyBinding::new("shift-tab", TabPrev, Some(CONTENT)),
    ]);
}

/// Extension trait for [`WindowContext`] and [`ViewContext`] to add drawer functionality.
pub trait ContextModal: Sized {
    /// Opens a Drawer at right placement.
    fn open_drawer<F>(&mut self, cx: &mut App, build: F)
    where
        F: Fn(Drawer, &mut Window, &mut App) -> Drawer + 'static;

    /// Opens a Drawer at the given placement.
    fn open_drawer_at<F>(&mut self, placement: Placement, cx: &mut App, build: F)
    where
        F: Fn(Drawer, &mut Window, &mut App) -> Drawer + 'static;

    /// Return true, if there is an active Drawer.
    fn has_active_drawer(&mut self, cx: &mut App) -> bool;

    /// Closes the active Drawer.
    fn close_drawer(&mut self, cx: &mut App);

    /// Opens a Modal.
    fn open_modal<F>(&mut self, cx: &mut App, build: F)
    where
        F: Fn(Modal, &mut Window, &mut App) -> Modal + 'static;

    /// Return true, if there is an active Modal.
    fn has_active_modal(&mut self, cx: &mut App) -> bool;

    /// Closes the last active Modal.
    fn close_modal(&mut self, cx: &mut App);

    /// Closes all active Modals.
    fn close_all_modals(&mut self, cx: &mut App);

    /// Pushes a notification to the notification list.
    fn push_notification(&mut self, note: impl Into<Notification>, cx: &mut App);

    /// Update the message and/or progress of an existing notification in-place.
    ///
    /// Unlike `push_notification`, this mutates the existing entity without
    /// removing and re-inserting it, so the notification does not re-animate.
    /// If no notification with the given type-tag exists the call is a no-op.
    fn update_notification<T: Sized + 'static>(
        &mut self,
        message: impl Into<SharedString>,
        progress: f32,
        cx: &mut App,
    );

    /// Removes the notification with the given id.
    fn remove_notification<T: Sized + 'static>(&mut self, cx: &mut App);

    /// Clears all notifications.
    fn clear_notifications(&mut self, cx: &mut App);

    /// Returns number of notifications.
    fn notifications(&mut self, cx: &mut App) -> Rc<Vec<Entity<Notification>>>;
    fn notification_history(&mut self, cx: &mut App) -> Vec<NotificationHistoryEntry>;
    fn restore_notification_history(
        &mut self,
        entries: Vec<NotificationHistoryEntry>,
        cx: &mut App,
    );
    fn dismiss_notification_history(&mut self, id: String, cx: &mut App);

    /// Return current focused Input entity.
    fn focused_input(&mut self, cx: &mut App) -> Option<Entity<InputState>>;
    /// Returns true if there is a focused Input entity.
    fn has_focused_input(&mut self, cx: &mut App) -> bool;
}

impl ContextModal for Window {
    fn open_drawer<F>(&mut self, cx: &mut App, build: F)
    where
        F: Fn(Drawer, &mut Window, &mut App) -> Drawer + 'static,
    {
        self.open_drawer_at(Placement::Right, cx, build)
    }

    fn open_drawer_at<F>(&mut self, placement: Placement, cx: &mut App, build: F)
    where
        F: Fn(Drawer, &mut Window, &mut App) -> Drawer + 'static,
    {
        Root::update(self, cx, move |root, window, cx| {
            if root.active_drawer.is_none() {
                root.previous_focus_handle = window.focused(cx);
            }

            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);

            root.active_drawer = Some(ActiveDrawer {
                focus_handle,
                placement,
                builder: Rc::new(build),
            });
            cx.notify();
        })
    }

    fn has_active_drawer(&mut self, cx: &mut App) -> bool {
        Root::read(self, cx).active_drawer.is_some()
    }

    fn close_drawer(&mut self, cx: &mut App) {
        Root::update(self, cx, |root, window, cx| {
            root.focused_input = None;
            root.active_drawer = None;
            root.focus_back(window, cx);
            cx.notify();
        })
    }

    fn open_modal<F>(&mut self, cx: &mut App, build: F)
    where
        F: Fn(Modal, &mut Window, &mut App) -> Modal + 'static,
    {
        Root::update(self, cx, move |root, window, cx| {
            // Only save focus handle if there are no active modals.
            // This is used to restore focus when all modals are closed.
            if root.active_modals.len() == 0 {
                root.previous_focus_handle = window.focused(cx);
            }

            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);

            root.active_modals.push(ActiveModal {
                focus_handle,
                builder: Rc::new(build),
            });
            cx.notify();
        })
    }

    fn has_active_modal(&mut self, cx: &mut App) -> bool {
        Root::read(self, cx).active_modals.len() > 0
    }

    fn close_modal(&mut self, cx: &mut App) {
        Root::update(self, cx, move |root, window, cx| {
            root.focused_input = None;
            root.active_modals.pop();

            if let Some(top_modal) = root.active_modals.last() {
                // Focus the next modal.
                top_modal.focus_handle.focus(window, cx);
            } else {
                // Restore focus if there are no more modals.
                root.focus_back(window, cx);
            }
            cx.notify();
        })
    }

    fn close_all_modals(&mut self, cx: &mut App) {
        Root::update(self, cx, |root, window, cx| {
            root.focused_input = None;
            root.active_modals.clear();
            root.focus_back(window, cx);
            cx.notify();
        })
    }

    fn push_notification(&mut self, note: impl Into<Notification>, cx: &mut App) {
        let note = note.into();
        Root::update(self, cx, move |root, window, cx| {
            root.notification
                .update(cx, |view, cx| view.push(note, window, cx));
            cx.notify();
        })
    }

    fn update_notification<T: Sized + 'static>(
        &mut self,
        message: impl Into<SharedString>,
        progress: f32,
        cx: &mut App,
    ) {
        let message: SharedString = message.into();
        let id = TypeId::of::<T>();
        Root::update(self, cx, move |root, _window, cx| {
            root.notification.update(cx, |view, cx| {
                view.update_in_place(id, Some(message), Some(progress), cx);
            });
        })
    }

    fn remove_notification<T: Sized + 'static>(&mut self, cx: &mut App) {
        Root::update(self, cx, move |root, window, cx| {
            root.notification.update(cx, |view, cx| {
                let id = TypeId::of::<T>();
                view.close(id, window, cx);
            });
            cx.notify();
        })
    }

    fn clear_notifications(&mut self, cx: &mut App) {
        Root::update(self, cx, move |root, window, cx| {
            root.notification
                .update(cx, |view, cx| view.clear(window, cx));
            cx.notify();
        })
    }

    fn notifications(&mut self, cx: &mut App) -> Rc<Vec<Entity<Notification>>> {
        let entity = Root::read(self, cx).notification.clone();
        Rc::new(entity.read(cx).notifications())
    }

    fn notification_history(&mut self, cx: &mut App) -> Vec<NotificationHistoryEntry> {
        let entity = Root::read(self, cx).notification.clone();
        entity.read(cx).history()
    }

    fn restore_notification_history(
        &mut self,
        entries: Vec<NotificationHistoryEntry>,
        cx: &mut App,
    ) {
        let entity = Root::read(self, cx).notification.clone();
        entity.update(cx, |list, cx| list.restore_history(entries, cx));
    }

    fn dismiss_notification_history(&mut self, id: String, cx: &mut App) {
        let entity = Root::read(self, cx).notification.clone();
        entity.update(cx, |list, cx| list.dismiss_history(&id, cx));
    }

    fn has_focused_input(&mut self, cx: &mut App) -> bool {
        Root::read(self, cx).focused_input.is_some()
    }

    fn focused_input(&mut self, cx: &mut App) -> Option<Entity<InputState>> {
        Root::read(self, cx).focused_input.clone()
    }
}

/// Root is a view for the App window for as the top level view (Must be the first view in the window).
///
/// It is used to manage the Drawer, Modal, and Notification.
pub struct Root {
    /// Used to store the focus handle of the previous view.
    /// When the Modal, Drawer closes, we will focus back to the previous view.
    previous_focus_handle: Option<FocusHandle>,
    active_drawer: Option<ActiveDrawer>,
    pub(crate) active_modals: Vec<ActiveModal>,
    pub(super) focused_input: Option<Entity<InputState>>,
    pub notification: Entity<NotificationList>,
    drawer_size: Option<DefiniteLength>,
    view: AnyView,
}

#[derive(Clone)]
struct ActiveDrawer {
    focus_handle: FocusHandle,
    placement: Placement,
    builder: Rc<dyn Fn(Drawer, &mut Window, &mut App) -> Drawer + 'static>,
}

#[derive(Clone)]
pub(crate) struct ActiveModal {
    focus_handle: FocusHandle,
    builder: Rc<dyn Fn(Modal, &mut Window, &mut App) -> Modal + 'static>,
}

impl Root {
    pub fn new(view: AnyView, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if cx.has_global::<crate::UiAppearance>() {
            window.set_background_appearance(cx.theme().window_background.into());
        }
        cx.observe_window_appearance(window, |_, window, cx| {
            let mode = crate::ThemeMode::from(window.appearance());
            if crate::UiAppearance::get(cx).follow_system_theme && cx.theme().mode != mode {
                cx.defer(move |cx| crate::Theme::change(mode, None, cx));
            }
        }).detach();
        Self {
            previous_focus_handle: None,
            active_drawer: None,
            active_modals: Vec::new(),
            focused_input: None,
            notification: cx.new(|cx| NotificationList::new(window, cx)),
            drawer_size: None,
            view,
        }
    }

    pub fn update<F, R>(window: &mut Window, cx: &mut App, f: F) -> R
    where
        F: FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R,
    {
        unsafe { window.update_root::<Root, R>(cx, |root, w, c| f(root, w, c)) }
    }

    pub fn read<'a>(window: &'a Window, cx: &'a App) -> &'a Self {
        unsafe { window.read_root::<Root>(cx) }
    }

    fn focus_back(&mut self, window: &mut Window, cx: &mut App) {
        if let Some(handle) = self.previous_focus_handle.clone() {
            window.focus(&handle, cx);
        }
    }

    // Render Notification layer.
    pub fn render_notification_layer(
        window: &mut Window,
        cx: &mut App,
    ) -> Option<impl IntoElement> {
        let root = window.root::<Root>()??;

        let active_drawer_placement = root.read(cx).active_drawer.clone().map(|d| d.placement);

        let (mb, mr) = match active_drawer_placement {
            Some(Placement::Right) => (None, root.read(cx).drawer_size),
            Some(Placement::Bottom) => (root.read(cx).drawer_size, None),
            _ => (None, None),
        };

        Some(
            div()
                .absolute()
                .bottom_0()
                .right_0()
                .when_some(mb, |this, offset| this.mb(offset))
                .when_some(mr, |this, offset| this.mr(offset))
                .child(root.read(cx).notification.clone()),
        )
    }

    /// Render the Drawer layer.
    pub fn render_drawer_layer(window: &mut Window, cx: &mut App) -> Option<impl IntoElement> {
        let root = window.root::<Root>()??;

        if let Some(active_drawer) = root.read(cx).active_drawer.clone() {
            let mut drawer = Drawer::new(window, cx);
            drawer = (active_drawer.builder)(drawer, window, cx);
            drawer.focus_handle = active_drawer.focus_handle.clone();
            drawer.placement = active_drawer.placement;

            let drawer_size = drawer.size;

            return Some(
                div().relative().child(drawer).child(
                    canvas(
                        move |_, _, cx| root.update(cx, |r, _| r.drawer_size = Some(drawer_size)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                ),
            );
        }

        None
    }

    /// Render the Modal layer.
    pub fn render_modal_layer(window: &mut Window, cx: &mut App) -> Option<impl IntoElement> {
        let root = window.root::<Root>()??;

        let active_modals = root.read(cx).active_modals.clone();

        if active_modals.is_empty() {
            return None;
        }

        let mut show_overlay_ix = None;

        let mut modals = active_modals
            .iter()
            .enumerate()
            .map(|(i, active_modal)| {
                let mut modal = Modal::new(window, cx);

                modal = (active_modal.builder)(modal, window, cx);

                // Give the modal the focus handle, because `modal` is a temporary value, is not possible to
                // keep the focus handle in the modal.
                //
                // So we keep the focus handle in the `active_modal`, this is owned by the `Root`.
                modal.focus_handle = active_modal.focus_handle.clone();

                modal.layer_ix = i;
                // Find the modal which one needs to show overlay.
                if modal.has_overlay() {
                    show_overlay_ix = Some(i);
                }

                modal
            })
            .collect::<Vec<_>>();

        if let Some(ix) = show_overlay_ix {
            if let Some(modal) = modals.get_mut(ix) {
                modal.overlay_visible = true;
            }
        }

        Some(div().children(modals))
    }

    /// Return the root view of the Root.
    pub fn view(&self) -> &AnyView {
        &self.view
    }

    /// Replace the root view (e.g. swap OOBE → entry screen in the same window).
    pub fn set_view(&mut self, view: AnyView, cx: &mut Context<Self>) {
        self.view = view;
        cx.notify();
    }

    fn on_action_tab(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
    }

    fn on_action_tab_prev(&mut self, _: &TabPrev, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = crate::UiAppearance::get(cx);
        let base_font_size = cx.theme().font_size;
        window.set_rem_size(base_font_size);

        window_border().child(
            div()
                .id("root")
                .key_context(CONTENT)
                .on_action(cx.listener(Self::on_action_tab))
                .on_action(cx.listener(Self::on_action_tab_prev))
                .relative()
                .size_full()
                .font_family(cx.theme().font_family.clone())
                .font_weight(appearance.font_weight)
                .when_some(appearance.line_height, |this, height| {
                    this.line_height(gpui::relative(height))
                })
                // NO BACKGROUND - allow transparency for viewports. Individual views add their own backgrounds.
                .text_color(cx.theme().foreground)
                .child(self.view.clone()),
        )
    }
}
