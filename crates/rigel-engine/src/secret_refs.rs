//! External secret references (`vault://…`, `aws-sm://…`, …) in secret variables.
//!
//! The engine only knows the *shape* of a reference and a [`SecretResolver`] hook; the
//! providers live in `rigel-secrets`. A variable is resolved only when it is marked
//! `secret = true` and its whole value is a reference; every other variable is literal.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;

use rigel_script::VariableScopes;

use crate::single::RuntimeLog;

/// URL schemes that mark a value as an external secret reference.
pub const SCHEMES: &[&str] = &["vault", "aws-sm", "azure-kv", "gcp-sm", "keychain", "env"];

/// True when `value` is exactly one external secret reference (`scheme://…`).
pub fn is_reference(value: &str) -> bool {
    let v = value.trim();
    v.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty() && !v.contains(char::is_whitespace) && SCHEMES.contains(&scheme)
    })
}

/// Boxed future returned by [`SecretResolver::resolve`].
pub type ResolveFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// Fetches the value behind a reference. Errors must never contain secret values.
pub trait SecretResolver: Send + Sync + std::fmt::Debug {
    /// Resolve one reference; the error is a message safe to show.
    fn resolve<'a>(&'a self, reference: &'a str) -> ResolveFuture<'a>;
}

/// Replace reference values of the `keys` secret variables in `vars` with their
/// resolved values (each distinct reference is fetched once) and register the
/// values with `log` for masking. The error names the variable and reference only.
pub(crate) async fn resolve_in_scopes(
    vars: &mut VariableScopes,
    keys: &BTreeSet<String>,
    resolver: &dyn SecretResolver,
    log: &RuntimeLog,
) -> Result<(), String> {
    let mut done: HashMap<String, String> = HashMap::new();
    for scope in [
        &mut vars.globals,
        &mut vars.collection,
        &mut vars.environment,
    ] {
        for key in keys {
            let Some(raw) = scope.get(key) else { continue };
            if !is_reference(raw) {
                continue;
            }
            let reference = raw.trim().to_owned();
            let value = match done.get(&reference) {
                Some(v) => v.clone(),
                None => {
                    let v = resolver.resolve(&reference).await.map_err(|e| {
                        format!("secret variable `{key}`: cannot resolve `{reference}`: {e}")
                    })?;
                    log.add_secret(&v);
                    done.insert(reference, v.clone());
                    v
                }
            };
            scope.insert(key.clone(), value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_references() {
        for ok in [
            "vault://secret/data/app#k",
            "aws-sm://prod/db?region=us-east-1#password",
            "azure-kv://v/n",
            "gcp-sm://projects/p/secrets/s/versions/latest",
            "keychain://svc/acct",
            "env://HOME",
        ] {
            assert!(is_reference(ok), "{ok}");
        }
        for no in [
            "https://example.com",
            "env://",
            "plain",
            "vault://a b",
            "",
            "xvault://a",
        ] {
            assert!(!is_reference(no), "{no}");
        }
    }
}
