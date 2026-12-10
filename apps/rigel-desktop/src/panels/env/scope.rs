//! Scope resolution for the editor and for hover on `{{var}}`.
//!
//! The UI names only two sources (owner decision): **Environment** (values you type,
//! saved for an environment) and **From earlier steps** (values a test passes along by
//! itself; in code: run values, `VarScope::Local`).

use std::collections::HashMap;

use rigel_app_core::state::variables::{MASK, VarContext, VarScope};
use rigel_model::Variable;

/// Where a run value ("From earlier steps") came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunFrom {
    /// Set by a request (extract rule, script, "Set as variable"): its step number in a
    /// run (`None` for a single Send) and its name.
    Step {
        /// 1-based step number in a run.
        step: Option<usize>,
        /// The request's name.
        request: String,
    },
    /// Typed by the user ("Use until I close Rigel" in the variable popup).
    Typed,
}

impl RunFrom {
    /// The source text: "From earlier steps: step 2, Login", "Typed by you (until you
    /// close Rigel)".
    pub fn describe(&self) -> String {
        match self {
            RunFrom::Step {
                step: Some(n),
                request,
            } => format!("From earlier steps: step {n}, {request}"),
            RunFrom::Step {
                step: None,
                request,
            } => format!("From earlier steps: {request}"),
            RunFrom::Typed => "Typed by you (until you close Rigel)".to_owned(),
        }
    }

    /// The short form under a "From earlier steps" heading: "step 2, Login", "Login",
    /// "typed by you".
    pub fn short(&self) -> String {
        match self {
            RunFrom::Step {
                step: Some(n),
                request,
            } => format!("step {n}, {request}"),
            RunFrom::Step {
                step: None,
                request,
            } => request.clone(),
            RunFrom::Typed => "typed by you".to_owned(),
        }
    }
}

/// The variable layers visible to a request.
#[derive(Debug, Clone, Copy, Default)]
pub struct Layers<'a> {
    /// Run values (what extract rules, Set as variable and scripts set this session).
    pub run: &'a [Variable],
    /// Where each run value came from (by name).
    pub run_from: Option<&'a HashMap<String, RunFrom>>,
    /// Variables of the active environment.
    pub environment: Option<&'a [Variable]>,
    /// Name of the active environment.
    pub env_name: Option<&'a str>,
}

/// Build an app-core context (secret flags included) from the layers.
pub fn context(l: Layers<'_>) -> VarContext {
    let mut c = VarContext::default();
    if let Some(e) = l.environment {
        c.add_variables(VarScope::Environment, e);
    }
    c.add_variables(VarScope::Local, l.run);
    c
}

/// Human label of a scope (one of the two UI words, or test data / dynamic).
pub fn scope_label(s: VarScope) -> &'static str {
    match s {
        VarScope::Local => "From earlier steps",
        VarScope::Data => "Test data",
        VarScope::Environment => "Environment",
        VarScope::Dynamic => "dynamic",
    }
}

