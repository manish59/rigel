//! Message filters: key and header equality, JSONPath on the value, substring.

use anyhow::{Context, Result};
use serde_json::Value;
use serde_json_path::JsonPath;

use crate::StreamMessage;

/// A JSONPath predicate: the path must select something, optionally equal to `equals`.
#[derive(Debug, Clone)]
pub struct JsonPathFilter {
    path: JsonPath,
    equals: Option<Value>,
}

impl JsonPathFilter {
    /// Parses `path`; `equals` is compared as JSON when it parses, else as a string.
    pub fn new(path: &str, equals: Option<&str>) -> Result<Self> {
        let path = JsonPath::parse(path).with_context(|| format!("invalid JSONPath `{path}`"))?;
        let equals = equals.map(|e| {
            serde_json::from_str::<Value>(e).unwrap_or_else(|_| Value::String(e.to_string()))
        });
        Ok(Self { path, equals })
    }

    fn matches(&self, value: &Value) -> bool {
        let nodes = self.path.query(value);
        match &self.equals {
            None => !nodes.is_empty(),
            Some(want) => nodes.iter().any(|n| *n == want),
        }
    }
}

/// All set conditions must hold (logical AND).
#[derive(Debug, Clone, Default)]
pub struct MessageFilter {
    /// Key must equal this string exactly.
    pub key_equals: Option<String>,
    /// Each `(name, value)` must be present as a header.
    pub header_equals: Vec<(String, String)>,
    /// JSONPath over the (decoded) value.
    pub jsonpath: Option<JsonPathFilter>,
    /// Value must contain this substring.
    pub contains: Option<String>,
}

impl MessageFilter {
    /// True when no condition is set.
    pub fn is_empty(&self) -> bool {
        self.key_equals.is_none()
            && self.header_equals.is_empty()
            && self.jsonpath.is_none()
            && self.contains.is_none()
    }

    /// Tests a message. `decoded` is the value as JSON when a codec produced one;
    /// otherwise the raw value is parsed as JSON only if a JSONPath is set.
    pub fn matches(&self, msg: &StreamMessage, decoded: Option<&Value>) -> bool {
        if let Some(k) = &self.key_equals
            && msg.key.as_deref() != Some(k.as_bytes())
        {
            return false;
        }
        for (name, want) in &self.header_equals {
            let hit = msg
                .headers
                .iter()
                .any(|(n, v)| n == name && v.as_slice() == want.as_bytes());
            if !hit {
                return false;
            }
        }
        if let Some(sub) = &self.contains {
            // The raw bytes first (what the user sees on the wire), then the decoded value:
            // a string's inner text, not its JSON-escaped form.
            let raw_hit = msg
                .value
                .as_deref()
                .is_some_and(|b| memfind(b, sub.as_bytes()));
            let hit = raw_hit
                || match decoded {
                    Some(Value::String(s)) => s.contains(sub.as_str()),
                    Some(v) => v.to_string().contains(sub.as_str()),
                    None => false,
                };
            if !hit {
                return false;
            }
        }
        if let Some(jp) = &self.jsonpath {
            let hit = match decoded {
                Some(v) => jp.matches(v),
                None => msg
                    .value
                    .as_deref()
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                    .is_some_and(|v| jp.matches(&v)),
            };
            if !hit {
                return false;
            }
        }
        true
    }
}

fn memfind(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(key: Option<&str>, value: &str, headers: &[(&str, &str)]) -> StreamMessage {
        StreamMessage {
            destination: "t".into(),
            partition: 0,
            offset: 0,
            timestamp_ms: None,
            key: key.map(|k| k.as_bytes().to_vec()),
            value: Some(value.as_bytes().to_vec()),
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec()))
                .collect(),
        }
    }

    #[test]
    fn empty_filter_matches_everything() {
        assert!(MessageFilter::default().matches(&msg(None, "x", &[]), None));
    }

    #[test]
    fn key_equality() {
        let f = MessageFilter {
            key_equals: Some("k1".into()),
            ..Default::default()
        };
        assert!(f.matches(&msg(Some("k1"), "x", &[]), None));
        assert!(!f.matches(&msg(Some("k2"), "x", &[]), None));
        assert!(!f.matches(&msg(None, "x", &[]), None));
    }

    #[test]
    fn header_equality_requires_all() {
        let f = MessageFilter {
            header_equals: vec![("a".into(), "1".into()), ("b".into(), "2".into())],
            ..Default::default()
        };
        assert!(f.matches(&msg(None, "x", &[("a", "1"), ("b", "2")]), None));
        assert!(!f.matches(&msg(None, "x", &[("a", "1")]), None));
        assert!(!f.matches(&msg(None, "x", &[("a", "1"), ("b", "3")]), None));
    }

    #[test]
    fn substring_on_raw_and_decoded() {
        let f = MessageFilter {
            contains: Some("needle".into()),
            ..Default::default()
        };
        assert!(f.matches(&msg(None, "hay needle hay", &[]), None));
        assert!(!f.matches(&msg(None, "hay", &[]), None));
        let decoded = serde_json::json!({"a": "needle"});
        assert!(f.matches(&msg(None, "\u{1}binary", &[]), Some(&decoded)));
    }

    #[test]
    fn contains_matches_string_text_not_json_escapes() {
        let f = MessageFilter {
            contains: Some("say \"hi\"\n".into()),
            ..Default::default()
        };
        let decoded = serde_json::Value::String("say \"hi\"\nbye".into());
        // The raw bytes differ from the decoded text (e.g. Avro/Protobuf string payloads).
        assert!(f.matches(&msg(None, "\u{1}binary", &[]), Some(&decoded)));
    }

    #[test]
    fn jsonpath_existence_and_equality() {
        let exists = MessageFilter {
            jsonpath: Some(JsonPathFilter::new("$.user.id", None).unwrap()),
            ..Default::default()
        };
        assert!(exists.matches(&msg(None, r#"{"user":{"id":7}}"#, &[]), None));
        assert!(!exists.matches(&msg(None, r#"{"user":{}}"#, &[]), None));
        assert!(!exists.matches(&msg(None, "not json", &[]), None));

        let eq = MessageFilter {
            jsonpath: Some(JsonPathFilter::new("$.items[*].sku", Some("\"b\"")).unwrap()),
            ..Default::default()
        };
        assert!(eq.matches(
            &msg(None, r#"{"items":[{"sku":"a"},{"sku":"b"}]}"#, &[]),
            None
        ));
        assert!(!eq.matches(&msg(None, r#"{"items":[{"sku":"a"}]}"#, &[]), None));

        let num = MessageFilter {
            jsonpath: Some(JsonPathFilter::new("$.n", Some("5")).unwrap()),
            ..Default::default()
        };
        assert!(num.matches(&msg(None, r#"{"n":5}"#, &[]), None));
        assert!(!num.matches(&msg(None, r#"{"n":"5"}"#, &[]), None));
    }

    #[test]
    fn conditions_are_anded() {
        let f = MessageFilter {
            key_equals: Some("k".into()),
            contains: Some("yes".into()),
            ..Default::default()
        };
        assert!(f.matches(&msg(Some("k"), "yes", &[]), None));
        assert!(!f.matches(&msg(Some("k"), "no", &[]), None));
        assert!(!f.matches(&msg(Some("x"), "yes", &[]), None));
    }

    #[test]
    fn bad_jsonpath_is_an_error() {
        assert!(JsonPathFilter::new("$[", None).is_err());
    }
}
