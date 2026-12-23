use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use mysql_async::{
    Conn, Opts, OptsBuilder, Row, SslOpts, Value, consts::StatusFlags, prelude::Queryable,
};
use tangul_core::{
    CatalogExtras, CheckInfo, ColumnInfo, ColumnMeta, ConnectConfig, EnumInfo, ForeignKey,
    IndexInfo, RoutineInfo, RowBatch, TableInfo, TableKind, TlsMode, ViewDef,
};

use crate::{BATCH_ROWS, CancelHandle, Driver, ExecEvent, Session, Sink, SqlError, catalog_part};

/// The server's own schemas, left out of the catalog.
const SYSTEM_SCHEMAS: &str = "('mysql','information_schema','performance_schema','sys')";

pub struct MysqlDriver;

fn opts(cfg: &ConnectConfig, tls: bool) -> Opts {
    let mut b = OptsBuilder::default()
        .ip_or_hostname(cfg.host.clone())
        .tcp_port(cfg.port)
        .user(Some(cfg.user.clone()))
        .pass(cfg.password.clone())
        .prefer_socket(false);
    if !cfg.database.is_empty() {
        b = b.db_name(Some(cfg.database.clone()));
    }
    if tls {
        // Encrypt without verification, same semantics as the Postgres driver.
        // TODO(tls): add verified modes.
        b = b.ssl_opts(
            SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true),
        );
    }
    b.into()
}

#[async_trait]
impl Driver for MysqlDriver {
    async fn connect(&self, cfg: &ConnectConfig) -> Result<Box<dyn Session>> {
        let conn = match cfg.tls {
            TlsMode::Disable => Conn::new(opts(cfg, false)).await?,
            TlsMode::Require => Conn::new(opts(cfg, true)).await?,
            // mysql_async has no native "prefer": try TLS first, fall back to plain.
            TlsMode::Prefer => match Conn::new(opts(cfg, true)).await {
                Ok(c) => c,
                Err(_) => Conn::new(opts(cfg, false)).await?,
            },
        };
        let cancel = Arc::new(MysqlCancel {
            opts: conn.opts().clone(),
            conn_id: conn.id(),
        });
        Ok(Box::new(MysqlSession {
            conn: Some(conn),
            cancel,
            in_transaction: false,
        }))
    }
}

struct MysqlSession {
    // Option so `close` can move the connection out for a clean disconnect.
    conn: Option<Conn>,
    cancel: Arc<MysqlCancel>,
    in_transaction: bool,
}

impl MysqlSession {
    fn conn(&mut self) -> Result<&mut Conn> {
        self.conn
            .as_mut()
            .ok_or_else(|| anyhow!("connection closed"))
    }
}

#[async_trait]
impl Session for MysqlSession {
    async fn execute(&mut self, sql: &str, row_limit: usize, sink: Sink<'_>) -> Result<()> {
        let conn = self.conn()?;
        let result = run_text(conn, sql, row_limit, sink)
            .await
            .map_err(|e| with_position(e, sql));
        // The server reports the transaction state in every OK packet.
        self.in_transaction = self
            .conn
            .as_ref()
            .and_then(|c| c.last_ok_packet())
            .map(|ok| {
                ok.status_flags()
                    .contains(StatusFlags::SERVER_STATUS_IN_TRANS)
            })
            .unwrap_or(self.in_transaction);
        result
    }

    fn in_transaction(&self) -> bool {
        self.in_transaction
    }

    async fn set_read_only(&mut self, on: bool) -> Result<()> {
        let mode = if on { "READ ONLY" } else { "READ WRITE" };
        self.conn()?
            .query_drop(format!("SET SESSION TRANSACTION {mode}"))
            .await?;
        Ok(())
    }

    /// MySQL limits `SELECT`s by `max_execution_time` (ms); MariaDB limits every
    /// statement by `max_statement_time` (seconds). 0 is no limit for both.
    async fn set_statement_timeout(&mut self, limit: Option<std::time::Duration>) -> Result<()> {
        let conn = self.conn()?;
        let ms = limit.map_or(0, |l| l.as_millis());
        if conn
            .query_drop(format!("SET SESSION max_execution_time = {ms}"))
            .await
            .is_ok()
        {
            return Ok(());
        }
        let secs = limit.map_or(0., |l| l.as_secs_f64());
        conn.query_drop(format!("SET SESSION max_statement_time = {secs}"))
            .await
            .map_err(|e| anyhow!("could not limit the statement time: {e}"))
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        self.cancel.clone()
    }

