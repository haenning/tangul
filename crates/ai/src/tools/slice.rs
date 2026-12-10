//! `schema_slice`: the part of the schema a question is about.

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tangul_assist::digest::digest;
use tangul_assist::slice::{MAX_TABLES, join_condition, render, slice};

use crate::ctx::Ctx;
use crate::tool::{Tool, ToolError, ToolOutput, input, schema_of};

pub(crate) struct SchemaSlice;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// The question in the user's words, e.g. `revenue per customer last month`.
    question: String,
    /// A name from list_connections; can be left out when there is only one.
    connection: Option<String>,
    /// Matching tables at most (default 8); their neighbours come on top.
    max_tables: Option<usize>,
}

#[derive(Debug, Serialize, PartialEq)]
struct Table {
    name: String,
    why: Vec<String>,
    /// The whole table (none for a table only there to join others).
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    /// How a table only there to join others joins them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    joins: Vec<String>,
    /// Close relatives folded into it (audit copies, backups, …).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    relatives: Vec<String>,
}

#[async_trait]
impl Tool for SchemaSlice {
    fn name(&self) -> &'static str {
        "schema_slice"
    }

    fn description(&self) -> &'static str {
        "Start here for a question about the data: the tables it is about (matched by \
         names, comments and enum values) with their columns, keys, references, enum \
         values and comments (wide tables: keys and the columns that matched), their \
         close relatives such as audit copies in one line, and how the tables between \
         and around them join. Then describe_table for all columns and find_join_path \
         for longer joins."
    }

    fn input_schema(&self) -> Value {
        schema_of::<Input>()
    }

    async fn call(&self, ctx: &Ctx, value: Value) -> Result<ToolOutput, ToolError> {
        let Input {
            question,
            connection,
            max_tables,
        } = input(value)?;
        super::common_values::ensure(ctx, connection.as_deref()).await;
        let conn = ctx.conn(connection.as_deref())?;
        let max = max_tables.unwrap_or(MAX_TABLES).clamp(1, 30);
        let found = slice(
            &conn.schema,
            &conn.usage,
            &conn.known_values,
            &question,
            max,
        );
        let text = if found.is_empty() {
            format!(
                "No table matches \"{question}\"; try other words with search_schema, or \
                 list the tables with a query."
            )
        } else {
            render(&conn.schema, &found)
        };
        let tables: Vec<Table> = found
            .into_iter()
            .map(|t| Table {
                name: conn.schema.sql_name(t.table),
                digest: t.joins.is_empty().then(|| digest(&conn.schema, t.table)),
                joins: t
                    .joins
                    .iter()
                    .map(|s| join_condition(&conn.schema, s))
                    .collect(),
                why: t.why,
                relatives: t
                    .relatives
                    .iter()
                    .map(|(r, _)| conn.schema.sql_name(*r))
                    .collect(),
            })
            .collect();
        Ok(ToolOutput::new(&tables, text))
    }
}