/// Where `name`'s value in scope `s` comes from, for hover and the variable popup:
/// "Environment: staging", "From earlier steps: step 2, Login", "Typed by you (until you
/// close Rigel)".
pub fn source_label(l: Layers<'_>, s: VarScope, name: &str) -> String {
    match s {
        VarScope::Local => match l.run_from.and_then(|m| m.get(name)) {
            Some(from) => from.describe(),
            None => scope_label(s).to_owned(),
        },
        VarScope::Environment => match l.env_name {
            Some(env) => format!("Environment: {env}"),
            None => scope_label(s).to_owned(),
        },
        _ => scope_label(s).to_owned(),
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
        (VarScope::Local, l.run),
        (VarScope::Environment, l.environment.unwrap_or(&[])),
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

/// How to change `name`'s value from scope `s` (the hover's action line), if anything.
pub fn action_label(l: Layers<'_>, s: VarScope, name: &str) -> Option<String> {
    match s {
        VarScope::Environment => Some("Click to change".to_owned()),
        VarScope::Local => Some(match l.run_from.and_then(|m| m.get(name)) {
            Some(RunFrom::Typed) => "Click to change".to_owned(),
            Some(RunFrom::Step { step: Some(n), .. }) => {
                format!("Click to override for now, or change step {n}")
            }
            Some(RunFrom::Step {
                step: None,
                request,
            }) => format!("Click to override for now, or change {request}"),
            None => "Click to override for now".to_owned(),
        }),
        VarScope::Data => Some("Click to override for now".to_owned()),
        VarScope::Dynamic => None,
    }
}

/// The hover's line for a name nothing defines.
pub const NOT_SET: &str = "Not set. Click to set a value";

/// Tooltip text for the `{{var}}`s in `text`: per variable, its value and where it comes
/// from, then how to change it ("Click to change", "Click to override for now, or change
/// step 1", "Not set. Click to set a value"); or "template expression" / the expression's
/// error. `None` when `text` has no variables.
pub fn hover_summary(l: Layers<'_>, text: &str) -> Option<String> {
    use rigel_app_core::state::variables::SpanKind;
    let ctx = context(l);
    let mut lines: Vec<String> = Vec::new();
    let kinds = ctx.classify_spans(text);
    for (r, c) in ctx.resolve_spans(text).into_iter().zip(kinds) {
        let line = match (&r.scope, &r.value, c.kind) {
            (Some(s), Some(v), _) => {
                let head = format!(
                    "{} = {}  ({})",
                    r.span.name,
                    v,
                    source_label(l, *s, &r.span.name)
                );
                match action_label(l, *s, &r.span.name) {
                    Some(a) => format!("{head}\n  {a}"),
                    None => head,
                }
            }
            (_, _, SpanKind::Expression) => format!("{}  template expression", r.span.name),
            (_, _, SpanKind::Error) => format!(
                "{}  error: {}",
                r.span.name,
                c.message.as_deref().unwrap_or("does not evaluate")
            ),
            _ => format!("{}  {NOT_SET}", r.span.name),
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
    fn run_values_beat_the_environment() {
        let g = [v("a", "g", false, true)];
        let e = [v("a", "e", false, true)];
        let hits = definitions(
            Layers {
                run: &g,
                environment: Some(&e),
                ..Default::default()
            },
            "a",
        );
        let order: Vec<_> = hits.iter().map(|h| (h.scope, h.winning)).collect();
        assert_eq!(
            order,
            vec![(VarScope::Local, true), (VarScope::Environment, false)]
        );
    }

    #[test]
    fn disabled_and_missing_do_not_resolve() {
        let e = [v("a", "c", false, false)];
        let l = Layers {
            environment: Some(&e),
            ..Default::default()
        };
        assert!(definitions(l, "a").is_empty());
        let s = hover_summary(l, "{{a}}").unwrap();
        assert!(s.contains("a  Not set. Click to set a value"), "{s}");
    }

    #[test]
    fn hover_shows_value_and_scope_and_masks_secrets() {
        let r = [v("base", "https://x", false, true)];
        let e = [v("token", "s3cret", true, true)];
        let l = Layers {
            run: &r,
            environment: Some(&e),
            ..Default::default()
        };
        let s = hover_summary(l, "{{base}}/a?t={{token}}&x={{nope}}&{{$guid}}").unwrap();
        assert!(s.contains("base = https://x  (From earlier steps)"), "{s}");
        assert!(s.contains(&format!("token = {MASK}  (Environment)")));
        assert!(!s.contains("s3cret"));
        assert!(s.contains("nope  Not set. Click to set a value"), "{s}");
        assert!(s.contains("(dynamic)"));
        assert_eq!(hover_summary(l, "plain"), None);
    }

    #[test]
    fn hover_names_where_each_value_came_from() {
        let r = [
            v("order_id", "42", false, true),
            v("token", "t", false, true),
            v("note", "hi", false, true),
        ];
        let e = [v("base", "https://x", false, true)];
        let from: HashMap<String, RunFrom> = [
            (
                "order_id".to_owned(),
                RunFrom::Step {
                    step: Some(2),
                    request: "Create order".into(),
                },
            ),
            (
                "token".to_owned(),
                RunFrom::Step {
                    step: None,
                    request: "Login".into(),
                },
            ),
            ("note".to_owned(), RunFrom::Typed),
        ]
        .into_iter()
        .collect();
        let l = Layers {
            run: &r,
            run_from: Some(&from),
            environment: Some(&e),
            env_name: Some("staging"),
        };
        let s = hover_summary(l, "{{base}}/{{order_id}}?t={{token}}&n={{note}}").unwrap();
        assert!(
            s.contains("base = https://x  (Environment: staging)"),
            "{s}"
        );
        assert!(
            s.contains("order_id = 42  (From earlier steps: step 2, Create order)"),
            "{s}"
        );
        assert!(s.contains("token = t  (From earlier steps: Login)"), "{s}");
        assert!(
            s.contains("note = hi  (Typed by you (until you close Rigel))"),
            "{s}"
        );
        for banned in ["run value", "session", "runtime", "scope", "global"] {
            assert!(!s.contains(banned), "{banned} in {s}");
        }
        // Each value says how to change it.
        assert!(
            s.contains("(Environment: staging)\n  Click to change"),
            "{s}"
        );
        assert!(
            s.contains("Create order)\n  Click to override for now, or change step 2"),
            "{s}"
        );
        assert!(
            s.contains("Login)\n  Click to override for now, or change Login"),
            "{s}"
        );
        assert!(s.contains("Rigel))\n  Click to change"), "{s}");
        let unset = hover_summary(l, "{{missing}}").unwrap();
        assert_eq!(unset, "missing  Not set. Click to set a value");
        assert_eq!(from["order_id"].short(), "step 2, Create order");
        assert_eq!(from["token"].short(), "Login");
        assert_eq!(RunFrom::Typed.short(), "typed by you");
    }
}
