//! Export logic: formats, file names and serialization. Pure and unit tested.

use rigel_model::Collection;

/// Output formats the dialog offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Postman Collection v2.1 JSON.
    Postman,
    /// Insomnia v4 export JSON.
    Insomnia,
    /// Bruno collection folder (`bruno.json` plus `.bru` files).
    Bruno,
    /// One `curl` command per request.
    Curl,
    /// OpenAPI 3.1 JSON (operations; auth as security schemes, never secrets).
    OpenApi,
    /// OpenAPI 3.1 YAML.
    OpenApiYaml,
    /// HAR 1.2 (requests only).
    Har,
    /// Every environment as a Postman environment file.
    PostmanEnv,
}

impl Format {
    /// All formats, in display order.
    pub const ALL: [Format; 8] = [
        Format::Postman,
        Format::Insomnia,
        Format::Bruno,
        Format::Curl,
        Format::OpenApi,
        Format::OpenApiYaml,
        Format::Har,
        Format::PostmanEnv,
    ];

    /// Label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            Format::Postman => "Postman Folder v2.1",
            Format::Insomnia => "Insomnia v4",
            Format::Bruno => "Bruno folder",
            Format::Curl => "cURL commands",
            Format::OpenApi => "OpenAPI 3.1 (JSON)",
            Format::OpenApiYaml => "OpenAPI 3.1 (YAML)",
            Format::Har => "HAR 1.2",
            Format::PostmanEnv => "Postman environments",
        }
    }

    /// One line on what the format is for and what it keeps.
    pub fn blurb(self) -> &'static str {
        match self {
            Format::Postman => "Folders, requests, auth, scripts and variables for Postman.",
            Format::Insomnia => "Requests, folders and environments; opens in Insomnia.",
            Format::Bruno => "A folder of .bru files you can commit and open in Bruno.",
            Format::Curl => "One curl per request in a shell file, ready to paste or run.",
            Format::OpenApi => "Operations and security schemes as an OpenAPI document.",
            Format::OpenApiYaml => "The same OpenAPI document, written as YAML.",
            Format::Har => "Requests as a HAR archive for browsers and proxies.",
            Format::PostmanEnv => "Each environment as its own file; secrets are left blank.",
        }
    }

    /// File extension shown on the card (`folder` for directory formats).
    pub fn extension(self) -> &'static str {
        match self {
            Format::Postman => ".postman_collection.json",
            Format::Insomnia => ".insomnia.json",
            Format::Bruno | Format::PostmanEnv => "folder",
            Format::Curl => ".sh",
            Format::OpenApi => ".openapi.json",
            Format::OpenApiYaml => ".openapi.yaml",
            Format::Har => ".har",
        }
    }

    /// True when the export is a folder of files (saved with a folder dialog).
    pub fn is_dir(self) -> bool {
        matches!(self, Format::Bruno | Format::PostmanEnv)
    }

    /// True when an environment can resolve `{{variables}}` in the output.
    pub fn takes_env(self) -> bool {
        self == Format::Curl
    }

    fn suffix(self) -> &'static str {
        match self {
            Format::Postman => ".postman_collection.json",
            Format::Insomnia => ".insomnia.json",
            Format::Bruno => "-bruno",
            Format::Curl => ".curl.sh",
            Format::OpenApi => ".openapi.json",
            Format::OpenApiYaml => ".openapi.yaml",
            Format::Har => ".har",
            Format::PostmanEnv => "-environments",
        }
    }
}

/// A serialized export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Document text (empty for folder formats).
    pub text: String,
    /// `(relative path, text)` of every file of a folder format (empty otherwise).
    pub files: Vec<(String, String)>,
    /// Things that could not be represented in the format.
    pub warnings: Vec<String>,
    /// Suggested file (or folder) name.
    pub file_name: String,
}

/// Suggested file (or folder) name for exporting the collection `name` as `format`.
pub fn file_name(name: &str, format: Format) -> String {
    format!("{}{}", rigel_model::fs::slugify(name), format.suffix())
}

/// Serialize `c` in `format`.
pub fn export(c: &Collection, format: Format) -> Output {
    export_with(c, format, None)
}

/// Like [`export`]; `env` names the environment that resolves `{{variables}}`
/// where the format supports it (cURL).
pub fn export_with(c: &Collection, format: Format, env: Option<&str>) -> Output {
    // Never a credential in an export (ADR 0029): blanked, `{{variables}}` kept.
    let (clean, blanked) = rigel_import::export::sanitize::collection_without_secrets(c);
    let mut out = export_clean(&clean, format, env);
    out.warnings.extend(blanked);
    out
}

