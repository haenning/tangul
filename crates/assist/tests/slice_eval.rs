//! How well `schema_slice` serves the AI: for fixed schemas and questions, whether the
//! tables a query needs are in the slice, and how many tokens the slice costs.
//!
//! The numbers are kept in `slice_eval/baseline.txt`; any change to them fails this
//! test, so a change to the slice shows its effect in the diff. Record new numbers
//! with `TANGUL_EVAL_UPDATE=1 cargo test -p tangul-assist --test slice_eval`.
//!
//! Fixtures (`slice_eval/*.schema`), one statement per paragraph or line:
//! - `table <name> [view] [~rows] ["comment"]`, then indented lines of columns,
//!   comma-separated: `<name> <type> [pk] [-> table.column] [enum:<name>] ["comment"]`
//! - `enum <name>: a, b, c`
//! - `copy <table> as <name> [+ column, …]`: the columns again, without keys
//! - `audit <suffix>`: an Envers copy of every table so far (`rev`, `revtype`) and `revinfo`
//! - `values <table>.<column>: a, b`: values the server's statistics hold (Postgres:
//!   `pg_stats`), as if the database allowed reading values
//!
//! Questions (`slice_eval/*.questions`): `question => table, table`.
//!
//! Usage (`slice_eval/*.usage`, optional): what the user works with, as learned from
//! their queries: `table uses days_ago`. A table counts as
//! found wherever it is in the slice, also as a neighbour or a folded close relative.
//!
//! `TANGUL_EVAL_SHOW=<question>` prints what the AI gets for that question (add
//! `-- --nocapture`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use tangul_assist::dialect::dialect_for;
use tangul_assist::schema::SchemaIndex;
use tangul_assist::slice::{KnownValues, MAX_TABLES, render, slice};
use tangul_assist::usage::{Usage, UsageKind, UsageStat, table_key};
use tangul_core::{ColumnMeta, DriverKind, EnumInfo, ForeignKey, SchemaInfo, TableInfo, TableKind};

const SCHEMA: &str = "public";
const FIXTURES: &[&str] = &["chinook", "energy"];

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/slice_eval")
}

/// Splits at `sep` outside double quotes and parentheses.
fn split_outside_quotes(text: &str, sep: char) -> Vec<String> {
    let (mut out, mut cur, mut quoted, mut depth) = (Vec::new(), String::new(), false, 0);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            _ => {}
        }
        if c == sep && !quoted && depth == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Words, a quoted part as one (without its quotes).
fn tokens(text: &str) -> Vec<String> {
    split_outside_quotes(text, ' ')
        .into_iter()
        .map(|t| t.trim_matches('"').to_string())
        .collect()
}

fn quoted(text: &str) -> Option<String> {
    let start = text.find('"')?;
    let end = text.rfind('"')?;
    (end > start).then(|| text[start + 1..end].to_string())
}

fn column(table: &str, spec: &str, info: &mut SchemaInfo) {
    let comment = quoted(spec);
    let spec = spec.split('"').next().unwrap_or_default();
    let t = tokens(spec);
    assert!(t.len() >= 2, "column needs a name and a type: {spec}");
    let mut c = ColumnMeta {
        schema: SCHEMA.into(),
        table: table.into(),
        name: t[0].clone(),
        data_type: t[1].clone(),
        nullable: true,
        comment,
        ..Default::default()
    };
    let mut rest = t[2..].iter();
    while let Some(word) = rest.next() {
        match word.as_str() {
            "pk" => {
                c.primary_key = true;
                c.nullable = false;
            }
            "->" => {
                let target = rest.next().expect("-> table.column");
                let (ref_table, ref_column) = target.split_once('.').expect("-> table.column");
                info.foreign_keys.push(ForeignKey {
                    name: format!("{table}_{}_fk", c.name),
                    schema: SCHEMA.into(),
                    table: table.into(),
                    columns: vec![c.name.clone()],
                    ref_schema: SCHEMA.into(),
                    ref_table: ref_table.into(),
                    ref_columns: vec![ref_column.into()],
                });
            }
            w if w.starts_with("enum:") => {
                c.enum_type = Some(format!("{SCHEMA}.{}", &w[5..]));
            }
            w => panic!("unknown word in column {}: {w}", c.name),
        }
    }
    info.columns.push(c);
}

fn add_table(info: &mut SchemaInfo, name: &str, kind: TableKind, rows: Option<u64>) {
    info.tables.push(TableInfo {
        schema: SCHEMA.into(),
        name: name.into(),
        kind,
        row_estimate: rows,
        ..Default::default()
    });
}

/// `name`'s columns again under `to`, without keys.
fn copy_columns(info: &mut SchemaInfo, name: &str, to: &str) {
    let columns: Vec<ColumnMeta> = info
        .columns
        .iter()
        .filter(|c| c.table == name)
        .map(|c| ColumnMeta {
            table: to.into(),
            primary_key: false,
            ..c.clone()
        })
        .collect();
    assert!(!columns.is_empty(), "no table {name} to copy");
    info.columns.extend(columns);
}

