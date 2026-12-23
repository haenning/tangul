//! Vectors as databases store them (pgvector's `vector`, `halfvec`, `sparsevec`):
//! a value read from its text, its numbers, the distance between two, the SQL to
//! look at a column's vectors (similar rows, a profile, distances from one row),
//! the plot of those distances, and distance queries an index can't serve.
//!
//! Nothing here embeds text: only vectors that are already stored are compared.

use std::ops::Range;

use tangul_core::ResultSet;

use crate::analyze::{analyze, statements_with};
use crate::dialect::Dialect;
use crate::lexer::{Token, TokenKind, tokenize_with, unquote};
use crate::schema::SchemaIndex;

/// Longest vector read from a cell (a sparse one is made dense).
const MAX_DIMS: usize = 100_000;
/// Values the grid shows of a vector.
const SHOWN_VALUES: usize = 3;
/// Rows "Find similar" lists.
pub const SIMILAR_ROWS: usize = 20;
/// Nearest neighbors in a distance plot. pgvector's HNSW indexes return at most
/// `hnsw.ef_search` rows (40 by default), so more would quietly be cut.
pub const PLOT_NEIGHBORS: usize = 40;
/// Rows sampled for a distance plot.
pub const PLOT_SAMPLE: usize = 2000;

/// A distance between two vectors, as the database orders by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Cosine,
    L2,
    /// The database's negative inner product (smaller is closer).
    Inner,
    L1,
}

impl Metric {
    pub const ALL: [Metric; 4] = [Metric::Cosine, Metric::L2, Metric::Inner, Metric::L1];

    pub fn label(self) -> &'static str {
        match self {
            Metric::Cosine => "cosine distance",
            Metric::L2 => "L2 distance",
            Metric::Inner => "negative inner product",
            Metric::L1 => "L1 distance",
        }
    }

    /// The value the database's operator gives for `a` and `b`; `None` when their
    /// dimensions differ, or for the cosine distance of a zero vector.
    pub fn between(self, a: &[f32], b: &[f32]) -> Option<f64> {
        if a.len() != b.len() {
            return None;
        }
        let pairs = || a.iter().zip(b).map(|(&x, &y)| (f64::from(x), f64::from(y)));
        Some(match self {
            Metric::L2 => pairs().map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt(),
            Metric::L1 => pairs().map(|(x, y)| (x - y).abs()).sum(),
            Metric::Inner => -pairs().map(|(x, y)| x * y).sum::<f64>(),
            Metric::Cosine => {
                let (na, nb) = (norm(a), norm(b));
                if na == 0.0 || nb == 0.0 {
                    return None;
                }
                1.0 - pairs().map(|(x, y)| x * y).sum::<f64>() / (na * nb)
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorKind {
    /// `vector`: 4-byte floats.
    Dense,
    /// `halfvec`: 2-byte floats.
    Half,
    /// `sparsevec`: only the values that aren't 0.
    Sparse,
}

/// A column's vector type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VectorType {
    pub kind: VectorKind,
    /// Declared dimensions (`vector(1536)`); `None` for any.
    pub dims: Option<usize>,
}

/// What the schema says about a vector column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VectorFacts {
    pub ty: VectorType,
    /// The distance its index orders by, else cosine.
    pub metric: Metric,
    /// The table's estimated row count.
    pub rows: Option<u64>,
}

/// `[1,2,3]`, or a sparse `{1:1.5,3:2}/5` (indexes from 1) made dense; `None` for
/// anything else.
pub fn parse(text: &str) -> Option<Vec<f32>> {
    let text = text.trim();
    if let Some(inner) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        if inner.trim().is_empty() {
            return Some(Vec::new());
        }
        let values: Option<Vec<f32>> = inner.split(',').map(|v| v.trim().parse().ok()).collect();
        return values.filter(|v| v.len() <= MAX_DIMS);
    }
    let (pairs, dims) = text.strip_prefix('{')?.split_once("}/")?;
    let dims: usize = dims.trim().parse().ok().filter(|&d| d <= MAX_DIMS)?;
    let mut out = vec![0.0; dims];
    for pair in pairs.split(',').filter(|p| !p.trim().is_empty()) {
        let (i, v) = pair.split_once(':')?;
        let i: usize = i.trim().parse().ok()?;
        *out.get_mut(i.checked_sub(1)?)? = v.trim().parse().ok()?;
    }
    Some(out)
}

/// What the value viewer shows of a vector.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub dims: usize,
    /// Euclidean length; 1 for a normalized vector.
    pub norm: f64,
    pub min: f32,
    pub max: f32,
    pub zeros: usize,
    pub nans: usize,
}

