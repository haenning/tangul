//! Snippets in the editor: the `/name` being typed, the snippets it matches, and
//! the text that replaces it.

use std::ops::Range;

use tangul_core::snippet::{CURSOR, Snippet, is_name_char};

use crate::ai_view::is_marked;
use crate::lexer::{Lexing, TokenKind, tokenize_with};
use crate::suggest::one_line;

/// The `/name` the cursor is at the end of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slash {
    /// Byte range of `/name` (what an inserted snippet replaces).
    pub range: Range<usize>,
    /// What was typed after `/`, in lower case.
    pub typed: String,
}

impl Slash {
    /// Where the `/` is.
    pub fn at(&self) -> usize {
        self.range.start
    }
}

/// The `/name` that ends at `offset`, if the `/` starts a token: at the start of
/// the text or a line, after a space, `(` or `,`. Never in a string, a comment or
/// a quoted name. Letters may be typed in upper case; they match in lower case.
pub fn slash_at(sql: &str, offset: usize, lexing: Lexing) -> Option<Slash> {
    let before = sql.get(..offset)?;
    let name_start = before
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_name_char(c.to_ascii_lowercase()))
        .last()
        .map_or(offset, |(i, _)| i);
    if !before[..name_start].ends_with('/') {
        return None;
    }
    let slash = name_start - 1;
    let lead = before[..slash].chars().next_back();
    if !lead.is_none_or(|c| c.is_whitespace() || c == '(' || c == ',') {
        return None;
    }
    // `/*`, `'…/x'`, `-- /x`, `"/x"`: not a snippet.
    let quoted = tokenize_with(sql, lexing).into_iter().any(|t| {
        matches!(
            t.kind,
            TokenKind::String | TokenKind::Comment | TokenKind::QuotedIdent
        ) && t.start <= slash
            && slash < t.end
            || t.kind == TokenKind::Comment && slash < t.start && t.start < offset
    });
    if quoted {
        return None;
    }
    Some(Slash {
        range: slash..offset,
        typed: before[name_start..].to_ascii_lowercase(),
    })
}

/// The snippets `typed` matches, best first: names starting with it, then names
/// containing it, then names holding its letters in order; by name within each.
pub fn matching<'a>(snippets: &'a [Snippet], typed: &str) -> Vec<&'a Snippet> {
    let rank = |name: &str| {
        if name.starts_with(typed) {
            Some(0)
        } else if name.contains(typed) {
            Some(1)
        } else if in_order(name, typed) {
            Some(2)
        } else {
            None
        }
    };
    let mut found: Vec<(u8, &Snippet)> = snippets
        .iter()
        .filter_map(|s| Some((rank(&s.name)?, s)))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    found.into_iter().map(|(_, s)| s).collect()
}

fn in_order(name: &str, typed: &str) -> bool {
    let mut rest = name.chars();
    typed.chars().all(|c| rest.any(|n| n == c))
}

/// What a snippet puts in place of `/name` at `slash`: its SQL without trailing
/// whitespace, lines after the first indented like the line it goes into, and
/// where the cursor goes in it (a byte offset): its first `$0` outside comments
/// (one in a string counts: `interval '$0'`), else its end. A `$0` in a comment,
/// or after the first, stays as it is.
pub fn expand(sql: &str, slash: usize, snippet: &Snippet) -> (String, usize) {
    let line_start = sql[..slash].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = sql[line_start..slash]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let body = snippet.sql.trim_end();
    let comments: Vec<Range<usize>> = tokenize_with(body, Lexing::default())
        .into_iter()
        .filter(|t| t.kind == TokenKind::Comment)
        .map(|t| t.start..t.end)
        .collect();
    let marker = body
        .match_indices(CURSOR)
        .map(|(at, _)| at)
        .find(|at| !comments.iter().any(|c| c.contains(at)));
    let (before, after) = match marker {
        Some(at) => (&body[..at], &body[at + CURSOR.len()..]),
        None => (body, ""),
    };
    // Lines after the first of each part: `after` goes on on the cursor's line.
    let indented = |text: &str| {
        let mut out = String::with_capacity(text.len());
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
                if !line.trim().is_empty() {
                    out.push_str(&indent);
                }
            }
            out.push_str(line);
        }
        out
    };
    let mut text = indented(before);
    let cursor = text.len();
    text.push_str(&indented(after));
    (text, cursor)
}