    async fn validate(&mut self, sql: &str) -> Result<()> {
        /// ER_UNSUPPORTED_PS: statements the prepared protocol can't take (USE, …).
        const UNSUPPORTED: u16 = 1295;
        let conn = self.conn()?;
        match conn.prep(sql).await {
            Ok(stmt) => Ok(conn.close(stmt).await?),
            Err(mysql_async::Error::Server(e)) if e.code == UNSUPPORTED => Ok(()),
            Err(e) => Err(with_position(e.into(), sql)),
        }
    }

    async fn list_tables(&mut self) -> Result<Vec<TableInfo>> {
        let sql = format!(
            "SELECT table_schema, table_name, table_type, table_comment, table_rows, \
               data_length + index_length, create_options \
             FROM information_schema.tables \
             WHERE table_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY 1, 2"
        );
        type Row = (
            String,
            String,
            String,
            Option<String>,
            Option<u64>,
            Option<u64>,
            Option<String>,
        );
        let rows: Vec<Row> = self.conn()?.query(sql).await?;
        Ok(rows
            .into_iter()
            .map(|(schema, name, kind, comment, rows, size, options)| {
                let view = kind.contains("VIEW");
                TableInfo {
                    schema,
                    name,
                    kind: if view {
                        TableKind::View
                    } else if options.is_some_and(|o| o.contains("partitioned")) {
                        TableKind::Partitioned
                    } else {
                        TableKind::Table
                    },
                    // A view's comment is always the word VIEW.
                    comment: comment.filter(|c| !c.is_empty() && !view),
                    row_estimate: rows.filter(|_| !view),
                    size_bytes: size.filter(|_| !view),
                }
            })
            .collect())
    }

    async fn list_columns(&mut self) -> Result<Vec<ColumnMeta>> {
        let sql = format!(
            "SELECT table_schema, table_name, column_name, column_type, \
               is_nullable = 'YES', column_key = 'PRI', column_comment, column_default, \
               generation_expression, extra, data_type \
             FROM information_schema.columns \
             WHERE table_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY table_schema, table_name, ordinal_position"
        );
        type Row = (
            String,
            String,
            String,
            String,
            i64,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        );
        let rows: Vec<Row> = self.conn()?.query(sql).await?;
        let some = |s: Option<String>| s.filter(|s| !s.is_empty());
        Ok(rows
            .into_iter()
            .map(
                |(
                    schema,
                    table,
                    name,
                    data_type,
                    nullable,
                    pk,
                    comment,
                    default,
                    generated,
                    extra,
                    base,
                )| {
                    let enum_type = (base == "enum").then(|| format!("{table}.{name}"));
                    let generated = some(generated);
                    ColumnMeta {
                        schema,
                        table,
                        name,
                        data_type,
                        nullable: nullable != 0,
                        primary_key: pk != 0,
                        comment: some(comment),
                        default: some(default).filter(|_| generated.is_none()),
                        generated,
                        identity: extra.is_some_and(|e| e.contains("auto_increment")),
                        enum_type,
                    }
                },
            )
            .collect())
    }

    async fn list_foreign_keys(&mut self) -> Result<Vec<ForeignKey>> {
        // GROUP_CONCAT's SEPARATOR must be a literal; CHAR(31) is not allowed there.
        const SQL: &str = "SELECT constraint_name, table_schema, table_name, \
              referenced_table_schema, referenced_table_name, \
              GROUP_CONCAT(column_name ORDER BY ordinal_position SEPARATOR ','), \
              GROUP_CONCAT(referenced_column_name ORDER BY ordinal_position SEPARATOR ',') \
            FROM information_schema.key_column_usage \
            WHERE referenced_table_name IS NOT NULL \
              AND table_schema NOT IN ('mysql','information_schema','performance_schema','sys') \
            GROUP BY constraint_name, table_schema, table_name, \
              referenced_table_schema, referenced_table_name \
            ORDER BY 2, 3, 1";
        type Row = (String, String, String, String, String, String, String);
        let rows: Vec<Row> = self.conn()?.query(SQL).await?;
        let split = |s: String| s.split(',').map(String::from).collect();
        Ok(rows
            .into_iter()
            .map(
                |(name, schema, table, ref_schema, ref_table, cols, ref_cols)| ForeignKey {
                    name,
                    schema,
                    table,
                    columns: split(cols),
                    ref_schema,
                    ref_table,
                    ref_columns: split(ref_cols),
                },
            )
            .collect())
    }

