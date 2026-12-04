//! Mock straight from a file: an OpenAPI 3.x / Swagger 2.0 spec, a Postman
//! v2.0/v2.1 collection, a HAR capture, any other importable format, or a
//! Rigel collection directory.
//!
//! The file is imported in memory (nothing is written). Spec responses, Postman
//! saved responses and HAR responses are already examples; every HTTP request
//! still without one gets a generated `200` (empty body, or the request's own
//! JSON body echoed for POST/PUT/PATCH), listed in [`FileSource::generated`].

use std::path::{Path, PathBuf};

use rigel_model::{Body, Collection, Example, Item, RequestKind};

/// Largest file read (bigger ones are refused, not truncated).
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Name of the examples [`fill_missing`] adds.
pub const GENERATED: &str = "Generated 200";

/// What a source file turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// OpenAPI 3.x or Swagger 2.0.
    OpenApi,
    /// Postman collection v2.0 / v2.1.
    Postman,
    /// HAR 1.2 capture.
    Har,
    /// A Rigel collection directory.
    Collection,
    /// Another importable format (its importer id).
    Other(&'static str),
}

impl Kind {
    /// Human label (`OpenAPI`, `Postman`, ...).
    pub fn label(self) -> &'static str {
        match self {
            Kind::OpenApi => "OpenAPI",
            Kind::Postman => "Postman",
            Kind::Har => "HAR",
            Kind::Collection => "Rigel collection",
            Kind::Other(id) => id,
        }
    }
}

/// A loaded mock source.
#[derive(Debug)]
pub struct FileSource {
    /// Detected format.
    pub kind: Kind,
    /// The collection to serve (with generated examples filled in).
    pub collection: Collection,
    /// Directory `body_file`s resolve against.
    pub root: PathBuf,
    /// Importer warnings.
    pub warnings: Vec<String>,
    /// `METHOD url` of the requests that got a generated `200`.
    pub generated: Vec<String>,
}

/// Detect the format of `path` and load it as a mock source.
pub fn load(path: &Path) -> Result<FileSource, String> {
    if path.is_dir() {
        let collection = rigel_model::fs::load_collection(path).map_err(|e| e.to_string())?;
        return Ok(finish(
            Kind::Collection,
            collection,
            path.to_path_buf(),
            Vec::new(),
        ));
    }
    let len = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if len > MAX_FILE_BYTES {
        return Err(format!(
            "{}: {len} bytes is over the {MAX_FILE_BYTES}-byte limit",
            path.display()
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let root = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let importer = rigel_import::importers()
        .into_iter()
        .find(|i| i.detect(&text))
        .ok_or_else(|| {
            format!(
                "{}: not an OpenAPI spec, Postman collection, HAR file or other importable format",
                path.display()
            )
        })?;
    let kind = match importer.id() {
        "openapi" => Kind::OpenApi,
        "postman" => Kind::Postman,
        "har" => Kind::Har,
        other => Kind::Other(other),
    };
    // OpenAPI resolves relative `$ref`s next to the file.
    let imported = if kind == Kind::OpenApi {
        rigel_import::openapi::OpenApiImporter.import_file(path)
    } else {
        importer.import(&text)
    }
    .map_err(|e| e.to_string())?;
    // The mock serves on its own address, so a spec without `servers` is fine.
    let mut warnings = imported.warnings;
    warnings.retain(|w| w != rigel_import::openapi::NO_SERVERS_WARNING);
    Ok(finish(kind, imported.collection, root, warnings))
}

fn finish(
    kind: Kind,
    mut collection: Collection,
    root: PathBuf,
    warnings: Vec<String>,
) -> FileSource {
    let generated = fill_missing(&mut collection);
    FileSource {
        kind,
        collection,
        root,
        warnings,
        generated,
    }
}

/// Give every HTTP request without examples a generated `200`; returns `METHOD url` of each.
pub fn fill_missing(collection: &mut Collection) -> Vec<String> {
    fn walk(items: &mut [Item], out: &mut Vec<String>) {
        for item in items {
            match item {
                Item::Folder(f) => walk(&mut f.items, out),
                Item::Request(r) => {
                    let req = &mut r.request;
                    let http = matches!(req.kind, RequestKind::Http | RequestKind::Graphql);
                    if !http || !req.examples.is_empty() {
                        continue;
                    }
                    let echo = matches!(
                        req.method.to_ascii_uppercase().as_str(),
                        "POST" | "PUT" | "PATCH"
                    );
                    let (body, content_type) = match &req.body {
                        Body::Json { text } if echo && !text.trim().is_empty() => {
                            (text.clone(), Some("application/json".to_owned()))
                        }
                        _ => (String::new(), None),
                    };
                    req.examples.push(Example {
                        name: GENERATED.into(),
                        status: 200,
                        body,
                        content_type,
                        ..Default::default()
                    });
                    out.push(format!("{} {}", req.method.to_uppercase(), req.url));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(&mut collection.root.items, &mut out);
    out
}