/// SQL to be saved as a snippet, split into what the comments above it say (its
/// description, without the comment signs) and the SQL below them. Comments that
/// change what runs stay in the SQL: `-- ai view`, hints (`/*+ … */`) and MySQL's
/// `/*! … */`. So do comments with no SQL below them, and any further down.
pub fn split_description(sql: &str, lexing: Lexing) -> (String, &str) {
    let mut lines: Vec<&str> = Vec::new();
    if !is_marked(sql) {
        for t in tokenize_with(sql, lexing) {
            let text = t.text(sql);
            match t.kind {
                TokenKind::Space => {}
                TokenKind::Comment if !text.starts_with("/*+") && !text.starts_with("/*!") => {
                    lines.extend(comment_lines(text));
                }
                _ => return (lines.join("\n").trim().to_string(), &sql[t.start..]),
            }
        }
    }
    (String::new(), sql)
}

/// The lines of a comment without its signs.
fn comment_lines(comment: &str) -> Vec<&str> {
    match comment.strip_prefix("/*") {
        Some(block) => block
            .strip_suffix("*/")
            .unwrap_or(block)
            .lines()
            .map(|l| l.trim().trim_start_matches('*').trim())
            .collect(),
        None => vec![comment.trim_start_matches(['-', '#']).trim()],
    }
}

/// What a list says about a snippet, on one line: its description, else the start
/// of its SQL.
pub fn summary(snippet: &Snippet) -> String {
    if snippet.description.trim().is_empty() {
        preview(&snippet.sql).to_string()
    } else {
        one_line(&snippet.description, usize::MAX)
    }
}

