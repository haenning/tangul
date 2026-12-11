//! Links in results: values that are links, and column extensions
//! (`tangul_core::extend`) that link or extend a column's values. Only what the grid
//! shows changes; the value stays what it is for everything else.

use tangul_core::ai_view::Pattern;
use tangul_core::extend::{ColumnExtensions, Template};

use crate::columns::ColumnFacts;
use crate::json::{Kind, Node, Problem};

/// Longest address offered as a link.
const MAX_URL: usize = 4096;

/// `text` as a link to open: the whole of it (spaces around aside) is one
/// `http://` or `https://` address with a host, a `mailto:` or a `tel:` link, or an
/// e-mail address (linked with `mailto:`), and nothing else. Other schemes
/// (`file:`, `smb:`, `javascript:`, an app's own) never are: values come from the
/// database, and those start programs.
pub fn value_link(text: &str) -> Option<String> {
    let url = text.trim();
    if url.len() > MAX_URL || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if is_email(url) {
        return Some(format!("mailto:{url}"));
    }
    link_with_scheme(url).map(str::to_string)
}

/// `text` is a plain e-mail address: a local part of letters, digits and `._%+-`,
/// one `@`, and a domain of at least two labels (letters, digits, `-`), the last
/// one letters only. Nothing that could add a query to the `mailto:` link.
fn is_email(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    let labels: Vec<&str> = domain.split('.').collect();
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._%+-".contains(c))
        && labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

/// `url` (trimmed, no spaces) as one of the schemes a value may link with.
fn link_with_scheme(url: &str) -> Option<&str> {
    let after = |scheme: &str| {
        url.get(..scheme.len())
            .filter(|s| s.eq_ignore_ascii_case(scheme))
            .map(|_| &url[scheme.len()..])
    };
    if let Some(to) = after("mailto:") {
        return (!to.is_empty()).then_some(url);
    }
    if let Some(number) = after("tel:") {
        let dialable = |c: char| c.is_ascii_digit() || "+-.()".contains(c);
        return (number.chars().any(|c| c.is_ascii_digit()) && number.chars().all(dialable))
            .then_some(url);
    }
    let rest = after("http://").or_else(|| after("https://"))?;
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
    /// The link it opens.
    pub link: Option<String>,
}

/// A column's extension, ready to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnExtension {
    template: Template,
    show: bool,
}

impl ColumnExtension {
    /// What a cell with `value` shows and links to: a link where the extension
    /// names its own scheme (the value percent-encoded in it), else where the
    /// extended text is a link a value could be ([`value_link`]).
    pub fn apply(&self, value: &str) -> Cell {
        let link = match self.template.scheme() {
            Some(_) => Some(self.template.render(value, encode)),
            None => value_link(&self.template.render(value, str::to_string)),
        };
        Cell {
            shown: self
                .show
                .then(|| self.template.render(value, str::to_string)),
            link,
        }
    }
}

