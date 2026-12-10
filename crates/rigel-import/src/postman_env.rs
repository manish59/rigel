//! Postman environment / globals JSON → a Rigel [`Environment`].
//!
//! The result is an otherwise empty collection whose `environments`
//! holds the one imported environment.

use rigel_model::{Environment, Variable};
use serde_json::Value;

use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for Postman environment exports.
pub struct PostmanEnvImporter;

impl Importer for PostmanEnvImporter {
    fn id(&self) -> &'static str {
        "postman-env"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(4096).collect();
        let head = head.trim_start();
        head.starts_with('{')
            && (head.contains("_postman_variable_scope")
                || (head.contains("\"values\"")
                    && head.contains("\"name\"")
                    && !head.contains("\"info\"")
                    && !head.contains("\"item\"")
                    && !head.contains("\"log\"")
                    && !head.contains("\"_type\"")))
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let doc: Value = serde_json::from_str(input).map_err(|e| invalid(e.to_string()))?;
        let values = doc
            .get("values")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("missing `values` array"))?;
        let name = doc
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .unwrap_or("Environment");

        let mut warnings = Vec::new();
        let mut variables = Vec::with_capacity(values.len());
        for v in values {
            let Some(key) = v.get("key").and_then(Value::as_str) else {
                continue;
            };
            let secret = v.get("type").and_then(Value::as_str) == Some("secret");
            let value = match v.get("value") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            if secret && !value.is_empty() {
                warnings.push(format!(
                    "variable \"{key}\" is secret: its value was not imported; set it locally"
                ));
            }
            variables.push(Variable {
                description: Default::default(),
                key: key.to_owned(),
                value: if secret { String::new() } else { value },
                secret,
                enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                ..Default::default()
            });
        }
        let mut collection = empty_collection(name);
        collection.environments.push(Environment {
            color: Default::default(),
            name: name.to_owned(),
            variables,
            hosts: Default::default(),
        });
        Ok(Imported {
            variables: Vec::new(),
            collection,
            warnings,
        })
    }
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "postman-env",
        message: message.into(),
    }
}
