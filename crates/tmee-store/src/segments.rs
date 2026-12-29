use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use tmee_model::live::{Segment, SegmentId};
use tmee_model::{MeetingId, TrackKind};

use crate::voiceprints::{self, Voiceprint};
use crate::{Error, Library, Result};

const COLS: &str = "id, meeting_id, track, start_ms, end_ms, text, translation, cluster, speaker";

fn row_segment(r: &Row) -> rusqlite::Result<Segment> {
    let track: String = r.get(2)?;
    Ok(Segment {
        speaker: match r.get(7)? {
            Some(cluster) => Some(tmee_model::live::Speaker { cluster, name: r.get(8)? }),
            None => None,
        },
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
        "INSERT INTO segments (id, meeting_id, track, start_ms, end_ms, text, translation, cluster, speaker)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![s.id.0, s.meeting.0, s.track.as_str(), s.start_ms, s.end_ms, s.text, s.translation, s.speaker.as_ref().map(|v| v.cluster), s.speaker.as_ref().map(|v| &v.name)],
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

    /// Takes a line out of the transcript; nothing happens when it is not there.
    pub fn remove_segment(&self, id: &SegmentId) -> Result<()> {
        self.conn().execute("DELETE FROM segments WHERE id = ?1", params![id.0])?;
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
        voiceprints::prune(&tx, id)?;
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

impl Library {
    pub fn has_previous(&self, id: &MeetingId) -> Result<bool> {
        Ok(self
            .conn()
            .query_row("SELECT EXISTS(SELECT 1 FROM previous_transcripts WHERE meeting_id=?1)", [&id.0], |r| {
                r.get(0)
            })?)
    }

    /// Compare-and-swap after slow local inference. Never overwrite intervening edits. The
    /// speakers that stay keep what they sound like.
    pub fn save_review(&self, id: &MeetingId, before: &[Segment], after: &[Segment]) -> Result<()> {
        self.swap(id, before, after, None)
    }

    /// As `save_review`, for a transcript whose speakers were told apart anew: `prints` is what
    /// they sound like.
    pub fn save_speakers(&self, id: &MeetingId, before: &[Segment], after: &[Segment], prints: &[Voiceprint]) -> Result<()> {
        self.swap(id, before, after, Some(prints))
    }

    /// `prints`: the voiceprints that belong to `after`; `None` keeps the ones there are.
    fn swap(&self, id: &MeetingId, before: &[Segment], after: &[Segment], prints: Option<&[Voiceprint]>) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if after.is_empty() {
            return Err(Error::Refused("The new transcript is empty, so the current one was kept."));
        }
        if after.iter().any(|s| &s.meeting != id) {
            return Err(Error::Forbidden("a line belongs to another meeting"));
        }
        if query(&tx, id)? != before {
            return Err(Error::Refused("Transcript changed. Please try again."));
        }
        if !before.is_empty() {
            tx.execute(
                "INSERT OR REPLACE INTO previous_transcripts (meeting_id, body, voiceprints) VALUES (?1,?2,?3)",
                params![id.0, serde_json::to_string(before)?, serde_json::to_string(&voiceprints::get(&tx, id)?)?],
            )?;
        }
        tx.execute("DELETE FROM segments WHERE meeting_id=?1", [&id.0])?;
        for line in after {
            insert(&tx, line)?;
        }
        if let Some(prints) = prints {
            voiceprints::set(&tx, id, prints)?;
        }
        voiceprints::prune(&tx, id)?;
        tx.commit()?;
        drop(conn);
        self.write_transcript_json(id)
    }

    pub fn restore_previous(&self, id: &MeetingId) -> Result<()> {
        let current = self.segments(id)?;
        let previous: Option<(String, Option<String>)> = self
            .conn()
            .query_row("SELECT body, voiceprints FROM previous_transcripts WHERE meeting_id=?1", [&id.0], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((body, prints)) = previous else {
            return Err(Error::Refused("There is no earlier transcript to restore."));
        };
        let previous: Vec<Segment> = serde_json::from_str(&body)?;
        // Kept by an earlier version of Tmee: nothing is known about its voices.
        let prints: Vec<Voiceprint> = prints.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        self.swap(id, &current, &previous, Some(&prints))
    }
}
