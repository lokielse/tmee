use crate::{Error, Library, Result};
use tmee_model::MeetingId;

/// How many names `recent_speakers` gives at most.
const RECENT: usize = 8;

#[derive(Debug, Clone)]
pub struct Hit {
    pub meeting: MeetingId,
    pub title: String,
    pub start_ms: i64,
    pub excerpt: String,
}

impl Library {
    /// Literal substrings, including punctuation. Trigrams need at least three characters.
    pub fn search(&self, query: &str) -> Result<Vec<Hit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let (filter, term) = if q.chars().count() < 3 {
            (
                "instr(lower(s.text),lower(?1)) OR instr(lower(s.translation),lower(?1))",
                q.to_owned(),
            )
        } else {
            (
                "s.rowid IN (SELECT rowid FROM transcript_index WHERE transcript_index MATCH ?1)",
                format!("\"{}\"", q.replace('"', "\"\"")),
            )
        };
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT m.id,m.title,s.start_ms,s.text,s.translation FROM segments s JOIN meetings m ON s.meeting_id=m.id
             WHERE {filter} ORDER BY m.started_at DESC,s.start_ms LIMIT 100"
        ))?;
        let needle = q.to_lowercase();
        let hits = stmt.query_map([term], |row| {
            let text: String = row.get(3)?;
            let line = if text.to_lowercase().contains(&needle) {
                text
            } else {
                row.get::<_, Option<String>>(4)?.unwrap_or(text)
            };
            let lower = line.to_lowercase();
            let start = lower.find(&needle).map_or(0, |i| lower[..i].chars().count().saturating_sub(24));
            let mut excerpt: String = line.chars().skip(start).take(150).collect();
            if start > 0 {
                excerpt.insert(0, '…');
            }
            Ok(Hit {
                meeting: MeetingId(row.get(0)?),
                title: row.get(1)?,
                start_ms: row.get(2)?,
                excerpt,
            })
        })?;
        Ok(hits.collect::<rusqlite::Result<_>>()?)
    }

    pub fn rename_speaker(&self, id: &MeetingId, cluster: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
            return Err(Error::Refused("Use a name of 1–60 characters on one line."));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if tx.execute("UPDATE segments SET speaker=?3 WHERE meeting_id=?1 AND cluster=?2", rusqlite::params![id.0, cluster, name])? == 0 {
            return Err(Error::NotFound("speaker".into()));
        }
        // From now on this is what somebody of that name sounds like.
        tx.execute("UPDATE voiceprints SET name=?3 WHERE meeting_id=?1 AND cluster=?2", rusqlite::params![id.0, cluster, name])?;
        tx.commit()?;
        drop(conn);
        self.write_transcript_json(id)
    }

    /// The last names that speakers were given, those of the newest meetings first. `defaults`:
    /// what a speaker is called before anybody names them, with `{number}` for their number. One
    /// for each language Tmee speaks, because a transcript keeps that name in the language of
    /// the day.
    pub fn recent_speakers(&self, defaults: &[&str]) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT speaker, cluster FROM segments JOIN meetings m ON m.id=meeting_id
            WHERE speaker IS NOT NULL AND cluster IS NOT NULL GROUP BY speaker, cluster ORDER BY max(m.started_at) DESC, speaker",
        )?;
        let mut names: Vec<String> = Vec::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (name, cluster) = row?;
            let number = cluster.to_string();
            if defaults.iter().any(|d| d.replace("{number}", &number) == name) || names.contains(&name) {
                continue;
            }
            names.push(name);
            if names.len() == RECENT {
                break;
            }
        }
        Ok(names)
    }
}
