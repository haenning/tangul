//! Links in results: values that are web addresses, and column extensions
//! (`tangul_core::extend`) that link or extend a column's values. Only what the grid
//! shows changes; the value stays what it is for everything else.

use tangul_core::ai_view::Pattern;
use tangul_core::extend::{ColumnExtensions, Template};

use crate::columns::ColumnFacts;

/// Longest address offered as a link.
const MAX_URL: usize = 4096;

/// `text` as a web address to open: the whole of it (spaces around aside) is one
/// `http://` or `https://` address with a host, and nothing else. Other schemes
/// (`file:`, `javascript:`, an app's own) never are: values come from the database.
pub fn web_link(text: &str) -> Option<&str> {
    let url = text.trim();
    if url.len() > MAX_URL || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let rest = ["http://", "https://"].iter().find_map(|scheme| {
        url.get(..scheme.len())
            .filter(|s| s.eq_ignore_ascii_case(scheme))
            .map(|_| &url[scheme.len()..])
    })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = host.strip_prefix('[').map_or_else(
        || host.split(':').next().unwrap_or_default(),
        |v6| v6.split(']').next().unwrap_or_default(),
    );
    if host.is_empty() || host.contains(['<', '>', '"', '\\', '`', '{', '}', '|', '^']) {
        return None;
    }
    Some(url)
}

/// `value` percent-encoded: everything but letters, digits and `-._~`.
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// What a cell shows and where it links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// The text to show instead of the value (`None`: the value).
    pub shown: Option<String>,
    /// The web address it opens.
    pub link: Option<String>,
}

/// A column's extension, ready to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnExtension {
    template: Template,
    show: bool,
}

impl ColumnExtension {
    /// What a cell with `value` shows and links to.
    pub fn apply(&self, value: &str) -> Cell {
        let target = self.template.render(value, encode);
        let link = web_link(&target).map(str::to_string);
        Cell {
            shown: self
                .show
                .then(|| self.template.render(value, str::to_string)),
            link,
        }
    }
}

/// What a cell with `value` shows and links to, with its column's extension if
/// it has one: else the value itself, a link if it is a web address.
pub fn cell(value: &str, extension: Option<&ColumnExtension>) -> Cell {
    match extension {
        Some(extension) => extension.apply(value),
        None => Cell {
            shown: None,
            link: web_link(value).map(str::to_string),
        },
    }
}

/// The extensions of a result's columns. `facts`: where each column comes from
/// ([`crate::columns::column_facts`]); `sql`: the statement, whose combined SELECTs
/// (`UNION` …) get none, as their columns come from several tables.
pub fn result_extensions(
    extensions: &ColumnExtensions,
    facts: &[Option<ColumnFacts>],
    sql: &str,
) -> Vec<Option<ColumnExtension>> {
    if extensions.entries.is_empty() || crate::columns::combines_selects(sql) {
        return vec![None; facts.len()];
    }
    let rules: Vec<(Pattern, ColumnExtension)> = extensions
        .entries
        .iter()
        .filter_map(|(pattern, extension)| {
            Some((
                Pattern::parse(pattern).ok()?,
                ColumnExtension {
                    template: Template::parse(&extension.extend).ok()?,
                    show: extension.show,
                },
            ))
        })
        .collect();
    facts
        .iter()
        .map(|f| {
            let f = f.as_ref()?;
            rules
                .iter()
                .rev()
                .find(|(p, _)| p.matches(&f.schema, &f.table, &f.column))
                .map(|(_, e)| e.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_links_are_whole_http_addresses() {
        for ok in [
            "https://example.com",
            " http://example.com/a?b=c#d ",
            "HTTPS://user@example.com:8080/x",
            "http://[::1]:3000/",
            "http://localhost",
        ] {
            assert_eq!(web_link(ok), Some(ok.trim()), "{ok}");
        }
        for no in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "vscode://file/x",
            "ftp://example.com",
            "https://",
            "https:///path",
            "http://user@/x",
            "see https://example.com",
            "https://example.com and more",
            "https://exa mple.com",
            "https://example.com/\nx",
            "http://<b>/",
            "example.com",
            "",
        ] {
            assert_eq!(web_link(no), None, "{no}");
        }
        assert_eq!(
            web_link(&format!("https://a.io/{}", "x".repeat(MAX_URL))),
            None
        );
    }

    #[test]
    fn values_are_percent_encoded() {
        assert_eq!(encode("a-b_c.d~9"), "a-b_c.d~9");
        assert_eq!(encode("a b/c?d&e=ü"), "a%20b%2Fc%3Fd%26e%3D%C3%BC");
    }

    fn facts(schema: &str, table: &str, column: &str) -> Option<ColumnFacts> {
        Some(ColumnFacts {
            schema: schema.into(),
            table: table.into(),
            column: column.into(),
            ..Default::default()
        })
    }

    fn extensions(json: &str) -> ColumnExtensions {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn columns_get_the_last_matching_extension() {
        let ext = extensions(
            r#"{"..id": {"extend": "https://a.io/{value}"},
                "public.users.id": {"extend": "https://admin.io/u/{value}"},
                "..kwh": {"extend": "{value} kWh", "show": true}}"#,
        );
        let cols = [
            facts("public", "users", "ID"),
            facts("public", "orders", "id"),
            facts("public", "meters", "kwh"),
            facts("public", "users", "name"),
            None,
        ];
        let got = result_extensions(&ext, &cols, "select …");
        let cell_of = |c: usize, v: &str| cell(v, got[c].as_ref());
        assert_eq!(
            cell_of(0, "a b"),
            Cell {
                shown: None,
                link: Some("https://admin.io/u/a%20b".into())
            }
        );
        assert_eq!(
            cell_of(1, "7").link.as_deref(),
            Some("https://a.io/7"),
            "the earlier pattern"
        );
        assert_eq!(
            cell_of(2, "3.5"),
            Cell {
                shown: Some("3.5 kWh".into()),
                link: None
            }
        );
        // No extension: a link only if the value is one.
        assert_eq!(cell_of(3, "Ann").link, None);
        assert_eq!(
            cell_of(4, "https://x.io").link.as_deref(),
            Some("https://x.io")
        );
        // Combined SELECTs: none.
        assert!(
            result_extensions(&ext, &cols, "select id from a union select id from b")
                .iter()
                .all(Option::is_none)
        );
        assert!(
            result_extensions(&ColumnExtensions::default(), &cols, "select 1")
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn shown_extensions_link_when_they_are_web_addresses() {
        let ext = extensions(r#"{"..url": {"extend": "{value}/docs", "show": true}}"#);
        let got = result_extensions(&ext, &[facts("s", "t", "url")], "select url from t");
        assert_eq!(
            cell("https://x.io", got[0].as_ref()),
            Cell {
                shown: Some("https://x.io/docs".into()),
                // The value is encoded in the target, so a whole address isn't one.
                link: None
            }
        );
        let ext = extensions(r#"{"..id": {"extend": "https://x.io/{value}", "show": true}}"#);
        let got = result_extensions(&ext, &[facts("s", "t", "id")], "select id from t");
        assert_eq!(
            cell("7", got[0].as_ref()),
            Cell {
                shown: Some("https://x.io/7".into()),
                link: Some("https://x.io/7".into())
            }
        );
    }
}
