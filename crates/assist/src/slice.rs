//! Finding the part of a schema a question is about: tables and columns whose names,
//! comments or enum values match its words, plus their direct neighbours in the join
//! graph. What an assistant needs to write the query, instead of the whole schema.

use std::collections::{HashMap, HashSet};

use crate::digest::{digest, digest_some};
use crate::join_graph::{JoinGraph, JoinStep};
use crate::relatives::close_relatives;
use crate::schema::SchemaIndex;
use crate::usage::{Usage, UsageKind, table_key};

/// A table or column that matches, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub table: usize,
    /// Index into the table's columns.
    pub column: Option<usize>,
    /// E.g. `name`, `comment: "Registered customers"`, `value 'paid'`.
    pub why: String,
    pub score: u32,
}

/// Values seen in columns (sampled, where the user allows it), by (schema, table,
/// column) as the catalog spells them.
pub type KnownValues = HashMap<(String, String, String), Vec<String>>;

/// Words that say nothing about where data is.
const STOP_WORDS: &[&str] = &[
    "a", "all", "an", "and", "are", "by", "each", "for", "from", "get", "give", "how", "in", "is",
    "last", "list", "many", "me", "much", "of", "on", "or", "per", "show", "that", "the", "their",
    "to", "what", "which", "who", "with", "der", "die", "das", "und", "wie", "viele", "welche",
    "von", "mit", "pro", "alle", "zeig",
];

/// The words of `text`, lower case.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The words of a question worth looking up.
fn terms(question: &str) -> Vec<String> {
    let mut terms: Vec<String> = words(question)
        .into_iter()
        .filter(|w| w.len() > 1 && !STOP_WORDS.contains(&w.as_str()))
        .collect();
    terms.dedup();
    terms
}

fn singular(term: &str) -> Option<&str> {
    term.strip_suffix('s').filter(|s| s.len() > 2)
}

/// The same word, either of them perhaps in its plural.
fn same_word(a: &str, b: &str) -> bool {
    a == b || singular(a) == Some(b) || singular(b) == Some(a)
}

