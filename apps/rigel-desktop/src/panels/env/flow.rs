//! The missing-value check before a run or a new cross test: a `{{name}}` that a step
//! uses, that no earlier step passes along and that the environment does not define.
//! Message: "`order_id` is used in step 2 but nothing gives it a value".

use std::collections::BTreeSet;

use rigel_model::{Collection, Request, Script};

/// One step of a flow, in run order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlowStep {
    /// The step's name (request name).
    pub name: String,
    /// The `{{names}}` the step uses (before it runs).
    pub uses: BTreeSet<String>,
    /// The names it passes to the next steps (extract rules, saves, scripts setting values).
    pub passes: BTreeSet<String>,
}

/// A name a step uses that nothing gives a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unset {
    /// Variable name.
    pub name: String,
    /// 1-based step that first uses it.
    pub step: usize,
}

impl Unset {
    /// "`order_id` is used in step 2 but nothing gives it a value".
    pub fn message(&self) -> String {
        format!(
            "`{}` is used in step {} but nothing gives it a value",
            self.name, self.step
        )
    }
}

/// Names used in step N that no earlier step passes and that `defined` (the environment,
/// overrides, test data) does not know. One entry per name, at the first step using it.
pub fn unset_values(steps: &[FlowStep], defined: impl Fn(&str) -> bool) -> Vec<Unset> {
    let mut given: BTreeSet<&str> = BTreeSet::new();
    let mut out: Vec<Unset> = Vec::new();
    for (i, st) in steps.iter().enumerate() {
        for name in &st.uses {
            if !given.contains(name.as_str())
                && !defined(name)
                && !out.iter().any(|u| &u.name == name)
            {
                out.push(Unset {
                    name: name.clone(),
                    step: i + 1,
                });
            }
        }
        given.extend(st.passes.iter().map(String::as_str));
    }
    out
}

