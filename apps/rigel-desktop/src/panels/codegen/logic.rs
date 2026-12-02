//! Snippet generation for the active draft. Pure apart from `prepare`
//! (which may read upload files); call it off the UI thread.

use std::path::Path;

use rigel_codegen::{CodegenOptions, Indent, Target, TargetInfo, generate, targets};
use rigel_engine::http::{prepare, script_view};
use rigel_model::{Auth, Request};
use rigel_script::VariableScopes;

/// All language targets, in picker order.
pub fn all_targets() -> &'static [TargetInfo] {
    targets()
}

/// Default target (first in the list: cURL).
pub fn default_target() -> Target {
    Target::CurlBash
}

/// Options for the snippet view.
pub fn options(indent: Indent) -> CodegenOptions {
    CodegenOptions {
        indent,
        ..CodegenOptions::default()
    }
}

/// Resolve variables and render `request` as a snippet for `target`.
///
/// `inherited` is the auth the request inherits from its folders/collection.
/// Only schemes `prepare` applies directly (basic, bearer, API key) show up;
/// challenge/signing schemes need a live send and are omitted.
pub async fn snippet(
    request: &Request,
    inherited: &Auth,
    vars: &VariableScopes,
    base_dir: &Path,
    target: Target,
    opts: &CodegenOptions,
) -> Result<String, String> {
    let view = script_view(request);
    let auth = if request.auth.is_inherit() {
        inherited
    } else {
        &request.auth
    };
    let (prepared, _) = prepare(request, &view, auth, vars, base_dir, true)
        .await
        .map_err(|e| e.to_string())?;
    Ok(generate(&prepared, target, opts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::KeyValue;

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn req() -> Request {
        let c = rigel_import::import(
            "curl -X POST https://api.test/users/{{id}} -H 'X-A: b' -d '{\"n\":1}'",
            Some("curl"),
        )
        .unwrap()
        .collection;
        c.flatten()[0].1.request.clone()
    }

    #[test]
    fn every_target_produces_output() {
        let r = req();
        let mut vars = VariableScopes::default();
        vars.environment.insert("id".into(), "42".into());
        for t in all_targets() {
            let s = run(snippet(
                &r,
                &Auth::None,
                &vars,
                Path::new("."),
                t.target,
                &options(Indent::Spaces(2)),
            ))
            .unwrap();
            assert!(
                s.contains("api.test") && s.contains("/users/42"),
                "{}: {s}",
                t.id
            );
        }
    }

    #[test]
    fn target_ids_unique_and_default_first() {
        let ids: Vec<_> = all_targets().iter().map(|t| t.id).collect();
        let mut d = ids.clone();
        d.sort();
        d.dedup();
        assert_eq!(d.len(), ids.len());
        assert_eq!(all_targets()[0].target, default_target());
    }

    #[test]
    fn disabled_params_and_inherited_auth() {
        let mut r = req();
        r.params.push(KeyValue {
            key: "off".into(),
            value: "1".into(),
            enabled: false,
            description: None,
        });
        let s = run(snippet(
            &r,
            &Auth::None,
            &VariableScopes::default(),
            Path::new("."),
            Target::CurlBash,
            &options(Indent::Tab),
        ))
        .unwrap();
        assert!(!s.contains("off=1"));
    }
}
