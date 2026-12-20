//! What the status item menu (and the main window's live view buttons) ask the app to do: each
//! choice is sent over a channel and a gpui task applies it to `AppState`.

use tmee_model::{AudioPreset, FolderId};

use crate::settings::CaptureTargetRef;

#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    Start,
    Pause,
    Resume,
    Stop,
    /// Show or hide the captions panel (the main window's live view "Captions" button). Task 13
    /// handles it; until then it does nothing.
    ToggleCaptions,
    SetPreset(AudioPreset),
    SetMic(Option<String>),
    SetVideo(Option<CaptureTargetRef>),
    /// `None`: the Inbox.
    SetFolder(Option<FolderId>),
    /// Turn the meeting reminder on or off (persisted).
    SetReminder(bool),
    ShowPermissions,
    OpenLibrary,
    Quit,
    /// Quit without waiting for finalization (offered while waiting).
    QuitNow,
    /// The menu is about to open: refresh the device and target lists.
    Opened,
}
