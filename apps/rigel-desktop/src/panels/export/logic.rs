//! Export logic: formats, file names and serialization. Pure and unit tested.

use rigel_model::Collection;

/// Output formats the dialog offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Postman Collection v2.1 JSON.
    Postman,
    /// HAR 1.2 (requests only).
    Har,
}

impl Format {
    /// All formats, in display order.
    pub const ALL: [Format; 2] = [Format::Postman, Format::Har];

    /// Label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            Format::Postman => "Postman Collection v2.1",
            Format::Har => "HAR 1.2",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Format::Postman => ".postman_collection.json",
            Format::Har => ".har",
        }
    }
}

/// A serialized export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Document text.
    pub text: String,
    /// Things that could not be represented in the format.
    pub warnings: Vec<String>,
    /// Suggested file name.
    pub file_name: String,
}

/// Serialize `c` in `format`.
pub fn export(c: &Collection, format: Format) -> Output {
    let (text, warnings) = match format {
        Format::Postman => {
            let e = rigel_import::export::postman_with_warnings(c);
            (e.text, e.warnings)
        }
        Format::Har => (
            rigel_import::export::har_collection(c),
            vec!["HAR carries requests only: scripts, auth and variables are not included".into()],
        ),
    };
    Output {
        text,
        warnings,
        file_name: format!(
            "{}{}",
            rigel_model::fs::slugify(&c.meta.name),
            format.suffix()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POSTMAN: &str = r#"{"info":{"name":"My API","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "item":[{"name":"Users","item":[{"name":"List","request":{"method":"GET","url":"https://x.test/users?a=1"}}]},
              {"name":"Ping","request":{"method":"POST","url":"https://x.test/ping","header":[{"key":"X-A","value":"b"}],
                "body":{"mode":"raw","raw":"{\"k\":1}"}}}]}"#;

    fn sample() -> Collection {
        rigel_import::import(POSTMAN, Some("postman"))
            .unwrap()
            .collection
    }

    #[test]
    fn postman_round_trip() {
        let c = sample();
        let out = export(&c, Format::Postman);
        assert_eq!(out.file_name, "my-api.postman_collection.json");
        let back = rigel_import::import(&out.text, None).unwrap().collection;
        assert_eq!(back.meta.name, "My API");
        let a: Vec<_> = c
            .flatten()
            .iter()
            .map(|(_, i)| (i.request.method.clone(), i.request.url.clone()))
            .collect();
        let b: Vec<_> = back
            .flatten()
            .iter()
            .map(|(_, i)| (i.request.method.clone(), i.request.url.clone()))
            .collect();
        assert_eq!(a, b);
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn har_has_all_entries() {
        let out = export(&sample(), Format::Har);
        assert!(out.file_name.ends_with(".har"));
        let v: serde_json::Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(v["log"]["entries"].as_array().unwrap().len(), 2);
        assert!(!out.warnings.is_empty());
    }

    #[test]
    fn har_imports_back() {
        let out = export(&sample(), Format::Har);
        let back = rigel_import::import(&out.text, None).unwrap();
        assert_eq!(back.collection.flatten().len(), 2);
    }
}
