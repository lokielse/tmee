use rusqlite::{Connection, Row, params};
use serde::Serialize;
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{MeetingId, TrackKind};

use crate::{Error, Library, Result};

const COLS: &str = "id, meeting_id, track, start_ms, end_ms, text, translation";

fn row_segment(r: &Row) -> rusqlite::Result<Segment> {
    let track: String = r.get(2)?;
    Ok(Segment {
        id: SegmentId(r.get(0)?),
        meeting: MeetingId(r.get(1)?),
        track: track.parse::<TrackKind>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, e.into())
        })?,
        start_ms: r.get(3)?,
        end_ms: r.get(4)?,
        text: r.get(5)?,
        translation: r.get(6)?,
    })
}

fn insert(conn: &Connection, s: &Segment) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO segments (id, meeting_id, track, start_ms, end_ms, text, translation)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![s.id.0, s.meeting.0, s.track.as_str(), s.start_ms, s.end_ms, s.text, s.translation],
    )
}

fn query(conn: &Connection, id: &MeetingId) -> Result<Vec<Segment>> {
    let mut st =
        conn.prepare(&format!("SELECT {COLS} FROM segments WHERE meeting_id = ?1 ORDER BY start_ms, track, rowid"))?;
    let rows = st.query_map(params![id.0], row_segment)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[derive(Serialize)]
struct TranscriptFile<'a> {
    language: &'a Option<String>,
    translate_to: &'a Option<String>,
    segments: &'a [Segment],
}

impl Library {
    pub fn add_segment(&self, s: &Segment) -> Result<()> {
        insert(&self.conn(), s)?;
        Ok(())
    }

    pub fn set_translation(&self, id: &SegmentId, text: &str) -> Result<()> {
        let n = self.conn().execute("UPDATE segments SET translation = ?2 WHERE id = ?1", params![id.0, text])?;
        if n == 0 {
            return Err(Error::NotFound(format!("segment {id}")));
        }
        Ok(())
    }

    /// Ordered by start time, then track.
    pub fn segments(&self, id: &MeetingId) -> Result<Vec<Segment>> {
        query(&self.conn(), id)
    }

    /// Replaces all segments of the meeting in one transaction.
    pub fn replace_segments(&self, id: &MeetingId, segs: &[Segment]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM segments WHERE meeting_id = ?1", params![id.0])?;
        for s in segs {
            insert(&tx, s)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Writes `<meeting_dir>/transcript.json` from the database (temp file, then rename).
    pub fn write_transcript_json(&self, id: &MeetingId) -> Result<()> {
        let conn = self.conn();
        let m = crate::meetings::get_meeting(&conn, id)?;
        let segments = query(&conn, id)?;
        let bytes = serde_json::to_vec_pretty(&TranscriptFile {
            language: &m.language,
            translate_to: &m.translate_to,
            segments: &segments,
        })?;
        let dir = self.meeting_dir(id);
        let tmp = dir.join("transcript.json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, dir.join("transcript.json"))?;
        Ok(())
    }
}
