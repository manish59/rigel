//! External secret references (`vault://…`, `aws-sm://…`, …) in secret variables.
//!
//! The engine only knows the *shape* of a reference and a [`SecretResolver`] hook; the
//! providers live in `rigel-secrets`. A variable is resolved only when it is marked
//! `secret = true` and its whole value is a reference; every other variable is literal.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;

use rigel_script::VariableScopes;

use crate::single::{RuntimeLog, Trust};

pub use rigel_model::{SECRET_REF_SCHEMES as SCHEMES, is_reference};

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
/// In [`Trust::Restricted`] mode no reference is fetched: the run is refused instead.
pub(crate) async fn resolve_in_scopes(
    vars: &mut VariableScopes,
    keys: &BTreeSet<String>,
    resolver: &dyn SecretResolver,
    log: &RuntimeLog,
    trust: Trust,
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
            if trust == Trust::Restricted {
                return Err(format!(
                    "secret variable `{key}`: `{reference}` is an external secret reference and \
                     is not resolved while the workspace is not trusted (run `rigel trust <dir>`, \
                     or pass --trust for this run only)"
                ));
            }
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
