//! What a collection run would send (for preflight) and which policy files apply.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rigel_model::{Collection, Environment, Folder, Item, ProxyMode, RequestItem};

use crate::eval::RequestFacts;
use crate::model::{Level, Policy, PolicyError};
use crate::reads::ContentRead;

pub(crate) fn substitute(text: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = text.to_owned();
    for _ in 0..5 {
        if !out.contains("{{") {
            break;
        }
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find("{{") {
            next.push_str(&rest[..i]);
            let tail = &rest[i + 2..];
            match tail.find("}}") {
                Some(j) => {
                    let key = tail[..j].trim();
                    match vars.get(key) {
                        Some(v) => next.push_str(v),
                        None => {
                            next.push_str("{{");
                            next.push_str(&tail[..j]);
                            next.push_str("}}");
                        }
                    }
                    rest = &tail[j + 2..];
                }
                None => {
                    next.push_str(&rest[i..]);
                    rest = "";
                }
            }
        }
        next.push_str(rest);
        if next == out {
            break;
        }
        out = next;
    }
    out
}

fn collect<'a>(
    folder: &'a Folder,
    stack: &mut Vec<&'a Folder>,
    out: &mut Vec<(Vec<&'a Folder>, &'a RequestItem)>,
) {
    stack.push(folder);
    for item in &folder.items {
        match item {
            Item::Folder(f) => collect(f, stack, out),
            Item::Request(r) => out.push((stack.clone(), r)),
        }
    }
    stack.pop();
}

/// What a saved request's content says about it only reading, with `vars` substituted
/// (preflight; see [`crate::classify_model_with`]).
pub fn content_of(r: &rigel_model::Request, vars: &BTreeMap<String, String>) -> ContentRead {
    if r.kind != rigel_model::RequestKind::Http && r.kind != rigel_model::RequestKind::Graphql {
        return ContentRead::NotInspected;
    }
    let method = substitute(&r.method, vars);
    let url = substitute(&r.url, vars);
    let headers: Vec<(String, String)> = r
        .headers
        .iter()
        .filter(|h| h.enabled)
        .map(|h| (substitute(&h.key, vars), substitute(&h.value, vars)))
        .collect();
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    crate::reads::classify_model_with(&method, &url, &refs, &r.body, vars)
}

/// What a run of `collection` would send, with `{{variables}}` resolved where the
/// environment and `overrides` define them.
pub fn run_facts(
    collection: &Collection,
    env: Option<&Environment>,
    overrides: &BTreeMap<String, String>,
) -> Vec<RequestFacts> {
    let mut vars = BTreeMap::new();
    if let Some(e) = env {
        for v in e.variables.iter().filter(|v| v.enabled && !v.secret) {
            vars.insert(v.key.clone(), v.value.clone());
        }
    }
    vars.extend(overrides.iter().map(|(k, v)| (k.clone(), v.clone())));
    let collection_proxy = collection
        .meta
        .network
        .as_ref()
        .is_some_and(|n| n.proxy.mode == ProxyMode::Custom);
    let mut items = Vec::new();
    collect(&collection.root, &mut Vec::new(), &mut items);
    items
        .into_iter()
        .map(|(ancestors, item)| {
            let r = &item.request;
            let auth = Collection::effective_auth(&ancestors, r);
            RequestFacts {
                name: item.path.clone(),
                method: r.method.clone(),
                url: substitute(&r.url, &vars),
                timeout_ms: r.settings.timeout_ms,
                verify_tls: r.settings.verify_tls,
                request_proxy: collection_proxy
                    || r.settings
                        .network
                        .as_ref()
                        .is_some_and(|n| n.proxy.mode == ProxyMode::Custom),
                has_auth: !matches!(auth, rigel_model::Auth::None | rigel_model::Auth::Inherit),
                content: content_of(r, &vars),
            }
        })
        .collect()
}

/// One policy file considered by [`load_effective`].
#[derive(Debug, Clone)]
pub struct PolicySource {
    /// File path.
    pub path: PathBuf,
    /// `org` for explicit files, `local` for the collection's own.
    pub level: Level,
    /// Rules the file contributes (0 when it was not applied).
    pub rules: usize,
    /// Whether the file is part of the effective policy.
    pub applied: bool,
    /// Why it was applied or skipped, or the validation error.
    pub note: String,
    /// The file should apply but does not parse or validate.
    pub invalid: bool,
}

/// The effective policy and where each part came from.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// Merged policy (empty when nothing applies).
    pub policy: Policy,
    /// Every file looked at, in merge order.
    pub sources: Vec<PolicySource>,
}

