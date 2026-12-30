use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use tmee_model::{AudioPreset, FolderId, MeetingId, MeetingStatus, TrackKind, VideoTargetKind};

use crate::{Error, Library, Result};

#[derive(Debug, Clone)]
pub struct NewMeeting {
    pub folder: FolderId,
    pub title: String,
    /// Unix milliseconds.
    pub started_at: i64,
    pub audio_preset: AudioPreset,
    pub video: Option<VideoTargetKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meeting {
    pub id: MeetingId,
    pub folder: FolderId,
    pub title: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_ms: Option<u64>,
    pub status: MeetingStatus,
    pub audio_preset: AudioPreset,
    pub has_video: bool,
    /// Spoken language of the meeting (BCP 47), once known.
    pub language: Option<String>,
    pub translate_to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRecord {
    pub kind: TrackKind,
    pub file_name: String,
    pub start_offset_ms: i64,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Serialize)]
struct MeetingFile<'a> {
    meeting: &'a Meeting,
    tracks: &'a [TrackRecord],
}

const MEETING_COLS: &str =
    "id, folder_id, title, started_at, ended_at, duration_ms, status, audio_preset, video, language, translate_to";

fn bad<E: std::fmt::Display>(e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.to_string().into())
}

fn row_meeting(r: &Row) -> rusqlite::Result<Meeting> {
    Ok(Meeting {
        id: MeetingId(r.get(0)?),
        folder: FolderId(r.get(1)?),
        title: r.get(2)?,
        started_at: r.get(3)?,
        ended_at: r.get(4)?,
        duration_ms: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
        status: r.get::<_, String>(6)?.parse().map_err(bad)?,
        audio_preset: r.get::<_, String>(7)?.parse().map_err(bad)?,
        has_video: r.get::<_, Option<String>>(8)?.is_some(),
        language: r.get(9)?,
        translate_to: r.get(10)?,
    })
}

