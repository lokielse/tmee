//! Tmee menu bar app: UI-agnostic state, settings and transcript model, the library window and
//! the captions panel (the menu bar UI lives in the binary).

pub mod app_state;
#[cfg(target_os = "macos")]
pub mod captions;
pub mod library_window;
pub mod menu_action;
pub mod settings;
pub mod transcript;