    async fn catalog_extras(&mut self) -> Result<CatalogExtras> {
        Ok(CatalogExtras {
            indexes: catalog_part("indexes", self.indexes().await),
            checks: catalog_part("check constraints", self.checks().await),
            enums: catalog_part("enums", self.enums().await),
            views: catalog_part("view definitions", self.views().await),
            routines: catalog_part("routines", self.routines().await),
        })
    }

    fn is_alive(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| !c.is_disconnected())
    }

    async fn close(mut self: Box<Self>) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.disconnect().await;
        }
    }
}

async fn run_text(conn: &mut Conn, sql: &str, row_limit: usize, sink: Sink<'_>) -> Result<()> {
    let mut result = conn.query_iter(sql).await?;
    loop {
        let columns = result.columns().unwrap_or_else(|| Arc::from([]));
        if columns.is_empty() {
            // OK packet only (INSERT/UPDATE/DDL ...).
            sink(ExecEvent::StatementDone {
                rows: result.affected_rows(),
            });
            // Advances to the next result set, if any.
            result.next().await?;
        } else {
            sink(ExecEvent::ResultStart(
                columns
                    .iter()
                    .map(|c| ColumnInfo {
                        name: c.name_str().into_owned(),
                    })
                    .collect(),
            ));
            let mut batch = RowBatch::default();
            let mut rows = 0usize;
            let mut truncated = false;
            // `next` returns None at the end of this set and moves to the next one.
            while let Some(row) = result.next().await? {
                rows += 1;
                if rows > row_limit {
                    // TODO(fetch-more): stop reading instead of discarding.
                    if !truncated {
                        truncated = true;
                        sink(ExecEvent::Truncated);
                    }
                    continue;
                }
                push_row(&mut batch, &row, columns.len());
                if batch.rows() >= BATCH_ROWS {
                    sink(ExecEvent::Rows(std::mem::take(&mut batch)));
                }
            }
            if !batch.is_empty() {
                sink(ExecEvent::Rows(batch));
            }
            sink(ExecEvent::StatementDone { rows: rows as u64 });
        }
        if result.is_empty() {
            break;
        }
    }
    Ok(())
}

