//! Confirmation prompts scoped to the panel that asks.
//!
//! A panel keeps a [`ConfirmHost`], wraps its content with [`ConfirmHost::wrap`]
//! and calls [`ConfirmHost::ask`]. The prompt covers that panel only, so the
//! rest of the window stays usable:
//!
//! ```ignore
//! let what = Confirmation::new("Delete the bone?").danger();
//! self.confirm.ask(what, window, cx, |this, window, cx| this.delete(window, cx));
//! ```
//!
//! Enter confirms and Escape cancels, focus goes back where it was, a panel
//! shows one prompt at a time, and the prompt goes away with its panel.
//! Prompts about the whole window (closing it, quitting) are not for this:
//! use a [`crate::modal::Modal`].

use std::rc::Rc;

use gpui::{
    div, px, App, AppContext as _, Context, Div, Empty, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, Render,
    SharedString, Styled as _, Window,
};
use rust_i18n::t;

use crate::{
    actions::{Cancel, Confirm},
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex,
    modal::ModalButtonProps,
    v_flex, ActiveTheme as _, ContextModal as _,
};

const CONTEXT: &str = "ConfirmPrompt";

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Cancel, Some(CONTEXT)),
        KeyBinding::new("enter", Confirm { secondary: false }, Some(CONTEXT)),
    ]);
}

struct ConfirmInit;
#[cfg(not(target_family = "wasm"))]
impl crate::registry::UiComponentInit for ConfirmInit {
    fn init(&self, cx: &mut App) {
        init(cx);
    }
}
#[cfg(not(target_family = "wasm"))]
crate::register_ui_component!(ConfirmInit);

/// What a prompt asks. The texts come from the caller's locale files; the
/// buttons default to "OK" and "Cancel".
pub struct Confirmation {
    title: SharedString,
    message: Option<SharedString>,
    ok_text: Option<SharedString>,
    cancel_text: Option<SharedString>,
    danger: bool,
}

impl Confirmation {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            message: None,
            ok_text: None,
            cancel_text: None,
            danger: false,
        }
    }

    /// Throwing away the unsaved changes to `names` (files or tabs): the
    /// prompt of every close, reload and revert that would lose some.
    pub fn discard_unsaved(names: &[SharedString]) -> Self {
        let names = names
            .iter()
            .map(|name| name.as_ref())
            .collect::<Vec<_>>()
            .join(", ");
        Self::new(t!("Discard.Title"))
            .message(t!("Discard.Message", names = names))
            .ok_text(t!("Discard.Ok"))
            .danger()
    }

    /// The title, as shown.
    pub fn title(&self) -> &SharedString {
        &self.title
    }

    /// The message, as shown.
    pub fn text(&self) -> Option<&SharedString> {
        self.message.as_ref()
    }

    /// Ask about the whole window (closing it, quitting) in a modal, and run
    /// `on_confirm` if the answer is yes. The window's root view must render
    /// `Root::render_modal_layer`. Nothing is asked while a modal is open.
    pub fn ask_window(
        self,
        window: &mut Window,
        cx: &mut App,
        on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        if window.has_active_modal(cx) {
            return;
        }
        let on_confirm: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_confirm);
        window.open_modal(cx, move |modal, _, _| {
            let mut buttons = ModalButtonProps::default().ok_variant(self.ok_variant());
            if let Some(text) = &self.ok_text {
                buttons = buttons.ok_text(text.clone());
            }
            if let Some(text) = &self.cancel_text {
                buttons = buttons.cancel_text(text.clone());
            }
            let on_confirm = on_confirm.clone();
            modal
                .confirm()
                .title(div().child(self.title.clone()))
                .button_props(buttons)
                .children(self.message.clone().map(|message| div().child(message)))
                .on_ok(move |_, window, cx| {
                    let on_confirm = on_confirm.clone();
                    // Deferred: the modal closes itself first.
                    window.defer(cx, move |window, cx| on_confirm(window, cx));
                    true
                })
        });
    }

    /// What happens on confirming.
    pub fn message(mut self, message: impl Into<SharedString>) -> Self {
        self.message = Some(message.into());
        self
    }

    pub fn ok_text(mut self, text: impl Into<SharedString>) -> Self {
        self.ok_text = Some(text.into());
        self
    }

    pub fn cancel_text(mut self, text: impl Into<SharedString>) -> Self {
        self.cancel_text = Some(text.into());
        self
    }

    /// The action destroys something: the confirming button is drawn so.
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    /// How the confirming button is drawn.
    pub fn ok_variant(&self) -> ButtonVariant {
        if self.danger {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Primary
        }
    }
}