fn parse_schema(text: &str) -> SchemaInfo {
    let mut info = SchemaInfo::default();
    let mut table: Option<String> = None;
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with(' ') {
            let t = table.as_deref().expect("columns before a table");
            for spec in split_outside_quotes(line, ',') {
                column(t, &spec, &mut info);
            }
            continue;
        }
        table = None;
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "table" => {
                let comment = quoted(rest);
                let t = tokens(rest.split('"').next().unwrap_or_default());
                let kind = if t.iter().any(|w| w == "view") {
                    TableKind::View
                } else {
                    TableKind::Table
                };
                let rows = t
                    .iter()
                    .find_map(|w| w.strip_prefix('~'))
                    .map(|n| n.parse().expect("~rows"));
                add_table(&mut info, &t[0], kind, rows);
                info.tables.last_mut().unwrap().comment = comment;
                table = Some(t[0].clone());
            }
            "enum" => {
                let (name, values) = rest.split_once(':').expect("enum name: values");
                info.enums.push(EnumInfo {
                    schema: SCHEMA.into(),
                    name: name.trim().into(),
                    values: split_outside_quotes(values, ','),
                    comment: None,
                });
            }
            "copy" => {
                let (head, extra) = rest.split_once('+').unwrap_or((rest, ""));
                let t = tokens(head);
                assert!(
                    t.len() == 3 && t[1] == "as",
                    "copy <table> as <name>: {line}"
                );
                let rows = info
                    .tables
                    .iter()
                    .find(|x| x.name == t[0])
                    .and_then(|x| x.row_estimate);
                add_table(&mut info, &t[2], TableKind::Table, rows);
                copy_columns(&mut info, &t[0], &t[2]);
                for spec in split_outside_quotes(extra, ',') {
                    column(&t[2], &spec, &mut info);
                }
            }
            // Read by `parse_values`.
            "values" => {}
            "audit" => {
                let suffix = rest.trim();
                let originals: Vec<TableInfo> = info
                    .tables
                    .iter()
                    .filter(|t| t.kind == TableKind::Table)
                    .cloned()
                    .collect();
                add_table(&mut info, "revinfo", TableKind::Table, Some(40_000_000));
                column("revinfo", "rev integer pk", &mut info);
                column("revinfo", "revtstmp bigint", &mut info);
                column("revinfo", "username varchar(80)", &mut info);
                for t in originals {
                    let name = format!("{}{suffix}", t.name);
                    add_table(
                        &mut info,
                        &name,
                        TableKind::Table,
                        t.row_estimate.map(|n| n * 4),
                    );
                    let keys: Vec<String> = info
                        .columns
                        .iter()
                        .filter(|c| c.table == t.name && c.primary_key)
                        .map(|c| c.name.clone())
                        .collect();
                    copy_columns(&mut info, &t.name, &name);
                    for c in info.columns.iter_mut().filter(|c| c.table == name) {
                        c.primary_key = keys.contains(&c.name);
                    }
                    column(&name, "rev integer pk -> revinfo.rev", &mut info);
                    column(&name, "revtype smallint", &mut info);
                }
            }
            _ => panic!("unknown line: {line}"),
        }
    }
    info
}

fn parse_questions(text: &str) -> Vec<(String, Vec<String>)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .map(|l| {
            let (q, tables) = l.split_once("=>").expect("question => tables");
            (q.trim().to_string(), split_outside_quotes(tables, ','))
        })
        .collect()
}

/// `values table.column: a, b`: what the server's statistics hold.
fn parse_values(text: &str) -> KnownValues {
    let mut known = KnownValues::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("values ") else {
            continue;
        };
        let (column, values) = rest.split_once(':').expect("values table.column: a, b");
        let (table, column) = column.trim().split_once('.').expect("table.column");
        known.insert(
            (SCHEMA.into(), table.into(), column.into()),
            split_outside_quotes(values, ','),
        );
    }
    known
}

/// Usage relative to a fixed now, so the numbers stay the same.
fn parse_usage(text: &str, tables: &[String]) -> Usage {
    const NOW: i64 = 1_800_000_000;
    let mut usage = Usage::new(NOW);
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let t = tokens(line);
        assert!(t.len() == 3, "table uses days_ago: {line}");
        assert!(tables.contains(&t[0]), "no table {}", t[0]);
        let days: i64 = t[2].parse().expect("days_ago");
        usage.insert(
            UsageKind::Table,
            table_key(SCHEMA, &t[0]),
            UsageStat {
                count: t[1].parse().expect("uses"),
                last_used: NOW - days * 86_400,
            },
        );
    }
    usage
}