fn query_meetings(conn: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Vec<Meeting>> {
    let mut st = conn.prepare(sql)?;
    let rows = st.query_map(p, row_meeting)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn query_tracks(conn: &Connection, id: &MeetingId) -> Result<Vec<TrackRecord>> {
    let mut st = conn.prepare(
        "SELECT kind, file_name, start_offset_ms, sample_rate, channels FROM tracks WHERE meeting_id = ?1 ORDER BY rowid",
    )?;
    let rows = st.query_map(params![id.0], |r| {
        Ok(TrackRecord {
            kind: r.get::<_, String>(0)?.parse().map_err(bad)?,
            file_name: r.get(1)?,
            start_offset_ms: r.get(2)?,
            sample_rate: r.get(3)?,
            channels: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub(crate) fn get_meeting(conn: &Connection, id: &MeetingId) -> Result<Meeting> {
    conn.query_row(&format!("SELECT {MEETING_COLS} FROM meetings WHERE id = ?1"), params![id.0], row_meeting)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("meeting {id}")))
}

impl Library {
    pub fn meeting_dir(&self, id: &MeetingId) -> PathBuf {
        self.media_root().join(crate::relocate::MEETINGS).join(&id.0)
    }

    pub fn create_meeting(&self, m: NewMeeting) -> Result<Meeting> {
        let id = MeetingId::new();
        self.conn().execute(
            "INSERT INTO meetings (id, folder_id, title, started_at, status, audio_preset, video)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id.0,
                m.folder.0,
                m.title,
                m.started_at,
                MeetingStatus::Recording.as_str(),
                m.audio_preset.as_str(),
                m.video.map(|v| v.as_str()),
            ],
        )?;
        let created = std::fs::create_dir_all(self.meeting_dir(&id))
            .map_err(Error::from)
            .and_then(|_| self.write_meeting_json(&id));
        if let Err(e) = created {
            // Do not leave a row without a directory behind.
            let _ = self.conn().execute("DELETE FROM meetings WHERE id = ?1", params![id.0]);
            return Err(e);
        }
        self.meeting(&id)
    }

    pub fn meeting(&self, id: &MeetingId) -> Result<Meeting> {
        get_meeting(&self.conn(), id)
    }

    pub fn add_track(&self, id: &MeetingId, t: TrackRecord) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO tracks (meeting_id, kind, file_name, start_offset_ms, sample_rate, channels)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id.0, t.kind.as_str(), t.file_name, t.start_offset_ms, t.sample_rate, t.channels],
        )?;
        self.write_json_locked(&conn, id)
    }

    /// Points a registered track at another file in the meeting directory (e.g. `mic.caf` →
    /// `mic.m4a` after encoding). `NotFound` if the meeting has no track of that kind.
    ///
    /// Committed only after `meeting.json` was rewritten: on any error neither changed, so the
    /// caller can trust that the record still points at the old file.
    pub fn update_track_file(&self, id: &MeetingId, kind: TrackKind, file_name: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE tracks SET file_name = ?3 WHERE meeting_id = ?1 AND kind = ?2",
            params![id.0, kind.as_str(), file_name],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("{} track of meeting {id}", kind.as_str())));
        }
        self.write_json_locked(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    /// Unregisters the meeting's track of `kind` (its file is left alone). `NotFound` if there is none.
    pub fn remove_track(&self, id: &MeetingId, kind: TrackKind) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute("DELETE FROM tracks WHERE meeting_id = ?1 AND kind = ?2", params![id.0, kind.as_str()])?;
        if n == 0 {
            return Err(Error::NotFound(format!("{} track of meeting {id}", kind.as_str())));
        }
        self.write_json_locked(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn tracks(&self, id: &MeetingId) -> Result<Vec<TrackRecord>> {
        query_tracks(&self.conn(), id)
    }

    pub fn set_status(&self, id: &MeetingId, s: MeetingStatus) -> Result<()> {
        self.update(id, "UPDATE meetings SET status = ?2 WHERE id = ?1", params![id.0, s.as_str()])
    }

    pub fn finish_meeting(&self, id: &MeetingId, ended_at: i64, duration_ms: u64) -> Result<()> {
        self.update(
            id,
            "UPDATE meetings SET ended_at = ?2, duration_ms = ?3 WHERE id = ?1",
            params![id.0, ended_at, duration_ms as i64],
        )
    }

    pub fn rename_meeting(&self, id: &MeetingId, title: &str) -> Result<()> {
        self.update(id, "UPDATE meetings SET title = ?2 WHERE id = ?1", params![id.0, title])
    }

    /// Marks the meeting as having no video (e.g. the video source failed to start).
    pub fn clear_video(&self, id: &MeetingId) -> Result<()> {
        self.update(id, "UPDATE meetings SET video = NULL WHERE id = ?1", params![id.0])
    }

    pub fn move_meeting(&self, id: &MeetingId, folder: &FolderId) -> Result<()> {
        self.update(id, "UPDATE meetings SET folder_id = ?2 WHERE id = ?1", params![id.0, folder.0])
    }

    /// Removes the rows and the meeting directory.
    ///
    /// The row delete runs in a transaction that is committed only after the
    /// directory is gone: if removing the directory fails, the meeting stays
    /// listed and the call can be retried.
    pub fn delete_meeting(&self, id: &MeetingId) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if tx.execute("DELETE FROM meetings WHERE id = ?1", params![id.0])? == 0 {
            return Err(Error::NotFound(format!("meeting {id}")));
        }
        match std::fs::remove_dir_all(self.meeting_dir(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        tx.commit()?;
        Ok(())
    }

    /// Newest first. `None` lists every folder.
    pub fn list_meetings(&self, folder: Option<&FolderId>) -> Result<Vec<Meeting>> {
        let conn = self.conn();
        match folder {
            Some(f) => query_meetings(
                &conn,
                &format!("SELECT {MEETING_COLS} FROM meetings WHERE folder_id = ?1 ORDER BY started_at DESC, id DESC"),
                params![f.0],
            ),
            None => query_meetings(
                &conn,
                &format!("SELECT {MEETING_COLS} FROM meetings ORDER BY started_at DESC, id DESC"),
                [],
            ),
        }
    }

    /// The folder's meetings that are saved and have a transcript, newest first.
    pub fn transcribed_meetings(&self, folder: &FolderId) -> Result<Vec<Meeting>> {
        query_meetings(
            &self.conn(),
            &format!(
                "SELECT {MEETING_COLS} FROM meetings WHERE folder_id = ?1 AND status NOT IN (?2, ?3)
                 AND EXISTS (SELECT 1 FROM segments WHERE meeting_id = meetings.id) ORDER BY started_at DESC, id DESC"
            ),
            params![folder.0, MeetingStatus::Recording.as_str(), MeetingStatus::Finalizing.as_str()],
        )
    }

    pub fn meetings_with_status(&self, s: MeetingStatus) -> Result<Vec<Meeting>> {
        query_meetings(
            &self.conn(),
            &format!("SELECT {MEETING_COLS} FROM meetings WHERE status = ?1 ORDER BY started_at DESC, id DESC"),
            params![s.as_str()],
        )
    }

    pub fn set_meeting_languages(&self, id: &MeetingId, language: &str, translate_to: Option<&str>) -> Result<()> {
        self.update(
            id,
            "UPDATE meetings SET language = ?2, translate_to = ?3 WHERE id = ?1",
            params![id.0, language, translate_to],
        )
    }

    fn update(&self, id: &MeetingId, sql: &str, p: impl rusqlite::Params) -> Result<()> {
        let conn = self.conn();
        if conn.execute(sql, p)? == 0 {
            return Err(Error::NotFound(format!("meeting {id}")));
        }
        self.write_json_locked(&conn, id)
    }

    /// Rewrites `<meeting_dir>/meeting.json` from the database (atomic replace).
    pub(crate) fn write_meeting_json(&self, id: &MeetingId) -> Result<()> {
        let conn = self.conn();
        self.write_json_locked(&conn, id)
    }

    /// Reads, serializes and writes while the caller holds the connection lock,
    /// so concurrent mutations cannot interleave and leave a stale file.
    fn write_json_locked(&self, conn: &Connection, id: &MeetingId) -> Result<()> {
        let meeting = get_meeting(conn, id)?;
        let tracks = query_tracks(conn, id)?;
        let dir = self.meeting_dir(id);
        let bytes = serde_json::to_vec_pretty(&MeetingFile { meeting: &meeting, tracks: &tracks })?;
        let tmp = dir.join("meeting.json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, dir.join("meeting.json"))?;
        Ok(())
    }
}
