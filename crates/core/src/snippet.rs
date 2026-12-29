//! Snippets: small pieces of SQL the editor inserts for `/name`.

/// A named piece of SQL. `$0` in `sql` marks where the cursor lands after it is
/// inserted (else at its end).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snippet {
    pub id: String,
    /// What follows `/` in the editor: see [`valid_name`].
    pub name: String,
    /// What it is for: shown where snippets are listed, never inserted.
    pub description: String,
    pub sql: String,
    /// Database the snippet belongs to; `None` offers it for every database.
    pub database_id: Option<String>,
}

/// The cursor marker in a snippet's SQL.
pub const CURSOR: &str = "$0";

/// Longest name a snippet may have.
pub const MAX_NAME: usize = 64;

/// A character a snippet's name may hold.
pub fn is_name_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'
}

/// Whether `name` can name a snippet: lowercase ASCII letters, digits, `-` and
/// `_`, at most [`MAX_NAME`] of them.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && name.chars().all(is_name_char)
}

/// The snippets offered for a database (`None`: no database) out of `all`: its
/// own and the global ones, by name. A database's own snippet hides a global one
/// of the same name.
pub fn for_database(all: &[Snippet], db_id: Option<&str>) -> Vec<Snippet> {
    let mut offered: Vec<Snippet> = all
        .iter()
        .filter(|s| s.database_id.is_none() || s.database_id.as_deref() == db_id)
        .cloned()
        .collect();
    offered.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.database_id.is_none().cmp(&b.database_id.is_none()))
    });
    offered.dedup_by(|later, first| later.name == first.name);
    offered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offered_per_database() {
        let s = |id: &str, name: &str, db: Option<&str>| Snippet {
            id: id.into(),
            name: name.into(),
            database_id: db.map(Into::into),
            ..Snippet::default()
        };
        let all = [
            s("1", "top", None),
            s("2", "top", Some("pg")),
            s("3", "alpha", Some("pg")),
            s("4", "beta", Some("mysql")),
        ];
        let ids = |db: Option<&str>| -> Vec<String> {
            for_database(&all, db).into_iter().map(|s| s.id).collect()
        };
        assert_eq!(ids(Some("pg")), ["3", "2"]);
        assert_eq!(ids(Some("mysql")), ["4", "1"]);
        assert_eq!(ids(None), ["1"]);
    }

    #[test]
    fn names() {
        assert!(valid_name("my-first_snippet2"));
        for bad in ["", "Upper", "with space", "dot.ted", "ümlaut", "/slash"] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_name(&"a".repeat(MAX_NAME)));
        assert!(!valid_name(&"a".repeat(MAX_NAME + 1)));
    }
}
