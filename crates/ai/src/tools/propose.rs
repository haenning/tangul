//! `propose_sql`: SQL for the user to look at and run themselves, opened in a new
//! tab, unrun, on the user's own connection to the database. The assistant never
//! runs it and never gets its result: changes, and queries the user runs
//! themselves (on a schema-only database the only way to hand one over). A result
//! the assistant already got goes over with `run_readonly` and `show` instead.

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tangul_assist::guard;

use super::one_line;
use super::query::Chart;
use crate::ctx::{ChartRequest, Ctx, SqlProposal};
use crate::tool::{Tool, ToolError, ToolOutput, input, schema_of};

pub(crate) struct ProposeSql;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Input {
    /// One tab each, opened in this order.
    queries: Vec<Proposed>,
    /// A name from list_connections; can be left out when there is only one.
    connection: Option<String>,
    /// The tabs open together as a group of this name in the tab bar; an open group
    /// of the same name gets them added.
    group: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Proposed {
    /// The statements, as the user should run them.
    sql: String,
    /// The tab's title.
    title: Option<String>,
    /// One line on what it does and why, shown above it.
    note: Option<String>,
    /// A query's result as this chart once the user runs it, instead of the grid.
    /// Label columns first, one number column last (see tangul_features).
    chart: Option<Chart>,
}

#[derive(Serialize)]
struct Opened {
    connection: String,
}

#[async_trait]
impl Tool for ProposeSql {
    fn name(&self) -> &'static str {
        "propose_sql"
    }

    fn description(&self) -> &'static str {
        "Hand the user SQL in tangul, one new tab per entry of `queries`, not run: they \
         review it and run it as themselves, and its result stays with them. For any \
         change (INSERT, UPDATE, DELETE, DDL, grants), which you never run, but only one \
         the user asked for. For queries the user should run or edit themselves; on a \
         schema-only database (list_connections) this is how you hand over a query, with \
         `chart` to draw its result (label columns first, one number column last; \
         tangul_features has the rules). Several that belong together go in one call \
         with a `group` name; the same name again adds to that group. A result you \
         already got goes over with run_readonly and `show`."
    }

    fn input_schema(&self) -> Value {
        schema_of::<Input>()
    }

    async fn call(&self, ctx: &Ctx, value: Value) -> Result<ToolOutput, ToolError> {
        let Input {
            queries,
            connection,
            group,
        } = input(value)?;
        let sink = ctx.proposals().ok_or_else(|| {
            ToolError::NotAllowed("there is no app to open proposals in here".into())
        })?;
        if queries.is_empty() {
            return Err(ToolError::BadInput("queries is empty".into()));
        }
        let conn = ctx.conn(connection.as_deref())?;
        let many = queries.len() > 1;
        // All are checked before any opens: all of them or none.
        let mut reads = Vec::with_capacity(queries.len());
        for (n, q) in queries.iter().enumerate() {
            let which = |e: &str| match many {
                true => format!("query {}: {e}", n + 1),
                false => e.to_string(),
            };
            if q.sql.trim().is_empty() {
                return Err(ToolError::BadInput(which("sql is empty")));
            }
            let read = guard::not_reads(&q.sql).is_empty();
            if q.chart.is_some() && !read {
                return Err(ToolError::BadInput(which(
                    "only a query's result can be a chart",
                )));
            }
            reads.push(read);
        }
        let name = conn.name.clone();
        let group = one_line(group);
        let count = queries.len();
        for q in queries {
            let sql = match one_line(q.note) {
                Some(note) => format!("-- Proposed by the assistant: {note}\n{}", q.sql.trim()),
                None => format!("-- Proposed by the assistant\n{}", q.sql.trim()),
            };
            sink(SqlProposal {
                connection: name.clone(),
                user: conn.user.clone(),
                sql,
                title: one_line(q.title),
                chart: q.chart.map(|c| ChartRequest { style: c.style() }),
                group: group.clone(),
            });
        }
        let tabs = match count {
            1 => "a new tab".to_string(),
            n => format!("{n} new tabs"),
        };
        let in_group = group.map(|g| format!(" (group {g})")).unwrap_or_default();
        let not_run = if many {
            "None was run."
        } else {
            "It was not run."
        };
        let mut text = format!(
            "Opened in tangul in {tabs}{in_group} on {name} for the user to review and run. \
             {not_run}"
        );
        if reads.iter().any(|r| *r) {
            text.push_str(match many {
                true => " Results of queries are the user's: they never come back to you.",
                false => " Its result is the user's: it never comes back to you.",
            });
        }
        Ok(ToolOutput::new(&Opened { connection: name }, text))
    }
}
