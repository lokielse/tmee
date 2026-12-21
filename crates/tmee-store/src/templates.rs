use rusqlite::params;
use tmee_model::TemplateId;

use crate::schema::now_ms;
use crate::{Error, Library, Result};

/// A summary template the user wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub id: TemplateId,
    pub name: String,
    pub instructions: String,
}

impl Library {
    /// The user's own templates, by name.
    pub fn templates(&self) -> Result<Vec<Template>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT id, name, instructions FROM templates ORDER BY name COLLATE NOCASE, id")?;
        let rows = st.query_map([], |r| Ok(Template { id: TemplateId(r.get(0)?), name: r.get(1)?, instructions: r.get(2)? }))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Adds the template, or updates the one with its id.
    pub fn save_template(&self, t: &Template) -> Result<()> {
        self.conn().execute(
            "INSERT INTO templates (id, name, instructions, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, instructions = excluded.instructions",
            params![t.id.0, t.name, t.instructions, now_ms()],
        )?;
        Ok(())
    }

    /// Folders using it go back to the built-in template; summaries made with it stay.
    pub fn delete_template(&self, id: &TemplateId) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("UPDATE folders SET template_id = NULL WHERE template_id = ?1", params![id.0])?;
        if tx.execute("DELETE FROM templates WHERE id = ?1", params![id.0])? == 0 {
            return Err(Error::NotFound(format!("template {id}")));
        }
        tx.commit()?;
        Ok(())
    }
}
