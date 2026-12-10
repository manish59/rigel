//! The environment editor's model (ADR 0030): one grid of keys × environments, keys kept
//! in step across environments, duplicate modes, missing values. No UI; the view in
//! `view.rs` renders it.

use std::collections::BTreeSet;

use rigel_model::env::{self as envops, CopyMode};
use rigel_model::{Environment, Variable};

use super::ops;

/// The environment to select: `chosen` when it exists, else `local`, else the first that
/// is not production, else the first. `None` only when there is no environment.
pub fn pick_selected(envs: &[Environment], chosen: Option<&str>) -> Option<usize> {
    if envs.is_empty() {
        return None;
    }
    chosen
        .and_then(|c| envs.iter().position(|e| e.name == c))
        .or_else(|| {
            envs.iter()
                .position(|e| e.name == rigel_model::project::DEFAULT_ENVIRONMENT)
        })
        .or_else(|| envs.iter().position(|e| !envops::is_production_env(e)))
        .or(Some(0))
}

/// True when a new environment named `name` should start marked as production
/// (`prod`, `production`, `live`, …).
pub fn looks_production(name: &str) -> bool {
    let n = name.to_lowercase();
    envops::is_production(name, false)
        || n.split(|c: char| !c.is_alphanumeric()).any(|w| w == "live")
}

/// Every key of every environment, in order of first appearance.
pub fn keys(envs: &[Environment]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for e in envs {
        for v in &e.variables {
            if seen.insert(v.key.as_str()) {
                out.push(v.key.clone());
            }
        }
    }
    out
}

/// The properties of a key shared by every environment: the first definition's choices
/// and note, secret when any environment marks it secret.
pub fn key_props(envs: &[Environment], key: &str) -> Variable {
    let mut out = Variable {
        key: key.to_owned(),
        enabled: true,
        ..Default::default()
    };
    let mut first = true;
    for v in envs
        .iter()
        .flat_map(|e| &e.variables)
        .filter(|v| v.key == key)
    {
        if first {
            out.choices = v.choices.clone();
            out.multi = v.multi;
            out.description = v.description.clone();
            out.enabled = v.enabled;
            first = false;
        }
        out.secret |= v.secret;
    }
    out
}

