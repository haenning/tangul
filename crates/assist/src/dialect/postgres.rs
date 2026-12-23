use tangul_core::DriverKind;

use crate::lexer::Lexing;
use crate::perf::{Facts, Offer};
use crate::vector::{Metric, VectorKind, VectorType};

use super::{AI_CONNECTION_LIMIT, Dialect, Namespace, Syntax, Upsert, quote_ident};

mod perf;

pub(super) struct Postgres;

impl Dialect for Postgres {
    fn kind(&self) -> DriverKind {
        DriverKind::Postgres
    }

    fn namespace(&self) -> Namespace {
        Namespace::Schema
    }

    fn default_schema(&self, _database: &str) -> Option<String> {
        Some("public".into())
    }

    fn plain_letter(&self, c: char) -> bool {
        c.is_ascii_lowercase()
    }

    fn quote(&self, ident: &str) -> String {
        format!("\"{}\"", ident.replace('"', "\"\""))
    }

    fn string(&self, value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn text_match(&self, column: &str) -> (String, &'static str) {
        (format!("CAST({column} AS text)"), "ILIKE")
    }

    fn before_next_day(&self, column: &str, day: &str) -> String {
        format!("{column} < CAST({day} AS date) + 1")
    }

    fn statement_keywords(&self) -> &'static [&'static str] {
        &[
            "SELECT",
            "WITH",
            "INSERT INTO",
            "UPDATE",
            "DELETE FROM",
            "EXPLAIN ANALYZE",
            "BEGIN",
            "COMMIT",
            "ROLLBACK",
            "TRUNCATE",
            "CREATE TABLE",
            "ALTER TABLE",
            "DROP TABLE",
            "VACUUM",
        ]
    }

