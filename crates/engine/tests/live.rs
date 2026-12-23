//! Integration tests against real servers. Skipped unless the env vars are set, e.g.:
//!   TANGUL_TEST_PG=postgres:@127.0.0.1:55432/postgres
//!   TANGUL_TEST_MYSQL=root:@127.0.0.1:53306/app
//!   TANGUL_TEST_SSH=tangul:tangul@127.0.0.1:52222  (bastion that reaches postgres:5432)
//!   TANGUL_TEST_SSH_DB=127.0.0.1:55432  (Postgres as the bastion sees it; default
//!   postgres:5432, the Docker network's name)
//! (`make test-live` starts the databases from docker-compose.yml and sets all three.)

use std::time::Duration;

use tangul_core::{
    ConnId, ConnectConfig, DriverKind, QueryId, ResultSet, SshAuth, SshConfig, SshTarget, TabId,
    TableKind, TlsMode,
};
use tangul_engine::{
    Approval, Caller, Command, EngineConfig, EngineHandle, Event, ExecEvent, QueryEvent,
    QueryOptions, SettingsSource,
};

fn config(var: &str) -> Option<ConnectConfig> {
    let url = std::env::var(var).ok()?;
    let (creds, rest) = url.split_once('@')?;
    let (user, password) = creds.split_once(':')?;
    let (hostport, database) = rest.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    Some(ConnectConfig {
        host: host.into(),
        port: port.parse().ok()?,
        user: user.into(),
        password: (!password.is_empty()).then(|| password.into()),
        database: database.into(),
        tls: TlsMode::Prefer,
    })
}

struct Harness {
    engine: EngineHandle,
    events: async_channel::Receiver<Event>,
    conn: ConnId,
    next_query: u64,
    /// The engine's settings.json; read-only mode and the time limit are set there,
    /// as in the app.
    settings: std::path::PathBuf,
    /// The database user the harness logs in as.
    user: String,
}

struct Outcome {
    result: Option<ResultSet>,
    error: Option<String>,
    error_position: Option<usize>,
    in_transaction: bool,
    truncated: bool,
    cancelled: bool,
}

impl Harness {
    async fn connect(driver: DriverKind, cfg: ConnectConfig) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let settings = std::env::temp_dir().join(format!(
            "tangul-live-settings-{}-{n}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&settings);
        let (engine, events) = tangul_engine::start_with(EngineConfig {
            settings: SettingsSource::File(Some(settings.clone())),
            audit_dir: None,
        });
        let user = cfg.user.clone();
        let conn = ConnId(1);
        engine.send(Command::Connect {
            conn,
            driver,
            cfg,
            ssh: None,
        });
        let mut h = Self {
            engine,
            events,
            conn,
            next_query: 0,
            settings,
            user,
        };
        // Connected, and the whole catalog loaded (it holds a session meanwhile), so
        // the pool is idle when a test starts.
        loop {
            match h.next().await {
                Event::Schema { complete: true, .. } => break,
                Event::ConnectFailed { error, .. } => panic!("connect failed: {error}"),
                _ => {}
            }
        }
        h
    }

    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(20), self.events.recv())
            .await
            .expect("timeout waiting for engine event")
            .expect("engine gone")
    }

    /// Starts `sql` as the user in a tab, dialogs confirmed.
    fn start(&mut self, tab: TabId, sql: &str) -> QueryId {
        self.next_query += 1;
        let query = QueryId(self.next_query);
        self.engine.send(Command::Execute {
            query,
            tab,
            conn: self.conn,
            sql: sql.into(),
            approval: Approval::Confirmed,
        });
        query
    }

    /// Writes the engine's settings: read-only mode for the harness's user, and the
    /// time limit in seconds (none without).
    fn set(&self, read_only: bool, limit_secs: Option<u64>) {
        let users = if read_only {
            vec![self.user.clone()]
        } else {
            vec![]
        };
        let limit = limit_secs.map(|s| format!("{s}s"));
        let json = serde_json::json!({
            "safety": { "read_only_users": users, "max_query_time": limit }
        });
        std::fs::write(&self.settings, json.to_string()).unwrap();
        self.engine.send(Command::ReloadSettings);
    }

    /// Runs `sql` with the user in read-only mode (the server refuses writes).
    async fn run_read_only(&mut self, tab: TabId, sql: &str) -> Outcome {
        self.set(true, None);
        let query = self.start(tab, sql);
        let out = self.wait(query).await;
        self.set(false, None);
        out
    }

    /// Runs `sql` with a statement time limit in seconds.
    async fn run_limited(&mut self, tab: TabId, sql: &str, limit_secs: Option<u64>) -> Outcome {
        self.set(false, limit_secs);
        let query = self.start(tab, sql);
        self.wait(query).await
    }

    async fn wait(&mut self, query: QueryId) -> Outcome {
        let mut out = Outcome {
            result: None,
            error: None,
            error_position: None,
            in_transaction: false,
            truncated: false,
            cancelled: false,
        };
        loop {
            if let Event::Query { query: q, event } = self.next().await {
                assert_eq!(q, query);
                match event {
                    QueryEvent::Exec(ExecEvent::ResultStart(cols)) => {
                        out.result = Some(ResultSet::new(cols))
                    }
                    QueryEvent::Exec(ExecEvent::Rows(b)) => out.result.as_mut().unwrap().append(b),
                    QueryEvent::Exec(ExecEvent::Truncated) => out.truncated = true,
                    QueryEvent::Exec(ExecEvent::StatementDone { .. }) => {}
                    QueryEvent::Finished {
                        error,
                        error_position,
                        in_transaction,
                        cancelled,
                        ..
                    } => {
                        out.error = error;
                        out.error_position = error_position;
                        out.in_transaction = in_transaction;
                        out.cancelled = cancelled;
                        return out;
                    }
                }
            }
        }
    }

    async fn run(&mut self, tab: TabId, sql: &str) -> Outcome {
        let q = self.start(tab, sql);
        self.wait(q).await
    }

    async fn stats(&mut self) -> tangul_engine::PoolStats {
        // Stats are sent after every release; drain until the latest one.
        let mut last = None;
        while let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(200), self.events.recv()).await
        {
            if let Event::PoolStats { stats, .. } = ev {
                last = Some(stats);
            }
        }
        last.expect("no pool stats")
    }
}

