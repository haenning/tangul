//! The most common values the server's statistics keep (Postgres: `pg_stats`), so
//! `schema_slice` and `search_schema` find a column by a value in it (`UTILMD`,
//! `contractConfirmation`) without anyone profiling it first.
//!
//! Read at most once per [`PROFILE_TTL`] per AI database user, on the AI's own
//! connection through the gate like `column_profile`'s reads, and only where its
//! values may be read. Kept in memory with the knowledge pool, never on disk. Left
//! out: enum columns (their values are known), anything but text, columns that look
//! like secrets and columns the database's rules redact or hide.
//!
//! [`PROFILE_TTL`]: tangul_service::knowledge::PROFILE_TTL

use std::collections::HashMap;

use tangul_assist::ai_view::{Mode, Rules};
use tangul_assist::profile::{clip, is_secret};
use tangul_assist::schema::SchemaIndex;
use tangul_service::knowledge::ColumnRef;

use super::query::read;
use crate::ctx::Ctx;

/// Rows of the statistics read at most (one per column).
const MAX_COLUMNS: usize = 10_000;

/// Values kept per column at most.
const MAX_VALUES: usize = 20;

/// Reads the server's common values for connection `name` unless they are known
/// already, can't be read here, or may not be. Failures are kept as "none", so they
/// aren't asked for again until the time is up; the tool goes on without them.
pub(crate) async fn ensure(ctx: &Ctx, name: Option<&str>) {
    let Ok(conn) = ctx.conn(name) else {
        return;
    };
    let knowledge = ctx.knowledge();
    if !conn.values.values() || knowledge.has_common_values(&conn.user) {
        return;
    }
    let dialect = conn.schema.dialect();
    let (Some(sql), Ok(session)) = (dialect.common_values_sql(), conn.session()) else {
        return;
    };
    let values = match read(ctx, session, sql.to_string(), MAX_COLUMNS).await {
        Ok(out) => out
            .results
            .last()
            .map(|set| {
                let rows = (0..set.row_count()).map(|r| {
                    let cell = |c| set.cell(r, c).unwrap_or_default();
                    [cell(0), cell(1), cell(2), cell(3)]
                });
                from_rows(&conn.schema, &conn.rules, rows)
            })
            .unwrap_or_default(),
        Err(_) => HashMap::new(),
    };
    knowledge.set_common_values(&conn.user, values);
}

/// Text types: `text`, `varchar(…)`, `character varying`, `char(…)`, `citext`.
fn is_text(data_type: &str) -> bool {
    let t = data_type.to_ascii_lowercase();
    t == "text" || t == "citext" || t.contains("char")
}

/// The values worth keeping of rows of schema, table, column and their values (as
/// the dialect's statistics read answers), by column as the catalog spells it.
pub(crate) fn from_rows<'a>(
    schema: &SchemaIndex,
    rules: &Rules,
    rows: impl IntoIterator<Item = [&'a str; 4]>,
) -> HashMap<ColumnRef, Vec<String>> {
    let dialect = schema.dialect();
    let mut out = HashMap::new();
    for [table_schema, table, column, cell] in rows {
        let Some(ix) = schema.resolve(Some(table_schema), table) else {
            continue;
        };
        let Some(meta) = schema
            .columns(ix)
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(column))
        else {
            continue;
        };
        if !is_text(&meta.data_type)
            || schema.enum_of(meta).is_some()
            || is_secret(&meta.name)
            || rules.mode(&meta.schema, &meta.table, &meta.name) != Mode::Visible
        {
            continue;
        }
        let values: Vec<String> = dialect
            .common_values(cell)
            .iter()
            .take(MAX_VALUES)
            .map(|v| clip(v))
            .collect();
        if !values.is_empty() {
            out.insert(
                (meta.schema.clone(), meta.table.clone(), meta.name.clone()),
                values,
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use tangul_assist::dialect::dialect_for;
    use tangul_core::ai_view::AiColumns;
    use tangul_core::{ColumnMeta, DriverKind, EnumInfo, SchemaInfo, TableInfo};

    use super::*;

    #[test]
    fn only_visible_text_columns_that_are_no_enums_or_secrets() {
        let col = |name: &str, ty: &str| ColumnMeta {
            schema: "app".into(),
            table: "Orders".into(),
            name: name.into(),
            data_type: ty.into(),
            enum_type: (ty == "app.state").then(|| "app.state".into()),
            ..Default::default()
        };
        let info = SchemaInfo {
            tables: vec![TableInfo {
                schema: "app".into(),
                name: "Orders".into(),
                ..Default::default()
            }],
            columns: vec![
                col("kind", "character varying(20)"),
                col("state", "app.state"),
                col("amount", "integer"),
                col("api_token", "text"),
                col("email", "text"),
                col("note", "text"),
            ],
            enums: vec![EnumInfo {
                schema: "app".into(),
                name: "state".into(),
                values: vec!["a".into()],
                comment: None,
            }],
            ..Default::default()
        };
        let schema = SchemaIndex::new(info, dialect_for(DriverKind::Postgres), None);
        let columns: AiColumns =
            serde_json::from_str(r#"{"redact": ["..email"], "hide": []}"#).unwrap();
        let rules = Rules::new(&columns);
        let long = format!("{{{}}}", "x".repeat(300));
        let many = format!(
            "{{{}}}",
            (0..30)
                .map(|i| format!("v{i}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let got = from_rows(
            &schema,
            &rules,
            [
                ["app", "orders", "kind", "{UTILMD,\"MS CONS\",NULL}"],
                ["app", "Orders", "state", "{a}"],
                ["app", "Orders", "amount", "{1,2}"],
                ["app", "Orders", "api_token", "{secret}"],
                ["app", "Orders", "email", "{a@b.c}"],
                ["app", "Orders", "note", &long],
                ["app", "gone", "kind", "{x}"],
                ["app", "Orders", "gone", "{x}"],
            ],
        );
        let key = |c: &str| ("app".to_string(), "Orders".to_string(), c.to_string());
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[&key("kind")], ["UTILMD", "MS CONS"]);
        assert!(got[&key("note")][0].chars().count() < 300);
        let got = from_rows(&schema, &rules, [["app", "Orders", "kind", many.as_str()]]);
        assert_eq!(got[&key("kind")].len(), MAX_VALUES);
    }
}