pub fn stats(v: &[f32]) -> Stats {
    let numbers = v.iter().copied().filter(|x| !x.is_nan());
    Stats {
        dims: v.len(),
        norm: norm(v),
        min: numbers.clone().fold(f32::INFINITY, f32::min),
        max: numbers.fold(f32::NEG_INFINITY, f32::max),
        zeros: v.iter().filter(|&&x| x == 0.0).count(),
        nans: v.iter().filter(|x| x.is_nan()).count(),
    }
}

fn norm(v: &[f32]) -> f64 {
    v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt()
}

/// One line for the value viewer: `1536 dims · norm 1.0000 · min -0.1200 · …`.
pub fn describe(text: &str) -> Option<String> {
    let s = stats(&parse(text)?);
    let mut out = format!("{} dims · norm {:.4}", s.dims, s.norm);
    if s.dims > s.nans {
        out += &format!(" · min {} · max {}", short(s.min), short(s.max));
    }
    if s.zeros > 0 {
        out += &format!(" · {} zeros", s.zeros);
    }
    if s.nans > 0 {
        out += &format!(" · {} NaN", s.nans);
    }
    Some(out)
}

/// A and B compared, for the value viewer: their distances (the inner product
/// itself, not the database's negative); `None` unless both are vectors.
pub fn compare(a: &str, b: &str) -> Option<String> {
    let (a, b) = (parse(a)?, parse(b)?);
    if a.len() != b.len() {
        return Some(format!("{} and {} dims: no distance", a.len(), b.len()));
    }
    let value = |m: Metric| m.between(&a, &b).map_or("–".into(), |d| format!("{d:.4}"));
    let inner = Metric::Inner.between(&a, &b).map_or(0.0, |d| -d);
    Some(format!(
        "cosine distance {} · L2 {} · inner product {inner:.4} · L1 {}",
        value(Metric::Cosine),
        value(Metric::L2),
        value(Metric::L1)
    ))
}

/// One line for the grid: `1536d · ‖v‖ 1.00 · [0.012, -0.044, …]`.
pub fn summary(text: &str) -> Option<String> {
    let v = parse(text)?;
    let shown: Vec<String> = v.iter().take(SHOWN_VALUES).map(|x| short(*x)).collect();
    let more = if v.len() > SHOWN_VALUES { ", …" } else { "" };
    Some(format!(
        "{}d · ‖v‖ {:.2} · [{}{more}]",
        v.len(),
        norm(&v),
        shown.join(", ")
    ))
}

/// A vector value in at most 3 significant digits.
fn short(x: f32) -> String {
    if x == 0.0 || !x.is_finite() {
        return x.to_string();
    }
    let digits = (2 - x.abs().log10().floor() as i32).clamp(0, 6) as usize;
    format!("{x:.digits$}")
}

/// The vector a query compares with.
#[derive(Debug, Clone, PartialEq)]
pub enum Reference {
    /// A row of the table, by its key: `"id" = 42` (the column of `Target`
    /// is read from it in the query, so the query stays short).
    Row(String),
    /// The vector's text, as a literal.
    Value(String),
}

/// A vector column and the vector to compare its rows with.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// The table as SQL (qualified and quoted where needed).
    pub table: String,
    /// The column as SQL (quoted where needed).
    pub column: String,
    /// The column's name, for comments.
    pub name: String,
    pub reference: Reference,
}

impl Target {
    /// The reference vector as SQL: a subquery or a literal.
    fn vector(&self, d: &dyn Dialect) -> String {
        match &self.reference {
            Reference::Row(key) => {
                format!("(SELECT {} FROM {} WHERE {key})", self.column, self.table)
            }
            Reference::Value(v) => d.string(v),
        }
    }

