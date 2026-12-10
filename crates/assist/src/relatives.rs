//! Close relatives: tables that copy another table's columns and add only a few of
//! their own, such as audit copies (`tariff_aud`: `+rev, revtype`), backups, import
//! tables and partitions. Found by their columns, not their names. Only tables:
//! a view is a deliberate, named concept, never a copy.

use std::collections::{HashMap, HashSet};

use tangul_core::TableKind;

use crate::schema::SchemaIndex;

/// Columns an original needs at least, so small tables like `(id, name)` don't count
/// as copies of each other.
const MIN_COLUMNS: usize = 4;

/// A table that is a close relative of another.
#[derive(Debug, Clone, PartialEq)]
pub struct Relative {
    /// The original: the first table up the chain that is no relative itself.
    pub of: usize,
    /// Its columns the original doesn't have, in its own order.
    pub extra: Vec<String>,
}

/// Own columns a copy may have on top of `columns`: three, or a tenth for wide tables.
fn allowed_extra(columns: usize) -> usize {
    3.max(columns.div_ceil(10))
}

/// Every close relative in `schema`, by table.
pub fn close_relatives(schema: &SchemaIndex) -> HashMap<usize, Relative> {
    let count = schema.tables().len();
    let signature = |t: usize| -> HashSet<(String, String)> {
        schema
            .columns(t)
            .iter()
            .map(|c| (c.name.to_lowercase(), c.data_type.to_lowercase()))
            .collect()
    };
    let columns: Vec<HashSet<(String, String)>> = (0..count).map(signature).collect();
    let referenced = |t: usize| {
        let table = schema.table(t);
        schema
            .info()
            .foreign_keys
            .iter()
            .filter(|f| {
                f.ref_schema.eq_ignore_ascii_case(&table.schema)
                    && f.ref_table.eq_ignore_ascii_case(&table.name)
            })
            .count()
    };
    let kind = |t: usize| schema.table(t).kind;
    // Which of two tables with the same columns is the original: a partitioned
    // parent, the one more keys point to, the shorter name.
    let rank = |t: usize| {
        let table = schema.table(t);
        (
            table.kind != TableKind::Partitioned,
            usize::MAX - referenced(t),
            table.name.len(),
            t,
        )
    };
    // Per copy, its direct original: the one it adds fewest columns to.
    let mut direct: HashMap<usize, usize> = HashMap::new();
    for copy in (0..count).filter(|&t| kind(t) == TableKind::Table) {
        let mut best: Option<usize> = None;
        for original in 0..count {
            let (o, c) = (&columns[original], &columns[copy]);
            if original == copy
                || !matches!(kind(original), TableKind::Table | TableKind::Partitioned)
                || o.len() < MIN_COLUMNS
                || c.len() < o.len()
                || c.len() - o.len() > allowed_extra(o.len())
                || !o.is_subset(c)
                || (o.len() == c.len() && rank(copy) < rank(original))
            {
                continue;
            }
            if best.is_none_or(|b| columns[original].len() > columns[b].len()) {
                best = Some(original);
            }
        }
        if let Some(original) = best {
            direct.insert(copy, original);
        }
    }
    direct
        .keys()
        .map(|&copy| {
            let mut of = direct[&copy];
            let mut seen = HashSet::from([copy]);
            while let Some(&up) = direct.get(&of) {
                if !seen.insert(of) {
                    break;
                }
                of = up;
            }
            let extra = schema
                .columns(copy)
                .iter()
                .filter(|c| {
                    !columns[of].contains(&(c.name.to_lowercase(), c.data_type.to_lowercase()))
                })
                .map(|c| c.name.clone())
                .collect();
            (copy, Relative { of, extra })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use tangul_core::{ColumnMeta, DriverKind, ForeignKey, SchemaInfo, TableInfo};

    use super::*;
    use crate::dialect::dialect_for;

    fn schema(tables: &[(&str, TableKind, &[&str])], fks_to: &[&str]) -> SchemaIndex {
        let mut info = SchemaInfo::default();
        for (name, kind, columns) in tables {
            info.tables.push(TableInfo {
                schema: "app".into(),
                name: (*name).into(),
                kind: *kind,
                ..Default::default()
            });
            info.columns.extend(columns.iter().map(|c| {
                let (column, ty) = c.split_once(' ').unwrap_or((c, "text"));
                ColumnMeta {
                    schema: "app".into(),
                    table: (*name).into(),
                    name: column.into(),
                    data_type: ty.into(),
                    ..Default::default()
                }
            }));
        }
        for (i, to) in fks_to.iter().enumerate() {
            info.foreign_keys.push(ForeignKey {
                name: format!("fk{i}"),
                schema: "app".into(),
                table: "other".into(),
                columns: vec!["x".into()],
                ref_schema: "app".into(),
                ref_table: (*to).into(),
                ref_columns: vec!["id".into()],
            });
        }
        SchemaIndex::new(info, dialect_for(DriverKind::Postgres), None)
    }

    fn found(s: &SchemaIndex) -> Vec<String> {
        let mut out: Vec<String> = close_relatives(s)
            .into_iter()
            .map(|(copy, r)| {
                format!(
                    "{} of {} +[{}]",
                    s.table(copy).name,
                    s.table(r.of).name,
                    r.extra.join(", ")
                )
            })
            .collect();
        out.sort();
        out
    }

    const T: TableKind = TableKind::Table;
    const TARIFF: &[&str] = &["id int", "code", "name", "price numeric"];

    #[test]
    fn audit_copies_backups_and_imports() {
        let s = schema(
            &[
                ("tariff", T, TARIFF),
                (
                    "tariff_aud",
                    T,
                    &[
                        "id int",
                        "code",
                        "name",
                        "price numeric",
                        "rev int",
                        "revtype",
                    ],
                ),
                (
                    "tariff_2023",
                    T,
                    &["id int", "code", "name", "price numeric"],
                ),
                (
                    "tariff_import",
                    T,
                    &["id int", "code", "name", "price numeric", "batch int"],
                ),
                (
                    "tariff_import_aud",
                    T,
                    &[
                        "id int",
                        "code",
                        "name",
                        "price numeric",
                        "batch int",
                        "rev int",
                        "revtype",
                    ],
                ),
            ],
            &[],
        );
        assert_eq!(
            found(&s),
            [
                "tariff_2023 of tariff +[]",
                "tariff_aud of tariff +[rev, revtype]",
                "tariff_import of tariff +[batch]",
                // Up the chain to the original, with all it adds.
                "tariff_import_aud of tariff +[batch, rev, revtype]",
            ]
        );
    }

    #[test]
    fn not_relatives() {
        let s = schema(
            &[
                ("tariff", T, TARIFF),
                // A column missing, or of another type.
                ("a", T, &["id int", "code", "name"]),
                ("b", T, &["id int", "code", "name", "price text", "x"]),
                // Too many of its own: more than three.
                (
                    "c",
                    T,
                    &[
                        "id int",
                        "code",
                        "name",
                        "price numeric",
                        "w",
                        "x",
                        "y",
                        "z",
                    ],
                ),
                // Small tables are no originals.
                ("kind", T, &["id int", "name"]),
                ("color", T, &["id int", "name"]),
            ],
            &[],
        );
        assert!(found(&s).is_empty());
    }

    #[test]
    fn wide_tables_may_add_a_tenth() {
        let wide: Vec<String> = (0..50).map(|i| format!("c{i}")).collect();
        let mut copy = wide.clone();
        copy.extend((0..5).map(|i| format!("extra{i}")));
        let mut too_many = wide.clone();
        too_many.extend((0..6).map(|i| format!("extra{i}")));
        fn refs(v: &[String]) -> Vec<&str> {
            v.iter().map(String::as_str).collect()
        }
        let (wide, copy, too_many) = (refs(&wide), refs(&copy), refs(&too_many));
        let s = schema(&[("wide", T, &wide), ("copy", T, &copy)], &[]);
        assert_eq!(
            found(&s),
            ["copy of wide +[extra0, extra1, extra2, extra3, extra4]"]
        );
        let s = schema(&[("wide", T, &wide), ("too_many", T, &too_many)], &[]);
        assert!(found(&s).is_empty());
    }

    #[test]
    fn the_original_of_two_with_the_same_columns() {
        // The one keys point to …
        let s = schema(
            &[("contract_x", T, TARIFF), ("c", T, TARIFF)],
            &["contract_x"],
        );
        assert_eq!(found(&s), ["c of contract_x +[]"]);
        // … else the shorter name …
        let s = schema(&[("tariff_old", T, TARIFF), ("tariff", T, TARIFF)], &[]);
        assert_eq!(found(&s), ["tariff_old of tariff +[]"]);
        // … and a partitioned parent before its partitions.
        let s = schema(
            &[
                ("m_2024", T, TARIFF),
                ("measures", TableKind::Partitioned, TARIFF),
            ],
            &[],
        );
        assert_eq!(found(&s), ["m_2024 of measures +[]"]);
    }

    #[test]
    fn views_are_no_relatives() {
        let s = schema(
            &[
                ("tariff", T, TARIFF),
                ("paid", TableKind::View, TARIFF),
                ("current", TableKind::MaterializedView, TARIFF),
            ],
            &[],
        );
        assert!(found(&s).is_empty());
    }
}
