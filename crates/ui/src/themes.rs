//! Theme System
//!
//! This module provides theme management for the engine UI.
//!
//! ## Features
//!
//! - Load themes from embedded resources
//! - Extract themes to application data directory
//! - Theme switching with hot reload
//! - Persistent theme selection
//!
//! ## Theme Storage
//!
//! Themes are stored in:
//! - Embedded: `themes/*.json`
//! - Runtime: `{appdata}/themes/*.json`
//! - State: `{appdata}/state.json`
//!
//! ## Usage
//!
//! ```rust,ignore
//! // Initialize themes in GPUI app
//! crate::themes::init(cx);
//!
//! // Theme will be loaded from last session
//! // or default to "Default Dark"
//! ```
//!
//! ## Implementation
//!
//! Uses GPUI's ThemeRegistry to manage themes and integrates with
//! the application's settings system.

use std::path::PathBuf;

use crate::{
    button::{Button, ButtonVariants},
    popup_menu::PopupMenuExt,
    scroll::ScrollbarShow,
    ActiveTheme, ColorBlindMode, IconName, Sizable, Theme, ThemeRegistry,
};
use gpui::{
    div, px, Action, App, InteractiveElement as _, ParentElement as _, Render, SharedString,
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "themes"]
struct EmbeddedThemes;

/// The per-user app-data directory, as `ProjectDirs::from("com", "Pulsar",
/// "Pulsar_Engine")` of the `directories` crate named it: people's settings are
/// there, so it must not change.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn user_data_dir() -> Option<PathBuf> {
    let base = dirs::data_dir()?;
    Some(if cfg!(windows) {
        base.join(r"Pulsar\Pulsar_Engine\data")
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        base.join("com.Pulsar.Pulsar_Engine")
    } else {
        base.join("pulsar_engine")
    })
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn the_per_user_folder_is_where_it_always_was() {
        let folder = if cfg!(windows) {
            r"Pulsar\Pulsar_Engine\data"
        } else if cfg!(target_os = "macos") {
            "com.Pulsar.Pulsar_Engine"
        } else {
            "pulsar_engine"
        };
        assert_eq!(user_data_dir(), dirs::data_dir().map(|base| base.join(folder)));
    }
}

fn get_state_file_path() -> PathBuf {
    #[cfg(not(target_family = "wasm"))]
    {
        return user_data_dir()
            .expect("Could not determine app data directory")
            .join("state.json");
    }
    #[cfg(target_family = "wasm")]
    PathBuf::from("state.json")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct State {
    theme: SharedString,
    scrollbar_show: Option<ScrollbarShow>,
    color_blind_mode: Option<ColorBlindMode>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            theme: "Default Dark".into(),
            scrollbar_show: None,
            color_blind_mode: None,
        }
    }
}

pub fn init(cx: &mut App) {
    // Load last theme state
    let state_file_path = get_state_file_path();
    let json = std::fs::read_to_string(&state_file_path).unwrap_or(String::default());
    tracing::debug!("Load themes...");
    let state = serde_json::from_str::<State>(&json).unwrap_or_default();

    // Get app data directory
    #[cfg(not(target_family = "wasm"))]
    let themes_dir = user_data_dir()
        .expect("Could not determine app data directory")
        .join("themes");
    #[cfg(target_family = "wasm")]
    let themes_dir = PathBuf::from("themes");

    // Ensure bundled themes exist in app data without overwriting user edits.
    std::fs::create_dir_all(&themes_dir).expect("Failed to create themes directory");

    let mut extracted = 0usize;
    for file in EmbeddedThemes::iter() {
        let file_path = themes_dir.join(file.as_ref());
        if file_path.exists() {
            continue;
        }

        tracing::info!("Extracting missing theme file: {}", file.as_ref());
        if let Some(data) = EmbeddedThemes::get(&file) {
            std::fs::write(&file_path, data.data).expect("Failed to write theme file");
            extracted += 1;
        }
    }

    if extracted > 0 {
        tracing::info!("Extracted {extracted} missing embedded theme files");
    } else {
        tracing::info!("All embedded themes already present");
    }

    tracing::info!("Themes dir: {}", themes_dir.display());

    // immediately apply configured theme (respecting its mode) before starting
    // the watcher, since sync_system_appearance may have set mode earlier.
    if let Some(theme) = ThemeRegistry::global(cx)
        .themes()
        .get(&state.theme)
        .cloned()
    {
        Theme::change(theme.mode, None, cx);
        Theme::global_mut(cx).apply_config(&theme);
    }

    if let Err(err) = ThemeRegistry::watch_dir(themes_dir, cx, move |cx| {
        if let Some(theme) = ThemeRegistry::global(cx)
            .themes()
            .get(&state.theme)
            .cloned()
        {
            Theme::change(theme.mode, None, cx);
            Theme::global_mut(cx).apply_config(&theme);
        }
    }) {
        tracing::error!("Failed to watch themes directory: {}", err);
    } else {
        tracing::info!("Watching themes directory successfully");
    }

    if let Some(scrollbar_show) = state.scrollbar_show {
        Theme::global_mut(cx).scrollbar_show = scrollbar_show;
    }
    if let Some(cb_mode) = state.color_blind_mode {
        Theme::global_mut(cx).color_blind_mode = cb_mode;
    }
    cx.refresh_windows();

    cx.observe_global::<Theme>(|cx| {
        let state = State {
            theme: cx.theme().theme_name().clone(),
            scrollbar_show: Some(cx.theme().scrollbar_show),
            color_blind_mode: Some(cx.theme().color_blind_mode),
        };

        let json = serde_json::to_string_pretty(&state).unwrap();
        let state_file_path = get_state_file_path();
        if let Some(parent) = state_file_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(state_file_path, json).unwrap();
    })
    .detach();
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = themes, no_json)]
struct SwitchTheme(SharedString);

pub struct ThemeSwitcher {}

impl ThemeSwitcher {
    pub fn new(_: &mut App) -> Self {
        Self {}
    }
}

impl Render for ThemeSwitcher {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let theme_name = cx.theme().theme_name().clone();

        div()
            .id("theme-switcher")
            .on_action(cx.listener(|_, switch: &SwitchTheme, _, cx| {
                let theme_name = switch.0.clone();
                if let Some(theme_config) =
                    ThemeRegistry::global(cx).themes().get(&theme_name).cloned()
                {
                    Theme::global_mut(cx).apply_config(&theme_config);
                    cx.refresh_windows();
                }
                cx.notify();
            }))
            .child(
                Button::new("btn")
                    .icon(IconName::Palette)
                    .ghost()
                    .small()
                    .popup_menu({
                        let current_theme_id = theme_name.clone();
                        move |menu, _, cx| {
                            let mut menu = menu.scrollable().max_h(px(600.));

                            let names = ThemeRegistry::global(cx)
                                .sorted_themes()
                                .iter()
                                .map(|theme| theme.name.clone())
                                .collect::<Vec<SharedString>>();

                            for theme_name in names {
                                let is_selected = theme_name == current_theme_id;
                                menu = menu.menu_with_check(
                                    theme_name.clone(),
                                    is_selected,
                                    Box::new(SwitchTheme(theme_name.clone())),
                                );
                            }

                            menu
                        }
                    }),
            )
    }
}