    fn what(&self) -> String {
        match &self.reference {
            Reference::Row(key) => format!("the row {key}"),
            Reference::Value(_) => "the vector".into(),
        }
    }
}

/// The metric a column's vector index orders by, else cosine (embeddings
/// mostly are compared that way). `None` where the database has no vectors.
pub fn default_metric(
    d: &dyn Dialect,
    schema: Option<&SchemaIndex>,
    table: (&str, &str),
    column: &str,
) -> Option<Metric> {
    d.distance_operator(Metric::Cosine)?;
    let indexed = schema.and_then(|s| {
        vector_indexes(s, table.0, table.1, column)
            .into_iter()
            .find_map(|(_, m)| m)
    });
    Some(indexed.unwrap_or(Metric::Cosine))
}

/// The `limit` rows nearest to the target's vector, the distance first.
pub fn similar_sql(d: &dyn Dialect, t: &Target, metric: Metric, limit: usize) -> Option<String> {
    let op = d.distance_operator(metric)?;
    let distance = format!("{} {op} {}", t.column, t.vector(d));
    Some(format!(
        "-- The {limit} rows nearest to {} by {} of {}\n\
         SELECT {distance} AS distance, *\nFROM {}\nORDER BY {distance}\nLIMIT {limit}",
        t.what(),
        metric.label(),
        t.name,
        t.table,
    ))
}

/// Distances from the target's vector: its nearest neighbors (`part` =
/// `neighbor`) and a random sample (`sample`), with the table's key columns
/// (`keys`, as SQL), not the vectors. `rows`: the table's estimated row count.
pub fn plot_sql(
    d: &dyn Dialect,
    t: &Target,
    metric: Metric,
    keys: &[String],
    rows: Option<u64>,
) -> Option<String> {
    let op = d.distance_operator(metric)?;
    let distance = format!("{} {op} {}", t.column, t.vector(d));
    let keys: String = keys.iter().map(|k| format!(", {k}")).collect();
    // About the sample's size; the whole table when it is small or unknown.
    let sampled = rows
        .filter(|&n| n > (PLOT_SAMPLE * 2) as u64)
        .and_then(|n| d.table_sample(&t.table, (PLOT_SAMPLE as f64 * 1.2 / n as f64) * 100.0));
    let (from, order) = match sampled {
        Some(from) => (from, String::new()),
        None => (t.table.clone(), "\n ORDER BY random()".into()),
    };
    Some(format!(
        "-- Distances ({}) of {} from {}: its {PLOT_NEIGHBORS} nearest neighbors \
         and a random sample of {PLOT_SAMPLE} rows\n\
         (SELECT 'neighbor' AS part, {distance} AS distance{keys}\n FROM {}\n \
         ORDER BY {distance}\n LIMIT {PLOT_NEIGHBORS})\n\
         UNION ALL\n\
         (SELECT 'sample', {distance}{keys}\n FROM {from}\n WHERE {} IS NOT NULL{order}\n \
         LIMIT {PLOT_SAMPLE})",
        metric.label(),
        t.name,
        t.what(),
        t.table,
        t.column,
    ))
}

/// One row of a distance plot.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotPoint {
    pub distance: f64,
    pub neighbor: bool,
    /// The row in the result.
    pub row: usize,
}

/// A distance plot read from [`plot_sql`]'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct Plot {
    pub points: Vec<PlotPoint>,
    /// The metric, from the result's first comment line.
    pub metric: Option<Metric>,
}