    fn functions(&self) -> &'static [&'static str] {
        &[
            "count",
            "sum",
            "avg",
            "min",
            "max",
            "coalesce",
            "nullif",
            "lower",
            "upper",
            "length",
            "trim",
            "now",
            "date_trunc",
            "extract",
            "to_char",
            "string_agg",
            "array_agg",
            "jsonb_build_object",
            "jsonb_agg",
            "generate_series",
            "cast",
            "round",
            "concat",
            "date_part",
            "age",
            "to_timestamp",
            "to_date",
            "greatest",
            "least",
            "abs",
            "replace",
            "substring",
            "split_part",
            "regexp_replace",
            "row_number",
            "rank",
            "dense_rank",
            "lag",
            "lead",
            "first_value",
            "percentile_cont",
            "bool_or",
            "unnest",
            "jsonb_array_elements",
        ]
    }

    fn interval_units(&self) -> &'static [&'static str] {
        &["DAY", "HOUR", "MINUTE", "MONTH", "YEAR", "SECOND"]
    }

    fn interval_text_units(&self) -> &'static [&'static str] {
        &["day", "hour", "minute", "week", "month", "year", "second"]
    }

    fn date_fields(&self) -> &'static [&'static str] {
        &[
            "YEAR", "MONTH", "DAY", "HOUR", "WEEK", "QUARTER", "DOW", "DOY", "EPOCH", "MINUTE",
            "SECOND", "ISODOW",
        ]
    }

    fn cast_types(&self) -> &'static [&'static str] {
        &[
            "int",
            "bigint",
            "numeric",
            "text",
            "date",
            "timestamp",
            "timestamptz",
            "boolean",
            "varchar",
            "uuid",
            "jsonb",
            "interval",
            "float8",
        ]
    }

    fn string_choices(&self, function: &str, arg: usize) -> &'static [&'static str] {
        match (function, arg) {
            ("date_trunc", 0) => &[
                "day", "week", "month", "hour", "year", "quarter", "minute", "second",
            ],
            ("date_part", 0) => &[
                "year", "month", "day", "hour", "dow", "week", "quarter", "epoch", "minute", "doy",
            ],
            ("to_char", 1) => &[
                "YYYY-MM-DD",
                "YYYY-MM",
                "YYYY-MM-DD HH24:MI",
                "HH24:MI",
                "Day",
            ],
            _ => &[],
        }
    }

    fn date_values(&self) -> &'static [&'static str] {
        &[
            "CURRENT_DATE",
            "NOW() - INTERVAL '7 days'",
            "CURRENT_DATE - INTERVAL '30 days'",
            "DATE_TRUNC('month', NOW())",
        ]
    }

    fn syntax(&self) -> Syntax {
        Syntax {
            ilike: true,
            regexp: false,
            returning: true,
            nulls_order: true,
            full_join: true,
            rollup: false,
            upsert: Upsert::OnConflict,
            default_values: true,
            insert_set: false,
            update_from: true,
            delete_using: true,
        }
    }

    /// Tables it may write to, or drop: owned by it or a role it belongs to
    /// (superusers pass every check).
    fn writable_tables_sql(&self) -> Option<&'static str> {
        Some(
            "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r', 'p') \
               AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
               AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%' \
               AND (has_table_privilege(c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE') \
                    OR pg_has_role(c.relowner, 'MEMBER'))",
        )
    }

    /// Read-only by grants, and by default for its sessions as a second line; its
    /// sessions stop a statement after 5 minutes and an idle transaction after one
    /// (tangul sets its own statement limit per session).
    fn readonly_account_sql(
        &self,
        user: &str,
        password: &str,
        database: &str,
        schemas: &[String],
    ) -> Option<Vec<String>> {
        let role = quote_ident(self, user);
        let mut sql = vec![
            format!(
                "CREATE ROLE {role} LOGIN PASSWORD {} CONNECTION LIMIT {AI_CONNECTION_LIMIT}",
                self.string(password)
            ),
            format!("ALTER ROLE {role} SET default_transaction_read_only = on"),
            format!("ALTER ROLE {role} SET statement_timeout = '5min'"),
            format!("ALTER ROLE {role} SET idle_in_transaction_session_timeout = '1min'"),
            format!(
                "GRANT CONNECT ON DATABASE {} TO {role}",
                quote_ident(self, database)
            ),
        ];
        for schema in schemas {
            let schema = quote_ident(self, schema);
            sql.push(format!("GRANT USAGE ON SCHEMA {schema} TO {role}"));
            sql.push(format!(
                "GRANT SELECT ON ALL TABLES IN SCHEMA {schema} TO {role}"
            ));
            sql.push(format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA {schema} GRANT SELECT ON TABLES TO {role}"
            ));
        }
        Some(sql)
    }

    fn lexing(&self) -> Lexing {
        Lexing {
            nested_comments: true,
            ..Lexing::default()
        }
    }

    fn array_syntax(&self) -> bool {
        true
    }

    fn perf_facts_sql(&self) -> Option<&'static str> {
        Some(perf::FACTS)
    }

    /// `pg_stats` only has rows for columns the user may read.
    fn common_values_sql(&self) -> Option<&'static str> {
        Some(
            "SELECT schemaname, tablename, attname, most_common_vals::text \
             FROM pg_catalog.pg_stats \
             WHERE schemaname NOT IN ('pg_catalog', 'information_schema') \
             AND schemaname NOT LIKE 'pg_toast%' AND schemaname NOT LIKE 'pg_temp%' \
             AND most_common_vals IS NOT NULL AND n_distinct BETWEEN 1 AND 50",
        )
    }

    /// An array's text: `{open,paid,"with space","a \"quote\"",NULL}`; `NULL`s and
    /// nested arrays (array columns) are left out.
    fn common_values(&self, cell: &str) -> Vec<String> {
        let Some(inner) = cell.strip_prefix('{').and_then(|c| c.strip_suffix('}')) else {
            return Vec::new();
        };
        if inner.starts_with('{') {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut chars = inner.chars().peekable();
        while chars.peek().is_some() {
            let mut value = String::new();
            let quoted = chars.peek() == Some(&'"');
            if quoted {
                chars.next();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => value.extend(chars.next()),
                        '"' => break,
                        c => value.push(c),
                    }
                }
                // Up to the comma after the closing quote.
                for c in chars.by_ref() {
                    if c == ',' {
                        break;
                    }
                }
            } else {
                for c in chars.by_ref() {
                    if c == ',' {
                        break;
                    }
                    value.push(c);
                }
            }
            if quoted || !value.eq_ignore_ascii_case("null") {
                out.push(value);
            }
        }
        out
    }

    fn perf_boards(&self, facts: &Facts) -> Vec<Offer> {
        perf::boards(facts)
    }

    fn vector_type(&self, data_type: &str) -> Option<VectorType> {
        // `extensions.vector(3)` where the extension's schema isn't on the path.
        let t = data_type.trim().to_ascii_lowercase();
        let t = match t.split_once('(') {
            Some((name, _)) => &t[name.rfind('.').map_or(0, |i| i + 1)..],
            None => &t[t.rfind('.').map_or(0, |i| i + 1)..],
        };
        let (name, dims) = match t.split_once('(') {
            Some((name, rest)) => (name, Some(rest.strip_suffix(')')?.trim().parse().ok()?)),
            None => (t, None),
        };
        let kind = match name.trim() {
            "vector" => VectorKind::Dense,
            "halfvec" => VectorKind::Half,
            "sparsevec" => VectorKind::Sparse,
            _ => return None,
        };
        Some(VectorType { kind, dims })
    }

    fn distance_operator(&self, metric: Metric) -> Option<&'static str> {
        Some(match metric {
            Metric::L2 => "<->",
            Metric::Inner => "<#>",
            Metric::Cosine => "<=>",
            Metric::L1 => "<+>",
        })
    }

    fn opclass_metric(&self, opclass: &str) -> Option<Metric> {
        let rest = ["vector_", "halfvec_", "sparsevec_"]
            .iter()
            .find_map(|p| opclass.strip_prefix(p))?;
        Some(match rest {
            "l2_ops" => Metric::L2,
            "ip_ops" => Metric::Inner,
            "cosine_ops" => Metric::Cosine,
            "l1_ops" => Metric::L1,
            _ => return None,
        })
    }

    fn vector_profile_sql(&self, table: &str, column: &str, ty: VectorType) -> Option<String> {
        let c = column;
        let norm = match ty.kind {
            VectorKind::Dense => format!("vector_norm({c})"),
            VectorKind::Half | VectorKind::Sparse => format!("l2_norm({c})"),
        };
        // A sparse vector's dimensions are its type's.
        let dims = match ty.kind {
            VectorKind::Sparse => String::new(),
            _ => format!(
                "  min(vector_dims({c})) AS min_dims,\n  max(vector_dims({c})) AS max_dims,\n"
            ),
        };
        Some(format!(
            "-- Profile of the vectors in {c}: normalized when every norm is 1\n\
             SELECT\n  count(*) AS rows,\n  count(*) - count({c}) AS nulls,\n{dims}  \
             round(min({norm})::numeric, 4) AS min_norm,\n  \
             round(max({norm})::numeric, 4) AS max_norm,\n  \
             coalesce(bool_and(abs({norm} - 1) < 0.001), false) AS normalized,\n  \
             count({c}) - count(DISTINCT {c}) AS duplicates\nFROM {table}"
        ))
    }

    fn table_sample(&self, table: &str, percent: f64) -> Option<String> {
        let percent = (percent.clamp(0.0001, 100.0) * 10_000.0).round() / 10_000.0;
        Some(format!("{table} TABLESAMPLE BERNOULLI ({percent})"))
    }

    fn explain_sql(&self, sql: &str) -> Option<String> {
        Some(format!("EXPLAIN (FORMAT JSON) {sql}"))
    }

    /// `[{"Plan": {"Total Cost": 1234.5, …}}]`
    fn plan_cost(&self, plan: &str) -> Option<f64> {
        let plan: serde_json::Value = serde_json::from_str(plan).ok()?;
        plan.get(0)?.get("Plan")?.get("Total Cost")?.as_f64()
    }

    fn side_effect_functions(&self) -> &'static [&'static str] {
        &[
            "pg_terminate_backend",
            "pg_cancel_backend",
            "pg_reload_conf",
            "pg_rotate_logfile",
            "pg_promote",
            "pg_notify",
            "pg_advisory",
            "set_config",
            "nextval",
            "setval",
            "lo_import",
            "lo_export",
            "lo_unlink",
            "pg_read_file",
            "pg_read_binary_file",
            "pg_ls_dir",
            "pg_file_write",
            "dblink",
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_values_from_an_array() {
        let d = Postgres;
        assert_eq!(
            d.common_values(r#"{open,paid,"with space","a \"quote\"","a\\b",NULL,"NULL"}"#),
            ["open", "paid", "with space", "a \"quote\"", "a\\b", "NULL"]
        );
        assert_eq!(d.common_values("{}"), Vec::<String>::new());
        assert!(d.common_values("{{a,b},{c,d}}").is_empty());
        assert!(d.common_values("not an array").is_empty());
        let sql = d.common_values_sql().unwrap();
        // A read the gate lets readers (the assistant) run, one statement.
        assert!(crate::guard::not_reads(sql).is_empty());
        assert_eq!(crate::guard::not_one_read(sql), None);
    }
}
