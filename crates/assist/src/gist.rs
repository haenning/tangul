//! What tells a query apart in a list: the tables it uses and what it does with
//! them, without the `SELECT … FROM` every query starts with.

use crate::analyze::analyze;
use crate::lexer::{Lexing, Token, TokenKind, tokenize, tokenize_with, unquote};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gist {
    /// The tables' names, each once, in the order the query names them. Empty when
    /// it uses none, or isn't a query or a change of rows (`CREATE …`).
    pub tables: Vec<String>,
    /// The rest in one line: the conditions, or what is selected; for a write its
    /// verb first. The whole statement when there are no `tables`.
    pub rest: String,
}

const CLAUSES: &[&str] = &["where", "group", "having", "order", "limit"];
const VERBS: &[&str] = &["select", "insert", "update", "delete"];

pub fn gist(sql: &str, lexing: Lexing) -> Gist {
    let sql = flat(sql, lexing);
    tables_and_rest(&sql).unwrap_or(Gist {
        tables: Vec::new(),
        rest: sql,
    })
}

/// `sql` in one line, without comments and the `;` at its end.
fn flat(sql: &str, lexing: Lexing) -> String {
    let mut out = String::with_capacity(sql.len());
    for t in tokenize_with(sql, lexing) {
        if t.is_trivia() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.extend(t.text(sql).chars().map(|c| match c {
                '\n' | '\r' | '\t' => ' ',
                c => c,
            }));
        }
    }
    out.truncate(out.trim_end_matches([' ', ';']).len());
    out
}

fn tables_and_rest(sql: &str) -> Option<Gist> {
    let tokens: Vec<Token> = tokenize(sql)
        .into_iter()
        .filter(|t| !t.is_trivia())
        .collect();
    let first = tokens.first()?;
    if !first.is_word(sql, "with") && !is_any(first, sql, VERBS) {
        return None;
    }
    // How deep in parentheses each token is, and whether the innermost ones hold a
    // query (`extract(year from x)` names no table).
    let mut open: Vec<bool> = Vec::new();
    let mut places = Vec::with_capacity(tokens.len());
    for (i, t) in tokens.iter().enumerate() {
        if t.is_punct(sql, ')') {
            open.pop();
        }
        places.push((open.len(), open.last().copied().unwrap_or(true)));
        if t.is_punct(sql, '(') {
            let query = tokens
                .get(i + 1)
                .is_some_and(|t| t.is_word(sql, "with") || is_any(t, sql, VERBS));
            open.push(query);
        }
    }
    let top = |from: usize, words: &[&str]| {
        (from..tokens.len()).find(|&i| places[i].0 == 0 && is_any(&tokens[i], sql, words))
    };
    let verb = top(0, VERBS)?;
    // `WITH name AS (…)`, `WITH name (columns) AS (…)`: not tables.
    let named: Vec<String> = (0..verb)
        .filter(|&i| places[i].0 == 0 && tokens[i].is_ident())
        .filter(|&i| {
            tokens
                .get(i + 1)
                .is_some_and(|t| t.is_word(sql, "as") || t.is_punct(sql, '('))
                && !is_any(&tokens[i], sql, &["as", "materialized"])
        })
        .map(|i| unquote(tokens[i].text(sql)))
        .collect();

    let mut tables: Vec<String> = Vec::new();
    for table in analyze(sql).tables {
        let Some(at) = tokens.iter().position(|t| t.start == table.start) else {
            continue;
        };
        // `IS DISTINCT FROM x`, `FOR UPDATE …`, `DO UPDATE SET`, `ON DUPLICATE KEY
        // UPDATE x = 1`.
        let other = at >= 2 && is_any(&tokens[at - 2], sql, &["distinct", "for", "do", "key"]);
        let known = |names: &[String]| names.iter().any(|n| n.eq_ignore_ascii_case(&table.name));
        if places[at].1 && !other && !known(&tables) && !(table.schema.is_none() && known(&named)) {
            tables.push(table.name);
        }
    }
    if tables.is_empty() {
        return None;
    }

    let from = |i: Option<usize>| i.map_or("", |i| &sql[tokens[i].start..]);
    let filter = top(verb, &["where"]);
    let verb_text = tokens[verb].text(sql);
    let rest = if tokens[verb].is_word(sql, "select") {
        match filter {
            Some(_) => from(filter).to_string(),
            None => {
                let end = top(verb, &["from"]).map_or(sql.len(), |i| tokens[i].start);
                let list = sql[tokens[verb].end..end].trim();
                let list = if list == "*" { "" } else { list };
                format!("{list} {}", from(top(verb, CLAUSES)))
            }
        }
    } else if tokens[verb].is_word(sql, "update") {
        format!("{verb_text} {}", from(top(verb, &["set"])))
    } else {
        format!("{verb_text} {}", from(filter))
    };
    Some(Gist {
        tables,
        rest: rest.trim().to_string(),
    })
}

