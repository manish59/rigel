//! `{{variable}}` spans, resolution with scope, and autocomplete.

use std::collections::{HashMap, HashSet};

use rigel_engine::interpolate;
use rigel_engine::vars::dynamic_var;
use rigel_model::Variable;
use rigel_script::VariableScopes;
use serde::{Deserialize, Serialize};

/// What secret values display as.
pub const MASK: &str = "••••••";

/// Names of the dynamic (`{{$name}}`) variables the engine understands.
pub const DYNAMIC_VARS: &[&str] = &[
    "guid",
    "randomUUID",
    "timestamp",
    "isoTimestamp",
    "randomInt",
    "randomBoolean",
    "randomAlphaNumeric",
];

/// Where a variable value comes from. Order is the engine's precedence,
/// highest first (`Dynamic` is looked up first, by its `$` prefix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VarScope {
    /// Set by a script for this run.
    Local,
    /// Current data-file row (runner iterations).
    Data,
    /// Active environment.
    Environment,
    /// Collection variables.
    Collection,
    /// Global variables.
    Global,
    /// `$guid`, `$timestamp`, ...
    Dynamic,
}

const PRECEDENCE: [VarScope; 5] = [
    VarScope::Local,
    VarScope::Data,
    VarScope::Environment,
    VarScope::Collection,
    VarScope::Global,
];

/// A `{{name}}` occurrence in a text field. Offsets are byte offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarSpan {
    /// Start of `{{`.
    pub start: usize,
    /// End after `}}`.
    pub end: usize,
    /// Variable name, trimmed.
    pub name: String,
}

/// Find every `{{name}}` span, using exactly the engine's parsing rules.
pub fn find_spans(text: &str) -> Vec<VarSpan> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("{{") {
        let start = pos + rel;
        let after = start + 2;
        let Some(end_rel) = text[after..].find("}}") else {
            break;
        };
        let raw = &text[after..after + end_rel];
        let name = raw.trim();
        if name.is_empty() || name.contains("{{") || name.contains('}') {
            // The first `{{` was literal; retry just after it.
            pos = after;
            continue;
        }
        let end = after + end_rel + 2;
        out.push(VarSpan {
            start,
            end,
            name: name.to_owned(),
        });
        pos = end;
    }
    out
}

/// The result of resolving one span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVar {
    /// The span in the text.
    pub span: VarSpan,
    /// Scope that supplied the value; `None` if unresolved.
    pub scope: Option<VarScope>,
    /// Fully interpolated value, or [`MASK`] for secrets. `None` if unresolved.
    pub value: Option<String>,
    /// True if the value is a secret (and so masked).
    pub secret: bool,
}

impl ResolvedVar {
    /// True when no scope defines the variable.
    pub fn is_unresolved(&self) -> bool {
        self.scope.is_none()
    }
}

/// An autocomplete suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Name to insert (includes `$` for dynamic variables).
    pub name: String,
    /// Scope that wins for this name.
    pub scope: VarScope,
    /// Masked/interpolated preview of the value.
    pub preview: String,
}

/// Variables visible to a request: engine scopes plus secret flags.
#[derive(Debug, Clone, Default)]
pub struct VarContext {
    scopes: VariableScopes,
    secrets: HashSet<(VarScope, String)>,
}

impl VarContext {
    /// Wrap engine scopes (no secrets).
    pub fn new(scopes: VariableScopes) -> Self {
        Self {
            scopes,
            secrets: HashSet::new(),
        }
    }

    /// The underlying scopes, for handing to the engine.
    pub fn scopes(&self) -> &VariableScopes {
        &self.scopes
    }

    /// Mark `key` in `scope` as secret.
    pub fn mark_secret(&mut self, scope: VarScope, key: &str) {
        self.secrets.insert((scope, key.to_owned()));
    }

    /// Load enabled model variables into `scope`, tracking secrets.
    pub fn add_variables(&mut self, scope: VarScope, vars: &[Variable]) {
        for v in vars.iter().filter(|v| v.enabled) {
            let Some(map) = self.map_mut(scope) else {
                return;
            };
            map.insert(v.key.clone(), v.value.clone());
            if v.secret {
                self.secrets.insert((scope, v.key.clone()));
            }
        }
    }

    fn map_mut(&mut self, scope: VarScope) -> Option<&mut rigel_script::VarMap> {
        Some(match scope {
            VarScope::Local => &mut self.scopes.local,
            VarScope::Data => &mut self.scopes.data,
            VarScope::Environment => &mut self.scopes.environment,
            VarScope::Collection => &mut self.scopes.collection,
            VarScope::Global => &mut self.scopes.globals,
            VarScope::Dynamic => return None,
        })
    }

    fn map(&self, scope: VarScope) -> Option<&rigel_script::VarMap> {
        Some(match scope {
            VarScope::Local => &self.scopes.local,
            VarScope::Data => &self.scopes.data,
            VarScope::Environment => &self.scopes.environment,
            VarScope::Collection => &self.scopes.collection,
            VarScope::Global => &self.scopes.globals,
            VarScope::Dynamic => return None,
        })
    }