/// Tokens as a rough, stable estimate: four characters each.
fn tokens_of(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

struct Row {
    question: String,
    found: usize,
    needed: usize,
    tokens: usize,
    tables: usize,
    missing: Vec<String>,
}

fn evaluate(name: &str) -> Vec<Row> {
    let read = |ext: &str| {
        let path = dir().join(format!("{name}.{ext}"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };
    let info = parse_schema(&read("schema"));
    let names: Vec<String> = info.tables.iter().map(|t| t.name.clone()).collect();
    let schema = SchemaIndex::new(info, dialect_for(DriverKind::Postgres), Some(SCHEMA.into()));
    let usage = std::fs::read_to_string(dir().join(format!("{name}.usage")))
        .map(|text| parse_usage(&text, &names))
        .unwrap_or_default();
    let known = parse_values(&read("schema"));
    parse_questions(&read("questions"))
        .into_iter()
        .map(|(question, needed)| {
            for t in &needed {
                assert!(names.contains(t), "{name}: no table {t} for \"{question}\"");
            }
            let tables = slice(&schema, &usage, &known, &question, MAX_TABLES);
            let text = render(&schema, &tables);
            if std::env::var("TANGUL_EVAL_SHOW").is_ok_and(|q| q == question) {
                eprintln!("{name}: {question}\n\n{text}\n");
            }
            let shown: Vec<&str> = tables
                .iter()
                .flat_map(|t| std::iter::once(t.table).chain(t.relatives.iter().map(|r| r.0)))
                .map(|t| schema.table(t).name.as_str())
                .collect();
            let missing: Vec<String> = needed
                .iter()
                .filter(|t| !shown.contains(&t.as_str()))
                .cloned()
                .collect();
            Row {
                found: needed.len() - missing.len(),
                needed: needed.len(),
                tokens: tokens_of(&text),
                tables: tables.len(),
                question,
                missing,
            }
        })
        .collect()
}

fn totals<'a>(rows: impl IntoIterator<Item = &'a Row>) -> (usize, usize, usize, usize) {
    rows.into_iter().fold((0, 0, 0, 0), |(f, n, t, s), r| {
        (f + r.found, n + r.needed, t + r.tokens, s + r.tables)
    })
}

fn summary((found, needed, tokens, tables): (usize, usize, usize, usize)) -> String {
    format!("found {found}/{needed} tables, {tokens} tokens, {tables} tables shown")
}

fn report() -> String {
    let all: Vec<(&str, Vec<Row>)> = FIXTURES.iter().map(|f| (*f, evaluate(f))).collect();
    let total = totals(all.iter().flat_map(|(_, rows)| rows));
    let mut out = String::new();
    writeln!(
        out,
        "# schema_slice baseline (tests/slice_eval.rs; tokens: characters / 4)"
    )
    .unwrap();
    writeln!(out, "total: {}", summary(total)).unwrap();
    for (name, rows) in &all {
        writeln!(out, "\n{name}: {}", summary(totals(rows))).unwrap();
        for r in rows {
            write!(
                out,
                "  {}/{} {:>6} tok {:>3} tables  {}",
                r.found, r.needed, r.tokens, r.tables, r.question
            )
            .unwrap();
            if !r.missing.is_empty() {
                write!(out, "  (missing: {})", r.missing.join(", ")).unwrap();
            }
            out.push('\n');
        }
    }
    out
}

#[test]
fn slice_matches_its_baseline() {
    let now = report();
    let path = dir().join("baseline.txt");
    if std::env::var_os("TANGUL_EVAL_UPDATE").is_some() {
        std::fs::write(&path, &now).unwrap();
        return;
    }
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    let total = |r: &str| r.lines().nth(1).unwrap_or_default().to_string();
    assert!(
        before == now,
        "schema_slice changed:\n  before {}\n  now    {}\n\n{now}\nIf that is intended, record \
         it with TANGUL_EVAL_UPDATE=1 cargo test -p tangul-assist --test slice_eval",
        total(&before),
        total(&now),
    );
}

#[test]
fn fixtures_parse() {
    let info = parse_schema(
        "enum kind: a, b\n\
         table t ~10 \"Things, many\"\n  id numeric(10,2) pk, k kind enum:kind \"a, b\"\n\
         table u view\n  t_id int -> t.id\n\
         copy t as t_bak + extra int\n\
         audit _aud\n",
    );
    let names: Vec<&str> = info.tables.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["t", "u", "t_bak", "revinfo", "t_aud", "t_bak_aud"]);
    assert_eq!(info.tables[0].comment.as_deref(), Some("Things, many"));
    assert_eq!(info.tables[1].kind, TableKind::View);
    let cols = |t: &str| -> Vec<String> {
        info.columns
            .iter()
            .filter(|c| c.table == t)
            .map(|c| format!("{}{}", c.name, if c.primary_key { "*" } else { "" }))
            .collect()
    };
    assert_eq!(cols("t_bak"), ["id", "k", "extra"]);
    assert_eq!(cols("t_aud"), ["id*", "k", "rev*", "revtype"]);
    assert_eq!(info.columns[1].comment.as_deref(), Some("a, b"));
    assert_eq!(info.columns[1].enum_type.as_deref(), Some("public.kind"));
    assert_eq!(info.foreign_keys.len(), 3);
    assert_eq!(
        parse_questions("# x\nq one => a, b\n"),
        [("q one".to_string(), vec!["a".to_string(), "b".to_string()])]
    );
}