fn export_clean(c: &Collection, format: Format, env: Option<&str>) -> Output {
    let mut files = Vec::new();
    let (text, warnings) = match format {
        Format::Postman => {
            let e = rigel_import::export::postman_with_warnings(c);
            (e.text, e.warnings)
        }
        Format::Insomnia => {
            let e = rigel_import::export::insomnia_with_warnings(c);
            (e.text, e.warnings)
        }
        Format::Curl => {
            let e = rigel_import::export::curl_with_warnings(c, env.and_then(|n| c.environment(n)));
            (e.text, e.warnings)
        }
        Format::OpenApi => {
            let e = rigel_import::export::openapi_with_warnings(c);
            (e.text, e.warnings)
        }
        Format::OpenApiYaml => {
            let e = rigel_import::export::openapi_yaml_with_warnings(c);
            (e.text, e.warnings)
        }
        Format::Har => (
            rigel_import::export::har_collection(c),
            vec!["HAR carries requests only: scripts, auth and variables are not included".into()],
        ),
        Format::Bruno => {
            let e = rigel_import::export::bruno_files(c);
            files = e.files.into_iter().map(|f| (f.path, f.content)).collect();
            (String::new(), e.warnings)
        }
        Format::PostmanEnv => {
            let mut warnings = Vec::new();
            if c.environments.is_empty() {
                warnings.push("this project has no environments to export".into());
            }
            let mut used = std::collections::HashSet::new();
            for env in &c.environments {
                let e = rigel_import::export::postman_environment_with_warnings(env);
                warnings.extend(e.warnings);
                let mut name = rigel_model::fs::slugify(&env.name);
                let mut n = 2;
                while !used.insert(name.clone()) {
                    name = format!("{}-{n}", rigel_model::fs::slugify(&env.name));
                    n += 1;
                }
                files.push((format!("{name}.postman_environment.json"), e.text));
            }
            (String::new(), warnings)
        }
    };
    Output {
        text,
        files,
        warnings,
        file_name: file_name(&c.meta.name, format),
    }
}

/// Write `out` to `path`: a file, or (folder formats) a folder holding every file.
pub fn write_output(out: &Output, path: &std::path::Path) -> std::io::Result<()> {
    if out.files.is_empty() {
        return std::fs::write(path, out.text.as_bytes());
    }
    for (rel, text) in &out.files {
        let rel = std::path::Path::new(rel);
        // Exporters only produce relative paths below the folder.
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(std::io::Error::other(format!(
                "refusing to write outside the export folder: {}",
                rel.display()
            )));
        }
        let target = path.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, text.as_bytes())?;
    }
    Ok(())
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
    fn every_format_has_a_card_and_exports() {
        let mut c = sample();
        c.environments.push(rigel_model::Environment {
            name: "staging".into(),
            color: None,
            variables: vec![rigel_model::Variable {
                key: "k".into(),
                value: "v".into(),
                ..Default::default()
            }],
            hosts: Default::default(),
        });
        for f in Format::ALL {
            assert!(!f.label().is_empty() && !f.blurb().is_empty() && !f.extension().is_empty());
            let out = export(&c, f);
            assert!(!out.file_name.is_empty());
            assert_eq!(f.is_dir(), !out.files.is_empty(), "{}", f.label());
            assert!(f.is_dir() || !out.text.is_empty());
        }
    }

    #[test]
    fn insomnia_and_curl_and_yaml_import_back() {
        let c = sample();
        let out = export(&c, Format::Insomnia);
        assert_eq!(out.file_name, "my-api.insomnia.json");
        let back = rigel_import::import(&out.text, None).unwrap().collection;
        assert_eq!(back.flatten().len(), 2);
        let out = export(&c, Format::Curl);
        assert_eq!(out.file_name, "my-api.curl.sh");
        let back = rigel_import::import(&out.text, None).unwrap().collection;
        assert_eq!(back.flatten().len(), 2);
        let out = export(&c, Format::OpenApiYaml);
        assert_eq!(out.file_name, "my-api.openapi.yaml");
        let back = rigel_import::import(&out.text, Some("openapi")).unwrap();
        assert_eq!(back.collection.flatten().len(), 2);
    }

    #[test]
    fn folder_formats_write_a_folder_that_imports_back() {
        let mut c = sample();
        c.environments.push(rigel_model::Environment {
            name: "Staging env".into(),
            color: None,
            variables: vec![],
            hosts: Default::default(),
        });
        let tmp = tempfile::tempdir().unwrap();
        let out = export(&c, Format::Bruno);
        assert_eq!(out.file_name, "my-api-bruno");
        let dir = tmp.path().join(&out.file_name);
        write_output(&out, &dir).unwrap();
        let back = rigel_import::bruno::import_dir(&dir).unwrap().collection;
        assert_eq!(back.flatten().len(), 2);
        assert_eq!(back.environments.len(), 1);

        let out = export(&c, Format::PostmanEnv);
        let dir = tmp.path().join(&out.file_name);
        write_output(&out, &dir).unwrap();
        assert!(dir.join("staging-env.postman_environment.json").is_file());
    }

    #[test]
    fn writing_refuses_paths_that_escape_the_folder() {
        let out = Output {
            text: String::new(),
            files: vec![("../evil".into(), "x".into())],
            warnings: vec![],
            file_name: "x".into(),
        };
        let tmp = tempfile::tempdir().unwrap();
        assert!(write_output(&out, &tmp.path().join("d")).is_err());
    }

    #[test]
    fn har_imports_back() {
        let out = export(&sample(), Format::Har);
        let back = rigel_import::import(&out.text, None).unwrap();
        assert_eq!(back.collection.flatten().len(), 2);
    }
}