type OnConfirm = Box<dyn FnOnce(&mut Window, &mut App)>;

struct Open {
    what: Confirmation,
    on_confirm: OnConfirm,
    /// What had focus before the prompt took it.
    previous: Option<FocusHandle>,
}

struct Prompt {
    focus: FocusHandle,
    open: Option<Open>,
}

impl Prompt {
    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else {
            return;
        };
        open.previous = window.focused(cx).filter(|held| *held != self.focus);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn answer(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else {
            return;
        };
        // Focus that has since moved elsewhere stays where it is.
        if self.focus.is_focused(window) || self.focus.contains_focused(window, cx) {
            if let Some(previous) = &open.previous {
                window.focus(previous, cx);
            }
        }
        if confirmed {
            // Deferred: the panel may ask again from the callback.
            window.defer(cx, open.on_confirm);
        }
        cx.notify();
    }
}

impl Render for Prompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(open) = &self.open else {
            return Empty.into_any_element();
        };
        let theme = cx.theme();
        let what = &open.what;
        let ok = what
            .ok_text
            .clone()
            .unwrap_or_else(|| t!("Modal.ok").into());
        let cancel = what
            .cancel_text
            .clone()
            .unwrap_or_else(|| t!("Modal.cancel").into());

        let surface = v_flex()
            .debug_selector(|| "confirm-surface".into())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .tab_group()
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.answer(true, window, cx)))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| this.answer(false, window, cx)))
            // Keys the prompt does not use must not act on what is behind it.
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .w(px(360.))
            .max_w_full()
            .gap_3()
            .p_4()
            .bg(theme.background)
            .text_color(theme.foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .shadow_lg()
            .child(div().child(what.title.clone()))
            .children(what.message.clone().map(|message| {
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(message)
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(div().debug_selector(|| "confirm-cancel".into()).child(
                        Button::new("confirm-cancel").label(cancel).on_click(
                            cx.listener(|this, _, window, cx| this.answer(false, window, cx)),
                        ),
                    ))
                    .child(
                        div().debug_selector(|| "confirm-ok".into()).child(
                            Button::new("confirm-ok")
                                .label(ok)
                                .with_variant(what.ok_variant())
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.answer(true, window, cx)
                                    }),
                                ),
                        ),
                    ),
            );

        div()
            .debug_selector(|| "confirm-backdrop".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(theme.overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    cx.stop_propagation();
                }),
            )
            .child(surface)
            .into_any_element()
    }
}

/// The prompts of one panel. Keep it in the panel: dropping it drops the prompt.
#[derive(Clone)]
pub struct ConfirmHost(Entity<Prompt>);

impl ConfirmHost {
    pub fn new(cx: &mut App) -> Self {
        Self(cx.new(|cx| Prompt {
            focus: cx.focus_handle(),
            open: None,
        }))
    }

    /// Ask, and run `on_confirm` on the panel if the answer is yes. `false`
    /// when this panel already shows a prompt; that one stays.
    pub fn ask<T: 'static>(
        &self,
        what: Confirmation,
        window: &mut Window,
        cx: &mut Context<T>,
        on_confirm: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> bool {
        if self.is_open(cx) {
            return false;
        }
        let panel = cx.weak_entity();
        let on_confirm: OnConfirm = Box::new(move |window, cx| {
            let _ = panel.update(cx, |panel, cx| on_confirm(panel, window, cx));
        });
        self.0.update(cx, |prompt, cx| {
            prompt.open = Some(Open {
                what,
                on_confirm,
                previous: None,
            });
            cx.notify();
        });
        // Deferred: a menu the question came from gives focus back as it closes.
        let prompt = self.0.clone();
        window.defer(cx, move |window, cx| {
            prompt.update(cx, |prompt, cx| prompt.take_focus(window, cx));
        });
        true
    }

    pub fn is_open(&self, cx: &App) -> bool {
        self.0.read(cx).open.is_some()
    }

    /// The open prompt's focus. A panel's `Focusable` returns this when there
    /// is one, so that coming back to the panel lands on the question.
    pub fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        let prompt = self.0.read(cx);
        prompt.open.as_ref().map(|_| prompt.focus.clone())
    }

    /// The panel's content with its prompts over it. The prompt is beside the
    /// content, not inside it, so the content's key bindings and key handlers
    /// do not see what is typed at the prompt.
    pub fn wrap(&self, content: impl IntoElement) -> Div {
        div()
            .relative()
            .size_full()
            .child(content)
            .child(self.0.clone())
    }
}