/// What a cell with `value` shows and links to, with its column's extension if
/// it has one: else the value itself, a link if it is one ([`value_link`]).
pub fn cell(value: &str, extension: Option<&ColumnExtension>) -> Cell {
    match extension {
        Some(extension) => extension.apply(value),
        None => Cell {
            shown: None,
            link: value_link(value),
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

/// Warnings for a database's settings file (`root`, as written): column
/// extensions that may do nothing (they are allowed, as who knows).
pub fn file_warnings(root: &Node) -> Vec<Problem> {
    let members = |node: &Node| match &node.kind {
        Kind::Object(members) => members.clone(),
        _ => Vec::new(),
    };
    let Some(columns) = members(root).into_iter().find(|m| m.key == "columns") else {
        return Vec::new();
    };
    members(&columns.value)
        .into_iter()
        .filter_map(|m| {
            let extension: tangul_core::extend::Extension =
                serde_json::from_value(m.value.value()).ok()?;
            let why = extension.may_do_nothing()?;
            Some(Problem::warning(m.key_range, why))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_links_are_whole_addresses_of_a_few_schemes() {
        for ok in [
            "https://example.com",
            " http://example.com/a?b=c#d ",
            "HTTPS://user@example.com:8080/x",
            "http://[::1]:3000/",
            "http://localhost",
            "mailto:anna@example.com",
            "MAILTO:anna@example.com?subject=Hi",
            "tel:+49-30-1234567",
            "tel:(030)1234",
        ] {
            assert_eq!(value_link(ok).as_deref(), Some(ok.trim()), "{ok}");
        }
        for (mail, to) in [
            ("anna@example.com", "mailto:anna@example.com"),
            (
                " a.b+c_d-1%x@mail.example.co.uk ",
                "mailto:a.b+c_d-1%x@mail.example.co.uk",
            ),
            ("A@Ex-ample.DE", "mailto:A@Ex-ample.DE"),
        ] {
            assert_eq!(value_link(mail).as_deref(), Some(to), "{mail}");
        }
        for no in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "vscode://file/x",
            "ftp://example.com",
            "smb://server/share",
            "mailto:",
            "tel:",
            "tel:+49 30 1234",
            "tel:call-me",
            "anna@localhost",
            "@example.com",
            "anna@@example.com",
            "a@b@example.com",
            "anna@example",
            "anna@example.c",
            "anna@example.c0m",
            "anna@.example.com",
            "anna@example..com",
            "anna@-example.com",
            "anna@example-.com",
            "anna?cc=eve@example.com",
            "anna&x@example.com",
            "an na@example.com",
            "anna@exa_mple.com",
            "anna@exam\nple.com",
            "anna@example.com, bob@example.com",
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
            assert_eq!(value_link(no), None, "{no}");
        }
        assert_eq!(
            value_link(&format!("https://a.io/{}", "x".repeat(MAX_URL))),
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
    fn links_follow_the_extended_text_whatever_is_shown() {
        let one = |json: &str, value: &str| {
            let ext = extensions(&format!(r#"{{"..c": {json}}}"#));
            let got = result_extensions(&ext, &[facts("s", "t", "c")], "select c from t");
            cell(value, got[0].as_ref())
        };
        // No scheme of its own: a link where the extended text is one a value
        // could be.
        assert_eq!(
            one(
                r#"{"extend": "{value}/docs", "show": true}"#,
                "https://x.io"
            ),
            Cell {
                shown: Some("https://x.io/docs".into()),
                link: Some("https://x.io/docs".into())
            }
        );
        assert_eq!(
            one(r#"{"extend": "{value}/docs"}"#, "https://x.io")
                .link
                .as_deref(),
            Some("https://x.io/docs"),
            "show doesn't matter"
        );
        assert_eq!(one(r#"{"extend": "{value}/docs"}"#, "file:///x").link, None);
        assert_eq!(
            one(r#"{"extend": "{value} kWh", "show": true}"#, "3").link,
            None
        );
        // Its own scheme, any the user writes; the value can't change it.
        assert_eq!(
            one(r#"{"extend": "https://x.io/{value}", "show": true}"#, "7"),
            Cell {
                shown: Some("https://x.io/7".into()),
                link: Some("https://x.io/7".into())
            }
        );
        assert_eq!(
            one(r#"{"extend": "mailto:{value}"}"#, "a b@c.de")
                .link
                .as_deref(),
            Some("mailto:a%20b%40c.de")
        );
        assert_eq!(
            one(r#"{"extend": "slack://user?id={value}"}"#, "U1/../x")
                .link
                .as_deref(),
            Some("slack://user?id=U1%2F..%2Fx")
        );
    }

    #[test]
    fn extensions_that_may_do_nothing_are_warnings() {
        let text = r#"{"ai": {}, "columns": {
            "..kwh": {"extend": "{value} kWh"},
            "..id": {"extend": "https://x.io/{value}"},
            "..n": {"extend": "{value} kWh", "show": true},
            "..bad": {"extend": "https://x.io/{id}"}}}"#;
        let warnings = file_warnings(&crate::json::parse(text).unwrap());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(&text[warnings[0].range.clone()], "\"..kwh\"");
        assert!(warnings[0].message.contains("may do nothing"));
        assert!(file_warnings(&crate::json::parse("{}").unwrap()).is_empty());
        assert!(file_warnings(&crate::json::parse(r#"{"columns": 1}"#).unwrap()).is_empty());
    }
}
