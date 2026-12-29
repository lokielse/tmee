//! What the speakers of a meeting sound like, so that someone who was named in one meeting can be
//! suggested in another. A voiceprint belongs to a speaker that the meeting's transcript has: it
//! is made when the speakers are told apart, kept and put back with the transcript, and gone with
//! the meeting.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use tmee_model::MeetingId;

use crate::{Library, Result};

/// How many named voices are compared with: the ones of the newest meetings.
const KNOWN: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Voiceprint {
    /// The speaker's number in the meeting.
    pub cluster: i64,
    /// The name the user gave the speaker; `None` until they did.
    pub name: Option<String>,
    /// The model `embedding` is from: only voiceprints of one model can be compared.
    pub model: String,
    pub embedding: Vec<f32>,
}

/// A speaker of a meeting whom the user named.
#[derive(Debug, Clone, PartialEq)]
pub struct KnownVoice {
    pub name: String,
    pub model: String,
    pub embedding: Vec<f32>,
}

/// 32-bit floats, little-endian.
fn bytes(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

fn row_print(r: &Row) -> rusqlite::Result<Voiceprint> {
    let embedding: Vec<u8> = r.get(3)?;
    Ok(Voiceprint { cluster: r.get(0)?, name: r.get(1)?, model: r.get(2)?, embedding: floats(&embedding) })
}

pub(crate) fn get(conn: &Connection, id: &MeetingId) -> Result<Vec<Voiceprint>> {
    let mut st = conn.prepare("SELECT cluster, name, model, embedding FROM voiceprints WHERE meeting_id = ?1 ORDER BY cluster")?;
    let rows = st.query_map(params![id.0], row_print)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Replaces the meeting's voiceprints. Call `prune` after the transcript is in place.
pub(crate) fn set(conn: &Connection, id: &MeetingId, prints: &[Voiceprint]) -> Result<()> {
    conn.execute("DELETE FROM voiceprints WHERE meeting_id = ?1", params![id.0])?;
    for p in prints {
        conn.execute(
            "INSERT OR REPLACE INTO voiceprints (meeting_id, cluster, name, model, embedding) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id.0, p.cluster, p.name, p.model, bytes(&p.embedding)],
        )?;
    }
    Ok(())
}

/// Forgets the voices of speakers that the meeting's transcript no longer has.
pub(crate) fn prune(conn: &Connection, id: &MeetingId) -> Result<()> {
    conn.execute(
        "DELETE FROM voiceprints WHERE meeting_id = ?1
         AND cluster NOT IN (SELECT cluster FROM segments WHERE meeting_id = ?1 AND cluster IS NOT NULL)",
        params![id.0],
    )?;
    Ok(())
}

impl Library {
    /// What the meeting's speakers sound like, by their number. Empty for a meeting whose
    /// speakers were told apart by an earlier version of Tmee, or not at all.
    pub fn voiceprints(&self, id: &MeetingId) -> Result<Vec<Voiceprint>> {
        get(&self.conn(), id)
    }

    /// The speakers of every other meeting whom the user named, those of the newest meetings first.
    pub fn known_voices(&self, except: &MeetingId) -> Result<Vec<KnownVoice>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT v.name, v.model, v.embedding FROM voiceprints v JOIN meetings m ON m.id = v.meeting_id
             WHERE v.name IS NOT NULL AND v.meeting_id != ?1 ORDER BY m.started_at DESC, m.id DESC, v.cluster LIMIT ?2",
        )?;
        let rows = st.query_map(params![except.0, KNOWN as i64], |r| {
            let embedding: Vec<u8> = r.get(2)?;
            Ok(KnownVoice { name: r.get(0)?, model: r.get(1)?, embedding: floats(&embedding) })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_embedding_is_stored_as_it_is() {
        let v = [0.0, -1.5, f32::MIN_POSITIVE, 3.25e-7, 1.0];
        assert_eq!(floats(&bytes(&v)), v);
        assert_eq!(bytes(&[1.0]), [0, 0, 0x80, 0x3f]);
        assert!(floats(&[1, 2, 3]).is_empty(), "a cut value is none");
    }
}