/// The messages, one line per name (the UI shows one row each, with its buttons).
#[cfg(test)]
pub fn unset_message(unset: &[Unset]) -> String {
    unset
        .iter()
        .map(Unset::message)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Names a script sets (`pm.environment.set("x", …)`, `pm.variables.set`, `pm.globals.set`,
/// `pm.collectionVariables.set`, …): any `.set("name"`.
pub fn script_sets(code: &str, out: &mut BTreeSet<String>) {
    let mut rest = code;
    while let Some(i) = rest.find(".set(") {
        rest = &rest[i + 5..];
        let r = rest.trim_start();
        let Some(q) = r.chars().next().filter(|c| matches!(c, '"' | '\'' | '`')) else {
            continue;
        };
        let body = &r[1..];
        if let Some(end) = body.find(q)
            && end > 0
            && end <= 200
        {
            out.insert(body[..end].to_owned());
        }
    }
}

fn script_code(s: &Option<Script>) -> &str {
    s.as_ref().map(|s| s.code.as_str()).unwrap_or("")
}

/// The `{{names}}` a request uses (URL, headers, body, auth, its scripts).
fn request_uses(r: &Request, out: &mut BTreeSet<String>) {
    // Docs and saved examples are prose and recorded responses: a `{{name}}` written in
    // them is not a value the request needs.
    let mut sent = r.clone();
    sent.docs = None;
    sent.examples.clear();
    if let Ok(text) = toml::to_string(&sent) {
        rigel_model::env::placeholders(&text, out);
    }
}

/// The steps of a run of `collection` (`only`: a folder or request path, as the runner's
/// selection), in run order, with their request paths. Folder auth and scripts count for
/// every request under them; a name a step's own pre-request scripts set is not "used"
/// by it.
pub fn collection_steps(collection: &Collection, only: Option<&str>) -> Vec<(String, FlowStep)> {
    collection
        .flatten()
        .into_iter()
        .filter(|(anc, item)| match only {
            None => true,
            Some(sel) => {
                item.path == sel
                    || item.request.name == sel
                    || anc.iter().skip(1).any(|f| f.path == sel || f.name == sel)
            }
        })
        .map(|(anc, item)| {
            let r = &item.request;
            let mut uses = BTreeSet::new();
            request_uses(r, &mut uses);
            let mut before = BTreeSet::new();
            let mut passes: BTreeSet<String> = r.extract.iter().map(|x| x.name.clone()).collect();
            for f in &anc {
                if let Ok(t) = toml::to_string(&f.auth) {
                    rigel_model::env::placeholders(&t, &mut uses);
                }
                rigel_model::env::placeholders(script_code(&f.scripts.pre_request), &mut uses);
                rigel_model::env::placeholders(script_code(&f.scripts.tests), &mut uses);
                script_sets(script_code(&f.scripts.pre_request), &mut before);
                script_sets(script_code(&f.scripts.tests), &mut passes);
            }
            script_sets(script_code(&r.scripts.pre_request), &mut before);
            script_sets(script_code(&r.scripts.tests), &mut passes);
            uses.retain(|n| !before.contains(n));
            passes.extend(before);
            (
                item.path.clone(),
                FlowStep {
                    name: r.name.clone(),
                    uses,
                    passes,
                },
            )
        })
        .collect()
}

/// The missing-value check before a run: each name with the request path of the step
/// right before the one using it (where an extract rule could pass it; `None` at step 1).
/// The environment, the overrides, run values and test-data columns define names.
pub fn run_unset(
    collection: &Collection,
    opts: &rigel_engine::runner::RunOptions,
) -> Vec<(Unset, Option<String>)> {
    let steps = collection_steps(collection, opts.only.as_deref());
    let env = opts.environment.as_ref();
    let defined = |k: &str| {
        env.is_some_and(|e| e.variables.iter().any(|v| v.enabled && v.key == k))
            || opts.environment_overrides.contains_key(k)
            || opts.run_values.contains_key(k)
            || opts.data.iter().any(|row| row.contains_key(k))
    };
    let paths: Vec<String> = steps.iter().map(|(p, _)| p.clone()).collect();
    let flow: Vec<FlowStep> = steps.into_iter().map(|(_, s)| s).collect();
    unset_values(&flow, defined)
        .into_iter()
        .map(|u| {
            let before = u.step.checked_sub(2).and_then(|i| paths.get(i)).cloned();
            (u, before)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{Extract, ExtractFrom};

    fn step(name: &str, uses: &[&str], passes: &[&str]) -> FlowStep {
        FlowStep {
            name: name.into(),
            uses: uses.iter().map(|s| s.to_string()).collect(),
            passes: passes.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn names_nothing_gives_a_value_are_reported_once_at_first_use() {
        let steps = [
            step("Login", &["base_url", "user"], &["token"]),
            step("Create order", &["base_url", "token", "order_id"], &[]),
            step("Order row", &["order_id", "token", "total"], &["total"]),
        ];
        let env = ["base_url"];
        let unset = unset_values(&steps, |n| env.contains(&n));
        assert_eq!(
            unset_message(&unset),
            "`user` is used in step 1 but nothing gives it a value\n\
             `order_id` is used in step 2 but nothing gives it a value\n\
             `total` is used in step 3 but nothing gives it a value"
        );
        // Step 2 passing `order_id` (and the environment defining `user`) fixes those two.
        let steps = [
            step("Login", &["base_url", "user"], &["token"]),
            step("Create order", &["base_url", "token"], &["order_id"]),
            step("Order row", &["order_id", "token"], &[]),
        ];
        let env = ["base_url", "user"];
        assert!(unset_values(&steps, |n| env.contains(&n)).is_empty());
    }

    #[test]
    fn a_name_written_in_docs_is_not_a_use() {
        let mut login = Request::new("Login", "POST", "{{base_url}}/login");
        login.docs = Some("Then request 07 uses Bearer {{token}}.".into());
        login.scripts.tests = Some(Script {
            code: "pm.environment.set(\"token\", 1);".into(),
            lang: Default::default(),
        });
        let mut col = crate::panels::traffic::demo::collection();
        col.root.items = vec![rigel_model::Item::Request(rigel_model::RequestItem {
            path: "login.toml".into(),
            request: login,
        })];
        let steps = collection_steps(&col, None);
        assert!(steps[0].1.uses.contains("base_url"));
        assert!(!steps[0].1.uses.contains("token"));
    }

    #[test]
    fn a_step_cannot_use_what_it_passes_itself() {
        let steps = [step("Create order", &["order_id"], &["order_id"])];
        let unset = unset_values(&steps, |_| false);
        assert_eq!(
            unset[0].message(),
            "`order_id` is used in step 1 but nothing gives it a value"
        );
    }

    #[test]
    fn scripts_and_extract_rules_pass_values_in_a_collection() {
        let mut login = Request::new("Login", "POST", "{{base_url}}/login");
        login.scripts.tests = Some(Script {
            code: "pm.environment.set('token', pm.response.json().t);\n\
                   pm.variables.set(\"sid\", 1)"
                .into(),
            lang: Default::default(),
        });
        let mut create = Request::new("Create", "POST", "{{base_url}}/orders?t={{token}}");
        create.extract.push(Extract {
            name: "order_id".into(),
            from: ExtractFrom::Json,
            path: "id".into(),
        });
        create.scripts.pre_request = Some(Script {
            code: "pm.variables.set('nonce', 'x')".into(),
            lang: Default::default(),
        });
        create
            .headers
            .push(rigel_model::KeyValue::new("N", "{{nonce}}"));
        let get = Request::new(
            "Get",
            "GET",
            "{{base_url}}/orders/{{order_id}}/{{sid}}/{{x}}",
        );
        let mut col = crate::panels::traffic::demo::collection();
        col.root.items = [login, create, get]
            .into_iter()
            .enumerate()
            .map(|(i, request)| {
                rigel_model::Item::Request(rigel_model::RequestItem {
                    path: format!("{i}.toml"),
                    request,
                })
            })
            .collect();
        let opts = rigel_engine::runner::RunOptions {
            environment_overrides: [("base_url".to_owned(), "http://x".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let run = run_unset(&col, &opts);
        assert_eq!(run.len(), 1);
        assert_eq!(run[0].0.name, "x");
        assert_eq!(
            run[0].1.as_deref(),
            Some("1.toml"),
            "the step before step 3"
        );
        let steps = collection_steps(&col, None);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1].0, "1.toml");
        let flow: Vec<FlowStep> = steps.into_iter().map(|(_, s)| s).collect();
        let unset = unset_values(&flow, |n| n == "base_url");
        assert_eq!(
            unset_message(&unset),
            "`x` is used in step 3 but nothing gives it a value"
        );
    }
}
