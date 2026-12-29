//! Tmee menu bar app: UI-agnostic state, settings and transcript model, the library window and
//! the captions panel (the menu bar UI lives in the binary).

pub mod ai;
pub mod app_state;
#[cfg(target_os = "macos")]
pub mod captions;
pub mod keychain;
pub mod library_window;
#[cfg(target_os = "macos")]
pub mod live_ui;
pub mod menu_action;
#[cfg(target_os = "macos")]
pub mod menu_model;
pub mod settings;
#[cfg(target_os = "macos")]
pub mod settings_window;
#[cfg(target_os = "macos")]
pub mod shortcut;
pub mod transcript;
pub mod translation;
pub mod updates;