impl Loaded {
    /// `Err` when a policy file that should apply is invalid: a send or run must not go out
    /// without the rules it was meant to follow (RIGEL-AUDIT-007). Use before enforcing;
    /// [`Loaded::sources`] still shows the error for display.
    pub fn require_valid(&self) -> Result<(), String> {
        match self.sources.iter().find(|s| s.invalid) {
            Some(s) => Err(format!(
                "the policy file {} cannot be used ({}); nothing is sent until it is fixed",
                s.path.display(),
                s.note.trim_start_matches("invalid: ")
            )),
            None => Ok(()),
        }
    }
}

/// Load `org_files` (explicit, e.g. `RIGEL_POLICY`) and the collection's own
/// `.rigel/policy.toml`. The collection file is applied only when
/// `trust_collection_file` is set (a trusted collection) and no org policy sets
/// `[discovery] collection_policy = false`; it can only restrict. A broken
/// collection file is reported in `sources` (flagged `invalid`, see
/// [`Loaded::require_valid`]) and not applied; a broken explicit
/// (org) file is an `Err`, so it can never silently open things up.
pub fn load_effective(
    collection_dir: &Path,
    org_files: &[PathBuf],
    trust_collection_file: bool,
) -> Result<Loaded, PolicyError> {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    for f in org_files {
        let p = crate::load_file(f, Level::Org)?;
        sources.push(PolicySource {
            path: f.clone(),
            level: Level::Org,
            rules: p.rules().len(),
            applied: true,
            note: "explicit policy".into(),
            invalid: false,
        });
        parts.push(p);
    }
    let explicit = Policy::merge(parts.clone());
    let discovered = collection_dir.join(".rigel").join("policy.toml");
    if discovered.is_file() {
        let mut src = PolicySource {
            path: discovered.clone(),
            level: Level::Local,
            rules: 0,
            applied: false,
            note: String::new(),
            invalid: false,
        };
        if explicit.collection_policy() == Some(false) {
            src.note = "ignored: an org policy sets collection_policy = false".into();
        } else if !trust_collection_file && explicit.collection_policy() != Some(true) {
            src.note = "ignored: the collection is not trusted".into();
        } else {
            match crate::load_file(&discovered, Level::Local) {
                Ok(p) => {
                    src.rules = p.rules().len();
                    src.applied = true;
                    src.note = "collection policy (can only restrict)".into();
                    parts.push(p);
                }
                Err(e) => {
                    src.note = format!("invalid: {e}");
                    src.invalid = true;
                }
            }
        }
        sources.push(src);
    }
    Ok(Loaded {
        policy: Policy::merge(parts),
        sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::create_dir_all(dir.join(".rigel")).unwrap();
        std::fs::write(dir.join(".rigel/policy.toml"), text).unwrap();
    }

    const DENY: &str = "version = 1\n[[rule]]\nid = \"no-evil\"\ndeny_hosts = [\"evil.com\"]\n";

    #[test]
    fn collection_policy_applies_only_when_trusted() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), DENY);
        let off = load_effective(d.path(), &[], false).unwrap();
        assert!(off.policy.is_empty() && !off.sources[0].applied);
        let on = load_effective(d.path(), &[], true).unwrap();
        assert_eq!(on.policy.rules().len(), 1);
        assert!(on.sources[0].applied);
    }

    #[test]
    fn org_policy_can_forbid_the_collection_file() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), DENY);
        let org = d.path().join("org.toml");
        std::fs::write(
            &org,
            "version = 1\n[discovery]\ncollection_policy = false\n",
        )
        .unwrap();
        let l = load_effective(d.path(), &[org], true).unwrap();
        assert!(!l.sources[1].applied, "{:?}", l.sources);
    }

    #[test]
    fn invalid_collection_policy_is_reported_not_applied() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "version = 1\n[[rule]]\nid = \"x\"\nnope = 1\n");
        let l = load_effective(d.path(), &[], true).unwrap();
        assert!(!l.sources[0].applied);
        assert!(l.sources[0].note.starts_with("invalid"), "{:?}", l.sources);
        // RIGEL-AUDIT-007: enforcing callers refuse instead of sending without the rules.
        assert!(l.sources[0].invalid);
        let e = l.require_valid().unwrap_err();
        assert!(e.contains("cannot be used"), "{e}");
        // An untrusted collection's file is ignored, not invalid.
        let l = load_effective(d.path(), &[], false).unwrap();
        assert!(l.require_valid().is_ok());
        write(d.path(), DENY);
        assert!(
            load_effective(d.path(), &[], true)
                .unwrap()
                .require_valid()
                .is_ok()
        );
    }
}
