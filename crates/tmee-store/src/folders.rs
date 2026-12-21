use rusqlite::params;
use serde::{Deserialize, Serialize};
use tmee_model::{FolderId, MeetingId};

use crate::schema::now_ms;
use crate::{Error, Library, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: FolderId,
    pub name: String,
    /// Unix milliseconds.
    pub created_at: i64,
}

impl Library {
    pub fn create_folder(&self, name: &str) -> Result<FolderId> {
        let id = FolderId::new();
        self.conn().execute(
            "INSERT INTO folders (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![id.0, name, now_ms()],
        )?;
        Ok(id)
    }

    pub fn rename_folder(&self, id: &FolderId, name: &str) -> Result<()> {
        if *id == self.inbox {
            return Err(Error::Forbidden("the Inbox cannot be renamed"));
        }
        let n = self.conn().execute("UPDATE folders SET name = ?2 WHERE id = ?1", params![id.0, name])?;
        if n == 0 {
            return Err(Error::NotFound(format!("folder {id}")));
        }
        Ok(())
    }

    /// Deletes the folder; its meetings move to the Inbox.
    pub fn delete_folder(&self, id: &FolderId) -> Result<()> {
        if *id == self.inbox {
            return Err(Error::Forbidden("the Inbox cannot be deleted"));
        }
        let moved: Vec<MeetingId> = {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let moved = {
                let mut st = tx.prepare("SELECT id FROM meetings WHERE folder_id = ?1")?;
                st.query_map(params![id.0], |r| r.get::<_, String>(0).map(MeetingId))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            tx.execute("UPDATE meetings SET folder_id = ?2 WHERE folder_id = ?1", params![id.0, self.inbox.0])?;
            if tx.execute("DELETE FROM folders WHERE id = ?1", params![id.0])? == 0 {
                return Err(Error::NotFound(format!("folder {id}")));
            }
            tx.commit()?;
            moved
        };
        for m in &moved {
            self.write_meeting_json(m)?;
        }
        Ok(())
    }

    /// Inbox first, then by name.
    pub fn list_folders(&self) -> Result<Vec<Folder>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT id, name, created_at FROM folders ORDER BY is_inbox DESC, name COLLATE NOCASE, id")?;
        let rows = st.query_map([], |r| Ok(Folder { id: FolderId(r.get(0)?), name: r.get(1)?, created_at: r.get(2)? }))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}
