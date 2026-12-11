//! Column extensions, as set in a database's own settings file
//! (`databases/<id>.json`): a text with `{value}` that a column's values are put
//! into, e.g. a link to an admin page for an id. They only change what the grid
//! shows (or links to); copying, filters, sorting and everything else keep the value.
//!
//! ```json
//! {
//!   "columns": {
//!     "public.users.id": { "extend": "https://admin.example.com/users/{value}" },
//!     "..amount_kwh": { "extend": "{value} kWh", "show": true }
//!   }
//! }
//! ```
//!
//! Keys are patterns as in content blocking ([`crate::ai_view`]), without
//! exceptions; where several match a column, the last one in the file decides.
//! `show` only decides what the cell shows: the value (`false`, the default) or the
//! extended text. The cell links to the extended text where it starts with a scheme
//! of its own (`https://`, `mailto:`, `slack://`: the user wrote it, so any), else
//! where it is a link a value could be.

use std::fmt;

use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ai_view::Pattern;

/// Every column extension of a database, in the file's order. A wrong one is left
/// out and named in `problems`, the others still apply: unlike the AI's rules,
/// extensions only change what the grid shows, so one mistake needn't fail the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnExtensions {
    pub entries: Vec<(String, Extension)>,
    /// Why entries were left out.
    pub problems: Vec<String>,
}

impl ColumnExtensions {
    /// Whether every entry could be used; else why not.
    pub fn check(&self) -> Result<(), String> {
        match self.problems.as_slice() {
            [] => Ok(()),
            problems => Err(format!("columns: {}", problems.join("; "))),
        }
    }
}

/// `pattern`'s extension `value`, or why it can't be used.
fn entry(pattern: &str, value: serde_json::Value) -> Result<Extension, String> {
    let parsed = Pattern::parse(pattern)?;
    if parsed.except {
        return Err(format!(
            "{pattern:?}: exceptions (!) mean nothing for extensions; the last pattern that \
             matches a column decides"
        ));
    }
    let extension: Extension =
        serde_json::from_value(value).map_err(|e| format!("{pattern:?}: {e}"))?;
    extension.check().map_err(|e| format!("{pattern:?}: {e}"))?;
    Ok(extension)
}

/// What one pattern's columns get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    /// The text the value is put into (`{value}`).
    pub extend: String,
    /// Show the extended text instead of the value.
    #[serde(default)]
    pub show: bool,
}

impl Extension {
    /// The extension's template; it was checked when the file was read.
    pub fn template(&self) -> Template {
        Template::parse(&self.extend).unwrap_or_default()
    }

    /// Why the extension can't be used, if it can't.
    pub fn check(&self) -> Result<(), String> {
        Template::parse(&self.extend).map(|_| ())
    }

    /// Why it may do nothing: the value is shown and the extended text names no
    /// scheme of its own, so it is a link only where a value makes it one.
    pub fn may_do_nothing(&self) -> Option<String> {
        let template = Template::parse(&self.extend).ok()?;
        (!self.show && template.scheme().is_none()).then(|| {
            format!(
                "{:?} doesn't start with a scheme (https://, mailto:, …), and with \"show\": \
                 false the value is shown as it is: this may do nothing",
                self.extend
            )
        })
    }
}

/// One part of a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Value,
}

/// A text with `{value}` in it; `{{` and `}}` are braces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Template(pub Vec<Part>);

/// The only variable, for now.
const VALUE: &str = "value";

impl Template {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '{' if chars.peek() == Some(&'{') => {
                    chars.next();
                    literal.push('{');
                }
                '}' if chars.peek() == Some(&'}') => {
                    chars.next();
                    literal.push('}');
                }
                '{' => {
                    let mut name = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some(c) => name.push(c),
                            None => {
                                return Err(format!(
                                    "{text:?}: a {{ without its }} (write {{{{ for a brace)"
                                ));
                            }
                        }
                    }
                    if name.trim() != VALUE {
                        return Err(format!(
                            "{text:?}: unknown variable {{{name}}}; the only one is {{value}} \
                             (write {{{{ and }}}} for braces)"
                        ));
                    }
                    if !literal.is_empty() {
                        parts.push(Part::Text(std::mem::take(&mut literal)));
                    }
                    parts.push(Part::Value);
                }
                '}' => {
                    return Err(format!(
                        "{text:?}: a }} without its {{ (write }}}} for a brace)"
                    ));
                }
                c => literal.push(c),
            }
        }
        if !literal.is_empty() {
            parts.push(Part::Text(literal));
        }
        if !parts.contains(&Part::Value) {
            return Err(format!("{text:?} has no {{value}}"));
        }
        Ok(Self(parts))
    }

    /// The text with `value` put in, as `put` gives it.
    pub fn render(&self, value: &str, put: impl Fn(&str) -> String) -> String {
        let mut out = String::new();
        for part in &self.0 {
            match part {
                Part::Text(t) => out.push_str(t),
                Part::Value => out.push_str(&put(value)),
            }
        }
        out
    }

    /// The scheme it starts with itself (`https`, `mailto`, `slack` …), whatever
    /// the value: the user wrote it, so it may be any.
    pub fn scheme(&self) -> Option<&str> {
        let Some(Part::Text(first)) = self.0.first() else {
            return None;
        };
        let (scheme, rest) = first.split_once(':')?;
        let mut chars = scheme.chars();
        // `Total: {value}` is a label, not a scheme.
        let valid = !rest.starts_with(char::is_whitespace)
            && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
        valid.then_some(scheme)
    }
}

impl Serialize for ColumnExtensions {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.entries.len()))?;
        for (pattern, extension) in &self.entries {
            map.serialize_entry(pattern, extension)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for ColumnExtensions {
    /// Never fails on what it reads: what can't be used goes to `problems`.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(InOrder)
    }
}

