use rusqlite::{Connection, OptionalExtension, params};
use tmee_model::FolderId;

use crate::{Error, Result};

const VERSION: i64 = 8;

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

const V5: &str = "
CREATE TABLE answers (
    id TEXT PRIMARY KEY,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    question TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_version INTEGER NOT NULL,
    body TEXT NOT NULL,
    citations TEXT NOT NULL
);
CREATE INDEX answers_meeting ON answers(meeting_id, created_at);
";

const V7: &str = "
CREATE TABLE folder_answers (
    id TEXT PRIMARY KEY,
    folder_id TEXT NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    question TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_version INTEGER NOT NULL,
    body TEXT NOT NULL,
    citations TEXT NOT NULL,
    meetings_read INTEGER NOT NULL,
    meetings_total INTEGER NOT NULL
);
CREATE INDEX folder_answers_folder ON folder_answers(folder_id, created_at);
";

/// What speakers sound like (`voiceprints.rs`), and those of the transcript that a review replaced.
const V8: &str = "
CREATE TABLE voiceprints (
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster INTEGER NOT NULL,
    name TEXT,
    model TEXT NOT NULL,
    embedding BLOB NOT NULL,
    PRIMARY KEY (meeting_id, cluster)
);
ALTER TABLE previous_transcripts ADD COLUMN voiceprints TEXT;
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

    if version < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch("
            ALTER TABLE segments ADD COLUMN cluster INTEGER;
            ALTER TABLE segments ADD COLUMN speaker TEXT;
            CREATE TABLE previous_transcripts(meeting_id TEXT PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE, body TEXT NOT NULL);
            CREATE VIRTUAL TABLE transcript_index USING fts5(text, translation, tokenize='trigram');
            INSERT INTO transcript_index(rowid,text,translation) SELECT rowid,text,translation FROM segments;
            CREATE TRIGGER index_insert AFTER INSERT ON segments BEGIN
                INSERT INTO transcript_index(rowid,text,translation) VALUES(new.rowid,new.text,new.translation);
            END;
            CREATE TRIGGER index_delete AFTER DELETE ON segments BEGIN
                DELETE FROM transcript_index WHERE rowid=old.rowid;
            END;
            CREATE TRIGGER index_update AFTER UPDATE OF text,translation ON segments BEGIN
                UPDATE transcript_index SET text=new.text,translation=new.translation WHERE rowid=new.rowid;
            END;
        ")?;
        tx.pragma_update(None, "user_version", 4)?;
        tx.commit()?;
    }
    if version < 5 {
        let tx = conn.transaction()?;
        tx.execute_batch(V5)?;
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }
    if version < 6 {
        let tx = conn.transaction()?;
        // What is spoken in a folder's meetings (BCP 47); NULL: what is chosen for recordings.
        tx.execute_batch("ALTER TABLE folders ADD COLUMN meeting_language TEXT;")?;
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()?;
    }
    if version < 7 {
        let tx = conn.transaction()?;
        tx.execute_batch(V7)?;
        tx.pragma_update(None, "user_version", 7)?;
        tx.commit()?;
    }
    if version < 8 {
        let tx = conn.transaction()?;
        tx.execute_batch(V8)?;
        tx.pragma_update(None, "user_version", 8)?;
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

/// Checks a read-only connection: the schema must be the current one (only the app migrates it)
/// and the Inbox must exist. Returns the Inbox id.
pub fn check_read_only(conn: &Connection) -> Result<FolderId> {
    conn.pragma_update(None, "query_only", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > VERSION {
        return Err(Error::Corrupt(format!("database schema {version} is newer than supported {VERSION}")));
    }
    if version < VERSION {
        return Err(Error::Corrupt(format!(
            "database schema {version} is older than {VERSION}; open Tmee once to upgrade the library"
        )));
    }
    conn.query_row("SELECT id FROM folders WHERE is_inbox = 1", [], |r| r.get(0))
        .optional()?
        .map(FolderId)
        .ok_or_else(|| Error::Corrupt("the library has no Inbox".into()))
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