impl Plot {
    /// From a result with a `part` and a `distance` column; `Err` says what is
    /// missing.
    pub fn read(sql: &str, result: &ResultSet) -> Result<Plot, String> {
        let column = |name: &str| {
            result
                .columns()
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("A distance plot needs a {name} column"))
        };
        let (part, distance) = (column("part")?, column("distance")?);
        let points: Vec<PlotPoint> = (0..result.row_count())
            .filter_map(|row| {
                let distance = result.cell(row, distance)?.trim().parse::<f64>().ok()?;
                Some(PlotPoint {
                    distance,
                    neighbor: result.cell(row, part) == Some("neighbor"),
                    row,
                })
            })
            .filter(|p| p.distance.is_finite())
            .collect();
        if points.is_empty() {
            return Err("No distances to plot".into());
        }
        let first = sql.lines().next().unwrap_or("");
        let metric = Metric::ALL.into_iter().find(|m| first.contains(m.label()));
        Ok(Plot { points, metric })
    }

    /// The points drawn: the neighbors only when `neighbors`.
    pub fn shown(&self, neighbors: bool) -> impl Iterator<Item = &PlotPoint> {
        self.points.iter().filter(move |p| neighbors || !p.neighbor)
    }

    /// Smallest and largest distance drawn (equal ones a little apart).
    pub fn range(&self, neighbors: bool) -> (f64, f64) {
        let (min, max) = self
            .shown(neighbors)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p.distance), hi.max(p.distance))
            });
        if !min.is_finite() {
            return (0.0, 1.0);
        }
        if max - min < 1e-12 {
            return (min - 0.5, max + 0.5);
        }
        (min, max)
    }

    /// Where `distance` sits on the axis, 0 to 1. `log` stretches the near end,
    /// where the neighbors are, and squeezes the far one.
    pub fn position(distance: f64, (min, max): (f64, f64), log: bool) -> f64 {
        let t = ((distance - min) / (max - min)).clamp(0.0, 1.0);
        if log {
            (1.0 + 99.0 * t).log10() / 2.0
        } else {
            t
        }
    }

    /// The distance at `position` (0 to 1) of the axis: [`Plot::position`] undone.
    pub fn distance_at(position: f64, (min, max): (f64, f64), log: bool) -> f64 {
        let t = if log {
            (10f64.powf(position.clamp(0.0, 1.0) * 2.0) - 1.0) / 99.0
        } else {
            position.clamp(0.0, 1.0)
        };
        min + t * (max - min)
    }

    /// `count` labels evenly along the axis: (position 0 to 1, distance), the
    /// distance in as many digits as the range needs.
    pub fn ticks(range: (f64, f64), log: bool, count: usize) -> Vec<(f64, String)> {
        let span = range.1 - range.0;
        let digits = (2 - span.abs().log10().floor() as i32).clamp(0, 6) as usize;
        let steps = count.max(2) - 1;
        (0..=steps)
            .map(|i| {
                let at = i as f64 / steps as f64;
                (
                    at,
                    format!("{:.digits$}", Self::distance_at(at, range, log)),
                )
            })
            .collect()
    }

    /// How many drawn points fall into each of `bins` equal parts of the axis.
    pub fn histogram(&self, neighbors: bool, log: bool, bins: usize) -> Vec<usize> {
        let mut out = vec![0; bins.max(1)];
        let range = self.range(neighbors);
        for p in self.shown(neighbors) {
            let i = (Self::position(p.distance, range, log) * out.len() as f64) as usize;
            let last = out.len() - 1;
            out[i.min(last)] += 1;
        }
        out
    }
}

/// The vector indexes on `schema.table (column)` (one key column), with the
/// metric each orders by where its operator class tells.
fn vector_indexes<'a>(
    s: &'a SchemaIndex,
    schema: &str,
    table: &str,
    column: &str,
) -> Vec<(&'a str, Option<Metric>)> {
    let d = s.dialect();
    s.info()
        .indexes
        .iter()
        .filter(|i| i.schema == schema && i.table == table)
        .filter(|i| i.columns.len() == 1 && i.columns[0] == column)
        .filter(|i| i.opclasses.len() == 1)
        .filter_map(|i| {
            let metric = d.opclass_metric(&i.opclasses[0])?;
            Some((i.name.as_str(), Some(metric)))
        })
        .collect()
}