const NOT_AN_OBJECT: &str = "must be an object of column patterns and their extensions";

/// Reads `columns` entry by entry, in the file's order.
struct InOrder;

impl InOrder {
    fn not_an_object<E>(self) -> Result<ColumnExtensions, E> {
        Ok(ColumnExtensions {
            entries: Vec::new(),
            problems: vec![NOT_AN_OBJECT.into()],
        })
    }
}

impl<'de> Visitor<'de> for InOrder {
    type Value = ColumnExtensions;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(NOT_AN_OBJECT)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut out = ColumnExtensions::default();
        while let Some((pattern, value)) = map.next_entry::<String, serde_json::Value>()? {
            match entry(&pattern, value) {
                Ok(extension) => out.entries.push((pattern, extension)),
                Err(problem) => out.problems.push(problem),
            }
        }
        Ok(out)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        self.not_an_object()
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        self.not_an_object()
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        self.not_an_object()
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        self.not_an_object()
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        self.not_an_object()
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        self.not_an_object()
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        self.not_an_object()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> ColumnExtensions {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn templates_know_value_and_double_braces() {
        let t = Template::parse("https://x.io/{value}?a={{b}}&c={ value }").unwrap();
        assert_eq!(
            t.render("7", |v| format!("<{v}>")),
            "https://x.io/<7>?a={b}&c=<7>"
        );
        let scheme = |t: &str| Template::parse(t).unwrap().scheme().map(str::to_string);
        assert_eq!(scheme("https://x.io/{value}").as_deref(), Some("https"));
        assert_eq!(scheme("HTTPS://a/{value}").as_deref(), Some("HTTPS"));
        assert_eq!(scheme("mailto:{value}").as_deref(), Some("mailto"));
        assert_eq!(
            scheme("x-app+v1.2://open?id={value}").as_deref(),
            Some("x-app+v1.2")
        );
        for none in [
            "{value} kWh",
            "{value}",
            "Total: {value}",
            "1x:{value}",
            ":{value}",
        ] {
            assert_eq!(scheme(none), None, "{none}");
        }
        for (bad, why) in [
            ("https://x/{id}", "unknown variable {id}"),
            ("https://x/{value", "a { without its }"),
            ("https://x/value}", "a } without its {"),
            ("https://x/", "has no {value}"),
            ("https://x/{{value}}", "has no {value}"),
        ] {
            let e = Template::parse(bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn reads_patterns_in_order_and_checks_them() {
        let got = parse(
            r#"{"public.users.id": {"extend": "https://a/{value}"},
                "..kwh": {"extend": "{value} kWh", "show": true}}"#,
        );
        assert_eq!(got.check(), Ok(()));
        assert_eq!(got.entries.len(), 2);
        assert_eq!(got.entries[0].0, "public.users.id");
        assert!(!got.entries[0].1.show, "show defaults to false");
        assert_eq!(got.entries[1].1.template().0[1], Part::Text(" kWh".into()));
        let back = serde_json::to_string(&got).unwrap();
        assert!(back.starts_with(r#"{"public.users.id":"#), "{back}");
        // The file's order, not the keys' (the last match decides).
        let got = parse(
            r#"{"z..id": {"extend": "https://a/{value}"}, "a..id": {"extend": "https://b/{value}"}}"#,
        );
        assert_eq!(got.entries[0].0, "z..id");
    }

    #[test]
    fn show_is_only_what_the_cell_shows() {
        let ext = |json: &str| -> Extension { serde_json::from_str(json).unwrap() };
        // Allowed whatever it extends to; only a warning where it may do nothing.
        let plain = ext(r#"{"extend": "{value} kWh"}"#);
        assert_eq!(plain.check(), Ok(()));
        assert!(plain.may_do_nothing().unwrap().contains("may do nothing"));
        for fine in [
            r#"{"extend": "{value} kWh", "show": true}"#,
            r#"{"extend": "mailto:{value}"}"#,
            r#"{"extend": "slack://user?id={value}"}"#,
        ] {
            assert_eq!(ext(fine).may_do_nothing(), None, "{fine}");
        }
    }

    #[test]
    fn wrong_entries_are_left_out_and_named() {
        for (bad, why) in [
            (r#"{"id": {"extend": "https://a/{value}"}}"#, "no dot"),
            (
                r#"{"!..id": {"extend": "https://a/{value}"}}"#,
                "exceptions",
            ),
            (
                r#"{"..id": {"extend": "https://a/{x}"}}"#,
                "unknown variable",
            ),
            (
                r#"{"..id": {"extend": "https://a/{value}", "shown": true}}"#,
                "unknown field",
            ),
            (r#"{"..id": "https://a/{value}"}"#, "invalid type"),
            (r#"["..id"]"#, NOT_AN_OBJECT),
            (r#""..id""#, NOT_AN_OBJECT),
            ("null", NOT_AN_OBJECT),
            ("1", NOT_AN_OBJECT),
            ("-1", NOT_AN_OBJECT),
            ("1.5", NOT_AN_OBJECT),
            ("true", NOT_AN_OBJECT),
        ] {
            let got = parse(bad);
            assert!(got.entries.is_empty(), "{bad}");
            let e = got.check().unwrap_err();
            assert!(e.starts_with("columns: ") && e.contains(why), "{bad}: {e}");
        }
        // The right ones still apply.
        let got = parse(
            r#"{"..id": {"extend": "https://a/{x}"}, "..ref": {"extend": "https://a/{value}"}}"#,
        );
        assert_eq!(got.entries.len(), 1);
        assert_eq!(got.entries[0].0, "..ref");
        assert_eq!(got.problems.len(), 1);
    }
}