fn is_any(token: &Token, sql: &str, words: &[&str]) -> bool {
    token.kind == TokenKind::Word && words.iter().any(|w| token.is_word(sql, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(sql: &str) -> (String, String) {
        let g = gist(sql, Lexing::default());
        (g.tables.join(", "), g.rest)
    }

    fn check(sql: &str, tables: &str, rest: &str) {
        assert_eq!(of(sql), (tables.into(), rest.into()), "{sql}");
    }

    #[test]
    fn a_select_says_its_conditions_or_what_it_selects() {
        check("select * from orders", "orders", "");
        check(
            "-- open ones\nselect id, total\nfrom app.orders\nwhere status = 'open'\n  and total > 5;",
            "orders",
            "where status = 'open' and total > 5",
        );
        check(
            "select path, max(ms) from request_log group by path",
            "request_log",
            "path, max(ms) group by path",
        );
        check(
            "select * from products order by price desc limit 5",
            "products",
            "order by price desc limit 5",
        );
        check(
            "select * from orders o join \"Order Items\" i on i.order_id = o.id join orders p on true",
            "orders, Order Items",
            "",
        );
    }

    #[test]
    fn only_tables_are_named() {
        check(
            "with recent as (select * from orders where id > 5), r2 (a) as (select 1) \
             select * from recent join r2 on true join users on true limit 3",
            "orders, users",
            "limit 3",
        );
        check(
            "select extract(year from created_at) from orders where a is distinct from b",
            "orders",
            "where a is distinct from b",
        );
        check(
            "select * from jobs where done = false for update skip locked",
            "jobs",
            "where done = false for update skip locked",
        );
        check(
            "select * from (select id from inner_t where a = 1) s",
            "inner_t",
            "",
        );
    }

    #[test]
    fn a_write_says_so_first() {
        check(
            "delete from orders where id = 1",
            "orders",
            "delete where id = 1",
        );
        check("DELETE FROM orders", "orders", "DELETE");
        check(
            "update orders set a = 1 where id = 2",
            "orders",
            "update set a = 1 where id = 2",
        );
        check(
            "insert into logs (a) values (1) on conflict (a) do update set a = 2",
            "logs",
            "insert",
        );
    }

    #[test]
    fn anything_else_is_shown_whole() {
        check("select 1;", "", "select 1");
        check(
            "create table a (\n  id int\n)",
            "",
            "create table a ( id int )",
        );
        check("explain select * from a", "", "explain select * from a");
        check("", "", "");
        check("-- only a comment", "", "");
        check(")) from (", "", ")) from (");
    }

    #[test]
    fn comments_are_the_databases() {
        let mysql = Lexing {
            hash_comments: true,
            ..Lexing::default()
        };
        let g = gist("select * # from b\nfrom a", mysql);
        assert_eq!((g.tables, g.rest), (vec!["a".to_string()], String::new()));
    }
}