/// Distance operators in `ORDER BY` whose column has vector indexes for other
/// distances only: the index isn't used and every row is compared. Byte ranges
/// of the operators in `sql`, with the reason.
pub fn index_warnings(sql: &str, s: &SchemaIndex) -> Vec<(Range<usize>, String)> {
    let d = s.dialect();
    let mut out = Vec::new();
    for (start, end) in statements_with(sql, d.lexing()) {
        let text = &sql[start..end];
        let tokens: Vec<Token> = tokenize_with(text, d.lexing())
            .into_iter()
            .filter(|t| !t.is_trivia())
            .collect();
        let tables = analyze(text).tables;
        for i in 0..tokens.len() {
            let Some((metric, len)) = operator_at(text, &tokens, i, d) else {
                continue;
            };
            if !in_order_by(text, &tokens[..i]) {
                continue;
            }
            let operands = [
                column_before(text, &tokens[..i]),
                column_after(text, &tokens[i + len..]),
            ];
            for (qualifier, column) in operands.into_iter().flatten() {
                let found = tables
                    .iter()
                    .filter(|t| qualifier.as_deref().is_none_or(|q| t.answers_to(q)))
                    .filter_map(|t| s.resolve(t.schema.as_deref(), &t.name))
                    .find(|&ix| s.columns(ix).iter().any(|c| c.name == column));
                let Some(ix) = found else { continue };
                let table = s.table(ix);
                let indexes = vector_indexes(s, &table.schema, &table.name, &column);
                if indexes.is_empty() || indexes.iter().any(|(_, m)| *m == Some(metric)) {
                    continue;
                }
                let (name, other) = indexes[0];
                let other = other.expect("vector indexes have a metric");
                let other_op = d.distance_operator(other).unwrap_or("?");
                let op = &text[tokens[i].start..tokens[i + len - 1].end];
                out.push((
                    start + tokens[i].start..start + tokens[i + len - 1].end,
                    format!(
                        "The index {name} orders by {} ({other_op}), so {op} ({}) can't \
                         use it: every row is compared",
                        other.label(),
                        metric.label()
                    ),
                ));
            }
        }
    }
    out
}

/// The distance operator starting at `tokens[i]` (one punctuation token per
/// character), and how many tokens it takes.
fn operator_at(text: &str, tokens: &[Token], i: usize, d: &dyn Dialect) -> Option<(Metric, usize)> {
    Metric::ALL.into_iter().find_map(|metric| {
        let op = d.distance_operator(metric)?;
        let n = op.chars().count();
        let run = tokens.get(i..i + n)?;
        let joined = run.iter().all(|t| t.kind == TokenKind::Punct)
            && run.windows(2).all(|w| w[0].end == w[1].start)
            && text[run[0].start..run[n - 1].end] == *op;
        joined.then_some((metric, n))
    })
}

/// Whether the tokens before an operator end in an `ORDER BY` (of this level).
fn in_order_by(text: &str, before: &[Token]) -> bool {
    let mut depth = 0i32;
    for (k, t) in before.iter().enumerate().rev() {
        if t.is_punct(text, ')') {
            depth += 1;
        } else if t.is_punct(text, '(') {
            depth -= 1;
            if depth < 0 {
                // Inside parentheses: `(... ORDER BY ...)` of a subquery counts.
                depth = 0;
            }
        } else if depth == 0 && t.kind == TokenKind::Word {
            let word = t.text(text).to_ascii_uppercase();
            match word.as_str() {
                "BY" => {
                    return k > 0 && before[k - 1].text(text).eq_ignore_ascii_case("ORDER");
                }
                "SELECT" | "FROM" | "WHERE" | "HAVING" | "ON" | "LIMIT" => return false,
                _ => {}
            }
        }
    }
    false
}

/// A name token's identifier, unquoted.
fn ident(text: &str, t: &Token) -> Option<String> {
    match t.kind {
        TokenKind::Word => Some(t.text(text).to_string()),
        TokenKind::QuotedIdent => Some(unquote(t.text(text))),
        _ => None,
    }
}

/// `[qualifier.]column` right before an operator.
fn column_before(text: &str, before: &[Token]) -> Option<(Option<String>, String)> {
    let (last, rest) = before.split_last()?;
    let column = ident(text, last)?;
    let qualifier = match rest {
        [.., q, dot] if dot.is_punct(text, '.') => Some(ident(text, q)?),
        _ => None,
    };
    Some((qualifier, column))
}

