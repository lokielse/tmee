//! What the status item menu (and buttons in the main window and the captions panel) ask the app to do: each
//! choice is sent over a channel and a gpui task applies it to `AppState`.

use tmee_model::{AudioPreset, FolderId, MeetingId};

use crate::settings::{CaptureTargetRef, StartView};

#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    Start,
    Pause,
    Resume,
    Stop,
    /// Show or hide the captions panel of the current recording.
    ToggleCaptions,
    /// The main window, on the live view while recording.
    ShowMainWindow,
    /// The main window on this meeting's page (the captions panel's "Open transcript").
    OpenMeeting(MeetingId),
    /// Speech locale of the next recordings (BCP 47); a missing speech model is downloaded.
    SetMeetingLanguage(String),
    /// Translate to this language (`None`: the OS's), turning translation on.
    SetUserLanguage(Option<String>),
    SetTranslation(bool),
    SetLiveTranscript(bool),
    SetStartView(StartView),
    SetPreset(AudioPreset),
    SetMic(Option<String>),
    SetVideo(Option<CaptureTargetRef>),
    /// `None`: the Inbox. A folder with its own language makes it the next recording's.
    SetFolder(Option<FolderId>),
    /// A folder's settings were saved with this language (`None`: it has none of its own now):
    /// a missing speech model is downloaded.
    FolderLanguageSet(Option<String>),
    /// Turn the meeting reminder on or off (persisted).
    SetReminder(bool),
    SetIdentifySpeakers(bool),
    ShowPermissions,
    /// General choices, AI providers and summary templates.
    ShowSettings,
    /// Ask now whether there is a newer Tmee.
    CheckForUpdates,
    /// The page of the newer version that was found, in the browser.
    ShowUpdate,
    /// The main window as it was last shown.
    OpenLibrary,
    Quit,
    /// Quit without waiting for finalization (offered while waiting).
    QuitNow,
    /// The menu or the settings window is about to open: refresh the device, target and
    /// language lists.
    Opened,
}
