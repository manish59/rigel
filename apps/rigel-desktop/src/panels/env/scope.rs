//! Scope resolution for the editor and for hover on `{{var}}`.

use rigel_app_core::state::variables::{MASK, VarContext, VarScope};
use rigel_model::Variable;

/// The variable layers visible to a request.
#[derive(Debug, Clone, Copy, Default)]
pub struct Layers<'a> {
    /// Global variables.
    pub globals: &'a [Variable],
    /// Collection variables.
    pub collection: &'a [Variable],
    /// Variables of the active environment.
    pub environment: Option<&'a [Variable]>,
}

/// Build an app-core context (secret flags included) from the layers.
pub fn context(l: Layers<'_>) -> VarContext {
    let mut c = VarContext::default();
    c.add_variables(VarScope::Global, l.globals);
    c.add_variables(VarScope::Collection, l.collection);
    if let Some(e) = l.environment {
        c.add_variables(VarScope::Environment, e);
    }
    c
}

/// Human label of a scope.
pub fn scope_label(s: VarScope) -> &'static str {
    match s {
        VarScope::Local => "local",
        VarScope::Data => "data file",
        VarScope::Environment => "environment",
        VarScope::Collection => "collection",
        VarScope::Global => "globals",
        VarScope::Dynamic => "dynamic",
    }
}

/// A definition of a name in one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeHit {
    /// Scope.
    pub scope: VarScope,
    /// Value (masked for secrets).
    pub value: String,
    /// Wins over the lower-precedence hits.
    pub winning: bool,
}

/// Every enabled definition of `name`, highest precedence first. The first
/// is `winning`; the rest are shadowed.
pub fn definitions(l: Layers<'_>, name: &str) -> Vec<ScopeHit> {
    let layers = [
        (VarScope::Environment, l.environment.unwrap_or(&[])),
        (VarScope::Collection, l.collection),
        (VarScope::Global, l.globals),
    ];
    let mut out: Vec<ScopeHit> = Vec::new();
    for (scope, vars) in layers {
        if let Some(v) = vars.iter().rfind(|v| v.enabled && v.key == name) {
            out.push(ScopeHit {
                scope,
                value: if v.secret {
                    MASK.to_owned()
                } else {
                    v.value.clone()
                },
                winning: out.is_empty(),
            });
        }
    }
    out
}

/// Tooltip text for the `{{var}}`s in `text`: one line each with value and
/// scope, "template expression", the expression's error, or "unresolved".
/// `None` when `text` has no variables.
pub fn hover_summary(l: Layers<'_>, text: &str) -> Option<String> {
    use rigel_app_core::state::variables::SpanKind;
    let ctx = context(l);
    let mut lines: Vec<String> = Vec::new();
    let kinds = ctx.classify_spans(text);
    for (r, c) in ctx.resolve_spans(text).into_iter().zip(kinds) {
        let line = match (&r.scope, &r.value, c.kind) {
            (Some(s), Some(v), _) => format!("{} = {}  ({})", r.span.name, v, scope_label(*s)),
            (_, _, SpanKind::Expression) => format!("{}  template expression", r.span.name),
            (_, _, SpanKind::Error) => format!(
                "{}  error: {}",
                r.span.name,
                c.message.as_deref().unwrap_or("does not evaluate")
            ),
            _ => format!("{}  unresolved", r.span.name),
        };
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(k: &str, val: &str, secret: bool, enabled: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: k.into(),
            value: val.into(),
            secret,
            enabled,
            ..Default::default()
        }
    }

    #[test]
    fn environment_beats_collection_beats_globals() {
        let g = [v("a", "g", false, true)];
        let c = [v("a", "c", false, true)];
        let e = [v("a", "e", false, true)];
        let hits = definitions(
            Layers {
                globals: &g,
                collection: &c,
                environment: Some(&e),
            },
            "a",
        );
        let order: Vec<_> = hits.iter().map(|h| (h.scope, h.winning)).collect();
        assert_eq!(
            order,
            vec![
                (VarScope::Environment, true),
                (VarScope::Collection, false),
                (VarScope::Global, false)
            ]
        );
    }

    #[test]
    fn disabled_and_missing_do_not_resolve() {
        let c = [v("a", "c", false, false)];
        let l = Layers {
            collection: &c,
            ..Default::default()
        };
        assert!(definitions(l, "a").is_empty());
        let s = hover_summary(l, "{{a}}").unwrap();
        assert!(s.contains("unresolved"));
    }

    #[test]
    fn hover_shows_value_and_scope_and_masks_secrets() {
        let c = [v("base", "https://x", false, true)];
        let e = [v("token", "s3cret", true, true)];
        let l = Layers {
            collection: &c,
            environment: Some(&e),
            ..Default::default()
        };
        let s = hover_summary(l, "{{base}}/a?t={{token}}&x={{nope}}&{{$guid}}").unwrap();
        assert!(s.contains("base = https://x  (collection)"));
        assert!(s.contains(&format!("token = {MASK}  (environment)")));
        assert!(!s.contains("s3cret"));
        assert!(s.contains("nope  unresolved"));
        assert!(s.contains("(dynamic)"));
        assert_eq!(hover_summary(l, "plain"), None);
    }
}