/// `[qualifier.]column` right after an operator.
fn column_after(text: &str, after: &[Token]) -> Option<(Option<String>, String)> {
    let first = ident(text, after.first()?)?;
    match after.get(1..3) {
        Some([dot, col]) if dot.is_punct(text, '.') => Some((Some(first), ident(text, col)?)),
        _ => Some((None, first)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::dialect_for;
    use tangul_core::{
        ColumnInfo, ColumnMeta, DriverKind, IndexInfo, RowBatch, SchemaInfo, TableInfo,
    };

    fn pg() -> &'static dyn Dialect {
        dialect_for(DriverKind::Postgres)
    }

    #[test]
    fn reads_dense_and_sparse_vectors() {
        assert_eq!(parse("[1,2.5,-3e-2]"), Some(vec![1.0, 2.5, -0.03]));
        assert_eq!(parse(" [] "), Some(vec![]));
        assert_eq!(parse("{1:1.5,3:2}/4"), Some(vec![1.5, 0.0, 2.0, 0.0]));
        assert_eq!(parse("{}/2"), Some(vec![0.0, 0.0]));
        for bad in [
            "",
            "1,2",
            "[1,x]",
            "{0:1}/2",
            "{3:1}/2",
            "{1:1}/x",
            "{1:1}/1000001",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn stats_and_summary() {
        let s = stats(&[3.0, 0.0, -4.0, f32::NAN]);
        assert_eq!(
            (s.dims, s.zeros, s.nans, s.min, s.max),
            (4, 1, 1, -4.0, 3.0)
        );
        assert!(s.norm.is_nan());
        assert_eq!(stats(&[3.0, 4.0]).norm, 5.0);
        assert_eq!(
            summary("[0.6,0.8,0,0.001234]").as_deref(),
            Some("4d · ‖v‖ 1.00 · [0.600, 0.800, 0, …]")
        );
        assert_eq!(
            summary("[120,-0.5]").as_deref(),
            Some("2d · ‖v‖ 120.00 · [120, -0.500]")
        );
        assert_eq!(summary("not a vector"), None);
    }

    #[test]
    fn viewer_lines() {
        assert_eq!(
            describe("[3,0,-4]").as_deref(),
            Some("3 dims · norm 5.0000 · min -4.00 · max 3.00 · 1 zeros")
        );
        assert_eq!(
            describe("[NaN]").as_deref(),
            Some("1 dims · norm NaN · 1 NaN")
        );
        assert_eq!(describe("x"), None);
        assert_eq!(
            compare("[1,0]", "[0,2]").as_deref(),
            Some("cosine distance 1.0000 · L2 2.2361 · inner product 0.0000 · L1 3.0000")
        );
        assert_eq!(
            compare("[0,0]", "[1,1]").as_deref(),
            Some("cosine distance – · L2 1.4142 · inner product 0.0000 · L1 2.0000")
        );
        assert_eq!(
            compare("[1]", "[1,2]").as_deref(),
            Some("1 and 2 dims: no distance")
        );
        assert_eq!(compare("[1]", "text"), None);
    }

    #[test]
    fn distances_as_the_operators_give_them() {
        let (a, b) = ([1.0, 2.0, 3.0], [0.0, 0.0, 1.0]);
        let close = |m: Metric, want: f64| {
            let got = m.between(&a, &b).unwrap();
            assert!((got - want).abs() < 1e-9, "{m:?}: {got}");
        };
        // The values pgvector 0.8 gives for these two.
        close(Metric::L2, 3.0);
        close(Metric::L1, 5.0);
        close(Metric::Inner, -3.0);
        close(Metric::Cosine, 1.0 - 3.0 / 14.0f64.sqrt());
        assert_eq!(Metric::L2.between(&a, &[1.0]), None);
        assert_eq!(Metric::Cosine.between(&a, &[0.0, 0.0, 0.0]), None);
    }

    fn target(reference: Reference) -> Target {
        Target {
            table: "app.docs".into(),
            column: "emb".into(),
            name: "emb".into(),
            reference,
        }
    }

    #[test]
    fn similar_rows() {
        let t = target(Reference::Row("\"id\" = 7".into()));
        assert_eq!(
            similar_sql(pg(), &t, Metric::Cosine, 20).unwrap(),
            "-- The 20 rows nearest to the row \"id\" = 7 by cosine distance of emb\n\
             SELECT emb <=> (SELECT emb FROM app.docs WHERE \"id\" = 7) AS distance, *\n\
             FROM app.docs\n\
             ORDER BY emb <=> (SELECT emb FROM app.docs WHERE \"id\" = 7)\n\
             LIMIT 20"
        );
        let t = target(Reference::Value("[1,2]".into()));
        assert!(
            similar_sql(pg(), &t, Metric::L2, 5)
                .unwrap()
                .contains("emb <-> '[1,2]' AS")
        );
        for d in [DriverKind::Mysql, DriverKind::Sqlite] {
            assert_eq!(similar_sql(dialect_for(d), &t, Metric::L2, 5), None);
        }
    }

    #[test]
    fn plot_samples_large_tables_and_takes_small_ones_whole() {
        let t = target(Reference::Row("\"id\" = 7".into()));
        let keys = ["\"id\"".to_string()];
        let big = plot_sql(pg(), &t, Metric::L2, &keys, Some(1_000_000)).unwrap();
        assert!(big.starts_with("-- Distances (L2 distance) of emb from the row \"id\" = 7"));
        assert!(big.contains("(SELECT 'neighbor' AS part, emb <-> (SELECT emb FROM app.docs WHERE \"id\" = 7) AS distance, \"id\"\n"));
        assert!(big.contains(" LIMIT 40)\nUNION ALL\n(SELECT 'sample', "));
        assert!(
            big.contains(
                " FROM app.docs TABLESAMPLE BERNOULLI (0.24)\n WHERE emb IS NOT NULL\n LIMIT 2000)"
            ),
            "{big}"
        );
        let small = plot_sql(pg(), &t, Metric::L2, &[], Some(100)).unwrap();
        assert!(
            small.contains(
                " FROM app.docs\n WHERE emb IS NOT NULL\n ORDER BY random()\n LIMIT 2000)"
            ),
            "{small}"
        );
        assert!(!small.contains("TABLESAMPLE"));
        assert_eq!(plot_sql(pg(), &t, Metric::L2, &[], None), Some(small));
    }

    fn result(rows: &[(&str, &str)]) -> ResultSet {
        let mut batch = RowBatch::with_capacity(rows.len() * 2);
        for (part, d) in rows {
            batch.push_cell(Some(part));
            batch.push_cell(Some(d));
            batch.finish_row();
        }
        let mut r = ResultSet::new(vec![
            ColumnInfo {
                name: "part".into(),
            },
            ColumnInfo {
                name: "distance".into(),
            },
        ]);
        r.append(batch);
        r
    }

    #[test]
    fn plot_reads_the_result() {
        let r = result(&[
            ("neighbor", "0"),
            ("neighbor", "0.1"),
            ("sample", "0.5"),
            ("sample", "1"),
            ("sample", "x"),
        ]);
        let plot = Plot::read("-- Distances (cosine distance) of e", &r).unwrap();
        assert_eq!(plot.metric, Some(Metric::Cosine));
        assert_eq!(plot.points.len(), 4);
        assert_eq!(plot.range(true), (0.0, 1.0));
        assert_eq!(plot.range(false), (0.5, 1.0));
        assert_eq!(plot.histogram(true, false, 4), vec![2, 0, 1, 1]);
        assert_eq!(plot.histogram(false, false, 2), vec![1, 1]);
        // Log stretches the near end: a 11th of the way is half the axis.
        assert!((Plot::position(1.0 / 11.0, (0.0, 1.0), true) - 0.5).abs() < 1e-9);
        assert_eq!(Plot::position(1.0, (0.0, 1.0), true), 1.0);
        assert_eq!(Plot::position(5.0, (0.0, 1.0), false), 1.0);
        assert_eq!(Plot::distance_at(0.5, (0.0, 1.0), true), 9.0 / 99.0);
        for at in [0.0, 0.3, 1.0] {
            let d = Plot::distance_at(at, (0.2, 0.9), true);
            assert!((Plot::position(d, (0.2, 0.9), true) - at).abs() < 1e-9);
        }
        assert_eq!(
            Plot::ticks((0.2, 0.9), false, 3),
            [
                (0.0, "0.200".into()),
                (0.5, "0.550".into()),
                (1.0, "0.900".into())
            ]
        );
        assert_eq!(Plot::ticks((-300.0, 100.0), false, 2)[0].1, "-300");
        let one = result(&[("sample", "2")]);
        assert_eq!(Plot::read("", &one).unwrap().range(true), (1.5, 2.5));
        assert!(Plot::read("", &result(&[])).is_err());
        let mut wrong = ResultSet::new(vec![ColumnInfo { name: "d".into() }]);
        wrong.append(RowBatch::default());
        assert_eq!(
            Plot::read("", &wrong).unwrap_err(),
            "A distance plot needs a part column"
        );
    }

    fn schema(opclass: &str) -> SchemaIndex {
        let column = |name: &str, data_type: &str| ColumnMeta {
            schema: "public".into(),
            table: "docs".into(),
            name: name.into(),
            data_type: data_type.into(),
            ..Default::default()
        };
        let info = SchemaInfo {
            tables: vec![TableInfo {
                schema: "public".into(),
                name: "docs".into(),
                ..Default::default()
            }],
            columns: vec![column("id", "integer"), column("emb", "vector(3)")],
            indexes: vec![IndexInfo {
                schema: "public".into(),
                table: "docs".into(),
                name: "docs_emb".into(),
                columns: vec!["emb".into()],
                method: Some("hnsw".into()),
                opclasses: vec![opclass.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        SchemaIndex::new(info, pg(), Some("public".into()))
    }

    #[test]
    fn warns_of_distances_their_index_cant_serve() {
        let s = schema("vector_cosine_ops");
        let sql = "SELECT 1;\nSELECT * FROM docs d ORDER BY d.emb <-> '[1,2,3]' LIMIT 5";
        let w = index_warnings(sql, &s);
        assert_eq!(w.len(), 1);
        assert_eq!(&sql[w[0].0.clone()], "<->");
        assert_eq!(
            w[0].1,
            "The index docs_emb orders by cosine distance (<=>), so <-> (L2 distance) can't \
             use it: every row is compared"
        );
        // The literal first, the column after the operator.
        assert_eq!(
            index_warnings("SELECT * FROM docs ORDER BY '[1]' <#> \"emb\"", &s).len(),
            1
        );
        for fine in [
            "SELECT * FROM docs ORDER BY emb <=> '[1,2,3]' LIMIT 5",
            // Not an ORDER BY: no index either way.
            "SELECT emb <-> '[1,2,3]' FROM docs",
            "SELECT * FROM docs WHERE emb <-> '[1,2,3]' < 1",
            // Another column, another table, spaces in the operator.
            "SELECT * FROM docs ORDER BY id <-> 1",
            "SELECT * FROM other ORDER BY emb <-> '[1]'",
            "SELECT * FROM docs ORDER BY emb < - > '[1]'",
            "SELECT * FROM docs ORDER BY x.emb <-> '[1]'",
        ] {
            assert_eq!(index_warnings(fine, &s), vec![], "{fine}");
        }
        // Inside a subquery's ORDER BY.
        let sub = "SELECT * FROM (SELECT * FROM docs ORDER BY emb <+> '[1]' LIMIT 3) x";
        assert_eq!(index_warnings(sub, &s).len(), 1);
        // An index without a vector operator class says nothing.
        assert_eq!(
            index_warnings(
                "SELECT * FROM docs ORDER BY emb <-> '[1]'",
                &schema("int4_ops")
            ),
            vec![]
        );
    }

    #[test]
    fn default_metric_follows_the_index() {
        let s = schema("vector_l2_ops");
        assert_eq!(
            default_metric(pg(), Some(&s), ("public", "docs"), "emb"),
            Some(Metric::L2)
        );
        assert_eq!(
            default_metric(pg(), Some(&s), ("public", "docs"), "id"),
            Some(Metric::Cosine)
        );
        assert_eq!(
            default_metric(pg(), None, ("public", "docs"), "emb"),
            Some(Metric::Cosine)
        );
        assert_eq!(
            default_metric(
                dialect_for(DriverKind::Mysql),
                Some(&s),
                ("public", "docs"),
                "emb"
            ),
            None
        );
    }
}
