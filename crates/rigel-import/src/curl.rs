//! cURL command lines (as copied from browser dev tools or docs).
//!
//! SPEC: docs/tasks/import-curl.md

use crate::{ImportError, Imported, Importer};

pub struct CurlImporter;

impl Importer for CurlImporter {
    fn id(&self) -> &'static str {
        "curl"
    }

    fn detect(&self, input: &str) -> bool {
        input.trim_start().starts_with("curl ")
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let _ = input;
        Err(ImportError::Unimplemented("curl"))
    }
}
