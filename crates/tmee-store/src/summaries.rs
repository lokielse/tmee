use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use tmee_model::{MeetingId, SummaryId};

use crate::{Library, Result};

/// A sentence a summary refers to. It holds a copy of the sentence, so it survives a new
/// transcription of the meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Citation {
    /// The number used in the summary's links.
    pub n: u32,
    /// Media timeline milliseconds.
    pub start_ms: i64,
    pub speaker: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: SummaryId,
    pub meeting: MeetingId,
    /// Unix milliseconds.
    pub created_at: i64,
    pub provider: String,
    pub model: String,
    pub template_id: String,
    pub template_name: String,
    pub prompt_version: u32,
    pub language: String,
    /// Markdown; citations are links to `tmee://cite/<n>`.
    pub body: String,
    pub citations: Vec<Citation>,
}

const COLS: &str =
    "id, meeting_id, created_at, provider, model, template_id, template_name, prompt_version, language, body, citations";

fn row_summary(r: &Row) -> rusqlite::Result<Summary> {
    let citations: String = r.get(10)?;
    Ok(Summary {
        id: SummaryId(r.get(0)?),
        meeting: MeetingId(r.get(1)?),
        created_at: r.get(2)?,
        provider: r.get(3)?,
        model: r.get(4)?,
        template_id: r.get(5)?,
        template_name: r.get(6)?,
        prompt_version: r.get(7)?,
        language: r.get(8)?,
        body: r.get(9)?,
        citations: serde_json::from_str(&citations)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, e.into()))?,
    })
}

fn query(conn: &Connection, id: &MeetingId) -> Result<Vec<Summary>> {
    let mut st = conn.prepare(&format!("SELECT {COLS} FROM summaries WHERE meeting_id = ?1 ORDER BY created_at DESC, rowid DESC"))?;
    let rows = st.query_map(params![id.0], row_summary)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[derive(Serialize)]
struct SummaryFile<'a> {
    summaries: &'a [Summary],
}

impl Library {
    /// Stores the summary in place of the meeting's earlier one with the same template and
    /// rewrites `<meeting_dir>/summary.json`. On an error nothing changed.
    pub fn save_summary(&self, s: &Summary) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM summaries WHERE meeting_id = ?1 AND template_id = ?2", params![s.meeting.0, s.template_id])?;
        tx.execute(
            &format!("INSERT INTO summaries ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"),
            params![
                s.id.0,
                s.meeting.0,
                s.created_at,
                s.provider,
                s.model,
                s.template_id,
                s.template_name,
                s.prompt_version,
                s.language,
                s.body,
                serde_json::to_string(&s.citations)?,
            ],
        )?;
        let bytes = serde_json::to_vec_pretty(&SummaryFile { summaries: &query(&tx, &s.meeting)? })?;
        let dir = self.meeting_dir(&s.meeting);
        let tmp = dir.join("summary.json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, dir.join("summary.json"))?;
        tx.commit()?;
        Ok(())
    }

    /// The meeting's summaries, newest first.
    pub fn summaries(&self, id: &MeetingId) -> Result<Vec<Summary>> {
        query(&self.conn(), id)
    }
}
