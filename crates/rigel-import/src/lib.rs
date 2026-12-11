//! Importers: turn other tools' formats into a Rigel [`Collection`].
//!
//! Each format lives in its own module behind the [`Importer`] trait.
//! Importers are pure (string in, collection out) — writing to disk is
//! [`rigel_model::fs::save_collection`]'s job.

pub mod bruno;
pub mod compose;
pub mod curl;
pub mod export;
pub mod graphql_sdl;
pub mod har;
pub mod insomnia;
pub mod openapi;
pub mod postman;
pub mod postman_bulk;
pub mod postman_env;
pub mod raml;
mod tree;
pub mod wsdl;

use rigel_model::{Auth, Collection, CollectionMeta, Folder, Scripts};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImportError {
    #[error("not a valid {format} input: {message}")]
    Invalid {
        format: &'static str,
        message: String,
    },
    #[error("unrecognized input format (tried: {0})")]
    UnknownFormat(String),
    #[error("{0} import is not implemented yet")]
    Unimplemented(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub collection: Collection,
    /// Things that could not be converted faithfully (shown to the user).
    pub warnings: Vec<String>,
    /// The source's collection-wide variables (Postman collection variables, Insomnia base
    /// environment, an API's `baseUrl`, ...). Rigel keeps variables only in environments
    /// (ADR 0030): [`into_environments`] adds them to every environment.
    pub variables: Vec<rigel_model::Variable>,
}

pub trait Importer: Send + Sync {
    /// Short id used on the command line, e.g. `postman`.
    fn id(&self) -> &'static str;
    /// Cheap sniff test: does `input` look like this format?
    fn detect(&self, input: &str) -> bool;
    fn import(&self, input: &str) -> Result<Imported, ImportError>;
}

/// All built-in importers, in detection order.
pub fn importers() -> Vec<Box<dyn Importer>> {
    vec![
        Box::new(postman::PostmanImporter),
        Box::new(openapi::OpenApiImporter),
        Box::new(har::HarImporter),
        Box::new(insomnia::InsomniaImporter),
        Box::new(postman_env::PostmanEnvImporter),
        Box::new(bruno::BrunoImporter),
        Box::new(wsdl::WsdlImporter),
        Box::new(raml::RamlImporter),
        Box::new(graphql_sdl::GraphqlSdlImporter),
        Box::new(curl::CurlImporter),
    ]
}

/// Import with an explicit format id, or auto-detect when `format` is `None`.
///
/// Collection variables and globals of the source go into every environment of the result
/// (an environment's own value wins); with no environment a `local` one is created
/// (ADR 0030). The format modules fill [`Imported::variables`].
pub fn import(input: &str, format: Option<&str>) -> Result<Imported, ImportError> {
    import_raw(input, format).map(into_environments)
}

/// Move an import's collection-wide variables into its environments ([`import`]).
pub fn into_environments(mut imported: Imported) -> Imported {
    let vars = std::mem::take(&mut imported.variables);
    rigel_model::project::fold_variables_into(&mut imported.collection.environments, &vars);
    imported
}

/// [`import`] without moving collection variables into environments.
pub(crate) fn import_raw(input: &str, format: Option<&str>) -> Result<Imported, ImportError> {
    let all = importers();
    let ids = || all.iter().map(|i| i.id()).collect::<Vec<_>>().join(", ");
    let chosen = match format {
        Some(id) => all
            .iter()
            .find(|i| i.id() == id)
            .ok_or_else(|| ImportError::UnknownFormat(ids()))?,
        None => all
            .iter()
            .find(|i| i.detect(input))
            .ok_or_else(|| ImportError::UnknownFormat(ids()))?,
    };
    chosen.import(input)
}

/// Import a file or a Bruno collection directory, with `format` or auto-detected.
///
/// Formats that refer to other files (OpenAPI `$ref`s, WSDL imports, RAML `!include`s)
/// are read from `path` so relative references resolve; `text` is the file's contents
/// (ignored for a directory). The CLI and the desktop share this so both import a path
/// the same way. Collection variables go into the environments, as with [`import`].
pub fn import_path(
    path: &std::path::Path,
    text: &str,
    format: Option<&str>,
) -> Result<Imported, ImportError> {
    import_path_raw(path, text, format).map(into_environments)
}

/// [`import_path`] without moving collection variables into environments.
pub(crate) fn import_path_raw(
    path: &std::path::Path,
    text: &str,
    format: Option<&str>,
) -> Result<Imported, ImportError> {
    if path.is_dir() {
        if format.is_some_and(|f| f != "bruno") {
            return Err(ImportError::Invalid {
                format: "bruno",
                message: "a directory can only be imported as a Bruno collection".into(),
            });
        }
        return bruno::import_dir(path);
    }
    let id = match format {
        Some(f) => Some(f),
        None => ["openapi", "wsdl", "raml"]
            .into_iter()
            .find(|id| importers().iter().any(|i| i.id() == *id && i.detect(text))),
    };
    match id {
        Some("openapi") => openapi::OpenApiImporter.import_file(path),
        Some("wsdl") => wsdl::WsdlImporter.import_file(path),
        Some("raml") => raml::RamlImporter.import_file(path),
        _ => import_raw(text, format),
    }
}

/// An empty collection skeleton for importers to fill.
pub fn empty_collection(name: impl Into<String>) -> Collection {
    let name = name.into();
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: name.clone(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
        root: Folder {
            name,
            seq: 0,
            path: String::new(),
            auth: Auth::None,
            scripts: Scripts::default(),
            items: vec![],
        },
        environments: vec![],
    }
}
