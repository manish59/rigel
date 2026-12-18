//! `verify_change`: map changed repository paths or keywords to impacted collection items,
//! run only the matched checks through Rigel's full policy/write-approval/governance path,
//! and optionally run `prove` on the matched folders.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use rigel_engine::Trust;
use rigel_model::{Collection, Folder, Item, RequestItem, RequestKind};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{Peer, RoleServer, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Call, ExecExtra, ProveArgs, RigelMcp, RunCollectionArgs, authoring, env_for, project_redactor,
    run_view,
};

/// Arguments for `verify_change`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct VerifyChangeArgs {
    /// Changed repository file paths or endpoint/table/topic keywords, e.g.
    /// `["src/routes/orders.rs", "orders_created"]`.
    pub paths: Vec<String>,
    /// Environment name (default: the project's selected one).
    pub env: Option<String>,
    /// Collection name or path (optional when only one is served).
    pub collection: Option<String>,
    /// Also run `prove` (fault/mutation check) on each matched folder when trusted and
    /// non-production (default false).
    #[serde(default)]
    pub prove: bool,
}

/// Generic path, framework and file-extension tokens that should not match unrelated items.
const STOP_WORDS: &[&str] = &[
    "api",
    "app",
    "apps",
    "base",
    "bin",
    "build",
    "cmd",
    "com",
    "common",
    "component",
    "components",
    "config",
    "controller",
    "controllers",
    "core",
    "cpp",
    "crates",
    "dist",
    "entities",
    "entity",
    "fixture",
    "fixtures",
    "graphql",
    "grpc",
    "handler",
    "handlers",
    "helper",
    "helpers",
    "hpp",
    "http",
    "https",
    "index",
    "init",
    "internal",
    "java",
    "json",
    "jsx",
    "lib",
    "local",
    "localhost",
    "main",
    "migration",
    "migrations",
    "mock",
    "mocks",
    "mod",
    "model",
    "models",
    "module",
    "modules",
    "net",
    "org",
    "out",
    "package",
    "packages",
    "php",
    "pkg",
    "proto",
    "req",
    "rest",
    "route",
    "router",
    "routes",
    "schema",
    "schemas",
    "service",
    "services",
    "settings",
    "shared",
    "spec",
    "specs",
    "sql",
    "src",
    "target",
    "test",
    "tests",
    "toml",
    "tsx",
    "txt",
    "types",
    "util",
    "utils",
    "view",
    "views",
    "www",
    "yaml",
    "yml",
];

fn is_stop_word(token: &str) -> bool {
    STOP_WORDS.binary_search(&token).is_ok()
}

/// Strip `{{...}}` variable placeholders before tokenizing URLs, SQL or topics so
/// `{{base_url}}` does not introduce spurious tokens like `base` or `url`.
fn strip_templates(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        out.push(' ');
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Split an identifier on CamelCase boundaries (`OrderItems` -> `["order", "items"]`,
/// `HTTPClient` -> `["http", "client"]`).
fn split_camel(piece: &str, out: &mut Vec<String>) {
    let chars: Vec<char> = piece.chars().collect();
    if chars.is_empty() {
        return;
    }
    let mut start = 0;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let curr = chars[i];
        let next = chars.get(i + 1).copied();
        let boundary = (prev.is_lowercase() && curr.is_uppercase())
            || (prev.is_ascii_digit() && curr.is_alphabetic())
            || (prev.is_alphabetic() && curr.is_ascii_digit())
            || (prev.is_uppercase() && curr.is_uppercase() && next.is_some_and(char::is_lowercase));
        if boundary {
            let part: String = chars[start..i].iter().collect();
            if !part.is_empty() {
                out.push(part.to_ascii_lowercase());
            }
            start = i;
        }
    }
    let tail: String = chars[start..].iter().collect();
    if !tail.is_empty() {
        out.push(tail.to_ascii_lowercase());
    }
}

/// Tokenize a string into lowercased alphanumeric tokens (splitting punctuation and CamelCase).
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        split_camel(raw, &mut out);
    }
    out
}