async fn common_checks(driver: DriverKind, cfg: ConnectConfig, sleep_sql: &str) {
    let mut h = Harness::connect(driver, cfg).await;
    let tab_a = TabId(1);
    let tab_b = TabId(2);

    // Validation prepares without executing: syntax and unknown objects are
    // reported with positions, and nothing runs (the CREATE must not happen).
    h.engine.send(Command::Validate {
        request: 1,
        conn: h.conn,
        statements: vec![
            (0, "SELECT 1".into()),
            (0, "SELECT * FORM x".into()),
            (0, "SELECT * FROM tangul_no_such_table".into()),
            (0, "CREATE TABLE tangul_validate_probe (id INT)".into()),
        ],
    });
    let problems = loop {
        if let Event::Validated { problems, .. } = h.next().await {
            break problems;
        }
    };
    let at = |i| problems.iter().find(|p| p.statement == i);
    assert!(at(0).is_none() && at(3).is_none(), "{problems:?}");
    assert_eq!(at(1).and_then(|p| p.position), Some(9), "{problems:?}");
    assert_eq!(at(2).and_then(|p| p.position), Some(14), "{problems:?}");
    let out = h.run(tab_a, "SELECT * FROM tangul_validate_probe").await;
    assert!(
        out.error.is_some(),
        "validation must not execute statements"
    );

    // Syntax errors carry the byte position of the offending token.
    let out = h.run(tab_a, "SELECT * FORM x").await;
    assert!(out.error.is_some());
    assert_eq!(out.error_position, Some(9), "{:?}", out.error);

    // Basic select with NULL, unicode and multiple result sets (last one wins in UI).
    let out = h
        .run(
            tab_a,
            "SELECT 1 AS a, NULL AS b, 'héllo' AS c; SELECT 2 AS x",
        )
        .await;
    assert_eq!(out.error, None);
    let rs = out.result.unwrap();
    assert_eq!(rs.columns()[0].name, "x");
    assert_eq!(rs.cell(0, 0), Some("2"));

    let out = h.run(tab_a, "SELECT 1 AS a, NULL AS b, 'héllo' AS c").await;
    let rs = out.result.unwrap();
    assert_eq!(
        (rs.cell(0, 0), rs.cell(0, 1), rs.cell(0, 2)),
        (Some("1"), None, Some("héllo"))
    );

    // Errors are reported, the session stays usable.
    let out = h.run(tab_a, "SELECT * FROM does_not_exist_xyz").await;
    assert!(out.error.is_some());
    assert_eq!(h.run(tab_a, "SELECT 1").await.error, None);

    // Idle tabs hold no connection: sequential queries reuse one session.
    assert_eq!(h.stats().await.open, 1);

    // BEGIN pins the session to tab A; tab B needs a second connection.
    let out = h.run(tab_a, "BEGIN").await;
    assert!(out.in_transaction, "BEGIN should pin");
    assert!(!h.run(tab_b, "SELECT 1").await.in_transaction);
    let s = h.stats().await;
    assert_eq!((s.open, s.pinned), (2, 1));
    let out = h.run(tab_a, "COMMIT").await;
    assert!(!out.in_transaction, "COMMIT should unpin");
    assert_eq!(h.stats().await.pinned, 0);

    // Closing a tab with an open transaction closes its pinned session.
    h.run(tab_a, "BEGIN").await;
    h.engine.send(Command::ReleaseTab {
        tab: tab_a,
        conn: h.conn,
    });
    let s = h.stats().await;
    assert_eq!((s.open, s.pinned), (1, 0));

    // Cancel a long-running statement.
    let q = h.start(tab_a, sleep_sql);
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.engine.send(Command::Cancel { query: q });
    let started = std::time::Instant::now();
    let out = h.wait(q).await;
    assert!(out.cancelled, "cancel should be reported");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cancelled query should stop early"
    );
    assert_eq!(h.run(tab_a, "SELECT 1").await.error, None);
}

/// A statement over the time limit is stopped; without a limit the same session
/// runs long statements again.
async fn time_limit_checks(h: &mut Harness, sleep_sql: &str, short_sleep_sql: &str) {
    let tab = TabId(7);
    let started = std::time::Instant::now();
    let out = h.run_limited(tab, sleep_sql, Some(1)).await;
    assert!(out.error.is_some(), "a statement over the limit must fail");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    let out = h.run_limited(tab, short_sleep_sql, None).await;
    assert_eq!(out.error, None, "the limit is lifted again");
}

