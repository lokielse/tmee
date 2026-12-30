//! Tmee menu bar app: UI-agnostic state, settings and transcript model, the library window and
//! the captions panel (the menu bar UI lives in the binary).

// The language of the app's own words, with `trf!` and `t!` in every module.
#[macro_use]
pub extern crate tmee_l10n as l10n;

pub mod ai;
pub mod app_state;
#[cfg(target_os = "macos")]
pub mod captions;
pub mod keychain;
#[cfg(target_os = "macos")]
mod launch_window;
#[cfg(target_os = "macos")]
pub mod library_location;
#[cfg(target_os = "macos")]
pub mod library_missing;
pub mod library_window;
#[cfg(target_os = "macos")]
pub mod live_ui;
pub mod mcp_setup;
pub mod menu_action;
#[cfg(target_os = "macos")]
pub mod menu_model;
#[cfg(target_os = "macos")]
pub mod recognize;
pub mod settings;
#[cfg(target_os = "macos")]
pub mod settings_unreadable;
#[cfg(target_os = "macos")]
pub mod settings_window;
#[cfg(target_os = "macos")]
pub mod shortcut;
pub mod transcript;
pub mod translation;
pub mod updates;
#[cfg(target_os = "macos")]
pub mod voiceprints;

/// Makes `language` the one of everything Tmee shows: its own words, and those the components
/// bring along (the "Cancel" of an alert, the menu of a text field). Before the first window:
/// what is on screen keeps its words.
#[cfg(target_os = "macos")]
pub fn speak(language: l10n::Language) {
    l10n::set_language(language);
    gpui_kit::component::set_locale(match language {
        l10n::Language::English => "en",
        l10n::Language::ChineseSimplified => "zh-CN",
    });
}
