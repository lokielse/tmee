use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};
use tmee_model::{AnswerId, MeetingId};

use crate::{Citation, Library, Result};

/// A question the user asked about a meeting, and what a model answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub id: AnswerId,
    pub meeting: MeetingId,
    /// Unix milliseconds.
    pub created_at: i64,
    pub question: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: u32,
    /// Markdown; citations are links to `tmee://cite/<n>`.
    pub body: String,
    pub citations: Vec<Citation>,
}

const COLS: &str = "id, meeting_id, created_at, question, provider, model, prompt_version, body, citations";

fn row_answer(r: &Row) -> rusqlite::Result<Answer> {
    let citations: String = r.get(8)?;
    Ok(Answer {
        id: AnswerId(r.get(0)?),
        meeting: MeetingId(r.get(1)?),
        created_at: r.get(2)?,
        question: r.get(3)?,
        provider: r.get(4)?,
        model: r.get(5)?,
        prompt_version: r.get(6)?,
        body: r.get(7)?,
        citations: serde_json::from_str(&citations)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, e.into()))?,
    })
}

impl Library {
    pub fn save_answer(&self, a: &Answer) -> Result<()> {
        self.conn().execute(
            &format!("INSERT INTO answers ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"),
            params![a.id.0, a.meeting.0, a.created_at, a.question, a.provider, a.model, a.prompt_version, a.body, serde_json::to_string(&a.citations)?],
        )?;
        Ok(())
    }

    /// What was asked about the meeting, oldest first.
    pub fn answers(&self, id: &MeetingId) -> Result<Vec<Answer>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!("SELECT {COLS} FROM answers WHERE meeting_id = ?1 ORDER BY created_at, rowid"))?;
        let rows = st.query_map(params![id.0], row_answer)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Forgets everything that was asked about the meeting.
    pub fn clear_answers(&self, id: &MeetingId) -> Result<()> {
        self.conn().execute("DELETE FROM answers WHERE meeting_id = ?1", params![id.0])?;
        Ok(())
    }
}
