//! The library window: folders on the left, the selected folder's meetings on the right.
//!
//! `LibraryModel` is a pure snapshot of the library, built by `LibraryModel::load` and rendered by
//! the window (macOS only). The window reloads it after each of its own changes, whenever it
//! becomes the key window, and when the menu bar UI calls `reload` (a recording started, stopped
//! or finished, or launch recovery completed).

use tmee_model::{MeetingId, MeetingStatus};
use tmee_store::{Folder, Library, Meeting, Result};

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
            .map(|folder| {
                let meetings = lib.list_meetings(Some(&folder.id))?.iter().map(row).collect();
                Ok(FolderSection { folder, meetings })
            })
            .collect::<Result<_>>()?;
        Ok(LibraryModel { sections })
    }

    pub fn sections(&self) -> &[FolderSection] {
        &self.sections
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
    if mins < 60 { format!("{mins} min") } else { format!("{} h {:02} min", mins / 60, mins % 60) }
}

/// Unix milliseconds as local time: "Dec 18, 10:02".
pub fn started_at_label(unix_ms: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let secs = unix_ms.div_euclid(1000) as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    let month = MONTHS.get(tm.tm_mon as usize).copied().unwrap_or("?");
    format!("{month} {}, {:02}:{:02}", tm.tm_mday, tm.tm_hour, tm.tm_min)
}

#[cfg(target_os = "macos")]
mod view;
#[cfg(target_os = "macos")]
pub use view::{install, open, reload, sync_theme};
