use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};
use tmee_model::{AnswerId, FolderId, MeetingId};

use crate::{Library, Result};

/// A sentence of one of a folder's meetings that an answer refers to. It holds a copy of the
/// sentence and of what the meeting was called, so it reads on after a new transcription, and
/// when the meeting has moved or is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderCitation {
    /// The number used in the answer's links.
    pub n: u32,
    pub meeting: MeetingId,
    pub title: String,
    /// When the meeting started, in Unix milliseconds.
    pub started_at: i64,
    /// Media timeline milliseconds.
    pub start_ms: i64,
    pub speaker: String,
    pub text: String,
}

/// A question the user asked about the meetings of a folder, and what a model answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderAnswer {
    pub id: AnswerId,
    pub folder: FolderId,
    /// Unix milliseconds.
    pub created_at: i64,
    pub question: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: u32,
    /// Markdown; citations are links to `tmee://cite/<n>`.
    pub body: String,
    pub citations: Vec<FolderCitation>,
    /// How many meetings the model read, the newest ones,
    pub meetings_read: u32,
    /// of this many that had a transcript then.
    pub meetings_total: u32,
}

const COLS: &str = "id, folder_id, created_at, question, provider, model, prompt_version, body, citations, meetings_read, meetings_total";

fn row_answer(r: &Row) -> rusqlite::Result<FolderAnswer> {
    let citations: String = r.get(8)?;
    Ok(FolderAnswer {
        id: AnswerId(r.get(0)?),
        folder: FolderId(r.get(1)?),
        created_at: r.get(2)?,
        question: r.get(3)?,
        provider: r.get(4)?,
        model: r.get(5)?,
        prompt_version: r.get(6)?,
        body: r.get(7)?,
        citations: serde_json::from_str(&citations)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, e.into()))?,
        meetings_read: r.get(9)?,
        meetings_total: r.get(10)?,
    })
}

impl Library {
    pub fn save_folder_answer(&self, a: &FolderAnswer) -> Result<()> {
        self.conn().execute(
            &format!("INSERT INTO folder_answers ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"),
            params![
                a.id.0,
                a.folder.0,
                a.created_at,
                a.question,
                a.provider,
                a.model,
                a.prompt_version,
                a.body,
                serde_json::to_string(&a.citations)?,
                a.meetings_read,
                a.meetings_total
            ],
        )?;
        Ok(())
    }

    /// What was asked about the folder's meetings, oldest first.
    pub fn folder_answers(&self, id: &FolderId) -> Result<Vec<FolderAnswer>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!("SELECT {COLS} FROM folder_answers WHERE folder_id = ?1 ORDER BY created_at, rowid"))?;
        let rows = st.query_map(params![id.0], row_answer)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Forgets everything that was asked about the folder's meetings.
    pub fn clear_folder_answers(&self, id: &FolderId) -> Result<()> {
        self.conn().execute("DELETE FROM folder_answers WHERE folder_id = ?1", params![id.0])?;
        Ok(())
    }
}
