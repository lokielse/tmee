//! The main window ("Tmee"): folders on the left (and, while recording, a "Recording" row above
//! them); on the right the selected `Route`: a folder's meetings, the live recording or a meeting.
//!
//! `LibraryModel` is a pure snapshot of the library, built by `LibraryModel::load` and rendered by
//! the window (macOS only). The window reloads it after each of its own changes, whenever it
//! becomes the key window, and when the menu bar UI calls `reload` (a recording started, stopped
//! or finished, or launch recovery completed).

use tmee_model::{FolderId, MeetingId, MeetingStatus};
use tmee_store::{Folder, Library, Meeting, Result};

use crate::app_state::folder_name;
use crate::l10n::tr;

pub mod transcript_list;

/// What the main window shows on the right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// A folder's meetings.
    Folder(FolderId),
    /// The current recording's live transcript.
    Live,
    /// One meeting's page.
    Meeting(MeetingId),
}

/// Where clicking a meeting row goes: the current recording (`recording`) to `Live`, any other
/// meeting to its page.
pub fn route_for_row(row: &MeetingRow, recording: Option<&MeetingId>) -> Route {
    if recording == Some(&row.id) { Route::Live } else { Route::Meeting(row.id.clone()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingRow {
    pub id: MeetingId,
    pub title: String,
    /// Local time, e.g. "Dec 18, 10:02".
    pub started_at_label: String,
    /// "48 min" or "1 h 05 min"; "—" while the duration is unknown.
    pub duration_label: String,
    pub status: MeetingStatus,
    pub has_video: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSection {
    pub folder: Folder,
    /// Newest first.
    pub meetings: Vec<MeetingRow>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryModel {
    sections: Vec<FolderSection>,
}

impl LibraryModel {
    /// Every folder (Inbox first, then by name) with its meetings (newest first).
    pub fn load(lib: &Library) -> Result<LibraryModel> {
        let sections = lib
            .list_folders()?
            .into_iter()
            .map(|mut folder| {
                folder.name = folder_name(lib, &folder);
                let meetings = lib.list_meetings(Some(&folder.id))?.iter().map(row).collect();
                Ok(FolderSection { folder, meetings })
            })
            .collect::<Result<_>>()?;
        Ok(LibraryModel { sections })
    }

    pub fn sections(&self) -> &[FolderSection] {
        &self.sections
    }

    /// The folder holding this meeting.
    pub fn folder_of(&self, meeting: &MeetingId) -> Option<&FolderId> {
        self.sections.iter().find(|s| s.meetings.iter().any(|m| m.id == *meeting)).map(|s| &s.folder.id)
    }

    /// The route to show, and the current folder, once the library or the recording changed:
    /// - `Live` without a recording: the meeting that just `ended`, else the folder;
    /// - a deleted meeting: the folder; an existing one makes its folder current;
    /// - a deleted folder: the Inbox.
    pub fn settle(&self, route: Route, folder: &FolderId, inbox: &FolderId, recording: bool, ended: Option<&MeetingId>) -> (Route, FolderId) {
        let folder = match &route {
            Route::Folder(f) => f,
            _ => folder,
        };
        let folder = if self.sections.iter().any(|s| s.folder.id == *folder) { folder } else { inbox }.clone();
        let meeting = match route {
            Route::Live if recording => return (Route::Live, folder),
            Route::Live => ended.cloned(),
            Route::Meeting(id) => Some(id),
            Route::Folder(_) => None,
        };
        match meeting.and_then(|id| self.folder_of(&id).cloned().map(|f| (id, f))) {
            Some((id, f)) => (Route::Meeting(id), f),
            None => (Route::Folder(folder.clone()), folder),
        }
    }

    /// No meeting in any folder.
    pub fn is_empty(&self) -> bool {
        self.sections.iter().all(|s| s.meetings.is_empty())
    }
}

fn row(m: &Meeting) -> MeetingRow {
    MeetingRow {
        id: m.id.clone(),
        title: m.title.clone(),
        started_at_label: started_at_label(m.started_at),
        duration_label: duration_label(m.duration_ms),
        status: m.status,
        has_video: m.has_video,
    }
}

/// Rounded to the nearest minute, at least one minute: "1 min", "49 min", "1 h 05 min".
pub fn duration_label(duration_ms: Option<u64>) -> String {
    let Some(ms) = duration_ms else { return "—".into() };
    let mins = ms.saturating_add(30_000).div_euclid(60_000).max(1);
    if mins < 60 { trf!("{mins} min", mins = mins) } else { trf!("{hours} h {mins} min", hours = mins / 60, mins = format!("{:02}", mins % 60)) }
}

/// Unix milliseconds as local time: "Dec 18, 10:02".
pub fn started_at_label(unix_ms: i64) -> String {
    let secs = unix_ms.div_euclid(1000) as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let offset = if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() { 0 } else { tm.tm_gmtoff };
    started_at_label_at_offset(unix_ms, offset)
}

/// Unix milliseconds at a fixed offset from UTC (seconds east): "Dec 18, 10:02".
pub fn started_at_label_at_offset(unix_ms: i64, utc_offset_secs: i64) -> String {
    const MONTHS: [&str; 12] = [t!("Jan"), t!("Feb"), t!("Mar"), t!("Apr"), t!("May"), t!("Jun"), t!("Jul"), t!("Aug"), t!("Sep"), t!("Oct"), t!("Nov"), t!("Dec")];
    let secs = unix_ms.div_euclid(1000) + utc_offset_secs;
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let time = format!("{:02}:{:02}", sod / 3600, sod % 3600 / 60);
    trf!("{month} {day}, {time}", month = tr(MONTHS[(month - 1) as usize]), day = day, time = time)
}

#[cfg(target_os = "macos")]
mod ask_jobs;
#[cfg(target_os = "macos")]
mod ask_panel;
#[cfg(target_os = "macos")]
mod assist_jobs;
#[cfg(target_os = "macos")]
mod assist_panel;
#[cfg(target_os = "macos")]
mod cited_text;
#[cfg(target_os = "macos")]
mod export;
#[cfg(target_os = "macos")]
mod folder_settings;
#[cfg(target_os = "macos")]
mod live_view;
#[cfg(target_os = "macos")]
mod meeting_jobs;
#[cfg(target_os = "macos")]
mod review;
#[cfg(target_os = "macos")]
mod review_models;
#[cfg(target_os = "macos")]
mod meeting_view;
#[cfg(target_os = "macos")]
mod model_stream;
#[cfg(target_os = "macos")]
mod summary_jobs;
#[cfg(target_os = "macos")]
mod summary_panel;
#[cfg(target_os = "macos")]
mod view;
#[cfg(target_os = "macos")]
pub use live_view::LiveHandle;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use meeting_view::test_support;
#[cfg(target_os = "macos")]
pub use meeting_jobs::{Services, stop_all as stop_reviews};
#[cfg(target_os = "macos")]
pub use ask_jobs::stop_all as stop_answers;
#[cfg(target_os = "macos")]
pub use assist_jobs::stop_all as stop_helpers;
#[cfg(target_os = "macos")]
pub use summary_jobs::{SummaryNotice, stop_all as stop_summaries, take_notices as take_summary_notices};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use view::shown_route;
#[cfg(target_os = "macos")]
pub use folder_settings::Speech;
#[cfg(target_os = "macos")]
pub use review::default_speaker_name;
#[cfg(target_os = "macos")]
pub(crate) use review_models::{first_run_mb as review_download_mb, seems_installed as review_seems_installed};
pub use view::{CloseWindow, captions_changed, install, is_moving, open_route, reload, set_finishing, set_live, set_moving, set_recorder_status, set_services, set_speech, sync_theme, working};

#[cfg(all(test, target_os = "macos"))]
pub(crate) use meeting_jobs::is_finishing;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use review_models::{files_of as review_files_of, keep_in as keep_review_models_in};
