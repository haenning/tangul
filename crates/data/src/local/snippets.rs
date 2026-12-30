//! Snippets: name, description, SQL, database. Inserted in the editor by `/name`.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension as _, params};
use tangul_core::snippet::{Snippet, valid_name};

use super::Local;

/// The snippet every install starts with, explaining the feature. Created once
/// (a migration), so deleting it is for good.
pub(super) const FIRST: &str = "INSERT INTO snippets (id, name, description, sql)
    VALUES ('my-first-snippet', 'my-first-snippet', 'How snippets work',
    '-- my-first-snippet: type /my-first-snippet in the editor to insert this.
-- Save your own: select SQL, then \"Save as Snippet…\".
-- $0 marks where the cursor lands after inserting.
SELECT $0');";

/// The first snippet's explanation out of its SQL, into its description (which is
/// never inserted), unless it was edited.
pub(super) const FIRST_DESCRIBED: &str = "UPDATE snippets
    SET sql = 'SELECT $0', description = 'How snippets work: type / and a name in the editor to insert its SQL.
Save your own: select SQL, then Edit → Save as Snippet….
$0 in the SQL marks where the cursor lands. This description is never inserted.'
    WHERE id = 'my-first-snippet' AND description = 'How snippets work'
      AND sql LIKE '-- my-first-snippet: type /my-first-snippet %SELECT $0';";

impl Local {
    /// Every snippet, of every database, by name.
    pub fn snippets(&self) -> Vec<Snippet> {
        self.query_snippets(
            "SELECT id, name, description, sql, database_id FROM snippets ORDER BY name",
            [],
        )
    }

    pub fn snippet(&self, id: &str) -> Option<Snippet> {
        self.query_snippets(
            "SELECT id, name, description, sql, database_id FROM snippets WHERE id = ?1",
            params![id],
        )
        .pop()
    }

    fn query_snippets(&self, sql: &str, params: impl rusqlite::Params) -> Vec<Snippet> {
        let result = self.conn.prepare_cached(sql).and_then(|mut stmt| {
            stmt.query_map(params, |r| {
                Ok(Snippet {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    sql: r.get(3)?,
                    database_id: r.get(4)?,
                })
            })?
            .collect()
        });
        result.unwrap_or_else(|e| {
            eprintln!("snippet query failed: {e}");
            Vec::new()
        })
    }

    /// Another snippet's id with this name in the same place (the database, or
    /// every database): saving under it would clash.
    pub fn snippet_named(&self, name: &str, db_id: Option<&str>, except: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT id FROM snippets
                 WHERE name = ?1 AND database_id IS ?2 AND id <> ?3",
                params![name, db_id, except],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Inserts or replaces a snippet (matched by id). The name must be valid and
    /// not taken in the same place.
    pub fn upsert_snippet(&self, s: &Snippet) -> Result<()> {
        if !valid_name(&s.name) {
            bail!("invalid snippet name {:?}", s.name);
        }
        self.conn.execute(
            "INSERT INTO snippets (id, name, description, sql, database_id)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (id) DO UPDATE SET name = ?2, description = ?3, sql = ?4,
               database_id = ?5",
            params![s.id, s.name, s.description, s.sql, s.database_id],
        )?;
        Ok(())
    }

    pub fn delete_snippet(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM snippets WHERE id = ?1", params![id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tangul_core::snippet::for_database;

    fn s(id: &str, name: &str, db: Option<&str>) -> Snippet {
        Snippet {
            id: id.into(),
            name: name.into(),
            description: format!("about {id}"),
            sql: "select $0".into(),
            database_id: db.map(Into::into),
        }
    }

    #[test]
    fn starts_with_the_first_snippet_once() {
        let l = Local::in_memory();
        let first = l.snippet("my-first-snippet").unwrap();
        assert_eq!(first.name, "my-first-snippet");
        assert_eq!(first.database_id, None);
        assert!(first.description.starts_with("How snippets work: "));
        // The explanation isn't inserted.
        assert_eq!(first.sql, "SELECT $0");
        l.delete_snippet("my-first-snippet").unwrap();
        // Migrations don't run again.
        l.migrate().unwrap();
        assert!(l.snippets().is_empty());
    }

    #[test]
    fn an_edited_first_snippet_is_kept() {
        let l = Local::in_memory();
        let mut edited = l.snippet("my-first-snippet").unwrap();
        edited.description = "How snippets work".into();
        edited.sql = "-- mine\nSELECT $0".into();
        l.upsert_snippet(&edited).unwrap();
        l.conn.execute_batch(FIRST_DESCRIBED).unwrap();
        assert_eq!(l.snippet("my-first-snippet"), Some(edited));
    }

    #[test]
    fn scoped_shadowed_and_unique() {
        let l = Local::in_memory();
        l.delete_snippet("my-first-snippet").unwrap();
        l.upsert_snippet(&s("1", "top", None)).unwrap();
        l.upsert_snippet(&s("2", "top", Some("pg"))).unwrap();
        l.upsert_snippet(&s("3", "alpha", Some("pg"))).unwrap();
        l.upsert_snippet(&s("4", "beta", Some("mysql"))).unwrap();
        let ids: Vec<String> = l.snippets().into_iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 4);
        assert_eq!(ids[0], "3");
        assert_eq!(for_database(&l.snippets(), Some("pg")).len(), 2);
        assert_eq!(l.snippet("3"), Some(s("3", "alpha", Some("pg"))));
        // Names clash only in the same place, and not with itself.
        assert_eq!(l.snippet_named("top", None, "x"), Some("1".into()));
        assert_eq!(l.snippet_named("top", None, "1"), None);
        assert_eq!(l.snippet_named("top", Some("pg"), "x"), Some("2".into()));
        assert_eq!(l.snippet_named("alpha", Some("mysql"), "x"), None);
        assert!(l.upsert_snippet(&s("5", "top", Some("pg"))).is_err());
        assert!(l.upsert_snippet(&s("5", "Top", None)).is_err());
        // Updating keeps the id.
        let mut changed = s("3", "gamma", None);
        changed.sql = "select 2".into();
        l.upsert_snippet(&changed).unwrap();
        assert_eq!(l.snippet("3"), Some(changed));
        l.delete_snippet("3").unwrap();
        assert_eq!(l.snippet("3"), None);
    }
}