/// The first line of a snippet's SQL that isn't a comment or empty, for the menu.
fn preview(sql: &str) -> &str {
    sql.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("--"))
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slash(sql: &str) -> Option<(Range<usize>, String)> {
        slash_at(sql, sql.len(), Lexing::default()).map(|s| (s.range, s.typed))
    }

    #[test]
    fn finds_the_slash_being_typed() {
        assert_eq!(slash("/"), Some((0..1, String::new())));
        assert_eq!(slash("/my-fi"), Some((0..6, "my-fi".into())));
        assert_eq!(slash("select 1\n/Top"), Some((9..13, "top".into())));
        assert_eq!(slash("select * from (/x"), Some((15..17, "x".into())));
        assert_eq!(slash("select a,/x"), Some((9..11, "x".into())));
        assert_eq!(slash("select a, \t/x_2"), Some((11..15, "x_2".into())));
        // Division, other operators.
        assert_eq!(slash("select a/b"), None);
        assert_eq!(slash("select 1 |/x"), None);
        assert_eq!(slash("select 1 ||/x"), None);
        // Not a name after it.
        assert_eq!(slash("/x."), None);
        assert_eq!(slash("/ä"), None);
        // In a string, a comment, a quoted name, or a comment itself.
        assert_eq!(slash("select '/x"), None);
        assert_eq!(slash("select ' /x"), None);
        assert_eq!(slash("-- /x"), None);
        assert_eq!(slash("/* /x"), None);
        assert_eq!(slash("/*"), None);
        assert_eq!(slash("select \" /x"), None);
        assert_eq!(slash("/a--b"), None);
        // A closed string before it is fine.
        assert_eq!(slash("select 'a' /x"), Some((11..13, "x".into())));
    }

    #[test]
    fn mysql_hash_comments() {
        let mysql = Lexing {
            hash_comments: true,
            ..Lexing::default()
        };
        assert_eq!(slash_at("# /x", 4, mysql), None);
        assert!(slash_at("# /x", 4, Lexing::default()).is_some());
    }

    #[test]
    fn offset_inside_the_text() {
        let s = slash_at("/ab cd", 3, Lexing::default()).unwrap();
        assert_eq!((s.at(), s.range, s.typed), (0, 0..3, "ab".to_string()));
        assert_eq!(slash_at("/ab", 9, Lexing::default()), None);
        assert_eq!(slash_at("ä", 1, Lexing::default()), None);
    }

    fn named(names: &[&str]) -> Vec<Snippet> {
        names
            .iter()
            .map(|n| Snippet {
                name: n.to_string(),
                ..Snippet::default()
            })
            .collect()
    }

    #[test]
    fn ranks_matches() {
        let all = named(&["top-tables", "locks", "stop", "table-size", "x"]);
        let names = |typed: &str| -> Vec<&str> {
            matching(&all, typed)
                .into_iter()
                .map(|s| s.name.as_str())
                .collect()
        };
        assert_eq!(
            names(""),
            ["locks", "stop", "table-size", "top-tables", "x"]
        );
        assert_eq!(names("top"), ["top-tables", "stop"]);
        assert_eq!(names("ts"), ["table-size", "top-tables"]);
        assert_eq!(names("zz"), Vec::<&str>::new());
    }

    fn snippet(sql: &str) -> Snippet {
        Snippet {
            sql: sql.into(),
            ..Snippet::default()
        }
    }

    #[test]
    fn expands_with_indent_and_cursor() {
        let s = snippet("select *\nfrom t\n\nwhere id = $0\n");
        let text = "select 1;\n  /s";
        let (out, at) = expand(text, 12, &s);
        assert_eq!(out, "select *\n  from t\n\n  where id = ");
        assert_eq!(at, out.len());
        let (out, at) = expand("/s", 0, &snippet("a '$0' b $0"));
        assert_eq!((out.as_str(), at), ("a '' b $0", 3));
        let (out, at) = expand("\t/s", 1, &snippet("a\nb"));
        assert_eq!((out.as_str(), at), ("a\n\tb", 4));
        // After the cursor, later lines are indented too.
        let (out, at) = expand(" /s", 1, &snippet("a $0\nb"));
        assert_eq!((out.as_str(), at), ("a \n b", 2));
        // In a comment `$0` is text; in a string it is the cursor.
        let (out, at) = expand("/s", 0, &snippet("-- $0 here\n/* $0 */ x '$0'"));
        assert_eq!((out.as_str(), at), ("-- $0 here\n/* $0 */ x ''", 23));
        let (out, at) = expand("/s", 0, &snippet("-- only $0"));
        assert_eq!((out.as_str(), at), ("-- only $0", 10));
    }

    #[test]
    fn comments_above_the_sql_become_the_description() {
        let split = |sql| {
            let (description, sql) = split_description(sql, Lexing::default());
            (description, sql.to_string())
        };
        let is = |description: &str, sql: &str| (description.to_string(), sql.to_string());
        assert_eq!(split("select 1"), is("", "select 1"));
        assert_eq!(
            split("-- Biggest tables\n--\n-- by size\n\nselect 1 -- one\n-- end"),
            is("Biggest tables\n\nby size", "select 1 -- one\n-- end")
        );
        assert_eq!(
            split("/*\n * Locks\n * held now\n */\nselect 1"),
            is("Locks\nheld now", "select 1")
        );
        // What changes how it runs stays, and so do comments alone.
        for sql in [
            "-- ai view\nselect 1",
            "/*+ SeqScan(t) */ select 1",
            "/*!40101 SET x = 1 */",
            "-- only a comment",
            "",
        ] {
            assert_eq!(split(sql), is("", sql));
        }
        assert_eq!(
            split("-- note\n/*+ SeqScan(t) */ select 1"),
            is("note", "/*+ SeqScan(t) */ select 1")
        );
        // `#` only where the database has such comments.
        let mysql = Lexing {
            hash_comments: true,
            ..Lexing::default()
        };
        assert_eq!(
            split_description("# note\nselect 1", mysql),
            ("note".to_string(), "select 1")
        );
        assert_eq!(split("# note\nselect 1"), is("", "# note\nselect 1"));
    }

    #[test]
    fn summaries_are_one_line() {
        let mut s = snippet("-- note\nselect 1");
        assert_eq!(summary(&s), "select 1");
        s.description = "Biggest tables\n\nby size".into();
        assert_eq!(summary(&s), "Biggest tables by size");
    }

    #[test]
    fn previews_first_statement_line() {
        assert_eq!(preview("-- note\n\n  select 1\nfrom t"), "select 1");
        assert_eq!(preview("-- only a comment"), "");
    }
}
