//! What tangul knows about the databases, in one place for every reader: the
//! schema of each connected database user and the learned usage and most run
//! queries of each database, and the snippets the editor offers.
//! The app's editor, schema tree and results read it, and so will the assistant's
//! tools; nothing keeps a copy of its own.
//!
//! Thread-safe and cheap to clone (a handle to the same pool), so readers off the
//! UI thread (completion, tools) can hold it.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use tangul_assist::schema::SchemaIndex;
use tangul_assist::usage::Usage;
use tangul_core::snippet::{Snippet, for_database};
use tangul_core::usage::HistoryPattern;
use tangul_core::{ColumnProfile, ConnId};

/// How long a value profile is used before it is sampled again.
pub const PROFILE_TTL: Duration = Duration::from_secs(60 * 60);

/// A column: (schema, table, column), as the catalog spells them.
pub type ColumnRef = (String, String, String);

/// Values of a column, most frequent first.
pub type Values = Arc<Vec<String>>;

/// Handle to the pool.
#[derive(Clone, Default)]
pub struct Knowledge(Arc<RwLock<Pool>>);

#[derive(Default)]
struct Pool {
    /// By database user id: stays the same when the connection is reopened.
    users: HashMap<String, UserKnowledge>,
    /// Learned usage by database id (shared by the database's users).
    usage: HashMap<String, Arc<Usage>>,
    /// The most run queries by database id, most run first.
    history: HashMap<String, Arc<Vec<HistoryPattern>>>,
    /// Value profiles by database user and column, with when they were taken. Only
    /// filled where the user allowed the assistant to read values.
    profiles: HashMap<(String, ColumnRef), (ColumnProfile, Instant)>,
    /// The most common values the server's statistics keep, by database user, with
    /// when they were read (also when none came back). Only filled where the user
    /// allowed the assistant to read values; in memory only, never on disk.
    common_values: HashMap<String, (HashMap<ColumnRef, Vec<String>>, Instant)>,
    /// The editor's quick looks at text columns (frequent values among a few
    /// hundred rows) by database user and column, with when they were taken. Kept
    /// apart from the profiles: the AI never reads them.
    quick_values: HashMap<(String, ColumnRef), (Values, Instant)>,
    /// By database id: how many tables the AI's database user may change or drop
    /// (as the server answered); unknown until checked.
    ai_writable: HashMap<String, u64>,
    /// Every snippet, of every database (as `local.db` has them).
    snippets: Arc<Vec<Snippet>>,
}

/// What is known for one database user.
#[derive(Clone)]
pub struct UserKnowledge {
    pub database: String,
    /// The connection it is open on now.
    pub conn: ConnId,
    pub schema: Arc<SchemaIndex>,
}

