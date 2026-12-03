//! Export logic: formats, file names and serialization. Pure and unit tested.

use rigel_model::Collection;

/// Output formats the dialog offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Postman Collection v2.1 JSON.
    Postman,
    /// HAR 1.2 (requests only).
    Har,
    /// OpenAPI 3.1 JSON (operations; auth as security schemes, never secrets).
    OpenApi,
}

impl Format {
    /// All formats, in display order.
    pub const ALL: [Format; 3] = [Format::Postman, Format::OpenApi, Format::Har];

    /// Label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            Format::Postman => "Postman Collection v2.1",
            Format::Har => "HAR 1.2",
            Format::OpenApi => "OpenAPI 3.1",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Format::Postman => ".postman_collection.json",
            Format::Har => ".har",
            Format::OpenApi => ".openapi.json",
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
        Format::OpenApi => {
            let e = rigel_import::export::openapi_with_warnings(c);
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

/// A collection holding only the folder at `path` (its items become the root),
/// with the same environments, or `None` when no such folder exists.
pub fn subtree(c: &Collection, path: &str) -> Option<Collection> {
    fn find<'a>(f: &'a rigel_model::Folder, path: &str) -> Option<&'a rigel_model::Folder> {
        f.items.iter().find_map(|i| match i {
            rigel_model::Item::Folder(sub) if sub.path == path => Some(sub),
            rigel_model::Item::Folder(sub) => find(sub, path),
            _ => None,
        })
    }
    let folder = find(&c.root, path)?.clone();
    let mut out = c.clone();
    out.meta.name = folder.name.clone();
    out.root = folder;
    Some(out)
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
    fn subtree_exports_one_folder() {
        let c = sample();
        let folder_path = c
            .root
            .items
            .iter()
            .find_map(|i| match i {
                rigel_model::Item::Folder(f) => Some(f.path.clone()),
                _ => None,
            })
            .unwrap();
        let sub = subtree(&c, &folder_path).unwrap();
        assert_eq!(sub.meta.name, "Users");
        assert_eq!(sub.flatten().len(), 1);
        assert!(subtree(&c, "nope").is_none());
        let out = export(&sub, Format::Postman);
        assert_eq!(out.file_name, "users.postman_collection.json");
    }

    #[test]
    fn har_has_all_entries() {
        let out = export(&sample(), Format::OpenApi);
        assert_eq!(out.file_name, "my-api.openapi.json");
        let back = rigel_import::import(&out.text, Some("openapi")).unwrap();
        assert_eq!(back.collection.flatten().len(), 2);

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