/// Extract meaningful search keywords from user-supplied changed paths or keywords.
fn extract_keywords(paths: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in paths {
        let cleaned = strip_templates(p.trim());
        for tok in tokenize(&cleaned) {
            if tok.len() < 3 || is_stop_word(&tok) {
                continue;
            }
            if seen.insert(tok.clone()) {
                out.push(tok);
            }
        }
    }
    out
}

fn singular(s: &str) -> Option<&str> {
    (s.len() >= 4 && !s.ends_with("ss"))
        .then(|| s.strip_suffix('s'))
        .flatten()
}

/// True when two lowercased tokens match directly or by simple singular/plural (`order`/`orders`).
fn tokens_match(a: &str, b: &str) -> bool {
    a == b || singular(a) == Some(b) || singular(b) == Some(a)
}

/// Collect the searchable tokens and exact identifiers of a saved item.
fn item_search_data(anc: &[&Folder], item: &RequestItem) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut exact = BTreeSet::new();
    let mut tokens = BTreeSet::new();

    let mut add_text = |text: &str| {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            exact.insert(trimmed.to_ascii_lowercase());
        }
        let cleaned = strip_templates(trimmed);
        for tok in tokenize(&cleaned) {
            if tok.len() >= 2 {
                tokens.insert(tok);
            }
        }
    };

    add_text(&item.path);
    add_text(&item.request.name);
    for f in anc.iter().skip(1) {
        add_text(&f.path);
        add_text(&f.name);
    }
    add_text(&item.request.url);
    if let Some(db) = &item.request.db {
        add_text(&db.sql);
        add_text(&db.connection);
    }
    if let Some(k) = &item.request.kafka {
        add_text(&k.topic);
        add_text(&k.connection);
        add_text(&k.profile);
    }
    if let Some(m) = &item.request.message {
        add_text(&m.source);
        add_text(&m.connection);
        add_text(&m.profile);
    }
    if let Some(g) = &item.request.grpc {
        add_text(&g.service);
        add_text(&g.method);
        add_text(&g.target);
    }
    if let Some(ws) = &item.request.websocket {
        add_text(&ws.url);
    }

    (exact, tokens)
}

#[derive(Debug, Clone)]
struct MatchedItem {
    path: String,
    name: String,
    folder: Option<String>,
    matched_by: Vec<String>,
}

/// Match `paths` against all runnable items in `collection`.
fn match_collection(collection: &Collection, paths: &[String]) -> (Vec<String>, Vec<MatchedItem>) {
    let keywords = extract_keywords(paths);
    let normalized_raw: Vec<(String, String)> = paths
        .iter()
        .map(|p| {
            let trimmed = p.trim();
            let norm = trimmed
                .replace('\\', "/")
                .trim_matches('/')
                .to_ascii_lowercase();
            (trimmed.to_owned(), norm)
        })
        .filter(|(_, n)| !n.is_empty())
        .collect();

    let mut matched = Vec::new();
    for (anc, item) in collection.flatten() {
        if item.request.kind == RequestKind::Manual {
            continue;
        }
        let (exact, tokens) = item_search_data(&anc, item);
        let mut reasons = BTreeSet::new();

        for (raw, norm) in &normalized_raw {
            if exact.contains(norm) {
                reasons.insert(raw.clone());
            }
        }
        for kw in &keywords {
            if tokens.iter().any(|t| tokens_match(kw, t)) {
                reasons.insert(kw.clone());
            }
        }

        if !reasons.is_empty() {
            let folder = anc
                .last()
                .filter(|f| !f.path.is_empty())
                .map(|f| f.path.clone());
            matched.push(MatchedItem {
                path: item.path.clone(),
                name: item.request.name.clone(),
                folder,
                matched_by: reasons.into_iter().collect(),
            });
        }
    }

    (keywords, matched)
}