/// The words of a name, lower case: split at anything not alphanumeric and where
/// camelCase starts a new word (`InvoiceLine`: `invoice`, `line`).
fn name_words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            prev_lower = false;
            out.push(String::new());
            continue;
        }
        if c.is_uppercase() && prev_lower {
            out.push(String::new());
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        match out.last_mut() {
            Some(w) => w.extend(c.to_lowercase()),
            None => out.push(c.to_lowercase().collect()),
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

/// How well `term` fits a name: exact, its first word, another word of it, its
/// start, part of it.
fn name_score(name: &str, term: &str) -> u32 {
    let fits = |w: &str| same_word(w, term);
    let singular = singular(term);
    let lower = name.to_lowercase();
    let words = name_words(name);
    if fits(&lower) || words.concat() == term {
        10
    } else if words.first().is_some_and(|w| fits(w)) {
        6
    } else if words.iter().any(|w| fits(w)) {
        5
    } else if lower.starts_with(term) || singular.is_some_and(|s| lower.starts_with(s)) {
        4
    } else if lower.contains(term) {
        3
    } else {
        0
    }
}

/// How well `term` fits a value: all of it, or a word of it (`contractConfirmation`:
/// `contract`, `confirmation`).
fn value_score(value: &str, term: &str) -> u32 {
    if value.to_lowercase() == term {
        8
    } else if name_words(value).iter().any(|w| same_word(w, term)) {
        5
    } else {
        0
    }
}

/// A word of the comment: 3 for the exact word, 2 for its singular.
fn comment_score(comment: Option<&str>, term: &str) -> u32 {
    let singular = singular(term);
    comment.map_or(0, |c| {
        let w = words(c);
        if w.iter().any(|w| w == term) {
            3
        } else if w.iter().any(|w| Some(w.as_str()) == singular) {
            2
        } else {
            0
        }
    })
}

/// Tables and columns matching the words of `query`, best first (a table before its
/// columns on a tie). Enum values count, and `known` sampled values.
pub fn matches(schema: &SchemaIndex, query: &str, known: &KnownValues) -> Vec<Match> {
    let terms = words(query);
    let mut out = Vec::new();
    for (ix, table) in schema.tables().iter().enumerate() {
        let (mut score, mut why) = (0, Vec::new());
        for t in &terms {
            let n = name_score(&table.name, t);
            let c = comment_score(table.comment.as_deref(), t);
            if n > 0 {
                why.push("name".to_string());
            } else if c > 0 {
                why.push(format!(
                    "comment: \"{}\"",
                    table.comment.as_deref().unwrap_or_default()
                ));
            }
            score += n.max(c);
        }
        if score > 0 {
            why.dedup();
            out.push(Match {
                table: ix,
                column: None,
                why: why.join(", "),
                score: score + 1,
            });
        }
        for (cix, column) in schema.columns(ix).iter().enumerate() {
            let key = (
                column.schema.clone(),
                column.table.clone(),
                column.name.clone(),
            );
            let values = schema
                .enum_of(column)
                .map(|e| &e.values)
                .or_else(|| known.get(&key));
            let (mut score, mut why) = (0, Vec::new());
            for t in &terms {
                let value = values
                    .into_iter()
                    .flatten()
                    .map(|v| (value_score(v, t), v))
                    .max_by_key(|(score, _)| *score)
                    .filter(|(score, _)| *score > 0)
                    .map_or((0, String::new()), |(score, v)| {
                        (score, format!("value '{v}'"))
                    });
                let comment = format!(
                    "comment: \"{}\"",
                    column.comment.as_deref().unwrap_or_default()
                );
                let (best, reason) = [
                    (name_score(&column.name, t), "name".to_string()),
                    value,
                    (comment_score(column.comment.as_deref(), t), comment),
                ]
                .into_iter()
                .max_by_key(|(s, _)| *s)
                .expect("three candidates");
                if best > 0 {
                    why.push(reason);
                }
                score += best;
            }
            if score > 0 {
                why.dedup();
                out.push(Match {
                    table: ix,
                    column: Some(cix),
                    why: why.join(", "),
                    score,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| schema.sql_name(a.table).cmp(&schema.sql_name(b.table)))
            .then_with(|| a.column.cmp(&b.column))
    });
    out
}

/// Matching tables in a slice unless the caller asks for another number.
pub const MAX_TABLES: usize = 8;

/// How much the user's own use of a table adds to its score: this times the log of
/// its uses (decayed by age, see [`Usage::score`]), at most [`MAX_USAGE_BOOST`].
const USAGE_WEIGHT: f64 = 0.1;
const MAX_USAGE_BOOST: f64 = 0.25;

/// How much more a hit in a table's name counts than one in a column.
const NAME_WEIGHT: f64 = 2.0;

/// How much a hit in a foreign key column counts: it is about the other table.
const FOREIGN_KEY_WEIGHT: f64 = 0.5;

/// Join steps at most between two matching tables for the tables between them to
/// be in the slice.
const MAX_PATH: usize = 3;

/// Tables with more columns show only their keys and the columns that matched.
const ALL_COLUMNS_UP_TO: usize = 15;

/// A table's score for a question, why, and its columns that matched.
#[derive(Debug, Clone, Default)]
struct Scored {
    score: f64,
    /// The part of `score` its name earned.
    name: f64,
    why: Vec<String>,
    columns: Vec<usize>,
}

/// A table of a slice and why it is in it.
#[derive(Debug, Clone, PartialEq)]
pub struct SliceTable {
    pub table: usize,
    /// What matched, or `joins <table>` for a neighbour.
    pub why: Vec<String>,
    /// The columns that matched (indexes into the table's columns).
    pub columns: Vec<usize>,
    /// For a table that is only here to join others: how it joins them.
    pub joins: Vec<JoinStep>,
    /// Its close relatives (audit copies, backups, …) folded into it, each with the
    /// columns it adds.
    pub relatives: Vec<(usize, Vec<String>)>,
}

/// The tables a question is about: the best matching ones (up to `max`), then their
/// direct neighbours in the join graph (up to half as many again), so the joins
/// between them are known. Tables the user works with fit a little better, and
/// learned usage breaks ties. A close relative of a table
/// (see [`crate::relatives`]) takes no place of its own unless one of its own columns
/// or its name fits the question better than its original; it is listed with it.
pub fn slice(
    schema: &SchemaIndex,
    usage: &Usage,
    known: &KnownValues,
    question: &str,
    max: usize,
) -> Vec<SliceTable> {
    // Per word, each table counts its best hit (its name or one column), weighed by
    // how rare the word is: a word most tables have says little about where data is.
    // A table's name says most about what it holds; a foreign key column is about
    // the table it points to.
    let tables_count = schema.tables().len().max(1) as f64;
    let foreign_keys: HashSet<(usize, String)> = schema
        .info()
        .foreign_keys
        .iter()
        .filter(|f| f.columns.len() == 1)
        .filter_map(|f| {
            let t = schema.resolve(Some(&f.schema), &f.table)?;
            Some((t, f.columns[0].to_lowercase()))
        })
        .collect();
    let weight = |m: &Match| match m.column {
        None => NAME_WEIGHT,
        Some(c) => {
            let name = schema.columns(m.table)[c].name.to_lowercase();
            if foreign_keys.contains(&(m.table, name)) {
                FOREIGN_KEY_WEIGHT
            } else {
                1.0
            }
        }
    };
    let mut scored: HashMap<usize, Scored> = HashMap::new();
    for term in terms(question) {
        let mut best: HashMap<usize, (f64, String, Option<usize>)> = HashMap::new();
        for m in matches(schema, &term, known) {
            let score = f64::from(m.score) * weight(&m);
            let why = match m.column {
                Some(c) => format!("{}: {}", schema.columns(m.table)[c].name, m.why),
                None => m.why.clone(),
            };
            match best.get(&m.table) {
                Some((b, ..)) if *b >= score => {}
                _ => {
                    best.insert(m.table, (score, why, m.column));
                }
            }
        }
        if best.is_empty() {
            continue;
        }
        let rarity = (1.0 + tables_count / best.len() as f64).ln();
        for (table, (score, why, column)) in best {
            let entry = scored.entry(table).or_default();
            entry.score += score * rarity;
            if column.is_none() {
                entry.name += score * rarity;
            }
            if !entry.why.contains(&why) {
                entry.why.push(why);
            }
            if let Some(c) = column.filter(|c| !entry.columns.contains(c)) {
                entry.columns.push(c);
            }
        }
    }
    // What the user works with fits a little better: a capped boost, only for
    // tables that match already.
    let used = |ix: usize| {
        let t = schema.table(ix);
        usage.score(UsageKind::Table, &table_key(&t.schema, &t.name))
    };
    for (&table, s) in scored.iter_mut() {
        s.score *= 1.0 + (USAGE_WEIGHT * used(table).ln_1p()).min(MAX_USAGE_BOOST);
    }
    let relatives = close_relatives(schema);
    // A relative keeps a place of its own only for what its original lacks: a column
    // of its own that matched, or a name that fits better.
    let own_fit = |t: usize, s: &Scored| {
        relatives.get(&t).is_none_or(|r| {
            let columns = schema.columns(t);
            s.columns
                .iter()
                .any(|&c| r.extra.contains(&columns[c].name))
                || s.name > scored.get(&r.of).map_or(0.0, |o| o.name)
        })
    };
    let mut tables: Vec<(usize, Scored)> = scored
        .iter()
        .filter(|(t, s)| own_fit(**t, s))
        .map(|(&table, s)| (table, s.clone()))
        .collect();
    tables.sort_by(|a, b| {
        b.1.score
            .total_cmp(&a.1.score)
            .then_with(|| used(b.0).total_cmp(&used(a.0)))
            .then_with(|| a.0.cmp(&b.0))
    });
    tables.truncate(max);
    let mut out: Vec<SliceTable> = tables
        .into_iter()
        .map(|(table, s)| SliceTable {
            table,
            why: s.why,
            columns: s.columns,
            joins: Vec::new(),
            relatives: Vec::new(),
        })
        .collect();
    let graph = JoinGraph::new(schema, usage);
    let chosen: Vec<usize> = out.iter().map(|t| t.table).collect();
    let skip = |t: usize| chosen.contains(&t) || relatives.contains_key(&t);
    // First the tables on short paths between matching ones (needed to join them),
    // then direct neighbours; each with the joins that bring it in.
    let mut between: Vec<(usize, String, Vec<JoinStep>)> = Vec::new();
    for (i, &a) in chosen.iter().enumerate() {
        for &b in &chosen[i + 1..] {
            let Some(path) = graph.path(a, b).filter(|p| p.len() <= MAX_PATH) else {
                continue;
            };
            if path[..path.len() - 1]
                .iter()
                .any(|s| relatives.contains_key(&s.to))
            {
                continue;
            }
            for step in &path {
                for end in [step.from, step.to].into_iter().filter(|&e| !skip(e)) {
                    let why = format!("between {} and {}", schema.sql_name(a), schema.sql_name(b));
                    match between.iter_mut().find(|(t, ..)| *t == end) {
                        Some((_, _, steps)) if !steps.iter().any(|s| same_join(s, step)) => {
                            steps.push(step.clone())
                        }
                        Some(_) => {}
                        None => between.push((end, why, vec![step.clone()])),
                    }
                }
            }
        }
    }
    let mut direct: Vec<JoinStep> = Vec::new();
    for &t in &chosen {
        for step in graph.neighbours(t) {
            if !skip(step.to)
                && !between.iter().any(|(n, ..)| *n == step.to)
                && !direct.iter().any(|d| d.to == step.to)
            {
                direct.push(step);
            }
        }
    }
    direct.sort_by(|a, b| {
        used(b.to)
            .total_cmp(&used(a.to))
            .then_with(|| a.to.cmp(&b.to))
    });
    let neighbour = |table: usize, why: String, joins: Vec<JoinStep>| SliceTable {
        table,
        why: vec![why],
        columns: Vec::new(),
        joins,
        relatives: Vec::new(),
    };
    out.extend(
        between
            .into_iter()
            .map(|(table, why, joins)| neighbour(table, why, joins)),
    );
    out.extend(direct.into_iter().take(max.div_ceil(2)).map(|step| {
        let why = format!("joins {}", schema.sql_name(step.from));
        neighbour(step.to, why, vec![step])
    }));
    let shown: Vec<usize> = out.iter().map(|t| t.table).collect();
    let mut folded: Vec<(&usize, &crate::relatives::Relative)> = relatives
        .iter()
        .filter(|(r, _)| !shown.contains(r))
        .collect();
    folded.sort_by_key(|(r, _)| **r);
    for t in out.iter_mut().filter(|t| t.joins.is_empty()) {
        t.relatives = folded
            .iter()
            .filter(|(_, r)| r.of == t.table)
            .map(|(r, rel)| (**r, rel.extra.clone()))
            .collect();
    }
    out
}

/// The same join, in either direction.
fn same_join(a: &JoinStep, b: &JoinStep) -> bool {
    a == b
        || (a.from == b.to
            && a.to == b.from
            && a.from_cols == b.to_cols
            && a.to_cols == b.from_cols)
}

/// `a.x = b.y`, with `AND` for several columns.
pub fn join_condition(schema: &SchemaIndex, step: &JoinStep) -> String {
    let (from, to) = (schema.sql_name(step.from), schema.sql_name(step.to));
    step.from_cols
        .iter()
        .zip(&step.to_cols)
        .map(|(a, b)| format!("{from}.{} = {to}.{}", schema.quote(a), schema.quote(b)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// The slice as the AI reads it: each table's digest (of a wide table only its keys
/// and the columns that matched) and why it is in it; a table only there to join
/// others as one line with its joins.
pub fn render(schema: &SchemaIndex, tables: &[SliceTable]) -> String {
    tables
        .iter()
        .map(|t| {
            if !t.joins.is_empty() {
                let on: Vec<String> = t.joins.iter().map(|s| join_condition(schema, s)).collect();
                return format!(
                    "{} (joins only): {}",
                    schema.sql_name(t.table),
                    on.join("; ")
                );
            }
            let digest = if schema.columns(t.table).len() > ALL_COLUMNS_UP_TO {
                digest_some(schema, t.table, &t.columns)
            } else {
                digest(schema, t.table)
            };
            let mut out = format!("{digest}\n  why: {}", t.why.join("; "));
            if !t.relatives.is_empty() {
                let relatives: Vec<String> = t
                    .relatives
                    .iter()
                    .map(|(r, extra)| match extra.is_empty() {
                        true => format!("{} (same columns)", schema.sql_name(*r)),
                        false => format!("{} (+{})", schema.sql_name(*r), extra.join(", ")),
                    })
                    .collect();
                out.push_str(&format!("\n  close relatives: {}", relatives.join(", ")));
            }
            out
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use tangul_core::{ColumnMeta, DriverKind, EnumInfo, ForeignKey, SchemaInfo, TableInfo};

    use super::*;
    use crate::dialect::dialect_for;

    fn schema() -> SchemaIndex {
        let table = |name: &str, comment: Option<&str>| TableInfo {
            schema: "app".into(),
            name: name.into(),
            comment: comment.map(str::to_string),
            ..Default::default()
        };
        let col = |table: &str, name: &str| ColumnMeta {
            schema: "app".into(),
            table: table.into(),
            name: name.into(),
            data_type: "text".into(),
            ..Default::default()
        };
        let info = SchemaInfo {
            tables: vec![
                table("customers", Some("People who buy")),
                table("invoices", Some("Bills sent to customers")),
                table("orders", None),
                table("warehouses", None),
            ],
            columns: vec![
                col("customers", "id"),
                col("customers", "email"),
                col("invoices", "id"),
                col("invoices", "order_id"),
                col("orders", "id"),
                col("orders", "customer_id"),
                ColumnMeta {
                    enum_type: Some("app.order_status".into()),
                    ..col("orders", "status")
                },
                col("warehouses", "city"),
            ],
            foreign_keys: vec![
                ForeignKey {
                    name: "orders_customer".into(),
                    schema: "app".into(),
                    table: "orders".into(),
                    columns: vec!["customer_id".into()],
                    ref_schema: "app".into(),
                    ref_table: "customers".into(),
                    ref_columns: vec!["id".into()],
                },
                ForeignKey {
                    name: "invoices_order".into(),
                    schema: "app".into(),
                    table: "invoices".into(),
                    columns: vec!["order_id".into()],
                    ref_schema: "app".into(),
                    ref_table: "orders".into(),
                    ref_columns: vec!["id".into()],
                },
            ],
            enums: vec![EnumInfo {
                schema: "app".into(),
                name: "order_status".into(),
                values: vec!["open".into(), "cancelled".into()],
                comment: None,
            }],
            ..Default::default()
        };
        SchemaIndex::new(
            info,
            dialect_for(DriverKind::Postgres),
            Some("public".into()),
        )
    }

    fn names(s: &SchemaIndex, slice: &[SliceTable]) -> Vec<String> {
        slice
            .iter()
            .map(|t| s.table(t.table).name.clone())
            .collect()
    }

    #[test]
    fn a_question_finds_its_tables_and_their_neighbours() {
        let s = schema();
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "How many cancelled orders per customer?",
            2,
        );
        // orders (name + a status value) and customers (name); invoices joins orders.
        assert_eq!(names(&s, &got), ["orders", "customers", "invoices"]);
        assert_eq!(
            got[0].why,
            ["status: value 'cancelled'", "name", "customer_id: name"]
        );
        assert_eq!(got[2].why, ["joins app.orders"]);
    }

    #[test]
    fn comments_count_and_stop_words_dont() {
        let s = schema();
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "Show me all the bills",
            3,
        );
        assert_eq!(names(&s, &got), ["invoices", "orders"]);
        assert_eq!(got[0].why, ["comment: \"Bills sent to customers\""]);
        assert!(
            slice(
                &s,
                &Usage::default(),
                &KnownValues::new(),
                "show me all of the",
                5
            )
            .is_empty()
        );
    }

    #[test]
    fn sampled_values_count_like_enum_values() {
        let s = schema();
        let none = KnownValues::new();
        assert!(slice(&s, &Usage::default(), &none, "stock in Berlin", 3).is_empty());
        let known = KnownValues::from([(
            (
                "app".to_string(),
                "warehouses".to_string(),
                "city".to_string(),
            ),
            vec!["Berlin".to_string(), "Hamburg".to_string()],
        )]);
        let got = slice(&s, &Usage::default(), &known, "stock in Berlin", 3);
        assert_eq!(names(&s, &got), ["warehouses"]);
        assert_eq!(got[0].why, ["city: value 'Berlin'"]);
    }

    #[test]
    fn usage_breaks_ties() {
        let s = schema();
        // One column each: a tie, in schema order …
        let got = slice(&s, &Usage::default(), &KnownValues::new(), "email city", 2);
        assert_eq!(names(&s, &got)[..2], ["customers", "warehouses"]);
        // … unless the user works with one of them.
        let mut usage = Usage::default();
        usage.record(UsageKind::Table, table_key("app", "warehouses"));
        let got = slice(&s, &usage, &KnownValues::new(), "email city", 2);
        assert_eq!(names(&s, &got)[..2], ["warehouses", "customers"]);
    }

    /// Tables with text columns, no keys.
    fn plain(tables: &[(&str, &[&str])]) -> SchemaIndex {
        let mut info = SchemaInfo::default();
        for (table, columns) in tables {
            info.tables.push(TableInfo {
                schema: "app".into(),
                name: (*table).into(),
                ..Default::default()
            });
            info.columns.extend(columns.iter().map(|c| ColumnMeta {
                schema: "app".into(),
                table: (*table).into(),
                name: (*c).into(),
                data_type: "text".into(),
                ..Default::default()
            }));
        }
        SchemaIndex::new(info, dialect_for(DriverKind::Postgres), None)
    }

    #[test]
    fn names_split_into_words() {
        assert_eq!(name_words("InvoiceLine"), ["invoice", "line"]);
        assert_eq!(name_words("changed_at"), ["changed", "at"]);
        assert_eq!(name_words("meter2Reading"), ["meter2", "reading"]);
        assert_eq!(name_words("HTTPServer"), ["httpserver"]);
        assert!(name_words("__").is_empty());
    }

    #[test]
    fn names_fit_by_whole_words_first() {
        assert_eq!(name_score("customers", "customer"), 10);
        assert_eq!(name_score("customer", "customers"), 10);
        assert_eq!(name_score("InvoiceLine", "invoiceline"), 10);
        assert_eq!(name_score("InvoiceLine", "invoice"), 6);
        assert_eq!(name_score("InvoiceLine", "lines"), 5);
        assert_eq!(name_score("contract_change", "changes"), 5);
        // "changed" is another word than "change".
        assert_eq!(name_score("changed_at", "change"), 4);
        assert_eq!(name_score("exchange", "change"), 3);
        assert_eq!(name_score("tariff", "change"), 0);
    }

    #[test]
    fn a_wide_table_does_not_win_by_many_columns() {
        let s = plain(&[
            ("wide", &["status_a", "status_b", "status_c", "status_d"]),
            ("status", &["id"]),
        ]);
        let got = slice(&s, &Usage::default(), &KnownValues::new(), "status", 1);
        assert_eq!(names(&s, &got), ["status"]);
        assert_eq!(got[0].why, ["name"]);
    }

    #[test]
    fn a_word_most_tables_have_weighs_less() {
        let s = plain(&[
            ("orders", &["status"]),
            ("items", &["status"]),
            ("users", &["status"]),
            ("refunds", &["invoice_id"]),
        ]);
        // "status" fits better, but three of four tables have it.
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "status invoice",
            1,
        );
        assert_eq!(names(&s, &got), ["refunds"]);
    }

    #[test]
    fn close_relatives_fold_into_their_original() {
        let tariff: &[&str] = &["id", "code", "name", "price"];
        let s = plain(&[
            ("tariff", tariff),
            (
                "tariff_aud",
                &["id", "code", "name", "price", "rev", "revtype"],
            ),
            (
                "tariff_import",
                &["id", "code", "name", "price", "import_status"],
            ),
        ]);
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "tariff price",
            8,
        );
        assert_eq!(names(&s, &got), ["tariff"]);
        assert_eq!(
            got[0].relatives,
            [
                (1, vec!["rev".to_string(), "revtype".to_string()]),
                (2, vec!["import_status".to_string()])
            ]
        );
        assert!(render(&s, &got).ends_with(
            "close relatives: app.tariff_aud (+rev, revtype), app.tariff_import (+import_status)"
        ));
        // A relative that fits the question better than its original keeps its place.
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "tariff import status",
            8,
        );
        assert_eq!(names(&s, &got), ["tariff_import", "tariff"]);
        assert_eq!(
            got[1].relatives,
            [(1, vec!["rev".to_string(), "revtype".to_string()])]
        );
    }

    #[test]
    fn wide_tables_show_only_keys_and_what_matched() {
        let wide: Vec<String> = (0..15).map(|i| format!("c{i}")).collect();
        let mut columns: Vec<&str> = wide.iter().map(String::as_str).collect();
        let s = plain(&[("narrow", &columns), ("other", &["x"])]);
        let got = slice(&s, &Usage::default(), &KnownValues::new(), "narrow", 8);
        assert!(render(&s, &got).contains("c0 text, c1 text"));
        columns.push("total");
        let s = plain(&[("wide", &columns)]);
        let got = slice(&s, &Usage::default(), &KnownValues::new(), "wide total", 8);
        assert_eq!(
            render(&s, &got),
            "app.wide\n  total text, +15 more (describe_table)\n  why: name; total: name"
        );
    }

    #[test]
    fn tables_between_matches_and_neighbours_come_as_joins() {
        let mut s = plain(&[
            ("orders", &["id", "r"]),
            ("route", &["id", "d"]),
            ("depot", &["id"]),
            ("refund", &["id", "o"]),
        ]);
        let mut info = s.info().clone();
        for (table, column, to) in [
            ("orders", "r", "route"),
            ("route", "d", "depot"),
            ("refund", "o", "orders"),
        ] {
            info.foreign_keys.push(ForeignKey {
                name: format!("{table}_fk"),
                schema: "app".into(),
                table: table.into(),
                columns: vec![column.into()],
                ref_schema: "app".into(),
                ref_table: to.into(),
                ref_columns: vec!["id".into()],
            });
        }
        s = SchemaIndex::new(info, dialect_for(DriverKind::Postgres), None);
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "orders depot",
            8,
        );
        assert_eq!(names(&s, &got), ["orders", "depot", "route", "refund"]);
        assert_eq!(got[2].why, ["between app.orders and app.depot"]);
        assert_eq!(got[3].why, ["joins app.orders"]);
        let text = render(&s, &got);
        assert!(text.contains(
            "app.route (joins only): app.orders.r = app.route.id; app.route.d = app.depot.id"
        ));
        assert!(text.ends_with("app.refund (joins only): app.orders.id = app.refund.o"));
    }

    fn with_fk(s: SchemaIndex, table: &str, column: &str, to: &str) -> SchemaIndex {
        let mut info = s.info().clone();
        info.foreign_keys.push(ForeignKey {
            name: format!("{table}_{column}_fk"),
            schema: "app".into(),
            table: table.into(),
            columns: vec![column.into()],
            ref_schema: "app".into(),
            ref_table: to.into(),
            ref_columns: vec!["id".into()],
        });
        SchemaIndex::new(info, dialect_for(DriverKind::Postgres), None)
    }

    #[test]
    fn names_count_more_than_columns_and_foreign_keys_less() {
        // A word of a table's name beats a column with exactly that name.
        let s = plain(&[("orders", &["status"]), ("status_log", &["id"])]);
        let got = slice(&s, &Usage::default(), &KnownValues::new(), "status", 1);
        assert_eq!(names(&s, &got), ["status_log"]);
        // A foreign key column is about the table it points to.
        let s = plain(&[
            ("contract", &["id"]),
            ("invoice", &["contract_id"]),
            ("notes", &["contract_note"]),
        ]);
        let s = with_fk(s, "invoice", "contract_id", "contract");
        let got = slice(&s, &Usage::default(), &KnownValues::new(), "contract", 3);
        assert_eq!(names(&s, &got), ["contract", "notes", "invoice"]);
    }

    #[test]
    fn usage_lifts_a_little_and_adds_nothing() {
        let s = plain(&[
            ("orders", &["status"]),
            ("items", &["status_code"]),
            ("x", &["y"]),
        ]);
        let mut usage = Usage::default();
        for table in ["items", "x"] {
            for _ in 0..1000 {
                usage.record(UsageKind::Table, table_key("app", table));
            }
        }
        let got = slice(&s, &usage, &KnownValues::new(), "status", 8);
        // Not enough to beat a clearly better fit; a table that doesn't fit stays out.
        assert_eq!(names(&s, &got), ["orders", "items"]);
    }

    #[test]
    fn a_copy_without_the_foreign_keys_still_folds() {
        let columns: &[&str] = &["id", "customer_id", "iban", "holder"];
        let s = plain(&[
            ("customer", &["id"]),
            ("bank_account", columns),
            (
                "bank_account_aud",
                &["id", "customer_id", "iban", "holder", "rev", "revtype"],
            ),
        ]);
        // Audit copies have no foreign keys, so customer_id counts more there.
        let s = with_fk(s, "bank_account", "customer_id", "customer");
        let got = slice(
            &s,
            &Usage::default(),
            &KnownValues::new(),
            "iban customer",
            8,
        );
        assert_eq!(names(&s, &got), ["customer", "bank_account"]);
        assert_eq!(got[1].relatives.len(), 1);
    }

    #[test]
    fn values_fit_whole_or_by_a_word() {
        assert_eq!(value_score("paid", "paid"), 8);
        assert_eq!(value_score("contractConfirmation", "confirmations"), 5);
        assert_eq!(value_score("UTILMD", "utilmd"), 8);
        assert_eq!(value_score("estimated", "estimate"), 0);
        let s = plain(&[("document", &["document_type"]), ("other", &["x"])]);
        let mut known = KnownValues::new();
        known.insert(
            ("app".into(), "document".into(), "document_type".into()),
            vec!["invoice".into(), "contractConfirmation".into()],
        );
        let got = slice(&s, &Usage::default(), &known, "contract confirmations", 8);
        assert_eq!(names(&s, &got), ["document"]);
        assert_eq!(got[0].why, ["document_type: value 'contractConfirmation'"]);
    }
}