/// Creates `tangul_fk_test.parent` / `.child` (child.parent_id → parent.id) and checks
/// the columns and foreign key the schema loader reports. Self-contained: the CI
/// service databases have no seed data.
async fn schema_checks(driver: DriverKind, cfg: ConnectConfig) {
    // MySQL's schemas are databases; neither DROP SCHEMA variant runs on both.
    let drop = match driver {
        DriverKind::Postgres => "DROP SCHEMA IF EXISTS tangul_fk_test CASCADE",
        DriverKind::Mysql => "DROP SCHEMA IF EXISTS tangul_fk_test",
        DriverKind::Sqlite => unreachable!("no schemas to create in a read-only file"),
    };
    let mut h = Harness::connect(driver, cfg).await;
    let tab = TabId(1);
    // The same objects on both: comments, an identity column, an enum, a default, a
    // check, a generated column, a composite index, a view and a function. Postgres
    // adds a partial index and a materialized view.
    let objects = match driver {
        DriverKind::Postgres => {
            "CREATE TABLE tangul_fk_test.parent (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY); \
             COMMENT ON TABLE tangul_fk_test.parent IS 'Parents'; \
             CREATE TYPE tangul_fk_test.mood AS ENUM ('sad', 'ok', 'happy'); \
             CREATE TABLE tangul_fk_test.child (id INT PRIMARY KEY, parent_id INT NOT NULL \
               REFERENCES tangul_fk_test.parent (id), \
               mood tangul_fk_test.mood NOT NULL DEFAULT 'ok', \
               amount numeric CHECK (amount >= 0), \
               doubled numeric GENERATED ALWAYS AS (amount * 2) STORED); \
             COMMENT ON COLUMN tangul_fk_test.child.parent_id IS 'Who it belongs to'; \
             CREATE INDEX child_mood ON tangul_fk_test.child (parent_id, mood); \
             CREATE INDEX child_happy ON tangul_fk_test.child (parent_id) WHERE mood = 'happy'; \
             CREATE VIEW tangul_fk_test.happy AS \
               SELECT id FROM tangul_fk_test.child WHERE mood = 'happy'; \
             CREATE MATERIALIZED VIEW tangul_fk_test.counts AS \
               SELECT parent_id, count(*) AS n FROM tangul_fk_test.child GROUP BY parent_id; \
             CREATE FUNCTION tangul_fk_test.twice(x int) RETURNS int LANGUAGE sql \
               AS 'SELECT x * 2'; \
             COMMENT ON FUNCTION tangul_fk_test.twice(int) IS 'Doubles'"
        }
        DriverKind::Mysql => {
            "CREATE TABLE tangul_fk_test.parent (id INT PRIMARY KEY AUTO_INCREMENT) \
               COMMENT = 'Parents'; \
             CREATE TABLE tangul_fk_test.child (id INT PRIMARY KEY, \
               parent_id INT NOT NULL COMMENT 'Who it belongs to', \
               mood ENUM('sad', 'ok', 'happy') NOT NULL DEFAULT 'ok', \
               amount DECIMAL(10, 2) CHECK (amount >= 0), \
               doubled DECIMAL(12, 2) GENERATED ALWAYS AS (amount * 2) STORED, \
               FOREIGN KEY (parent_id) REFERENCES tangul_fk_test.parent (id), \
               INDEX child_mood (parent_id, mood)); \
             CREATE VIEW tangul_fk_test.happy AS \
               SELECT id FROM tangul_fk_test.child WHERE mood = 'happy'; \
             CREATE FUNCTION tangul_fk_test.twice(x INT) RETURNS INT DETERMINISTIC \
               COMMENT 'Doubles' RETURN x * 2"
        }
        DriverKind::Sqlite => unreachable!(),
    };
    let setup = format!("{drop}; CREATE SCHEMA tangul_fk_test; {objects}");
    assert_eq!(h.run(tab, &setup).await.error, None);

    h.engine.send(Command::RefreshSchema { conn: h.conn });
    let info = loop {
        if let Event::Schema {
            result,
            complete: true,
            ..
        } = h.next().await
        {
            let info = result.expect("schema failed");
            // Skip a schema load that started before the tables existed.
            if info.tables.iter().any(|t| t.schema == "tangul_fk_test") {
                break info;
            }
        }
    };
    let col = |table: &str, name: &str| {
        info.columns
            .iter()
            .find(|c| c.schema == "tangul_fk_test" && c.table == table && c.name == name)
            .unwrap_or_else(|| panic!("column {table}.{name}"))
    };
    assert!(!col("child", "parent_id").nullable);
    assert!(!col("child", "parent_id").primary_key);
    assert!(col("parent", "id").primary_key);
    let fk = info
        .foreign_keys
        .iter()
        .find(|f| f.schema == "tangul_fk_test" && f.table == "child")
        .expect("child foreign key");
    assert_eq!(fk.columns, ["parent_id"]);
    assert_eq!(
        (
            fk.ref_schema.as_str(),
            fk.ref_table.as_str(),
            &fk.ref_columns[..]
        ),
        ("tangul_fk_test", "parent", &["id".to_string()][..])
    );

    // What AI tools see, traced through the catalog as the server reports it: a
    // generated column counts as what it is computed from, a view's column as what
    // its definition reads.
    {
        use tangul_assist::ai_view::{Mode, Rules, plan};
        let d = tangul_assist::dialect::dialect_for(driver);
        let index = tangul_assist::schema::SchemaIndex::new(info.clone(), d, None);
        let rules = Rules::new(&tangul_core::ai_view::AiColumns {
            redact: vec![".child.amount".into(), ".child.id".into()],
            ..Default::default()
        });
        let seen = |sql: &str| plan(sql, &index, &rules, d.lexing()).unwrap().modes(1);
        assert_eq!(
            seen("SELECT doubled FROM tangul_fk_test.child"),
            [Mode::Redacted]
        );
        assert_eq!(
            seen("SELECT id FROM tangul_fk_test.happy"),
            [Mode::Redacted]
        );
        assert_eq!(
            seen("SELECT parent_id FROM tangul_fk_test.child"),
            [Mode::Visible]
        );
    }

    // What the rich catalog (#112) adds.
    let table = |name: &str| {
        info.tables
            .iter()
            .find(|t| t.schema == "tangul_fk_test" && t.name == name)
            .unwrap_or_else(|| panic!("table {name}"))
    };
    assert_eq!(table("parent").comment.as_deref(), Some("Parents"));
    assert!(table("child").size_bytes.is_some());
    assert_eq!(table("happy").kind, TableKind::View);
    assert_eq!(
        col("child", "parent_id").comment.as_deref(),
        Some("Who it belongs to")
    );
    assert!(col("parent", "id").identity);
    assert!(!col("child", "id").identity);
    assert!(col("child", "mood").enum_type.is_some());
    assert!(
        col("child", "mood")
            .default
            .as_deref()
            .unwrap()
            .contains("ok")
    );
    assert!(
        col("child", "doubled")
            .generated
            .as_deref()
            .unwrap()
            .contains("amount")
    );
    let index = |name: &str| {
        info.indexes
            .iter()
            .find(|i| i.schema == "tangul_fk_test" && i.name == name)
            .unwrap_or_else(|| panic!("index {name}"))
    };
    assert_eq!(index("child_mood").columns, ["parent_id", "mood"]);
    assert!(!index("child_mood").unique);
    assert!(
        info.indexes
            .iter()
            .any(|i| i.table == "parent" && i.primary && i.unique)
    );
    let check = info
        .checks
        .iter()
        .find(|c| c.schema == "tangul_fk_test" && c.table == "child")
        .expect("check constraint");
    assert!(check.expression.contains("amount"), "{}", check.expression);
    let mood = info
        .enums
        .iter()
        .find(|e| e.schema == "tangul_fk_test")
        .expect("enum");
    assert_eq!(mood.values, ["sad", "ok", "happy"]);
    let view = info
        .views
        .iter()
        .find(|v| v.schema == "tangul_fk_test" && v.name == "happy")
        .expect("view definition");
    assert!(view.definition.contains("happy"), "{}", view.definition);
    let twice = info
        .routines
        .iter()
        .find(|r| r.schema == "tangul_fk_test" && r.name == "twice")
        .expect("function");
    assert_eq!(
        (twice.kind.as_str(), twice.comment.as_deref()),
        ("function", Some("Doubles"))
    );
    assert!(twice.arguments.contains('x'), "{}", twice.arguments);
    if driver == DriverKind::Postgres {
        assert_eq!(table("counts").kind, TableKind::MaterializedView);
        assert_eq!(
            index("child_happy").predicate.as_deref(),
            Some("mood = 'happy'::tangul_fk_test.mood")
        );
        assert_eq!(mood.name, "mood");
        assert_eq!(
            col("child", "mood").enum_type.as_deref(),
            Some("tangul_fk_test.mood")
        );
    } else {
        assert_eq!(mood.name, "child.mood");
    }

    assert_eq!(h.run(tab, drop).await.error, None);
}

/// The dialect's count of tables the connected user may change or drop: all of
/// them for the admin, none for the read-only account the dialect sets up (which
/// can still read).
async fn writable_checks(driver: DriverKind, cfg: ConnectConfig) {
    let dialect = tangul_assist::dialect::dialect_for(driver);
    let sql = dialect
        .writable_tables_sql()
        .expect("a count for this database");
    let mut admin = Harness::connect(driver, cfg.clone()).await;
    assert!(writable_count(&mut admin, sql).await > 0);
    let (clear, schema, drop) = match driver {
        DriverKind::Postgres => (
            "DROP OWNED BY tangul_ro_live; DROP ROLE tangul_ro_live",
            "public".to_string(),
            "DROP OWNED BY tangul_ro_live; DROP ROLE tangul_ro_live",
        ),
        DriverKind::Mysql => (
            "DROP USER IF EXISTS 'tangul_ro_live'@'%'",
            cfg.database.clone(),
            "DROP USER 'tangul_ro_live'@'%'",
        ),
        DriverKind::Sqlite => unreachable!(),
    };
    // Left over from an aborted run (fails harmlessly if there is none).
    admin.run(TabId(1), clear).await;
    let create = dialect
        .readonly_account_sql("tangul_ro_live", "ro-pw", &cfg.database, &[schema])
        .expect("account statements")
        .join(";\n");
    assert_eq!(admin.run(TabId(1), &create).await.error, None, "{create}");
    let reader = ConnectConfig {
        user: "tangul_ro_live".into(),
        password: Some("ro-pw".into()),
        ..cfg
    };
    let mut ro = Harness::connect(driver, reader).await;
    assert_eq!(writable_count(&mut ro, sql).await, 0);
    let tables = match driver {
        DriverKind::Postgres => {
            "SELECT count(*) FROM pg_tables WHERE schemaname = 'public' \
             AND has_table_privilege(format('%I.%I', schemaname, tablename), 'SELECT')"
        }
        _ => "SELECT count(*) FROM information_schema.tables WHERE table_schema = DATABASE()",
    };
    assert!(
        writable_count(&mut ro, tables).await > 0,
        "it can see the tables"
    );
    drop_harness(ro).await;
    let limit = match driver {
        DriverKind::Postgres => {
            "SELECT rolconnlimit FROM pg_roles WHERE rolname = 'tangul_ro_live'"
        }
        _ => "SELECT max_user_connections FROM mysql.user WHERE user = 'tangul_ro_live'",
    };
    assert_eq!(
        writable_count(&mut admin, limit).await,
        u64::from(tangul_assist::dialect::AI_CONNECTION_LIMIT)
    );
    assert_eq!(admin.run(TabId(1), drop).await.error, None);
}