/// Clone `folder`, retaining only requests whose `path` is in `keep` (and non-empty sub-folders).
fn filter_folder(folder: &Folder, keep: &BTreeSet<String>) -> Folder {
    let mut items = Vec::new();
    for item in &folder.items {
        match item {
            Item::Request(r) if keep.contains(&r.path) => items.push(Item::Request(r.clone())),
            Item::Folder(f) => {
                let sub = filter_folder(f, keep);
                if !sub.items.is_empty() {
                    items.push(Item::Folder(sub));
                }
            }
            _ => {}
        }
    }
    Folder {
        name: folder.name.clone(),
        seq: folder.seq,
        path: folder.path.clone(),
        auth: folder.auth.clone(),
        scripts: folder.scripts.clone(),
        items,
    }
}

fn filter_collection(c: &Collection, keep: &BTreeSet<String>) -> Collection {
    Collection {
        meta: c.meta.clone(),
        root: filter_folder(&c.root, keep),
        environments: c.environments.clone(),
    }
}

/// Compact summary of available folders and runnable requests when nothing matches.
fn available_summary(c: &Collection) -> (Vec<String>, Vec<Value>) {
    let mut folders = BTreeSet::new();
    let mut requests = Vec::new();
    for (anc, item) in c.flatten() {
        if item.request.kind == RequestKind::Manual {
            continue;
        }
        for f in anc.iter().skip(1) {
            if !f.path.is_empty() {
                folders.insert(f.path.clone());
            }
        }
        if requests.len() < 100 {
            requests.push(json!({
                "path": item.path,
                "name": item.request.name,
                "method": item.request.method,
                "kind": item.request.kind.as_str(),
            }));
        }
    }
    (folders.into_iter().take(50).collect(), requests)
}

#[tool_router(router = verify_change_router, vis = "pub(super)")]
impl RigelMcp {
    /// Map changed paths/keywords to impacted checks and run them.
    #[tool(
        description = "Map changed repo paths or endpoint/table/topic keywords (`paths`) to impacted folders/items and run them through the same policy, write-approval and governance guards as `run` (whole matched folders run so multi-step `save` chains stay intact). Returns available folders/requests without running if nothing matches. With `prove = true` (trusted, non-prod), also fault-tests matched folders."
    )]
    async fn verify_change(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<VerifyChangeArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("verify_change");
        call.env = a.env.clone();
        call.request = Some(a.paths.join(", "));
        let r = self.do_verify_change(&peer, &mut call, a).await;
        self.finish(&peer, started, call, r).await
    }
}