fn push_row(batch: &mut RowBatch, row: &Row, cols: usize) {
    for i in 0..cols {
        match row.as_ref(i) {
            None | Some(Value::NULL) => batch.push_cell(None),
            Some(Value::Bytes(b)) => match std::str::from_utf8(b) {
                Ok(text) => batch.push_cell(Some(text)),
                // Binary data (BLOB, BINARY, ...) is shown as hex, like Postgres bytea.
                Err(_) => batch.push_cell(Some(&hex(b))),
            },
            // Text protocol only yields bytes; other variants are formatted defensively.
            Some(v) => batch.push_cell(Some(&v.as_sql(true))),
        }
    }
    batch.finish_row();
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

struct MysqlCancel {
    opts: Opts,
    conn_id: u32,
}

#[async_trait]
impl CancelHandle for MysqlCancel {
    /// MySQL has no out-of-band cancel: open a short-lived second connection.
    async fn cancel(&self) -> Result<()> {
        let mut conn = Conn::new(self.opts.clone()).await?;
        conn.query_drop(format!("KILL QUERY {}", self.conn_id))
            .await?;
        conn.disconnect().await?;
        Ok(())
    }
}

/// Server errors become a [`SqlError`] with the position MySQL describes as
/// `near '…' at line N`.
fn with_position(e: anyhow::Error, sql: &str) -> anyhow::Error {
    match e.downcast_ref::<mysql_async::Error>() {
        Some(mysql_async::Error::Server(server)) => {
            let message = e.to_string();
            let position = mysql_near(&server.message, sql)
                .or_else(|| quoted_name_position(&server.message, sql));
            anyhow::anyhow!(SqlError { message, position })
        }
        _ => e,
    }
}

/// For errors without a position that name an object in quotes (MySQL's
/// `Table 'app.x' doesn't exist`, `Unknown column 'u.nme' in 'field list'`): where
/// the last part of the first quoted name appears in `sql`.
fn quoted_name_position(message: &str, sql: &str) -> Option<usize> {
    let start = message.find('\'')? + 1;
    let end = start + message[start..].find('\'')?;
    let name = message[start..end].rsplit('.').next()?;
    if name.is_empty() {
        return None;
    }
    let lower = sql.to_lowercase();
    let needle = name.to_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(&needle) {
        let at = from + i;
        let before = lower[..at].chars().next_back();
        let after = lower[at + needle.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if boundary(before) && boundary(after) {
            return Some(at);
        }
        from = at + needle.len();
    }
    None
}

/// Locates MySQL's `… near '<rest of statement>' at line N` in `sql`. The quoted part
/// is the (possibly cut) remainder of the statement from the error on; empty means
/// the statement ended unexpectedly.
fn mysql_near(message: &str, sql: &str) -> Option<usize> {
    let start = message.find("near '")? + "near '".len();
    let end = start + message[start..].rfind("' at line ")?;
    let near = &message[start..end];
    let line: usize = message[end + "' at line ".len()..]
        .trim()
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .ok()?;
    if near.is_empty() {
        return Some(sql.trim_end().trim_end_matches(';').trim_end().len());
    }
    // The server cuts long snippets; a short prefix is enough to find the spot.
    let probe: String = near.chars().take(24).collect();
    let line_start = sql
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum::<usize>();
    sql.get(line_start..)
        .and_then(|rest| rest.find(&probe))
        .map(|i| line_start + i)
        .or_else(|| sql.find(&probe))
}

impl MysqlSession {
    async fn indexes(&mut self) -> Result<Vec<IndexInfo>> {
        let sql = format!(
            "SELECT table_schema, table_name, index_name, non_unique, column_name, index_type \
             FROM information_schema.statistics \
             WHERE table_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY 1, 2, 3, seq_in_index"
        );
        type Row = (String, String, String, i64, Option<String>, Option<String>);
        let rows: Vec<Row> = self.conn()?.query(sql).await?;
        let mut out: Vec<IndexInfo> = Vec::new();
        for (schema, table, name, non_unique, column, method) in rows {
            // An expression's key part has no column name.
            let column = column.unwrap_or_else(|| "(expression)".into());
            match out.last_mut() {
                Some(i) if i.schema == schema && i.table == table && i.name == name => {
                    i.columns.push(column)
                }
                _ => out.push(IndexInfo {
                    primary: name == "PRIMARY",
                    unique: non_unique == 0,
                    schema,
                    table,
                    name,
                    columns: vec![column],
                    predicate: None,
                    method: method.map(|m| m.to_lowercase()),
                    opclasses: Vec::new(),
                }),
            }
        }
        Ok(out)
    }

    async fn checks(&mut self) -> Result<Vec<CheckInfo>> {
        let sql = format!(
            "SELECT tc.table_schema, tc.table_name, cc.constraint_name, cc.check_clause \
             FROM information_schema.table_constraints tc \
             JOIN information_schema.check_constraints cc \
               ON cc.constraint_schema = tc.constraint_schema \
              AND cc.constraint_name = tc.constraint_name \
             WHERE tc.constraint_type = 'CHECK' AND tc.table_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY 1, 2, 3"
        );
        let rows: Vec<(String, String, String, String)> = self.conn()?.query(sql).await?;
        Ok(rows
            .into_iter()
            .map(|(schema, table, name, expression)| CheckInfo {
                schema,
                table,
                name,
                expression,
            })
            .collect())
    }

    /// MySQL enums belong to a column: named `table.column`.
    async fn enums(&mut self) -> Result<Vec<EnumInfo>> {
        let sql = format!(
            "SELECT table_schema, table_name, column_name, column_type \
             FROM information_schema.columns \
             WHERE data_type = 'enum' AND table_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY 1, 2, ordinal_position"
        );
        let rows: Vec<(String, String, String, String)> = self.conn()?.query(sql).await?;
        Ok(rows
            .into_iter()
            .map(|(schema, table, column, column_type)| EnumInfo {
                schema,
                name: format!("{table}.{column}"),
                values: enum_values(&column_type),
                comment: None,
            })
            .collect())
    }

    async fn views(&mut self) -> Result<Vec<ViewDef>> {
        let sql = format!(
            "SELECT table_schema, table_name, view_definition \
             FROM information_schema.views \
             WHERE table_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY 1, 2"
        );
        let rows: Vec<(String, String, Option<String>)> = self.conn()?.query(sql).await?;
        Ok(rows
            .into_iter()
            .map(|(schema, name, definition)| ViewDef {
                schema,
                name,
                definition: definition.unwrap_or_default(),
            })
            .collect())
    }

    async fn routines(&mut self) -> Result<Vec<RoutineInfo>> {
        let sql = format!(
            "SELECT r.routine_schema, r.routine_name, LOWER(r.routine_type), \
               (SELECT GROUP_CONCAT(CONCAT_WS(' ', p.parameter_mode, p.parameter_name, \
                                              p.dtd_identifier) \
                                    ORDER BY p.ordinal_position SEPARATOR ', ') \
                  FROM information_schema.parameters p \
                 WHERE p.specific_schema = r.routine_schema \
                   AND p.specific_name = r.specific_name AND p.ordinal_position > 0), \
               NULLIF(r.dtd_identifier, ''), r.routine_comment \
             FROM information_schema.routines r \
             WHERE r.routine_schema NOT IN {SYSTEM_SCHEMAS} \
             ORDER BY 1, 2"
        );
        type Row = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = self.conn()?.query(sql).await?;
        Ok(rows
            .into_iter()
            .map(
                |(schema, name, kind, arguments, returns, comment)| RoutineInfo {
                    schema,
                    name,
                    kind,
                    arguments: arguments.unwrap_or_default(),
                    returns,
                    comment: comment.filter(|c| !c.is_empty()),
                },
            )
            .collect())
    }
}

/// The values of a column type like `enum('open','it''s')`, in order.
fn enum_values(column_type: &str) -> Vec<String> {
    let Some(inner) = column_type
        .strip_prefix("enum(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return Vec::new();
    };
    let mut values = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut value = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\'' if chars.peek() == Some(&'\'') => {
                    chars.next();
                    value.push('\'');
                }
                '\'' => break,
                '\\' => value.extend(chars.next()),
                c => value.push(c),
            }
        }
        values.push(value);
    }
    values
}

