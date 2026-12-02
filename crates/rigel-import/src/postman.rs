//! Postman Collection Format v2.0 / v2.1.
//!
//! SPEC: docs/tasks/import-postman.md

use crate::{ImportError, Imported, Importer};

pub struct PostmanImporter;

impl Importer for PostmanImporter {
    fn id(&self) -> &'static str {
        "postman"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(4096).collect();
        head.trim_start().starts_with('{') && head.contains("schema.getpostman.com")
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let _ = input;
        Err(ImportError::Unimplemented("postman"))
    }
}