/// Add `key` (empty) to every environment. Refused when the name is not usable or exists.
pub fn add_key(envs: &mut [Environment], key: &str, secret: bool) -> Result<(), String> {
    let key = key.trim();
    if envs
        .iter()
        .any(|e| e.variables.iter().any(|v| v.key == key))
    {
        return Err(format!("`{key}` already exists"));
    }
    if envs.is_empty() {
        return Err("Add an environment first".into());
    }
    envops::add_key_everywhere(envs, key, secret)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Rename `old` to `new` in every environment.
pub fn rename_key(envs: &mut [Environment], old: &str, new: &str) -> Result<(), String> {
    envops::rename_key_everywhere(envs, old, new.trim())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Remove `key` from every environment.
pub fn delete_key(envs: &mut [Environment], key: &str) {
    envops::delete_key_everywhere(envs, key);
}

/// Give every environment the keys it lacks (empty), keeping the order of [`keys`].
pub fn sync_keys(envs: &mut [Environment]) {
    let all = keys(envs);
    for k in &all {
        let props = key_props(envs, k);
        for e in envs.iter_mut() {
            if !e.variables.iter().any(|v| v.key == *k) {
                e.variables.push(Variable {
                    key: k.clone(),
                    secret: props.secret,
                    choices: props.choices.clone(),
                    multi: props.multi,
                    enabled: true,
                    ..Default::default()
                });
            }
        }
    }
}

/// What the Duplicate dialog asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicatePlan {
    /// Index of the environment copied.
    pub source: usize,
    /// New name.
    pub name: String,
    /// Keys only (default), keys and values, or empty.
    pub mode: CopyMode,
    /// Mark the copy as production (a red colour).
    pub production: bool,
}

/// Add the copy described by `plan`. Secret values and the production marker are never
/// copied (`rigel_model::env::copy_environment`); `plan.production` marks it again.
/// Returns the new environment's index.
pub fn duplicate(envs: &mut Vec<Environment>, plan: &DuplicatePlan) -> Result<usize, String> {
    let src = envs
        .get(plan.source)
        .ok_or_else(|| "No environment to copy".to_owned())?;
    let names: Vec<&str> = envs.iter().map(|e| e.name.as_str()).collect();
    let name = ops::check_name(&names, None, &plan.name)?;
    let mut copy = envops::copy_environment(src, &name, plan.mode);
    if plan.production {
        copy.color = Some("red".into());
    }
    envs.push(copy);
    Ok(envs.len() - 1)
}

/// The hint shown in an empty cell of an environment copied with *keys only*: the source's
/// value, never for a secret. Hints are only shown, never sent.
pub fn hint(source: Option<&Environment>, key: &str) -> Option<String> {
    source?
        .variables
        .iter()
        .find(|v| v.key == key && !v.secret && !v.value.is_empty())
        .map(|v| v.value.clone())
}

/// The names `used` that environment `env` (personal values applied) gives no value.
pub fn missing(env: &Environment, used: &BTreeSet<String>) -> Vec<String> {
    envops::missing_values(env, used)
}

/// The names in `used` that `env` lists but leaves empty (its red cells), minus those
/// `given` gives a value some other way (run values, overrides). Names the environment
/// does not list at all are the unset-variable check's (`send_gate`), not this prompt's.
pub fn empty_values(
    env: &Environment,
    used: &BTreeSet<String>,
    given: impl Fn(&str) -> bool,
) -> Vec<String> {
    missing(env, used)
        .into_iter()
        .filter(|k| env.variables.iter().any(|v| v.key == *k && v.enabled))
        .filter(|k| !given(k))
        .collect()
}

/// The sentence of the missing-values prompt (`verb`: "send", "run").
pub fn missing_message(env: &str, names: &[String], verb: &str) -> String {
    let list: Vec<String> = names.iter().take(6).map(|n| format!("`{n}`")).collect();
    let more = names.len().saturating_sub(6);
    format!(
        "{env} is missing {}{}. Fill them or {verb} anyway?",
        list.join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(k: &str, v: &str, secret: bool) -> Variable {
        Variable {
            key: k.into(),
            value: v.into(),
            secret,
            enabled: true,
            ..Default::default()
        }
    }

    fn env(name: &str, vars: Vec<Variable>) -> Environment {
        Environment {
            name: name.into(),
            color: None,
            variables: vars,
            hosts: Default::default(),
        }
    }

    #[test]
    fn selection_prefers_saved_then_local_then_not_production() {
        let envs = vec![
            env("prod", vec![]),
            env("staging", vec![]),
            env("local", vec![]),
        ];
        assert_eq!(pick_selected(&envs, Some("staging")), Some(1));
        assert_eq!(pick_selected(&envs, Some("gone")), Some(2));
        let envs = vec![env("prod", vec![]), env("qa", vec![])];
        assert_eq!(pick_selected(&envs, None), Some(1));
        assert_eq!(pick_selected(&[env("prod", vec![])], None), Some(0));
        assert_eq!(pick_selected(&[], None), None);
    }

    #[test]
    fn production_names() {
        assert!(looks_production("prod"));
        assert!(looks_production("Production"));
        assert!(looks_production("live"));
        assert!(looks_production("eu-live"));
        assert!(!looks_production("preprod"));
        assert!(!looks_production("delivery"));
        assert!(!looks_production("staging"));
    }

    #[test]
    fn keys_are_kept_in_step() {
        let mut envs = vec![
            env("dev", vec![var("base", "d", false)]),
            env(
                "prod",
                vec![var("base", "p", false), var("token", "", true)],
            ),
        ];
        assert_eq!(keys(&envs), ["base", "token"]);
        add_key(&mut envs, "user", false).unwrap();
        assert!(
            envs.iter()
                .all(|e| e.variables.iter().any(|v| v.key == "user"))
        );
        assert!(add_key(&mut envs, "user", false).is_err());
        assert!(add_key(&mut envs, "bad}", false).is_err());
        rename_key(&mut envs, "base", "base_url").unwrap();
        assert_eq!(keys(&envs), ["base_url", "user", "token"]);
        assert!(rename_key(&mut envs, "user", "token").is_err());
        delete_key(&mut envs, "user");
        assert_eq!(keys(&envs), ["base_url", "token"]);
        sync_keys(&mut envs);
        let dev_token = envs[0].variables.iter().find(|v| v.key == "token").unwrap();
        assert!(dev_token.secret && dev_token.value.is_empty());
        assert!(key_props(&envs, "token").secret);
    }

    #[test]
    fn duplicate_modes_never_copy_secrets_or_production() {
        let mut prod = env(
            "prod",
            vec![
                var("base", "https://api", false),
                var("token", "s3cret", true),
            ],
        );
        prod.color = Some("red".into());
        let mut envs = vec![prod];
        let keys_only = duplicate(
            &mut envs,
            &DuplicatePlan {
                source: 0,
                name: "qa".into(),
                mode: CopyMode::KeysOnly,
                production: false,
            },
        )
        .unwrap();
        let qa = &envs[keys_only];
        assert_eq!(qa.color, None);
        assert!(qa.variables.iter().all(|v| v.value.is_empty()));
        assert_eq!(hint(envs.first(), "base").as_deref(), Some("https://api"));
        assert_eq!(
            hint(envs.first(), "token"),
            None,
            "secrets are never hinted"
        );
        let with = duplicate(
            &mut envs,
            &DuplicatePlan {
                source: 0,
                name: "prod-eu".into(),
                mode: CopyMode::WithValues,
                production: true,
            },
        )
        .unwrap();
        let eu = &envs[with];
        assert_eq!(eu.color.as_deref(), Some("red"));
        assert_eq!(eu.variables[0].value, "https://api");
        assert!(eu.variables[1].value.is_empty(), "secret value copied");
        let empty = duplicate(
            &mut envs,
            &DuplicatePlan {
                source: 0,
                name: "blank".into(),
                mode: CopyMode::Empty,
                production: false,
            },
        )
        .unwrap();
        assert!(envs[empty].variables.is_empty());
        let clash = DuplicatePlan {
            source: 0,
            name: "QA".into(),
            mode: CopyMode::Empty,
            production: false,
        };
        assert!(duplicate(&mut envs, &clash).is_err());
    }

    #[test]
    fn missing_values_and_message() {
        let e = env(
            "prod",
            vec![var("base", "x", false), var("user", "", false)],
        );
        let used: BTreeSet<String> = ["base", "user", "password"]
            .into_iter()
            .map(String::from)
            .collect();
        let m = missing(&e, &used);
        assert_eq!(m, ["password", "user"]);
        // Only the listed-but-empty ones ask; a run value counts as a value.
        assert_eq!(empty_values(&e, &used, |_| false), ["user"]);
        assert!(empty_values(&e, &used, |k| k == "user").is_empty());
        let msg = missing_message("prod", &m, "run");
        assert_eq!(
            msg,
            "prod is missing `password`, `user`. Fill them or run anyway?"
        );
    }
}
