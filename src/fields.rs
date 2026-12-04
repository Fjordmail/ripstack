//! The `fields` query parameter: `fields=main`, `fields=ip,country_code`,
//! `fields=location.capital,time_zone`, and so on.
//!
//! Filtering happens locally so every `fields` variant of a lookup shares the
//! same cache entry (and the same ipstack credit).

use std::collections::BTreeMap;

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
enum Selection {
    All,
    Some(BTreeMap<String, Selection>),
}

/// A parsed `fields` parameter. Empty means "return everything".
#[derive(Debug, Clone)]
pub struct Fields {
    selection: Option<Selection>,
    main: bool,
}

impl Fields {
    pub fn parse(raw: Option<&str>) -> Self {
        let mut root = BTreeMap::new();
        let mut main = false;

        for path in raw.unwrap_or_default().split(',').map(str::trim) {
            if path.is_empty() {
                continue;
            }
            if path == "main" {
                main = true;
                continue;
            }
            let parts: Vec<&str> = path.split('.').filter(|part| !part.is_empty()).collect();
            insert(&mut root, &parts);
        }

        let selection = if root.is_empty() && !main {
            None
        } else {
            Some(Selection::Some(root))
        };
        Self { selection, main }
    }

    /// Returns `value` restricted to the selected fields.
    pub fn apply(&self, value: Value) -> Value {
        let Some(selection) = &self.selection else {
            return value;
        };
        let Value::Object(object) = value else {
            return value;
        };
        let Selection::Some(selected) = selection else {
            return Value::Object(object);
        };

        let mut out = Map::new();
        for (key, child) in object {
            // `main` is every top-level scalar: ip, type, country_code, city, latitude…
            let is_main = self.main && !child.is_object() && !child.is_array();
            match selected.get(&key) {
                Some(selection) if !is_main => {
                    out.insert(key, filter(child, selection));
                }
                _ if is_main => {
                    out.insert(key, child);
                }
                _ => {}
            }
        }
        Value::Object(out)
    }
}

fn insert(node: &mut BTreeMap<String, Selection>, parts: &[&str]) {
    let Some((head, rest)) = parts.split_first() else {
        return;
    };
    if rest.is_empty() {
        node.insert((*head).to_owned(), Selection::All);
        return;
    }
    let child = node
        .entry((*head).to_owned())
        .or_insert_with(|| Selection::Some(BTreeMap::new()));
    if let Selection::Some(children) = child {
        insert(children, rest);
    }
}

fn filter(value: Value, selection: &Selection) -> Value {
    let Selection::Some(selected) = selection else {
        return value;
    };
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .filter_map(|(key, child)| {
                    selected
                        .get(&key)
                        .map(|selection| (key, filter(child, selection)))
                })
                .collect(),
        ),
        // e.g. `location.languages.code` selects `code` in every language.
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| filter(item, selection))
                .collect(),
        ),
        scalar => scalar,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample() -> Value {
        json!({
            "ip": "134.201.250.155",
            "type": "ipv4",
            "country_code": "US",
            "city": "Los Angeles",
            "latitude": 34.0453,
            "location": {
                "capital": "Washington D.C.",
                "languages": [{ "code": "en", "name": "English", "native": "English" }],
                "is_eu": false,
            },
            "time_zone": { "id": "America/Los_Angeles", "code": "PST" },
        })
    }

    #[test]
    fn no_fields_returns_everything() {
        assert_eq!(Fields::parse(None).apply(sample()), sample());
        assert_eq!(Fields::parse(Some(" , ")).apply(sample()), sample());
    }

    #[test]
    fn top_level_fields() {
        let out = Fields::parse(Some("country_code,ip")).apply(sample());
        assert_eq!(
            out,
            json!({ "ip": "134.201.250.155", "country_code": "US" })
        );
        // Original key order is kept, not the requested order.
        assert_eq!(out.as_object().unwrap().keys().next().unwrap(), "ip");
    }

    #[test]
    fn nested_fields() {
        let out = Fields::parse(Some("location.capital,time_zone")).apply(sample());
        assert_eq!(
            out,
            json!({
                "location": { "capital": "Washington D.C." },
                "time_zone": { "id": "America/Los_Angeles", "code": "PST" },
            })
        );
    }

    #[test]
    fn nested_fields_through_arrays() {
        let out = Fields::parse(Some("location.languages.code")).apply(sample());
        assert_eq!(
            out,
            json!({ "location": { "languages": [{ "code": "en" }] } })
        );
    }

    #[test]
    fn main_selects_top_level_scalars() {
        let out = Fields::parse(Some("main,location.is_eu")).apply(sample());
        assert_eq!(
            out,
            json!({
                "ip": "134.201.250.155",
                "type": "ipv4",
                "country_code": "US",
                "city": "Los Angeles",
                "latitude": 34.0453,
                "location": { "is_eu": false },
            })
        );
    }

    #[test]
    fn whole_object_wins_over_subfield() {
        let out = Fields::parse(Some("location.capital,location")).apply(sample());
        assert_eq!(out["location"], sample()["location"]);
    }

    #[test]
    fn unknown_fields_are_omitted() {
        let out = Fields::parse(Some("nope,location.nope")).apply(sample());
        assert_eq!(out, json!({ "location": {} }));
    }
}
