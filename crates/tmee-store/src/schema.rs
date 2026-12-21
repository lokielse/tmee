use rusqlite::{Connection, OptionalExtension, params};
use tmee_model::FolderId;

use crate::{Error, Result};

const VERSION: i64 = 3;

const V1: &str = "
CREATE TABLE folders (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    is_inbox INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX folders_one_inbox ON folders(is_inbox) WHERE is_inbox = 1;
CREATE TABLE meetings (
    id TEXT PRIMARY KEY,
    folder_id TEXT NOT NULL REFERENCES folders(id),
    title TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    duration_ms INTEGER,
    status TEXT NOT NULL,
    audio_preset TEXT NOT NULL,
    video TEXT
);
CREATE INDEX meetings_folder ON meetings(folder_id);
CREATE INDEX meetings_started ON meetings(started_at DESC);
CREATE TABLE tracks (
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    file_name TEXT NOT NULL,
    start_offset_ms INTEGER NOT NULL,
    sample_rate INTEGER NOT NULL,
    channels INTEGER NOT NULL,
    PRIMARY KEY (meeting_id, kind)
);
";

const V2: &str = "
CREATE TABLE segments (
    id TEXT PRIMARY KEY,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    track TEXT NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL,
    text TEXT NOT NULL, translation TEXT);
CREATE INDEX segments_meeting ON segments(meeting_id, start_ms);
ALTER TABLE meetings ADD COLUMN language TEXT;
ALTER TABLE meetings ADD COLUMN translate_to TEXT;
";

const V3: &str = "
ALTER TABLE folders ADD COLUMN brief TEXT NOT NULL DEFAULT '';
ALTER TABLE folders ADD COLUMN glossary TEXT NOT NULL DEFAULT '';
ALTER TABLE folders ADD COLUMN template_id TEXT;
CREATE TABLE templates (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    instructions TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE summaries (
    id TEXT PRIMARY KEY,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    template_id TEXT NOT NULL,
    template_name TEXT NOT NULL,
    prompt_version INTEGER NOT NULL,
    language TEXT NOT NULL,
    body TEXT NOT NULL,
    citations TEXT NOT NULL,
    UNIQUE (meeting_id, template_id)
);
";

/// Configures the connection, migrates the schema, seeds the Inbox and returns its id.
pub fn init(conn: &mut Connection) -> Result<FolderId> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // F_FULLFSYNC on macOS: a commit survives power loss, not only a crash.
    conn.pragma_update(None, "fullfsync", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;

    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > VERSION {
        return Err(Error::Corrupt(format!("database schema {version} is newer than supported {VERSION}")));
    }
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(V1)?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }
    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(V2)?;
        tx.pragma_update(None, "user_version", 2)?;
        tx.commit()?;
    }
    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(V3)?;
        tx.pragma_update(None, "user_version", 3)?;
        tx.commit()?;
    }

    let existing: Option<String> =
        conn.query_row("SELECT id FROM folders WHERE is_inbox = 1", [], |r| r.get(0)).optional()?;
    match existing {
        Some(id) => Ok(FolderId(id)),
        None => {
            let id = FolderId::new();
            conn.execute(
                "INSERT INTO folders (id, name, created_at, is_inbox) VALUES (?1, 'Inbox', ?2, 1)",
                params![id.0, now_ms()],
            )?;
            Ok(id)
        }
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_turns_on_full_fsync() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(dir.path().join("t.sqlite")).unwrap();
        init(&mut conn).unwrap();
        let on: i64 = conn.pragma_query_value(None, "fullfsync", |r| r.get(0)).unwrap();
        assert_eq!(on, 1);
    }
}
