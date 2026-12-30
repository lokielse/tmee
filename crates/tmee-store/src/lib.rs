//! Local library: SQLite index, folders, and per-meeting directories.

mod answers;
mod folder_answers;
mod folders;
mod meetings;
mod paths;
pub mod relocate;
mod schema;
mod segments;
mod review;
pub use review::Hit;
mod summaries;
mod templates;
mod voiceprints;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use rusqlite::{Connection, OpenFlags};
use tmee_model::FolderId;

pub use answers::Answer;
pub use folder_answers::{FolderAnswer, FolderCitation};
pub use folders::{Folder, FolderContext};
pub use meetings::{Meeting, NewMeeting, TrackRecord};
pub use paths::{default_db_path, default_media_root};
pub use summaries::{Citation, Summary};
pub use templates::Template;
pub use voiceprints::{KnownVoice, Voiceprint};

#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// The operation is not allowed (e.g. deleting the Inbox).
    Forbidden(&'static str),
    /// Why nothing was changed, as a sentence the user reads as it is.
    Refused(&'static str),
    NotFound(String),
    /// Stored data could not be decoded.
    Corrupt(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "database error: {e}"),
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Json(e) => write!(f, "json error: {e}"),
            Error::Forbidden(m) => write!(f, "not allowed: {m}"),
            Error::Refused(m) => f.write_str(m),
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::Corrupt(m) => write!(f, "corrupt data: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

/// Handle to the library. Cheap to clone; all clones share one connection and one media root.
#[derive(Clone)]
pub struct Library {
    conn: Arc<Mutex<Connection>>,
    media_root: Arc<RwLock<PathBuf>>,
    inbox: FolderId,
}

impl Library {
    pub fn open(db_path: &Path, media_root: &Path) -> Result<Library> {
        if let Some(dir) = db_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::create_dir_all(media_root.join("meetings"))?;
        let mut conn = Connection::open(db_path)?;
        let inbox = schema::init(&mut conn)?;
        Ok(Library { conn: Arc::new(Mutex::new(conn)), media_root: Arc::new(RwLock::new(media_root.into())), inbox })
    }

    /// Opens an existing library without ever writing to it: no directories are created, the
    /// schema is not migrated and every write fails. For readers outside the app (the MCP server).
    pub fn open_read_only(db_path: &Path, media_root: &Path) -> Result<Library> {
        if !db_path.is_file() {
            return Err(Error::NotFound(format!("library database {}", db_path.display())));
        }
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
        )?;
        let inbox = schema::check_read_only(&conn)?;
        Ok(Library { conn: Arc::new(Mutex::new(conn)), media_root: Arc::new(RwLock::new(media_root.into())), inbox })
    }

    /// Opens the library at the default locations under Application Support.
    pub fn open_default() -> Result<Library> {
        Library::open(&default_db_path()?, &default_media_root()?)
    }

    pub fn inbox(&self) -> FolderId {
        self.inbox.clone()
    }

    /// The folder the audio and video files of all meetings are in.
    pub fn media_root(&self) -> PathBuf {
        self.media_root.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Makes `root` that folder, for this handle and all its clones. Nothing is copied or made
    /// here: the caller has put there what the meetings need (`relocate`).
    pub fn set_media_root(&self, root: &Path) {
        *self.media_root.write().unwrap_or_else(|p| p.into_inner()) = root.to_owned();
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }
}