    /// Resolve one name to its winning scope and value (the engine's precedence).
    pub fn resolve_name(&self, name: &str) -> Option<(VarScope, &str)> {
        PRECEDENCE.iter().find_map(|s| {
            self.map(*s)
                .and_then(|m| m.get(name))
                .map(|v| (*s, v.as_str()))
        })
    }

    /// True if the winning definition of `name` is a secret.
    pub fn is_secret(&self, name: &str) -> bool {
        self.resolve_name(name)
            .is_some_and(|(s, _)| self.secrets.contains(&(s, name.to_owned())))
    }

    /// Resolve every `{{var}}` span in `text`.
    pub fn resolve_spans(&self, text: &str) -> Vec<ResolvedVar> {
        find_spans(text)
            .into_iter()
            .map(|span| self.resolve_span(span))
            .collect()
    }

    fn resolve_span(&self, span: VarSpan) -> ResolvedVar {
        if let Some(dynamic) = span.name.strip_prefix('$') {
            return match dynamic_var(dynamic) {
                Some(v) => ResolvedVar {
                    span,
                    scope: Some(VarScope::Dynamic),
                    value: Some(v),
                    secret: false,
                },
                None => ResolvedVar {
                    span,
                    scope: None,
                    value: None,
                    secret: false,
                },
            };
        }
        match self.resolve_name(&span.name) {
            Some((scope, raw)) => {
                let secret = self.secrets.contains(&(scope, span.name.clone()));
                let value = if secret {
                    MASK.to_owned()
                } else {
                    // Nested references resolve too; secrets inside stay literal
                    // in the preview only if the outer value is not secret.
                    self.interpolate_masked(raw)
                };
                ResolvedVar {
                    span,
                    scope: Some(scope),
                    value: Some(value),
                    secret,
                }
            }
            None => ResolvedVar {
                span,
                scope: None,
                value: None,
                secret: false,
            },
        }
    }

    /// Interpolate `text`, replacing secret variables with [`MASK`]
    /// so previews never reveal them.
    pub fn interpolate_masked(&self, text: &str) -> String {
        if self.secrets.is_empty() {
            return interpolate(text, &self.scopes);
        }
        // Hide secrets by shadowing them in a local copy of the scopes.
        let mut shadow = self.scopes.clone();
        let mut by_name: HashMap<&str, ()> = HashMap::new();
        for (_, name) in &self.secrets {
            by_name.insert(name.as_str(), ());
        }
        for name in by_name.keys() {
            if self.is_secret(name) {
                shadow.local.insert((*name).to_owned(), MASK.to_owned());
            }
        }
        interpolate(text, &shadow)
    }

    /// Unresolved spans in `text` (for red underlines).
    pub fn unresolved(&self, text: &str) -> Vec<VarSpan> {
        self.resolve_spans(text)
            .into_iter()
            .filter(ResolvedVar::is_unresolved)
            .map(|r| r.span)
            .collect()
    }

    /// Candidates for a prefix (without braces). Prefix `$...` lists dynamic
    /// variables. Prefix matches rank before substring matches; shorter first.
    pub fn complete(&self, prefix: &str) -> Vec<Candidate> {
        let p = prefix.trim().to_ascii_lowercase();
        let mut names: Vec<(String, VarScope, String)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for scope in PRECEDENCE {
            if let Some(m) = self.map(scope) {
                for (k, v) in m {
                    if seen.insert(k.as_str()) {
                        let preview = if self.secrets.contains(&(scope, k.clone())) {
                            MASK.to_owned()
                        } else {
                            self.interpolate_masked(v)
                        };
                        names.push((k.clone(), scope, preview));
                    }
                }
            }
        }
        if p.is_empty() || p.starts_with('$') {
            for d in DYNAMIC_VARS {
                let preview = dynamic_var(d).unwrap_or_default();
                names.push((format!("${d}"), VarScope::Dynamic, preview));
            }
        }
        let mut scored: Vec<(u8, usize, Candidate)> = names
            .into_iter()
            .filter_map(|(name, scope, preview)| {
                let lower = name.to_ascii_lowercase();
                let rank = if lower.starts_with(&p) {
                    0
                } else if lower.contains(&p) {
                    1
                } else {
                    return None;
                };
                Some((
                    rank,
                    name.len(),
                    Candidate {
                        name,
                        scope,
                        preview,
                    },
                ))
            })
            .collect();
        scored.sort_by(|a, b| (a.0, a.1, &a.2.name).cmp(&(b.0, b.1, &b.2.name)));
        scored.into_iter().map(|(_, _, c)| c).collect()
    }
}

/// If the cursor is inside an unclosed `{{`, return the byte offset just after
/// the `{{` and the prefix typed so far.
pub fn completion_prefix(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let open = before.rfind("{{")?;
    let typed = &before[open + 2..];
    if typed.contains('}') || typed.contains('{') {
        return None;
    }
    Some((open + 2, typed.trim_start()))
}