impl Knowledge {
    fn read<T>(&self, f: impl FnOnce(&Pool) -> T) -> T {
        f(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn write<T>(&self, f: impl FnOnce(&mut Pool) -> T) -> T {
        f(&mut self.0.write().unwrap_or_else(PoisonError::into_inner))
    }

    /// `user` of `database` is (being) opened as `conn` with `schema`: from the cache
    /// until the server answers, then the server's.
    pub fn set_schema(&self, user: &str, database: &str, conn: ConnId, schema: Arc<SchemaIndex>) {
        self.write(|p| {
            p.users.insert(
                user.to_string(),
                UserKnowledge {
                    database: database.to_string(),
                    conn,
                    schema,
                },
            )
        });
    }

    /// `user`'s connection was opened again as `conn`; what is known stays.
    pub fn set_conn(&self, user: &str, conn: ConnId) {
        self.write(|p| {
            if let Some(u) = p.users.get_mut(user) {
                u.conn = conn;
            }
        });
    }

    pub fn forget_user(&self, user: &str) {
        self.write(|p| {
            p.users.remove(user);
            p.profiles.retain(|(u, _), _| u != user);
            p.common_values.remove(user);
            p.quick_values.retain(|(u, _), _| u != user);
        });
    }

    /// `database` was removed: everything known about it and its users goes.
    pub fn forget_database(&self, database: &str) {
        let users: Vec<String> = self.read(|p| {
            p.users
                .iter()
                .filter(|(_, u)| u.database == database)
                .map(|(id, _)| id.clone())
                .collect()
        });
        for user in users {
            self.forget_user(&user);
        }
        self.write(|p| {
            p.usage.remove(database);
            p.history.remove(database);
            p.ai_writable.remove(database);
        });
    }

    /// How many tables the AI's user of `database` may change or drop, if checked.
    pub fn ai_writable(&self, database: &str) -> Option<u64> {
        self.read(|p| p.ai_writable.get(database).copied())
    }

    pub fn set_ai_writable(&self, database: &str, tables: u64) {
        self.write(|p| p.ai_writable.insert(database.to_string(), tables));
    }

    /// `user`'s profile of `column`, unless it is older than [`PROFILE_TTL`].
    pub fn profile(&self, user: &str, column: &ColumnRef) -> Option<ColumnProfile> {
        self.read(|p| {
            let (profile, at) = p.profiles.get(&(user.to_string(), column.clone()))?;
            (at.elapsed() < PROFILE_TTL).then(|| profile.clone())
        })
    }

    pub fn set_profile(&self, user: &str, column: ColumnRef, profile: ColumnProfile) {
        self.write(|p| {
            p.profiles
                .insert((user.to_string(), column), (profile, Instant::now()))
        });
    }

    /// Whether the server's common values were read for `user` within
    /// [`PROFILE_TTL`] (also when there were none).
    pub fn has_common_values(&self, user: &str) -> bool {
        self.read(|p| {
            p.common_values
                .get(user)
                .is_some_and(|(_, at)| at.elapsed() < PROFILE_TTL)
        })
    }

    pub fn set_common_values(&self, user: &str, values: HashMap<ColumnRef, Vec<String>>) {
        self.write(|p| {
            p.common_values
                .insert(user.to_string(), (values, Instant::now()))
        });
    }

    /// The most frequent values of `user`'s columns: of fresh profiles, else of the
    /// server's statistics while fresh.
    pub fn known_values(&self, user: &str) -> HashMap<ColumnRef, Vec<String>> {
        self.read(|p| {
            let mut out: HashMap<ColumnRef, Vec<String>> = p
                .common_values
                .get(user)
                .filter(|(_, at)| at.elapsed() < PROFILE_TTL)
                .map(|(values, _)| values.clone())
                .unwrap_or_default();
            out.extend(
                p.profiles
                    .iter()
                    .filter(|((u, _), (_, at))| u == user && at.elapsed() < PROFILE_TTL)
                    .map(|((_, c), (profile, _))| {
                        (
                            c.clone(),
                            profile.top.iter().map(|(v, _)| v.clone()).collect(),
                        )
                    }),
            );
            out
        })
    }

    /// The database user connection `conn` is open as.
    pub fn user_of_conn(&self, conn: ConnId) -> Option<String> {
        self.read(|p| {
            p.users
                .iter()
                .find(|(_, u)| u.conn == conn)
                .map(|(id, _)| id.clone())
        })
    }

    /// Whether `user`'s `column` had a quick look within [`PROFILE_TTL`].
    pub fn has_quick_values(&self, user: &str, column: &ColumnRef) -> bool {
        self.read(|p| {
            p.quick_values
                .get(&(user.to_string(), column.clone()))
                .is_some_and(|(_, at)| at.elapsed() < PROFILE_TTL)
        })
    }

    pub fn set_quick_values(&self, user: &str, column: ColumnRef, values: Vec<String>) {
        self.write(|p| {
            p.quick_values.insert(
                (user.to_string(), column),
                (Arc::new(values), Instant::now()),
            )
        });
    }

    /// The fresh quick looks of the user behind connection `conn`.
    pub fn quick_values_for_conn(&self, conn: ConnId) -> Vec<(ColumnRef, Values)> {
        let Some(user) = self.user_of_conn(conn) else {
            return Vec::new();
        };
        self.read(|p| {
            p.quick_values
                .iter()
                .filter(|((u, _), (_, at))| *u == user && at.elapsed() < PROFILE_TTL)
                .map(|((_, c), (values, _))| (c.clone(), values.clone()))
                .collect()
        })
    }

    pub fn user(&self, user: &str) -> Option<UserKnowledge> {
        self.read(|p| p.users.get(user).cloned())
    }

    /// The schema of `user`, if it was opened.
    pub fn schema(&self, user: &str) -> Option<Arc<SchemaIndex>> {
        self.read(|p| p.users.get(user).map(|u| u.schema.clone()))
    }

    /// The schema of `database` as its users last read it: the largest, if several.
    pub fn database_schema(&self, database: &str) -> Option<Arc<SchemaIndex>> {
        self.read(|p| {
            p.users
                .values()
                .filter(|u| u.database == database)
                .max_by_key(|u| u.schema.tables().len())
                .map(|u| u.schema.clone())
        })
    }

    /// The schema and usage behind connection `conn`.
    pub fn for_conn(&self, conn: ConnId) -> Option<(Arc<SchemaIndex>, Arc<Usage>)> {
        self.read(|p| {
            let u = p.users.values().find(|u| u.conn == conn)?;
            let usage = p.usage.get(&u.database).cloned().unwrap_or_default();
            Some((u.schema.clone(), usage))
        })
    }

    /// The most run queries of the database behind connection `conn`.
    pub fn history_for_conn(&self, conn: ConnId) -> Arc<Vec<HistoryPattern>> {
        self.read(|p| {
            p.users
                .values()
                .find(|u| u.conn == conn)
                .and_then(|u| p.history.get(&u.database).cloned())
                .unwrap_or_default()
        })
    }

    pub fn set_history(&self, database: &str, history: Arc<Vec<HistoryPattern>>) {
        self.write(|p| p.history.insert(database.to_string(), history));
    }

    pub fn usage(&self, database: &str) -> Option<Arc<Usage>> {
        self.read(|p| p.usage.get(database).cloned())
    }

    pub fn set_usage(&self, database: &str, usage: Arc<Usage>) {
        self.write(|p| p.usage.insert(database.to_string(), usage));
    }

    /// The snippets offered on connection `conn` (its database's and the global
    /// ones; [`for_database`]).
    pub fn snippets_for_conn(&self, conn: ConnId) -> Vec<Snippet> {
        self.read(|p| {
            let db = p.users.values().find(|u| u.conn == conn)?.database.clone();
            Some(for_database(&p.snippets, Some(&db)))
        })
        .unwrap_or_default()
    }

    /// `local.db`'s snippets changed: all of them.
    pub fn set_snippets(&self, snippets: Vec<Snippet>) {
        self.write(|p| p.snippets = Arc::new(snippets));
    }

    /// Every opened database user: (user id, what is known).
    pub fn users(&self) -> Vec<(String, UserKnowledge)> {
        let mut users: Vec<_> = self.read(|p| {
            p.users
                .iter()
                .map(|(id, u)| (id.clone(), u.clone()))
                .collect()
        });
        users.sort_by(|a, b| a.0.cmp(&b.0));
        users
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tangul_assist::dialect::dialect_for;
    use tangul_core::{DriverKind, SchemaInfo, TableInfo, TableKind};

    fn schema(table: &str) -> Arc<SchemaIndex> {
        let info = SchemaInfo {
            tables: vec![TableInfo {
                schema: "public".into(),
                name: table.into(),
                kind: TableKind::Table,
                ..Default::default()
            }],
            ..Default::default()
        };
        Arc::new(SchemaIndex::new(
            info,
            dialect_for(DriverKind::Postgres),
            None,
        ))
    }

    fn tables(s: &SchemaIndex) -> Vec<String> {
        s.tables().iter().map(|t| t.name.clone()).collect()
    }

    #[test]
    fn snippets_per_connection() {
        let k = Knowledge::default();
        let s = |name: &str, db: Option<&str>| Snippet {
            id: name.into(),
            name: name.into(),
            database_id: db.map(Into::into),
            ..Snippet::default()
        };
        k.set_snippets(vec![s("a", Some("pg")), s("b", None), s("c", Some("my"))]);
        k.set_schema("u", "pg", ConnId(1), schema("t"));
        let names = |conn| -> Vec<String> {
            k.snippets_for_conn(conn)
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        assert_eq!(names(ConnId(1)), ["a", "b"]);
        // An unknown connection: none.
        assert!(names(ConnId(2)).is_empty());
    }

    #[test]
    fn one_pool_for_every_handle() {
        let k = Knowledge::default();
        let reader = k.clone();
        k.set_schema("u1", "db1", ConnId(1), schema("users"));
        assert_eq!(tables(&reader.schema("u1").unwrap()), ["users"]);
        // The server's schema replaces the cached one.
        k.set_schema("u1", "db1", ConnId(1), schema("orders"));
        assert_eq!(tables(&reader.schema("u1").unwrap()), ["orders"]);
        assert!(reader.schema("u2").is_none());
    }

    #[test]
    fn a_database_schema_is_its_largest_users() {
        let k = Knowledge::default();
        assert!(k.database_schema("db1").is_none());
        k.set_schema("u1", "db1", ConnId(1), schema("users"));
        let mut two = (*schema("orders")).info().clone();
        two.tables.push(two.tables[0].clone());
        two.tables[1].name = "items".into();
        let two = Arc::new(SchemaIndex::new(
            two,
            dialect_for(DriverKind::Postgres),
            None,
        ));
        k.set_schema("u2", "db1", ConnId(2), two);
        k.set_schema("u3", "db2", ConnId(3), schema("other"));
        assert_eq!(
            tables(&k.database_schema("db1").unwrap()),
            ["orders", "items"]
        );
    }

    #[test]
    fn a_removed_database_is_forgotten_with_its_users() {
        let k = Knowledge::default();
        for (user, db) in [("u1", "db1"), ("u2", "db1"), ("u3", "db2")] {
            k.set_schema(user, db, ConnId(1), schema("users"));
        }
        for db in ["db1", "db2"] {
            k.set_usage(db, Arc::new(Usage::default()));
            k.set_history(db, Arc::new(Vec::new()));
            k.set_ai_writable(db, 2);
        }
        k.forget_database("db1");
        assert!(k.user("u1").is_none() && k.user("u2").is_none());
        assert!(k.usage("db1").is_none() && k.ai_writable("db1").is_none());
        assert!(k.user("u3").is_some() && k.usage("db2").is_some());
        assert_eq!(k.ai_writable("db2"), Some(2));
    }

    #[test]
    fn a_reopened_connection_keeps_what_is_known() {
        let k = Knowledge::default();
        k.set_schema("u1", "db1", ConnId(1), schema("users"));
        k.set_usage("db1", Arc::new(Usage::default()));
        k.set_conn("u1", ConnId(7));
        assert!(k.for_conn(ConnId(1)).is_none());
        let (s, _) = k.for_conn(ConnId(7)).unwrap();
        assert_eq!(tables(&s), ["users"]);
        assert_eq!(k.user("u1").unwrap().database, "db1");
        // Unknown users are ignored.
        k.set_conn("nobody", ConnId(9));
        assert_eq!(k.users().len(), 1);
        k.forget_user("u1");
        assert!(k.users().is_empty());
    }

    #[test]
    fn profiles_per_user_until_they_expire() {
        let k = Knowledge::default();
        let col = (
            "app".to_string(),
            "orders".to_string(),
            "status".to_string(),
        );
        let profile = ColumnProfile {
            rows: 4,
            top: vec![("paid".into(), 2), ("open".into(), 1)],
            ..Default::default()
        };
        k.set_profile("u1", col.clone(), profile.clone());
        assert_eq!(k.profile("u1", &col), Some(profile));
        assert_eq!(k.profile("u2", &col), None);
        assert_eq!(k.known_values("u1")[&col], ["paid", "open"]);
        assert!(k.known_values("u2").is_empty());
        k.forget_user("u1");
        assert_eq!(k.profile("u1", &col), None);
    }

    #[test]
    fn common_values_per_user_under_the_profiles() {
        let k = Knowledge::default();
        let col = |c: &str| ("app".to_string(), "orders".to_string(), c.to_string());
        assert!(!k.has_common_values("u1"));
        k.set_common_values(
            "u1",
            HashMap::from([
                (col("status"), vec!["stats".to_string()]),
                (col("kind"), vec!["a".to_string()]),
            ]),
        );
        assert!(k.has_common_values("u1"));
        assert!(!k.has_common_values("u2"));
        assert!(k.known_values("u2").is_empty());
        // A profile of the column wins.
        let profile = ColumnProfile {
            top: vec![("paid".into(), 2)],
            ..Default::default()
        };
        k.set_profile("u1", col("status"), profile);
        let known = k.known_values("u1");
        assert_eq!(known[&col("status")], ["paid"]);
        assert_eq!(known[&col("kind")], ["a"]);
        // None came back: still read, so not asked again.
        k.set_common_values("u2", HashMap::new());
        assert!(k.has_common_values("u2"));
        k.forget_user("u1");
        assert!(!k.has_common_values("u1"));
    }

    #[test]
    fn usage_is_per_database() {
        let k = Knowledge::default();
        k.set_schema("u1", "db1", ConnId(1), schema("users"));
        k.set_schema("u2", "db1", ConnId(2), schema("users"));
        assert!(k.usage("db1").is_none());
        let usage = Arc::new(Usage::default());
        k.set_usage("db1", usage.clone());
        // Both users of the database see the same usage.
        for conn in [ConnId(1), ConnId(2)] {
            assert!(Arc::ptr_eq(&k.for_conn(conn).unwrap().1, &usage));
        }
        assert_eq!(
            k.users()
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["u1", "u2"]
        );
    }

    #[test]
    fn most_run_queries_per_database() {
        let k = Knowledge::default();
        k.set_schema("u1", "db1", ConnId(1), schema("users"));
        k.set_schema("u2", "db2", ConnId(2), schema("users"));
        assert!(k.history_for_conn(ConnId(1)).is_empty());
        let history = vec![HistoryPattern {
            sql: "select 1".into(),
            runs: 2,
        }];
        k.set_history("db1", Arc::new(history));
        assert_eq!(k.history_for_conn(ConnId(1))[0].sql, "select 1");
        assert!(k.history_for_conn(ConnId(2)).is_empty());
        assert!(k.history_for_conn(ConnId(9)).is_empty());
    }

    #[test]
    fn quick_values_per_user_apart_from_profiles() {
        let k = Knowledge::default();
        k.set_schema("u1", "db1", ConnId(1), schema("orders"));
        k.set_schema("u2", "db1", ConnId(2), schema("orders"));
        let col = (
            "app".to_string(),
            "orders".to_string(),
            "status".to_string(),
        );
        assert_eq!(k.user_of_conn(ConnId(2)).as_deref(), Some("u2"));
        assert!(!k.has_quick_values("u1", &col));
        k.set_quick_values("u1", col.clone(), vec!["paid".into()]);
        assert!(k.has_quick_values("u1", &col));
        assert_eq!(*k.quick_values_for_conn(ConnId(1))[0].1, ["paid"]);
        assert!(k.quick_values_for_conn(ConnId(2)).is_empty());
        assert!(k.quick_values_for_conn(ConnId(9)).is_empty());
        // Never a profile: the AI doesn't see them.
        assert!(k.known_values("u1").is_empty());
        k.forget_user("u1");
        assert!(!k.has_quick_values("u1", &col));
    }
}