impl RigelMcp {
    async fn do_verify_change(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: VerifyChangeArgs,
    ) -> Result<Value, String> {
        let paths: Vec<String> = a
            .paths
            .iter()
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        if paths.is_empty() {
            return Err(
                "`paths` must contain at least one changed file path or endpoint/table/topic keyword"
                    .into(),
            );
        }

        let root = self.resolve_root(a.collection.as_deref())?;
        let c = self.load(&root).await?;
        let (keywords, matched) = match_collection(&c, &paths);

        if matched.is_empty() {
            let project = authoring::project_root(&root);
            call.redactor = tokio::task::spawn_blocking(move || project_redactor(&project))
                .await
                .map_err(|e| e.to_string())?;
            let (available_folders, available_requests) = available_summary(&c);
            return Ok(json!({
                "matched": false,
                "paths": paths,
                "keywords": keywords,
                "matched_items": [],
                "matched_folders": [],
                "available_folders": available_folders,
                "available_requests": available_requests,
                "note": "No saved requests matched the given paths/keywords; nothing was run. Pass a more specific keyword or call `run` on one of the available folders or requests.",
            }));
        }

        let matched_folders_set: BTreeSet<String> =
            matched.iter().filter_map(|m| m.folder.clone()).collect();
        let matched_folders: Vec<String> = matched_folders_set.iter().cloned().collect();
        // Expand folder matches to the whole folder so cross-service `save` chains (step 1
        // saving a value step 2 reads) stay intact and `run` matches `prove`'s folder scope.
        let mut keep: BTreeSet<String> = matched.iter().map(|m| m.path.clone()).collect();
        for (anc, item) in c.flatten() {
            if item.request.kind == RequestKind::Manual {
                continue;
            }
            if anc
                .iter()
                .skip(1)
                .any(|f| matched_folders_set.contains(&f.path))
            {
                keep.insert(item.path.clone());
            }
        }
        let all_in_one_folder =
            matched_folders.len() == 1 && matched.iter().all(|m| m.folder.is_some());

        let filtered = filter_collection(&c, &keep);
        let run_args = RunCollectionArgs {
            collection: a.collection.clone(),
            folder: all_in_one_folder.then(|| matched_folders[0].clone()),
            env: a.env.clone(),
            iterations: Some(1),
            vars: None,
        };
        let ex = self
            .execute_with(
                peer,
                call,
                &run_args,
                ExecExtra {
                    over: Some((filtered, None)),
                    ..ExecExtra::default()
                },
            )
            .await?;

        let run_ok = ex.summary.success() && ex.denials.is_empty();
        let run_out = run_view(&ex);

        let matched_items_json: Vec<Value> = matched
            .iter()
            .map(|m| {
                json!({
                    "path": m.path,
                    "name": m.name,
                    "matched_by": m.matched_by,
                })
            })
            .collect();

        let mut out = json!({
            "matched": true,
            "ok": run_ok,
            "paths": paths,
            "keywords": keywords,
            "matched_items": matched_items_json,
            "matched_folders": matched_folders,
            "run": run_out,
        });

        if a.prove {
            let trusted = self.inner.cfg.trust_for(&root) == Trust::Full;
            let env_name = env_for(&root, a.env.as_deref());
            let is_prod = env_name
                .as_deref()
                .and_then(|n| c.environment(n))
                .is_some_and(rigel_model::env::is_production_env);
            if !trusted {
                out["prove"] = json!({
                    "ran": false,
                    "skipped": true,
                    "reason": "prove requires a trusted project; start the server with --trust or --trust-project",
                });
            } else if is_prod {
                out["prove"] = json!({
                    "ran": false,
                    "skipped": true,
                    "reason": "prove is refused in production environments",
                });
            } else if !run_ok {
                out["prove"] = json!({
                    "ran": false,
                    "skipped": true,
                    "reason": "matched checks did not pass",
                });
            } else {
                let mut targets: Vec<String> = matched_folders.clone();
                for m in &matched {
                    if m.folder.is_none() {
                        targets.push(m.path.clone());
                    }
                }
                let mut results = BTreeMap::new();
                let mut prove_ok = true;
                for target in &targets {
                    match self
                        .do_prove(
                            peer,
                            call,
                            ProveArgs {
                                collection: a.collection.clone(),
                                path: Some(target.clone()),
                                env: a.env.clone(),
                                max_faults: None,
                            },
                        )
                        .await
                    {
                        Ok(pr) => {
                            let target_ok = pr.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            prove_ok &= target_ok;
                            results.insert(target.clone(), pr);
                        }
                        Err(err) => {
                            prove_ok = false;
                            results.insert(
                                target.clone(),
                                json!({
                                    "ok": false,
                                    "error": err,
                                }),
                            );
                        }
                    }
                }
                out["ok"] = json!(run_ok && prove_ok);
                out["prove"] = json!({
                    "ran": true,
                    "ok": prove_ok,
                    "targets": targets,
                    "results": results,
                });
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{CollectionMeta, DbSpec, KafkaSpec, MessageSpec, Request};

    fn sample_collection() -> Collection {
        let mut root = Folder {
            name: "root".into(),
            seq: 0,
            path: String::new(),
            auth: Default::default(),
            scripts: Default::default(),
            items: vec![],
        };

        let mut orders_db = Request::new("Check orders row", "", "");
        orders_db.kind = RequestKind::Db;
        orders_db.db = Some(DbSpec {
            connection: "orders_pg".into(),
            sql: "SELECT id, total FROM orders WHERE status = $1".into(),
            params: vec!["paid".into()],
        });

        let mut orders_kafka = Request::new("Wait order event", "", "");
        orders_kafka.kind = RequestKind::Kafka;
        orders_kafka.kafka = Some(KafkaSpec {
            topic: "orders.created".into(),
            ..Default::default()
        });

        let mut payments_msg = Request::new("Check payment queue", "", "");
        payments_msg.kind = RequestKind::Message;
        payments_msg.message = Some(MessageSpec {
            source: "sqs:payments-settlement".into(),
            ..Default::default()
        });

        root.items.push(Item::Folder(Folder {
            name: "Orders".into(),
            seq: 1,
            path: "orders".into(),
            auth: Default::default(),
            scripts: Default::default(),
            items: vec![
                Item::Request(RequestItem {
                    path: "orders/list.req.toml".into(),
                    request: Request::new("List orders", "GET", "{{base_url}}/v1/orders"),
                }),
                Item::Request(RequestItem {
                    path: "orders/check-db.req.toml".into(),
                    request: orders_db,
                }),
                Item::Request(RequestItem {
                    path: "orders/event.req.toml".into(),
                    request: orders_kafka,
                }),
            ],
        }));
        root.items.push(Item::Folder(Folder {
            name: "Payments".into(),
            seq: 2,
            path: "payments".into(),
            auth: Default::default(),
            scripts: Default::default(),
            items: vec![Item::Request(RequestItem {
                path: "payments/queue.req.toml".into(),
                request: payments_msg,
            })],
        }));

        Collection {
            meta: CollectionMeta {
                name: "Shop".into(),
                format: rigel_model::FORMAT_VERSION,
                description: None,
                auth: Default::default(),
                scripts: Default::default(),
                git: Default::default(),
                network: None,
            },
            root,
            environments: vec![],
        }
    }

    #[test]
    fn stop_words_are_strictly_sorted_for_binary_search() {
        assert!(
            STOP_WORDS.windows(2).all(|w| w[0] < w[1]),
            "STOP_WORDS must be strictly sorted for binary_search"
        );
    }

    #[test]
    fn extracts_keywords_without_path_noise() {
        let kw = extract_keywords(&[
            "src/routes/OrderController.rs".into(),
            "migrations/004_payments_settlement.sql".into(),
        ]);
        assert!(kw.contains(&"order".to_owned()), "{kw:?}");
        assert!(kw.contains(&"payments".to_owned()), "{kw:?}");
        assert!(kw.contains(&"settlement".to_owned()), "{kw:?}");
        assert!(!kw.contains(&"src".to_owned()), "{kw:?}");
        assert!(!kw.contains(&"routes".to_owned()), "{kw:?}");
        assert!(!kw.contains(&"controller".to_owned()), "{kw:?}");
        assert!(!kw.contains(&"migrations".to_owned()), "{kw:?}");
    }

    #[test]
    fn matches_urls_sql_topics_and_singular_plural() {
        let c = sample_collection();
        let (_, m) = match_collection(&c, &["src/handlers/order_handler.rs".into()]);
        let paths: Vec<&str> = m.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "orders/list.req.toml",
                "orders/check-db.req.toml",
                "orders/event.req.toml"
            ]
        );

        let (_, m2) = match_collection(&c, &["settlement".into()]);
        let paths2: Vec<&str> = m2.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths2, ["payments/queue.req.toml"]);

        let (_, none) = match_collection(&c, &["src/routes/inventory.rs".into()]);
        assert!(none.is_empty());
    }

    #[test]
    fn filter_collection_keeps_only_selected_requests_and_ancestors() {
        let c = sample_collection();
        let keep: BTreeSet<String> = ["orders/list.req.toml".into()].into_iter().collect();
        let filtered = filter_collection(&c, &keep);
        let paths: Vec<String> = filtered
            .flatten()
            .into_iter()
            .map(|(_, r)| r.path.clone())
            .collect();
        assert_eq!(paths, ["orders/list.req.toml"]);
    }
}