async fn writable_count(h: &mut Harness, sql: &str) -> u64 {
    let out = h.run(TabId(1), sql).await;
    assert_eq!(out.error, None, "{sql}");
    out.result.unwrap().cell(0, 0).unwrap().parse().unwrap()
}

/// Closes a harness's connection (so its user can be dropped).
async fn drop_harness(h: Harness) {
    h.engine.send(Command::Disconnect { conn: h.conn });
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// Read-only mode is enforced by the server: writes fail, reads work, and a script
/// that switches the session back to read-write does not get around it.
async fn read_only_checks(h: &mut Harness, switch_to_read_write: &str) {
    let tab = TabId(9);
    h.run(tab, "DROP TABLE IF EXISTS tangul_ro_test").await;
    assert_eq!(
        h.run(tab, "CREATE TABLE tangul_ro_test (id INT)")
            .await
            .error,
        None
    );
    assert_eq!(
        h.run(tab, "INSERT INTO tangul_ro_test VALUES (1)")
            .await
            .error,
        None
    );

    let out = h.run_read_only(tab, "SELECT * FROM tangul_ro_test").await;
    assert_eq!(out.error, None);
    assert_eq!(out.result.unwrap().row_count(), 1);
    for write in [
        "INSERT INTO tangul_ro_test VALUES (2)",
        "UPDATE tangul_ro_test SET id = 5",
        "DELETE FROM tangul_ro_test",
        "DROP TABLE tangul_ro_test",
    ] {
        let out = h.run_read_only(tab, write).await;
        assert!(out.error.is_some(), "{write} must fail in read-only mode");
    }
    // Switching the session to read-write doesn't stick: the next statement is
    // read-only again.
    h.run_read_only(tab, switch_to_read_write).await;
    let out = h
        .run_read_only(tab, "INSERT INTO tangul_ro_test VALUES (3)")
        .await;
    assert!(out.error.is_some(), "read-only mode must be re-applied");

    // Nothing changed, and turning read-only off allows writes again.
    let out = h.run(tab, "SELECT * FROM tangul_ro_test").await;
    assert_eq!(out.result.unwrap().row_count(), 1);
    assert_eq!(
        h.run(tab, "INSERT INTO tangul_ro_test VALUES (4)")
            .await
            .error,
        None
    );

    // An open transaction that can write can't be made read-only.
    h.run(tab, "BEGIN").await;
    let out = h.run_read_only(tab, "SELECT 1").await;
    assert!(out.error.is_some_and(|e| e.contains("Read-only")));
    h.run(tab, "ROLLBACK").await;
    h.run(tab, "DROP TABLE tangul_ro_test").await;
}

/// The assistant through [`EngineHandle::query`]: reads run in a read-only
/// transaction that is rolled back, so a write hidden in a read (`sneak`, a
/// statement on the allow-list that writes) doesn't stay; a write is only proposed,
/// never run.
async fn assistant_checks(h: &mut Harness, sneak: Option<(&str, &str)>) {
    let tab = TabId(11);
    h.set(false, None);
    h.run(tab, "DROP TABLE IF EXISTS tangul_ai_test").await;
    h.run(tab, "CREATE TABLE tangul_ai_test (id INT)").await;
    h.run(tab, "INSERT INTO tangul_ai_test VALUES (1)").await;
    let mut query = 1000;
    let mut ask = async |h: &mut Harness, sql: &str, approval: Approval| {
        query += 1;
        let options = QueryOptions {
            approval,
            ..QueryOptions::new(Caller::Assistant)
        };
        h.engine.query(QueryId(query), h.conn, sql, options).await
    };
    let count = "SELECT count(*) FROM tangul_ai_test";
    let out = ask(h, count, Approval::None).await.unwrap();
    assert_eq!(out.results[0].cell(0, 0), Some("1"));

    if let Some((create, call)) = sneak {
        assert_eq!(h.run(tab, create).await.error, None);
        let error = ask(h, call, Approval::None).await.unwrap_err();
        assert!(error.proposal.is_none(), "{call} passes the allow-list");
        let message = error.message.to_lowercase().replace('-', " ");
        assert!(message.contains("read only"), "{error}");
    }

    for write in [
        "INSERT INTO tangul_ai_test VALUES (2)",
        "SELECT 1; DELETE FROM tangul_ai_test",
        "SELECT * FROM tangul_ai_test FOR UPDATE",
    ] {
        for approval in [Approval::None, Approval::Confirmed] {
            let error = ask(h, write, approval).await.unwrap_err();
            assert!(error.proposal.is_some(), "{write} is proposed");
        }
    }
    // Hidden in a comment the server runs (MySQL `/*! … */`) or behind a string the
    // server ends earlier than the guard's tokens: at most the one read reaches it.
    for hidden in [
        "SELECT 1; /*! COMMIT */; /*! SET SESSION TRANSACTION READ WRITE */; \
         /*! DELETE FROM tangul_ai_test */",
        "SELECT '\\'; COMMIT; DELETE FROM tangul_ai_test; --'",
    ] {
        let _ = ask(h, hidden, Approval::None).await;
    }
    // Nothing the assistant sent changed data.
    let out = ask(h, count, Approval::None).await.unwrap();
    assert_eq!(out.results[0].cell(0, 0), Some("1"));
    h.run(tab, "DROP TABLE tangul_ai_test").await;
}

/// A board's batch: only reads run, a write hidden in a tile fails (`sneak`: a
/// function that writes, which passes the allow-list), and a failing tile (on
/// Postgres it aborts the transaction) costs the ones after it nothing.
async fn board_checks(h: &mut Harness, sneak: &str) {
    let tab = TabId(12);
    h.set(false, None);
    h.run(tab, "DROP TABLE IF EXISTS tangul_ai_test").await;
    h.run(tab, "CREATE TABLE tangul_ai_test (id INT)").await;
    h.run(tab, "INSERT INTO tangul_ai_test VALUES (1)").await;
    let count = "SELECT count(*) FROM tangul_ai_test";
    let statements = [
        count,
        sneak,
        "SELECT * FROM tangul_missing",
        "DELETE FROM tangul_ai_test",
        "SELECT 1; DELETE FROM tangul_ai_test",
        "SELECT '\\'; COMMIT; DELETE FROM tangul_ai_test; --'",
        count,
    ];
    h.next_query += 1;
    let out = h
        .engine
        .query_batch(
            QueryId(h.next_query),
            h.conn,
            statements.iter().map(|s| s.to_string()).collect(),
            QueryOptions::new(Caller::Board),
        )
        .await
        .unwrap();
    assert_eq!(out.len(), statements.len());
    let first = out[0].as_ref().unwrap();
    assert_eq!(first.results[0].cell(0, 0), Some("1"));
    let sneaked = out[1].as_ref().unwrap_err();
    let message = sneaked.message.to_lowercase().replace('-', " ");
    assert!(message.contains("read only"), "{sneaked}");
    assert!(out[2].is_err());
    for refused in &out[3..6] {
        assert!(refused.is_err());
    }
    let last = out[6].as_ref().unwrap();
    assert_eq!(last.results[0].cell(0, 0), Some("1"), "nothing changed");
    assert_eq!(
        h.run(tab, count).await.result.unwrap().cell(0, 0),
        Some("1")
    );
    h.run(tab, "DROP TABLE tangul_ai_test").await;
}

/// The editor's quick look at a column (`Caller::Editor`): the generated read runs
/// and answers with the frequent values; a write hidden in a read (`sneak`, a call
/// of the function `assistant_checks` set up) fails read-only, and writes are
/// refused, never proposed.
async fn editor_checks(h: &mut Harness, driver: DriverKind, sneak: &str) {
    let tab = TabId(12);
    h.set(false, None);
    h.run(tab, "DROP TABLE IF EXISTS tangul_ai_test").await;
    h.run(
        tab,
        "CREATE TABLE tangul_ai_test (id INT, status VARCHAR(10))",
    )
    .await;
    h.run(
        tab,
        "INSERT INTO tangul_ai_test VALUES (1, 'paid'), (2, 'paid'), (3, 'open'), (4, NULL)",
    )
    .await;
    let mut query = 1100;
    let mut ask = async |h: &mut Harness, sql: &str| {
        query += 1;
        let options = QueryOptions::new(Caller::Editor);
        h.engine.query(QueryId(query), h.conn, sql, options).await
    };
    let d = tangul_assist::dialect::dialect_for(driver);
    let look = tangul_assist::profile::quick_values_sql(d, "tangul_ai_test", "status");
    let out = ask(h, &look).await.unwrap();
    let values: Vec<_> = (0..out.results[0].row_count())
        .map(|r| out.results[0].cell(r, 0).unwrap_or_default().to_string())
        .collect();
    assert_eq!(values, ["paid", "open"]);

    let error = ask(h, sneak).await.unwrap_err();
    let message = error.message.to_lowercase().replace('-', " ");
    assert!(message.contains("read only"), "{error}");
    for write in [
        "DELETE FROM tangul_ai_test",
        "SELECT 1; DELETE FROM tangul_ai_test",
        "SELECT * FROM tangul_ai_test FOR UPDATE",
    ] {
        let error = ask(h, write).await.unwrap_err();
        assert!(error.proposal.is_none(), "{write} is refused, not proposed");
    }
    let out = ask(h, "SELECT count(*) FROM tangul_ai_test").await.unwrap();
    assert_eq!(out.results[0].cell(0, 0), Some("4"));
    h.run(tab, "DROP TABLE tangul_ai_test").await;
}

#[tokio::test]
async fn postgres() {
    let Some(cfg) = config("TANGUL_TEST_PG") else {
        eprintln!("TANGUL_TEST_PG not set, skipping");
        return;
    };
    let cfg_reader = ConnectConfig {
        user: "tangul_cv_reader".into(),
        password: None,
        ..cfg.clone()
    };
    common_checks(DriverKind::Postgres, cfg.clone(), "SELECT pg_sleep(30)").await;
    schema_checks(DriverKind::Postgres, cfg.clone()).await;
    writable_checks(DriverKind::Postgres, cfg.clone()).await;

    let mut h = Harness::connect(DriverKind::Postgres, cfg).await;
    let out = h
        .run(TabId(1), "SELECT g FROM generate_series(1, 25000) g")
        .await;
    assert!(out.truncated);
    assert_eq!(out.result.unwrap().row_count(), tangul_engine::ROW_LIMIT);

    // A failed statement inside a transaction keeps the tab pinned (aborted txn).
    h.run(TabId(1), "BEGIN").await;
    assert!(h.run(TabId(1), "SELECT 1/0").await.in_transaction);
    assert!(!h.run(TabId(1), "ROLLBACK").await.in_transaction);

    read_only_checks(
        &mut h,
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
    )
    .await;
    time_limit_checks(&mut h, "SELECT pg_sleep(30)", "SELECT pg_sleep(2)").await;
    assistant_checks(
        &mut h,
        Some((
            "CREATE OR REPLACE FUNCTION tangul_ai_sneak() RETURNS int LANGUAGE sql \
             AS 'INSERT INTO tangul_ai_test VALUES (99) RETURNING id'",
            "SELECT tangul_ai_sneak()",
        )),
    )
    .await;
    board_checks(&mut h, "SELECT tangul_ai_sneak()").await;
    plan_checks(&mut h, DriverKind::Postgres).await;
    perf_board_checks(&mut h, DriverKind::Postgres).await;
    editor_checks(&mut h, DriverKind::Postgres, "SELECT tangul_ai_sneak()").await;
    h.run(TabId(1), "DROP FUNCTION tangul_ai_sneak()").await;
    lock_wait_checks(&mut h).await;
    common_values_checks(&mut h, cfg_reader).await;
    vector_checks(&mut h).await;
}

/// pgvector (`tangul_assist::vector`): the catalog reports vector columns and the
/// operator classes of their indexes; the generated SQL (similar rows, the
/// profile, the distance plot) runs as the user and gives what the app computes;
/// the similar rows' query uses the HNSW index, and the index check knows which
/// distance it serves. `halfvec` and `sparsevec` where the extension has them (0.7).
async fn vector_checks(h: &mut Harness) {
    use tangul_assist::vector::{self, Metric, Plot, Reference, Target};
    let d = tangul_assist::dialect::dialect_for(DriverKind::Postgres);
    let tab = TabId(16);
    h.set(false, None);
    let setup = "DROP SCHEMA IF EXISTS tangul_vec_test CASCADE; \
         CREATE EXTENSION IF NOT EXISTS vector; \
         CREATE SCHEMA tangul_vec_test; \
         CREATE TABLE tangul_vec_test.docs (id INT PRIMARY KEY, e vector(3)); \
         INSERT INTO tangul_vec_test.docs \
           SELECT g, ARRAY[g, g % 7, 1]::real[]::vector FROM generate_series(1, 300) g; \
         INSERT INTO tangul_vec_test.docs VALUES (301, NULL); \
         CREATE INDEX docs_e ON tangul_vec_test.docs USING hnsw (e vector_cosine_ops)";
    assert_eq!(h.run(tab, setup).await.error, None);
    let version = h
        .run(
            tab,
            "SELECT extversion FROM pg_extension WHERE extname = 'vector'",
        )
        .await;
    let version = version.result.unwrap().cell(0, 0).unwrap().to_string();
    let part = |i: usize| {
        version
            .split('.')
            .nth(i)
            .and_then(|p| p.parse::<u32>().ok())
    };
    let newer = (part(0), part(1)) >= (Some(0), Some(7));
    if newer {
        let more = "ALTER TABLE tangul_vec_test.docs ADD h halfvec(3), ADD s sparsevec(5); \
             UPDATE tangul_vec_test.docs SET h = e::halfvec, s = '{1:1,4:2}/5'";
        assert_eq!(h.run(tab, more).await.error, None);
    }

    h.engine.send(Command::RefreshSchema { conn: h.conn });
    let info = loop {
        if let Event::Schema {
            result,
            complete: true,
            ..
        } = h.next().await
        {
            let info = result.expect("schema failed");
            if info
                .columns
                .iter()
                .any(|c| c.schema == "tangul_vec_test" && c.name == "e")
            {
                break info;
            }
        }
    };
    let ty = |name: &str| {
        let c = info
            .columns
            .iter()
            .find(|c| c.schema == "tangul_vec_test" && c.name == name);
        d.vector_type(&c.unwrap().data_type)
    };
    assert_eq!(ty("e").unwrap().dims, Some(3));
    assert_eq!(ty("id"), None);
    if newer {
        assert_eq!(ty("h").unwrap().kind, vector::VectorKind::Half);
        assert_eq!(ty("s").unwrap().kind, vector::VectorKind::Sparse);
    }
    let index = info.indexes.iter().find(|i| i.name == "docs_e").unwrap();
    assert_eq!(index.opclasses, ["vector_cosine_ops"]);
    let pk = info.indexes.iter().find(|i| i.name == "docs_pkey").unwrap();
    assert_eq!(pk.opclasses, ["int4_ops"]);
    let schema = tangul_assist::schema::SchemaIndex::new(info, d, Some("public".into()));
    let docs = ("tangul_vec_test", "docs");
    assert_eq!(
        vector::default_metric(d, Some(&schema), docs, "e"),
        Some(Metric::Cosine)
    );
    let warned = "SELECT * FROM tangul_vec_test.docs ORDER BY e <-> '[1,1,1]' LIMIT 3";
    assert_eq!(vector::index_warnings(warned, &schema).len(), 1);

    let target = Target {
        table: "tangul_vec_test.docs".into(),
        column: "e".into(),
        name: "e".into(),
        reference: Reference::Row("\"id\" = 7".into()),
    };
    // The nearest first, the row itself among them, with the distance the app
    // computes from the vectors.
    let similar = vector::similar_sql(d, &target, Metric::L2, 5).unwrap();
    let out = h.run(tab, &similar).await;
    assert_eq!(out.error, None, "{similar}");
    let rows = out.result.unwrap();
    assert_eq!(rows.row_count(), 5);
    assert_eq!(rows.columns()[0].name, "distance");
    assert_eq!(rows.cell(0, 0), Some("0"));
    let e = rows.columns().iter().position(|c| c.name == "e").unwrap();
    let seven = vector::parse(rows.cell(0, e).unwrap()).unwrap();
    for r in 0..5 {
        let v = vector::parse(rows.cell(r, e).unwrap()).unwrap();
        let theirs: f64 = rows.cell(r, 0).unwrap().parse().unwrap();
        let ours = Metric::L2.between(&seven, &v).unwrap();
        assert!((theirs - ours).abs() < 1e-4, "{theirs} vs {ours}");
    }
    // The index serves the subquery's vector (a plan only; the table is small).
    let cosine = vector::similar_sql(d, &target, Metric::Cosine, 5).unwrap();
    h.run(tab, "SET enable_seqscan = off").await;
    let plan = h
        .run(tab, &format!("EXPLAIN {cosine}"))
        .await
        .result
        .unwrap();
    let plan: Vec<&str> = (0..plan.row_count())
        .filter_map(|r| plan.cell(r, 0))
        .collect();
    assert!(plan.iter().any(|l| l.contains("docs_e")), "{plan:?}");
    h.run(tab, "RESET enable_seqscan").await;

    let columns: &[(&str, vector::VectorKind)] = if newer {
        &[
            ("e", vector::VectorKind::Dense),
            ("h", vector::VectorKind::Half),
            ("s", vector::VectorKind::Sparse),
        ]
    } else {
        &[("e", vector::VectorKind::Dense)]
    };
    for &(column, kind) in columns {
        let ty = vector::VectorType { kind, dims: None };
        let sql = d
            .vector_profile_sql("tangul_vec_test.docs", column, ty)
            .unwrap();
        let out = h.run(tab, &sql).await;
        assert_eq!(out.error, None, "{sql}");
        let p = out.result.unwrap();
        let get = |name: &str| {
            let c = p.columns().iter().position(|c| c.name == name).unwrap();
            p.cell(0, c).map(String::from)
        };
        assert_eq!(get("rows").as_deref(), Some("301"));
        assert_eq!(
            get("nulls").as_deref(),
            Some(if column == "s" { "0" } else { "1" })
        );
        assert_eq!(get("normalized").as_deref(), Some("f"));
        if kind != vector::VectorKind::Sparse {
            assert_eq!(get("max_dims").as_deref(), Some("3"));
        }
        // `s` is the same everywhere.
        let dupes = if column == "s" { "300" } else { "0" };
        assert_eq!(get("duplicates").as_deref(), Some(dupes), "{column}");
    }

    // The plot: the neighbors, then the sample (the small table whole, a large one
    // as about its share).
    let keys = ["\"id\"".to_string()];
    for rows in [Some(301), Some(100_000)] {
        let sql = vector::plot_sql(d, &target, Metric::Cosine, &keys, rows).unwrap();
        let out = h.run(tab, &sql).await;
        assert_eq!(out.error, None, "{sql}");
        let result = out.result.unwrap();
        let plot = Plot::read(&sql, &result).unwrap();
        assert_eq!(plot.metric, Some(Metric::Cosine));
        let neighbors = plot.points.iter().filter(|p| p.neighbor).count();
        assert_eq!(neighbors, vector::PLOT_NEIGHBORS);
        let sample = plot.points.len() - neighbors;
        if rows == Some(301) {
            assert_eq!(sample, 300, "{sql}");
        } else {
            assert!(sample < 300, "{sample}");
        }
        assert_eq!(result.columns()[2].name, "id");
    }
    h.run(tab, "DROP SCHEMA tangul_vec_test CASCADE").await;
}

/// The statistics' common values (what `schema_slice` matches words against): read
/// as the assistant through the gate, split by the dialect, and only of tables the
/// connecting user may read.
async fn common_values_checks(h: &mut Harness, reader: ConnectConfig) {
    let d = tangul_assist::dialect::dialect_for(DriverKind::Postgres);
    let sql = d.common_values_sql().unwrap();
    let tab = TabId(13);
    h.set(false, None);
    for setup in [
        "DROP TABLE IF EXISTS tangul_cv_test",
        "DROP ROLE IF EXISTS tangul_cv_reader",
        "CREATE TABLE tangul_cv_test (kind text, n int)",
        "INSERT INTO tangul_cv_test SELECT CASE WHEN g % 10 < 5 THEN 'UTILMD' \
         WHEN g % 10 < 8 THEN 'MS CONS' ELSE 'a \"quoted\" one' END, g \
         FROM generate_series(1, 1000) g",
        "ANALYZE tangul_cv_test",
        "CREATE ROLE tangul_cv_reader LOGIN",
    ] {
        assert_eq!(h.run(tab, setup).await.error, None, "{setup}");
    }
    let values = async |h: &mut Harness, column: &str| {
        let options = QueryOptions::new(Caller::Assistant);
        let out = h
            .engine
            .query(QueryId(3000), h.conn, sql, options)
            .await
            .unwrap();
        let set = &out.results[0];
        (0..set.row_count())
            .find(|&r| set.cell(r, 1) == Some("tangul_cv_test") && set.cell(r, 2) == Some(column))
            .map(|r| d.common_values(set.cell(r, 3).unwrap()))
    };
    let mut kinds = values(h, "kind")
        .await
        .expect("statistics of tangul_cv_test.kind");
    kinds.sort();
    assert_eq!(kinds, ["MS CONS", "UTILMD", "a \"quoted\" one"]);
    // A column of many distinct values isn't one.
    assert_eq!(values(h, "n").await, None);
    // A user who may not read the table sees nothing of it.
    let mut r = Harness::connect(DriverKind::Postgres, reader).await;
    assert_eq!(values(&mut r, "kind").await, None);
    drop_harness(r).await;
    h.run(tab, "DROP TABLE tangul_cv_test").await;
    h.run(tab, "DROP ROLE tangul_cv_reader").await;
}

/// A query's plan, asked for as a board's read (what an AI's tile queries get
/// before they are saved): a cost both dialects read; a missing table fails.
async fn plan_checks(h: &mut Harness, driver: DriverKind) {
    let d = tangul_assist::dialect::dialect_for(driver);
    let ask = async |h: &mut Harness, sql: &str| {
        h.next_query += 1;
        let explain = d.explain_sql(sql).unwrap();
        let options = QueryOptions::new(Caller::Board);
        h.engine
            .query(QueryId(h.next_query), h.conn, explain, options)
            .await
    };
    let tab = TabId(14);
    h.set(false, None);
    h.run(tab, "DROP TABLE IF EXISTS tangul_plan_test").await;
    h.run(tab, "CREATE TABLE tangul_plan_test (id INT)").await;
    let out = ask(h, "SELECT count(*) FROM tangul_plan_test")
        .await
        .unwrap();
    let plan = out.results[0].cell(0, 0).unwrap().to_string();
    let cost = d
        .plan_cost(&plan)
        .unwrap_or_else(|| panic!("no cost in {plan}"));
    assert!(cost < tangul_assist::dialect::HEAVY_COST, "{cost}");
    assert!(ask(h, "SELECT * FROM tangul_no_such_table").await.is_err());
    h.run(tab, "DROP TABLE tangul_plan_test").await;
}

/// The performance boards (`tangul_assist::perf`) against the real server: the facts
/// query sees what the server has (statement statistics on, as the dev databases
/// are set up), and every tile of every board runs as a board's read. A table with a
/// unique index, an unused one, a duplicate of it and (Postgres) a foreign key
/// without an index: each shows where it belongs, the unique one never as unused.
async fn perf_board_checks(h: &mut Harness, driver: DriverKind) {
    use tangul_assist::perf::{Facts, Kind, Stats};
    let d = tangul_assist::dialect::dialect_for(driver);
    let tab = TabId(15);
    h.set(false, None);
    if driver == DriverKind::Postgres {
        h.run(tab, "CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
            .await;
    }
    for sql in [
        "DROP TABLE IF EXISTS tangul_perf_child",
        "DROP TABLE IF EXISTS tangul_perf_parent",
        "CREATE TABLE tangul_perf_parent (id INT PRIMARY KEY, code INT, note VARCHAR(20))",
        "CREATE UNIQUE INDEX tangul_perf_code ON tangul_perf_parent (code)",
        "CREATE INDEX tangul_perf_note ON tangul_perf_parent (note)",
        "CREATE INDEX tangul_perf_note_again ON tangul_perf_parent (note)",
        "CREATE TABLE tangul_perf_child (id INT PRIMARY KEY, parent_id INT, \
         CONSTRAINT tangul_perf_fk FOREIGN KEY (parent_id) REFERENCES tangul_perf_parent (id))",
        // Opened once, so usage statistics know its indexes.
        "SELECT count(*) FROM tangul_perf_parent",
    ] {
        let out = h.run(tab, sql).await;
        assert_eq!(out.error, None, "{sql}");
    }

    let board_read = QueryOptions::new(Caller::Board);
    h.next_query += 1;
    let out = h
        .engine
        .query(
            QueryId(h.next_query),
            h.conn,
            d.perf_facts_sql().unwrap(),
            board_read.clone(),
        )
        .await
        .unwrap();
    let row = &out.results[0];
    let cells: Vec<(&str, Option<&str>)> = (row.columns().iter().enumerate())
        .map(|(c, col)| (col.name.as_str(), row.cell(0, c)))
        .collect();
    let facts = Facts::read(&cells);
    assert!(facts.version.0 >= 8, "{facts:?}");
    assert_eq!(facts.statements, Stats::Yes, "{facts:?}");

    let offers = d.perf_boards(&facts);
    assert!(offers.iter().all(|o| o.unavailable.is_none()), "{offers:?}");
    let tiles: Vec<(Kind, &tangul_assist::perf::Tile)> = offers
        .iter()
        .flat_map(|o| o.board.tiles.iter().map(move |t| (o.board.kind, t)))
        .collect();
    h.next_query += 1;
    let results = h
        .engine
        .query_batch(
            QueryId(h.next_query),
            h.conn,
            tiles.iter().map(|(_, t)| t.sql.clone()).collect(),
            board_read,
        )
        .await
        .unwrap();
    let mut by_title = std::collections::HashMap::new();
    for ((kind, tile), result) in tiles.iter().zip(&results) {
        let out = result
            .as_ref()
            .unwrap_or_else(|e| panic!("{driver:?} {kind:?} \"{}\": {e}", tile.title));
        by_title.insert(tile.title.as_str(), out.results[0].clone());
    }
    // The values of `column` in the tile titled `title`.
    let column = |title: &str, column: &str| -> Vec<String> {
        let result = by_title
            .get(title)
            .unwrap_or_else(|| panic!("no tile {title}"));
        let c = (result.columns().iter())
            .position(|col| col.name == column)
            .unwrap_or_else(|| panic!("{title} has no column {column}"));
        (0..result.row_count())
            .filter_map(|r| result.cell(r, c).map(str::to_string))
            .collect()
    };
    let unused = match driver {
        DriverKind::Postgres => "Unused indexes, largest first",
        _ => "Unused indexes, on the largest tables first",
    };
    let unused = column(unused, "index");
    assert!(unused.iter().any(|i| i == "tangul_perf_note"), "{unused:?}");
    assert!(
        !unused.iter().any(|i| i == "tangul_perf_code"),
        "unique: {unused:?}"
    );
    let duplicates = column("Duplicate and redundant indexes", "index");
    let covered_by = column("Duplicate and redundant indexes", "covered_by");
    let pair = duplicates
        .iter()
        .zip(&covered_by)
        .find(|(i, _)| *i == "tangul_perf_note_again");
    assert_eq!(
        pair.map(|(_, by)| by.as_str()),
        Some("tangul_perf_note"),
        "{duplicates:?} {covered_by:?}"
    );
    assert!(
        !duplicates.iter().any(|i| i == "tangul_perf_note"),
        "one of the pair"
    );
    if driver == DriverKind::Postgres {
        let keys = column("Foreign keys without an index", "foreign_key");
        assert!(keys.iter().any(|k| k == "tangul_perf_fk"), "{keys:?}");
    }
    let tables = column("Tables without a primary key", "table");
    assert!(
        !tables.iter().any(|t| t.starts_with("tangul_perf")),
        "{tables:?}"
    );

    h.run(tab, "DROP TABLE tangul_perf_child").await;
    h.run(tab, "DROP TABLE tangul_perf_parent").await;
}

/// A read that runs for others (here a board's) waits only so long for a lock: a
/// migration's `ALTER TABLE` holding one doesn't keep it waiting until the time limit.
async fn lock_wait_checks(h: &mut Harness) {
    let tab = TabId(13);
    h.set(false, None);
    h.run(tab, "DROP TABLE IF EXISTS tangul_lock_test").await;
    h.run(tab, "CREATE TABLE tangul_lock_test (id INT)").await;
    h.run(tab, "BEGIN").await;
    h.run(tab, "LOCK TABLE tangul_lock_test IN ACCESS EXCLUSIVE MODE")
        .await;
    h.next_query += 1;
    let started = std::time::Instant::now();
    let out = h
        .engine
        .query_batch(
            QueryId(h.next_query),
            h.conn,
            vec!["SELECT count(*) FROM tangul_lock_test".into()],
            QueryOptions::new(Caller::Board),
        )
        .await
        .unwrap();
    let error = out[0].as_ref().unwrap_err();
    assert!(error.message.contains("lock timeout"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(15));
    h.run(tab, "ROLLBACK").await;
    h.run(tab, "DROP TABLE tangul_lock_test").await;
}

#[tokio::test]
async fn mysql() {
    let Some(cfg) = config("TANGUL_TEST_MYSQL") else {
        eprintln!("TANGUL_TEST_MYSQL not set, skipping");
        return;
    };
    common_checks(DriverKind::Mysql, cfg.clone(), "SELECT SLEEP(30)").await;
    schema_checks(DriverKind::Mysql, cfg.clone()).await;
    writable_checks(DriverKind::Mysql, cfg.clone()).await;

    let mut h = Harness::connect(DriverKind::Mysql, cfg).await;
    let out = h
        .run(
            TabId(1),
            "CREATE TEMPORARY TABLE t (id int); INSERT INTO t VALUES (1),(2); SELECT * FROM t",
        )
        .await;
    assert_eq!(out.error, None);
    assert_eq!(out.result.unwrap().row_count(), 2);

    // Binary data is shown as hex instead of broken UTF-8.
    let out = h.run(TabId(1), "SELECT UNHEX('DEADBEEF') AS b").await;
    assert_eq!(out.result.unwrap().cell(0, 0), Some("0xdeadbeef"));

    read_only_checks(&mut h, "SET SESSION TRANSACTION READ WRITE").await;
    // `max_execution_time` ends a SLEEP() early without an error (it returns 1), so
    // the statement over the limit is a long read instead.
    time_limit_checks(
        &mut h,
        "SELECT count(*) FROM information_schema.columns a, information_schema.columns b, \
         information_schema.columns c",
        "SELECT SLEEP(2)",
    )
    .await;
    h.run(TabId(1), "DROP FUNCTION IF EXISTS tangul_ai_sneak")
        .await;
    // DETERMINISTIC: with binary logging on (MySQL 8 default) it can't be created
    // otherwise.
    assistant_checks(
        &mut h,
        Some((
            "CREATE FUNCTION tangul_ai_sneak() RETURNS INT DETERMINISTIC MODIFIES SQL DATA \
             BEGIN INSERT INTO tangul_ai_test VALUES (99); RETURN 1; END",
            "SELECT tangul_ai_sneak()",
        )),
    )
    .await;
    board_checks(&mut h, "SELECT tangul_ai_sneak()").await;
    plan_checks(&mut h, DriverKind::Mysql).await;
    perf_board_checks(&mut h, DriverKind::Mysql).await;
    editor_checks(&mut h, DriverKind::Mysql, "SELECT tangul_ai_sneak()").await;
    h.run(TabId(1), "DROP FUNCTION tangul_ai_sneak").await;
}

/// Through the SSH bastion to Postgres: an unknown host key is reported (not
/// accepted), and after trusting it the connection works. Postgres is
/// `TANGUL_TEST_SSH_DB` as the bastion sees it (`postgres:5432` in Docker).
#[tokio::test]
async fn ssh_tunnel() {
    let Some(url) = std::env::var("TANGUL_TEST_SSH").ok() else {
        eprintln!("TANGUL_TEST_SSH not set, skipping");
        return;
    };
    let (creds, hostport) = url.split_once('@').expect("user:pw@host:port");
    let (user, password) = creds.split_once(':').expect("user:pw");
    let (host, port) = hostport.split_once(':').expect("host:port");
    let db = std::env::var("TANGUL_TEST_SSH_DB").unwrap_or_else(|_| "postgres:5432".into());
    let (db_host, db_port) = db.split_once(':').expect("TANGUL_TEST_SSH_DB: host:port");
    let known_hosts =
        std::env::temp_dir().join(format!("tangul-known-hosts-{}", std::process::id()));
    let _ = std::fs::remove_file(&known_hosts);
    // SAFETY: only this test reads the variable (in the tunnel code it starts).
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("TANGUL_KNOWN_HOSTS", &known_hosts)
    };

    let ssh = SshTarget {
        config: SshConfig {
            host: host.into(),
            port: port.parse().unwrap(),
            user: user.into(),
            auth: SshAuth::Password,
            key_path: String::new(),
        },
        secret: Some(password.into()),
    };
    let cfg = ConnectConfig {
        host: db_host.into(),
        port: db_port.parse().expect("TANGUL_TEST_SSH_DB port"),
        user: "postgres".into(),
        password: None,
        database: "postgres".into(),
        tls: TlsMode::Disable,
    };
    let (engine, events) = tangul_engine::start_with(EngineConfig::isolated());
    let connect = |ssh: &SshTarget| Command::Connect {
        conn: ConnId(1),
        driver: DriverKind::Postgres,
        cfg: cfg.clone(),
        ssh: Some(ssh.clone()),
    };
    let next = || async {
        tokio::time::timeout(Duration::from_secs(30), events.recv())
            .await
            .expect("timeout")
            .expect("engine gone")
    };

    engine.send(connect(&ssh));
    let (host, port, key) = loop {
        match next().await {
            Event::HostKeyUnknown {
                host,
                port,
                key,
                fingerprint,
                ..
            } => {
                assert!(fingerprint.starts_with("SHA256:"));
                break (host, port, key);
            }
            Event::Connected { .. } => panic!("unknown host key was accepted"),
            Event::ConnectFailed { error, .. } => panic!("connect failed: {error}"),
            _ => {}
        }
    };
    engine.send(Command::TrustHostKey { host, port, key });
    engine.send(connect(&ssh));
    loop {
        match next().await {
            Event::Connected { .. } => break,
            Event::ConnectFailed { error, .. } => panic!("connect failed: {error}"),
            Event::HostKeyUnknown { .. } => panic!("trusted key not found"),
            _ => {}
        }
    }
    engine.send(Command::Execute {
        query: QueryId(1),
        tab: TabId(1),
        conn: ConnId(1),
        sql: "SELECT 42".into(),
        approval: Approval::None,
    });
    loop {
        if let Event::Query {
            event: QueryEvent::Finished { error, .. },
            ..
        } = next().await
        {
            assert_eq!(error, None);
            break;
        }
    }

    // Wrong password: a clear auth error, no hang.
    let bad = SshTarget {
        secret: Some("wrong".into()),
        ..ssh
    };
    engine.send(Command::Connect {
        conn: ConnId(2),
        driver: DriverKind::Postgres,
        cfg: cfg.clone(),
        ssh: Some(bad),
    });
    loop {
        match next().await {
            Event::ConnectFailed {
                conn: ConnId(2),
                error,
            } => {
                assert!(error.contains("authentication"), "{error}");
                break;
            }
            Event::Connected { conn: ConnId(2) } => panic!("wrong password accepted"),
            _ => {}
        }
    }
    let _ = std::fs::remove_file(&known_hosts);
}
