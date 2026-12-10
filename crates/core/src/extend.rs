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
//! `show: false` (the default): the cell shows the value and links to the extended
//! text, which must then start with `http://` or `https://`. `show: true`: the cell
//! shows the extended text (a link only if it is a web address).

use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::ai_view::Pattern;

/// Every column extension of a database, in the file's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnExtensions(pub Vec<(String, Extension)>);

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
        let template = Template::parse(&self.extend)?;
        if !self.show && !template.is_web() {
            return Err(format!(
                "{:?}: with \"show\": false the value is shown and links to the extended \
                 text, so it must start with http:// or https:// (or set \"show\": true)",
                self.extend
            ));
        }
        Ok(())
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

    /// Whether it starts with `http://` or `https://` itself, whatever the value.
    pub fn is_web(&self) -> bool {
        let Some(Part::Text(first)) = self.0.first() else {
            return false;
        };
        ["http://", "https://"].iter().any(|scheme| {
            first.len() > scheme.len()
                && first
                    .get(..scheme.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
        })
    }
}

impl Serialize for ColumnExtensions {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (pattern, extension) in &self.0 {
            map.serialize_entry(pattern, extension)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for ColumnExtensions {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct InOrder;
        impl<'de> Visitor<'de> for InOrder {
            type Value = ColumnExtensions;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object of column patterns and their extensions")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                use serde::de::Error;
                let mut out = Vec::new();
                while let Some((pattern, extension)) = map.next_entry::<String, Extension>()? {
                    let parsed = Pattern::parse(&pattern).map_err(A::Error::custom)?;
                    if parsed.except {
                        return Err(A::Error::custom(format!(
                            "{pattern:?}: exceptions (!) mean nothing for extensions; the last \
                             pattern that matches a column decides"
                        )));
                    }
                    extension
                        .check()
                        .map_err(|e| A::Error::custom(format!("{pattern:?}: {e}")))?;
                    out.push((pattern, extension));
                }
                Ok(ColumnExtensions(out))
            }
        }
        d.deserialize_map(InOrder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<ColumnExtensions, String> {
        serde_json::from_str(json).map_err(|e| e.to_string())
    }

    #[test]
    fn templates_know_value_and_double_braces() {
        let t = Template::parse("https://x.io/{value}?a={{b}}&c={ value }").unwrap();
        assert_eq!(
            t.render("7", |v| format!("<{v}>")),
            "https://x.io/<7>?a={b}&c=<7>"
        );
        assert!(t.is_web());
        assert!(!Template::parse("{value} kWh").unwrap().is_web());
        assert!(
            !Template::parse("http://{value}").unwrap().is_web(),
            "no host"
        );
        assert!(Template::parse("HTTPS://a/{value}").unwrap().is_web());
        assert!(!Template::parse("ftp://a/{value}").unwrap().is_web());
        assert!(!Template::parse("{value}").unwrap().is_web());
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
        )
        .unwrap();
        assert_eq!(got.0.len(), 2);
        assert_eq!(got.0[0].0, "public.users.id");
        assert!(!got.0[0].1.show, "show defaults to false");
        assert_eq!(got.0[1].1.template().0[1], Part::Text(" kWh".into()));
        let back = serde_json::to_string(&got).unwrap();
        assert!(back.starts_with(r#"{"public.users.id":"#), "{back}");

        for (bad, why) in [
            (r#"{"id": {"extend": "https://a/{value}"}}"#, "no dot"),
            (
                r#"{"!..id": {"extend": "https://a/{value}"}}"#,
                "exceptions",
            ),
            (
                r#"{"..id": {"extend": "{value} kWh"}}"#,
                "must start with http",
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
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
    }
}