#[cfg(test)]
mod tests {
    #[test]
    fn enum_values_in_order() {
        use super::enum_values;
        assert_eq!(
            enum_values("enum('open','paid','shipped')"),
            ["open", "paid", "shipped"]
        );
        // Quotes doubled or escaped, commas inside values.
        assert_eq!(
            enum_values(r"enum('it''s','a,b','c\'d')"),
            ["it's", "a,b", "c'd"]
        );
        assert_eq!(enum_values("enum('')"), [""]);
        assert!(enum_values("varchar(10)").is_empty());
    }

    use super::{mysql_near, quoted_name_position};

    #[test]
    fn error_positions() {
        let msg = "ERROR 42000 (1064): You have an error in your SQL syntax; check the manual \
                   that corresponds to your MySQL server version for the right syntax to use \
                   near 'form users' at line 2";
        let sql = "select 1;\nselect * form users";
        assert_eq!(mysql_near(msg, sql), Some(sql.find("form").unwrap()));
        let msg = "… to use near '' at line 1";
        assert_eq!(mysql_near(msg, "select * from;"), Some(13));
        assert_eq!(mysql_near("no position here", "x"), None);

        let sql = "select nme from users u where u.idx = 1";
        assert_eq!(
            quoted_name_position("Unknown column 'u.idx' in 'where clause'", sql),
            Some(sql.find("idx").unwrap())
        );
        assert_eq!(
            quoted_name_position("Table 'app.users' doesn't exist", sql),
            Some(sql.find("users").unwrap())
        );
        // Whole words only.
        assert_eq!(
            quoted_name_position("Unknown column 'u' in 'x'", "select users"),
            None
        );
    }
}
