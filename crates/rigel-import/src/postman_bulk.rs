//! Bulk import: a Postman "Export data" dump, or several collection files at once,
//! into one folder holding one Rigel collection per imported collection.
//!
//! Accepted inputs (detected by structure, never by file name alone):
//! - the extracted export folder (`archive.json`, `collection/*.json`,
//!   `environment/*.json`), or any folder of Postman collection, environment and
//!   globals files;
//! - a dump file: one JSON object with a `collections` array (plus `environments`
//!   and `globals`), as the Postman app's data export writes it;
//! - several files chosen or dropped together (collections in any format this crate
//!   imports, Postman environments and globals).
//!
//! Postman collections v2.0 and v2.1 are imported; v1 collections inside old dumps are
//! skipped with a warning. Zip archives are not read (no zip support in the
//! workspace): extract the archive and import the folder.
//!
//! The result is a project (ADR 0030): one shared `environments/` folder and one
//! collection per imported collection under `collections/`. Collection variables and
//! globals go into every environment (an environment's own value wins). The plan still
//! records which collections use which environment, for the preview.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use rigel_model::{Collection, Environment, Folder, Item, Variable};
use serde_json::Value;

use crate::{ImportError, Imported, Importer};

/// Largest single file read (guards against dropping a disk image).
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Files read from one folder at most.
const MAX_FILES: usize = 2_000;

/// What the inputs held, before environments are assigned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkSource {
    /// Imported collections, in input order.
    pub collections: Vec<Imported>,
    /// Postman environments.
    pub environments: Vec<Environment>,
    /// Postman globals.
    pub globals: Vec<Variable>,
    /// Problems with whole inputs (unreadable, unknown format, v1 collection).
    pub warnings: Vec<String>,
}

/// One collection of a [`BulkPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCollection {
    /// The collection, with its environments.
    pub collection: Collection,
    /// Its collection variables and the globals, which go into every environment of the
    /// project ([`shared_environments`]; ADR 0030).
    pub variables: Vec<Variable>,
    /// Number of requests.
    pub requests: usize,
    /// Names of the environments it gets.
    pub environments: Vec<String>,
    /// Importer warnings for this collection.
    pub warnings: Vec<String>,
}

/// What a bulk import will write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkPlan {
    /// One entry per collection.
    pub collections: Vec<PlannedCollection>,
    /// Environments used by no collection, copied to every one.
    pub shared_environments: Vec<String>,
    /// Number of global variables copied into each collection.
    pub globals: usize,
    /// Problems with whole inputs.
    pub warnings: Vec<String>,
}

impl BulkPlan {
    /// Requests over all collections.
    pub fn requests(&self) -> usize {
        self.collections.iter().map(|c| c.requests).sum()
    }

    /// One line per thing done with environments and globals (for a summary).
    pub fn summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut envs: Vec<(&str, Vec<&str>)> = Vec::new();
        for c in &self.collections {
            for e in &c.environments {
                if self.shared_environments.iter().any(|s| s == e) {
                    continue;
                }
                match envs.iter_mut().find(|(n, _)| n == e) {
                    Some((_, cs)) => cs.push(&c.collection.meta.name),
                    None => envs.push((e, vec![&c.collection.meta.name])),
                }
            }
        }
        for (e, cs) in envs {
            out.push(format!("Environment {e} → {}", cs.join(", ")));
        }
        for e in &self.shared_environments {
            out.push(format!(
                "Environment {e} → copied to every collection (none uses it alone)"
            ));
        }
        if self.globals > 0 {
            out.push(format!(
                "Globals ({} variable{}) → copied into every environment",
                self.globals,
                if self.globals == 1 { "" } else { "s" }
            ));
        }
        out
    }
}

/// True when `path` is something only a bulk import handles: a Postman export folder,
/// a folder with several Postman collections, or a dump file. Cheap for folders (a
/// directory listing); a file is read and parsed.
pub fn is_bulk_path(path: &Path) -> bool {
    if path.is_dir() {
        return is_bulk_dir(path);
    }
    read_text(path).is_ok_and(|t| is_dump(&t))
}

/// True for a folder that is a Postman export (or holds two or more Postman
/// collection files) and is not a Rigel or Bruno collection.
pub fn is_bulk_dir(dir: &Path) -> bool {
    if dir.join(rigel_model::fs::COLLECTION_FILE).is_file() || dir.join("bruno.json").is_file() {
        return false;
    }
    if dir.join("archive.json").is_file() || dir.join("collection").is_dir() {
        return true;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(".postman_collection.json")
        })
        .take(2)
        .count()
        >= 2
}

/// True when `text` is a Postman data dump (an object with a `collections` array).
pub fn is_dump(text: &str) -> bool {
    let head: String = text.chars().take(4096).collect();
    if !head.trim_start().starts_with('{') || !text.contains("\"collections\"") {
        return false;
    }
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("collections").map(Value::is_array))
        .unwrap_or(false)
}

/// Read every input. Folders are read one level deep plus their `collection/`,
/// `environment/` and `globals/` folders.
pub fn load(paths: &[PathBuf]) -> Result<BulkSource, ImportError> {
    let mut src = BulkSource::default();
    for p in paths {
        if p.is_dir() {
            load_dir(p, &mut src);
        } else {
            load_file(p, &mut src);
        }
    }
    if src.collections.is_empty() {
        let why = if src.warnings.is_empty() {
            String::new()
        } else {
            format!(": {}", src.warnings.join("; "))
        };
        return Err(ImportError::Invalid {
            format: "postman-export",
            message: format!("no collection found{why}"),
        });
    }
    Ok(src)
}

fn load_dir(dir: &Path, src: &mut BulkSource) {
    let mut files = json_files(dir);
    for sub in [
        "collection",
        "collections",
        "environment",
        "environments",
        "globals",
    ] {
        let d = dir.join(sub);
        if d.is_dir() {
            files.extend(json_files(&d));
        }
    }
    files.truncate(MAX_FILES);
    for f in files {
        if f.file_name().is_some_and(|n| n == "archive.json") {
            continue; // the export's index of what it holds
        }
        load_file(&f, src);
    }
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect();
    v.sort();
    v
}

fn read_text(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("{} is too large to import", path.display()));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn load_file(path: &Path, src: &mut BulkSource) {
    let text = match read_text(path) {
        Ok(t) => t,
        Err(e) => {
            src.warnings.push(e);
            return;
        }
    };
    let label = file_label(path);
    if is_dump(&text) {
        load_dump(&text, &label, src);
        return;
    }
    let env = crate::postman_env::PostmanEnvImporter;
    if env.detect(&text) {
        add_env_text(&text, &label, src);
        return;
    }
    if text.trim_start().starts_with('{') && !crate::postman::PostmanImporter.detect(&text) {
        // A Postman v1 collection (no `info`): say so instead of "unknown format".
        if let Ok(v) = serde_json::from_str::<Value>(&text)
            && is_v1_collection(&v)
        {
            src.warnings.push(v1_warning(&v, &label));
            return;
        }
    }
    match crate::import_path_raw(path, &text, None) {
        Ok(imp) => src.collections.push(imp),
        Err(e) => src.warnings.push(format!("{label}: {e}")),
    }
}

fn is_v1_collection(v: &Value) -> bool {
    v.get("info").is_none() && v.get("requests").is_some_and(Value::is_array)
}

fn v1_warning(v: &Value, label: &str) -> String {
    let name = v.get("name").and_then(Value::as_str).unwrap_or(label);
    format!("{name}: a Postman v1 collection was skipped (export it again as Collection v2.1)")
}

fn add_env_text(text: &str, label: &str, src: &mut BulkSource) {
    let is_globals = serde_json::from_str::<Value>(text).ok().is_some_and(|v| {
        v.get("_postman_variable_scope").and_then(Value::as_str) == Some("globals")
    });
    match crate::postman_env::PostmanEnvImporter.import(text) {
        Ok(mut imp) => {
            src.warnings
                .extend(imp.warnings.into_iter().map(|w| format!("{label}: {w}")));
            if let Some(env) = imp.collection.environments.pop() {
                if is_globals {
                    merge_vars(&mut src.globals, env.variables);
                } else {
                    src.environments.push(env);
                }
            }
        }
        Err(e) => src.warnings.push(format!("{label}: {e}")),
    }
}

fn load_dump(text: &str, label: &str, src: &mut BulkSource) {
    let Ok(doc) = serde_json::from_str::<Value>(text) else {
        src.warnings.push(format!("{label}: not valid JSON"));
        return;
    };
    for c in doc
        .get("collections")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if is_v1_collection(c) {
            src.warnings.push(v1_warning(c, label));
            continue;
        }
        match crate::postman::PostmanImporter.import(&c.to_string()) {
            Ok(imp) => src.collections.push(imp),
            Err(e) => src.warnings.push(format!("{label}: {e}")),
        }
    }
    for e in doc
        .get("environments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        add_env_text(&e.to_string(), label, src);
    }
    match doc.get("globals") {
        // An array of variables (data dump) or a globals object with `values`.
        Some(Value::Array(vars)) => {
            let env = serde_json::json!({ "name": "Globals", "values": vars,
                "_postman_variable_scope": "globals" });
            add_env_text(&env.to_string(), label, src);
        }
        Some(obj @ Value::Object(_)) => {
            let mut obj = obj.clone();
            obj["_postman_variable_scope"] = Value::from("globals");
            if obj.get("name").is_none() {
                obj["name"] = Value::from("Globals");
            }
            add_env_text(&obj.to_string(), label, src);
        }
        _ => {}
    }
}

/// Add `more` to `vars`; a key already present keeps its first value.
fn merge_vars(vars: &mut Vec<Variable>, more: Vec<Variable>) {
    for v in more {
        if !vars.iter().any(|x| x.key == v.key) {
            vars.push(v);
        }
    }
}

/// `{{name}}` references anywhere in the collection's requests, folders and settings.
pub fn referenced_vars(c: &Collection) -> HashSet<String> {
    let mut text = serde_json::to_string(&c.meta).unwrap_or_default();
    fn walk(f: &Folder, text: &mut String) {
        text.push_str(&serde_json::to_string(&f.auth).unwrap_or_default());
        text.push_str(&serde_json::to_string(&f.scripts).unwrap_or_default());
        for it in &f.items {
            match it {
                Item::Folder(sub) => walk(sub, text),
                Item::Request(r) => {
                    text.push_str(&serde_json::to_string(&r.request).unwrap_or_default())
                }
            }
        }
    }
    walk(&c.root, &mut text);
    let mut out = HashSet::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("{{") {
        rest = &rest[i + 2..];
        let Some(j) = rest.find("}}") else { break };
        let name = rest[..j].trim();
        if !name.is_empty() && name.len() <= 200 && !name.contains('{') {
            out.insert(name.to_owned());
        }
        rest = &rest[j + 2..];
    }
    // Scripts read variables by name (`pm.environment.get("token")`): count those too.
    let mut rest = text.as_str();
    while let Some(i) = rest.find(".get(") {
        rest = &rest[i + 5..];
        let r = rest.trim_start_matches(['\\', '"', '\'']);
        let end = r.find(['\\', '"', '\'', ')']).unwrap_or(0);
        if end > 0 && end <= 200 {
            out.insert(r[..end].to_owned());
        }
    }
    out
}

/// Assign environments and globals to the collections.
pub fn plan(src: BulkSource) -> BulkPlan {
    let BulkSource {
        collections,
        environments,
        globals,
        warnings,
    } = src;
    let refs: Vec<HashSet<String>> = collections
        .iter()
        .map(|c| referenced_vars(&c.collection))
        .collect();
    // For each environment, the collections that use one of its variables.
    let users: Vec<Vec<usize>> = environments
        .iter()
        .map(|e| {
            (0..collections.len())
                .filter(|&i| e.variables.iter().any(|v| refs[i].contains(&v.key)))
                .collect()
        })
        .collect();
    let shared: Vec<usize> = (0..environments.len())
        .filter(|&e| users[e].is_empty())
        .collect();
    let mut out = BulkPlan {
        shared_environments: shared
            .iter()
            .map(|&e| environments[e].name.clone())
            .collect(),
        globals: globals.len(),
        warnings,
        collections: Vec::with_capacity(collections.len()),
    };
    for (i, imp) in collections.into_iter().enumerate() {
        let mut c = imp.collection;
        let mut names: BTreeSet<String> = c.environments.iter().map(|e| e.name.clone()).collect();
        let mut got = Vec::new();
        for (e, env) in environments.iter().enumerate() {
            if !(users[e].contains(&i) || shared.contains(&e)) {
                continue;
            }
            let mut env = env.clone();
            env.name = unique_name(&names, &env.name);
            names.insert(env.name.clone());
            got.push(env.name.clone());
            c.environments.push(env);
        }
        let mut variables = imp.variables;
        merge_vars(&mut variables, globals.clone());
        let requests = c.flatten().len();
        out.collections.push(PlannedCollection {
            collection: c,
            variables,
            requests,
            environments: got,
            warnings: imp.warnings,
        });
    }
    out
}

fn unique_name(taken: &BTreeSet<String>, base: &str) -> String {
    if !taken.contains(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|n| !taken.contains(n))
        .unwrap_or_else(|| base.to_owned())
}

/// A folder under `parent` named after `name` that does not exist yet
/// (`<slug>`, then `<slug>-2`, `<slug>-3`…).
pub fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let slug = rigel_model::fs::slugify(name);
    let mut dest = parent.join(&slug);
    let mut n = 2;
    while dest.exists() {
        dest = parent.join(format!("{slug}-{n}"));
        n += 1;
    }
    dest
}

/// The project's shared environments for `plan` (ADR 0030): every environment of every
/// collection (by name), each holding every collection's variables and the globals it lacks
/// (the environment's own value wins; between collections the first one wins). With no
/// environment at all, one `local` environment holds them.
pub fn shared_environments(plan: &BulkPlan) -> Vec<Environment> {
    let mut envs: Vec<Environment> = Vec::new();
    for c in &plan.collections {
        for e in &c.collection.environments {
            match envs.iter_mut().find(|x| x.name == e.name) {
                Some(have) => merge_vars(&mut have.variables, e.variables.clone()),
                None => envs.push(e.clone()),
            }
        }
    }
    let mut defaults: Vec<Variable> = Vec::new();
    for c in &plan.collections {
        merge_vars(&mut defaults, c.variables.clone());
    }
    rigel_model::project::fold_variables_into(&mut envs, &defaults);
    envs
}

/// Write the plan as a project in `into` (created if missing; ADR 0030): a
/// `rigel-project.toml` (unless `into` already is inside a project), the shared
/// environments in `environments/` ([`shared_environments`]) and one new folder per
/// collection under `collections/`. Never overwrites a collection: a name in use gets `-2`,
/// `-3`…; an environment that already exists only gains the keys it lacks. Returns the
/// collection roots.
pub fn write(into: &Path, plan: &BulkPlan) -> Result<Vec<PathBuf>, String> {
    let err = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    std::fs::create_dir_all(into).map_err(|e| err(into, &e))?;
    match rigel_model::project::find_project(into) {
        Some(root) => write_environments(&root.join(rigel_model::fs::ENV_DIR), plan)?,
        None => {
            let name = into
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Project".into());
            // Environments first, so the project starts on one of them, not an empty `local`.
            write_environments(&into.join(rigel_model::fs::ENV_DIR), plan)?;
            rigel_model::project::create_project(into, &name).map_err(|e| err(into, &e))?;
        }
    }
    let parent = into.join(rigel_model::project::COLLECTIONS_DIR);
    std::fs::create_dir_all(&parent).map_err(|e| err(&parent, &e))?;
    let mut roots = Vec::with_capacity(plan.collections.len());
    for c in &plan.collections {
        let dest = unique_dir(&parent, &c.collection.meta.name);
        std::fs::create_dir(&dest).map_err(|e| err(&dest, &e))?;
        let mut coll = c.collection.clone();
        coll.environments.clear();
        rigel_model::fs::save_collection(&dest, &coll).map_err(|e| err(&dest, &e))?;
        roots.push(dest);
    }
    Ok(roots)
}

/// Write [`shared_environments`] into `dir`, merging into files that exist.
fn write_environments(dir: &Path, plan: &BulkPlan) -> Result<(), String> {
    let existing = rigel_model::fs::environment_files(dir).map_err(|e| e.to_string())?;
    for env in shared_environments(plan) {
        let res = match existing.iter().find(|(e, _)| e.name == env.name) {
            Some((have, path)) => {
                let mut merged = have.clone();
                merge_vars(&mut merged.variables, env.variables);
                rigel_model::fs::save_environment_file(path, &merged)
            }
            None => rigel_model::fs::save_environment_in(dir, &env).map(|_| ()),
        };
        res.map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coll(name: &str, schema: &str, url: &str) -> String {
        format!(
            r#"{{"info":{{"name":"{name}","schema":"https://schema.getpostman.com/json/collection/{schema}/collection.json"}},
              "item":[{{"name":"Get","request":{{"method":"GET","url":"{url}"}}}},
                      {{"name":"F","item":[{{"name":"Post","request":{{"method":"POST","url":"{url}/x"}}}}]}}]}}"#
        )
    }

    fn env(name: &str, keys: &[&str]) -> String {
        let vals: Vec<String> = keys
            .iter()
            .map(|k| format!(r#"{{"key":"{k}","value":"v-{k}","enabled":true}}"#))
            .collect();
        format!(
            r#"{{"name":"{name}","values":[{}],"_postman_variable_scope":"environment"}}"#,
            vals.join(",")
        )
    }

    /// An extracted Postman export: three collections (v2.0 and v2.1), two
    /// environments, globals.
    fn export_dir(d: &Path) {
        std::fs::create_dir_all(d.join("collection")).unwrap();
        std::fs::create_dir_all(d.join("environment")).unwrap();
        std::fs::write(
            d.join("archive.json"),
            r#"{"collection":{},"environment":{}}"#,
        )
        .unwrap();
        std::fs::write(
            d.join("collection/1.json"),
            coll("Orders", "v2.1.0", "{{orders_url}}/orders"),
        )
        .unwrap();
        std::fs::write(
            d.join("collection/2.json"),
            coll("Billing", "v2.0.0", "{{billing_url}}/bills"),
        )
        .unwrap();
        std::fs::write(
            d.join("collection/3.json"),
            coll("Orders", "v2.1.0", "https://x.test"),
        )
        .unwrap();
        std::fs::write(
            d.join("environment/a.json"),
            env("Orders dev", &["orders_url"]),
        )
        .unwrap();
        std::fs::write(d.join("environment/b.json"), env("Shared", &["region"])).unwrap();
        std::fs::write(
            d.join("globals.json"),
            r#"{"name":"Globals","_postman_variable_scope":"globals","values":[{"key":"tenant","value":"acme"}]}"#,
        )
        .unwrap();
    }

    #[test]
    fn detects_exports_and_dumps() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("export");
        export_dir(&d);
        assert!(is_bulk_path(&d));
        assert!(!is_bulk_path(t.path()), "a folder with only a folder in it");
        let rigel = t.path().join("r");
        std::fs::create_dir_all(rigel.join("collection")).unwrap();
        std::fs::write(rigel.join("rigel.toml"), "name = \"R\"\n").unwrap();
        assert!(!is_bulk_dir(&rigel), "a Rigel collection is never a dump");
        let single = t.path().join("one.postman_collection.json");
        std::fs::write(&single, coll("One", "v2.1.0", "https://x.test")).unwrap();
        assert!(
            !is_bulk_path(&single),
            "one collection is the normal import"
        );
        let dump = t.path().join("dump.json");
        std::fs::write(
            &dump,
            format!(
                r#"{{"version":1,"collections":[{}],"environments":[],"globals":[]}}"#,
                coll("A", "v2.1.0", "https://a.test")
            ),
        )
        .unwrap();
        assert!(is_bulk_path(&dump));
        let loose = t.path().join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        for n in ["a", "b"] {
            std::fs::write(
                loose.join(format!("{n}.postman_collection.json")),
                coll(n, "v2.1.0", "https://x.test"),
            )
            .unwrap();
        }
        assert!(is_bulk_dir(&loose));
    }

    #[test]
    fn export_folder_assigns_environments_and_globals() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("export");
        export_dir(&d);
        let src = load(std::slice::from_ref(&d)).unwrap();
        assert_eq!(src.collections.len(), 3);
        assert_eq!(src.environments.len(), 2);
        assert_eq!(src.globals.len(), 1);
        let p = plan(src);
        assert_eq!(p.requests(), 6);
        let by = |n: usize| &p.collections[n];
        // Orders uses orders_url: it gets "Orders dev"; Billing does not.
        assert_eq!(by(0).environments, ["Orders dev", "Shared"]);
        assert_eq!(by(1).environments, ["Shared"]);
        assert_eq!(p.shared_environments, ["Shared"]);
        for c in &p.collections {
            assert!(c.variables.iter().any(|v| v.key == "tenant"));
        }
        let s = p.summary();
        assert!(
            s.iter().any(|l| l == "Environment Orders dev → Orders"),
            "{s:?}"
        );
        assert!(s.iter().any(|l| l.contains("Shared → copied")), "{s:?}");
        assert!(
            s.iter().any(|l| l.starts_with("Globals (1 variable)")),
            "{s:?}"
        );

        // Written as a project: collections side by side under collections/, unique
        // names, never overwriting; one shared environments/ folder (ADR 0030).
        let into = t.path().join("ws");
        std::fs::create_dir_all(into.join("collections/orders")).unwrap();
        let roots = write(&into, &p).unwrap();
        let names: Vec<String> = roots
            .iter()
            .map(|r| r.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["orders-2", "billing", "orders-3"]);
        assert!(
            roots
                .iter()
                .all(|r| r.parent() == Some(&into.join("collections")))
        );
        let meta = rigel_model::project::load_project(&into).unwrap();
        assert_eq!(meta.environment.as_deref(), Some("Orders dev"));
        for r in &roots {
            let back = rigel_model::fs::load_collection(r).unwrap();
            assert!(!r.join("environments").exists());
            let envs: Vec<&str> = back.environments.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(
                envs,
                ["Orders dev", "Shared"],
                "every collection sees every environment"
            );
            for e in &back.environments {
                assert!(
                    e.variables
                        .iter()
                        .any(|v| v.key == "tenant" && v.value == "acme")
                );
            }
        }
        assert_eq!(
            rigel_model::fs::load_collection(&roots[0])
                .unwrap()
                .meta
                .name,
            "Orders"
        );
        assert!(
            std::fs::read_dir(into.join("collections/orders"))
                .unwrap()
                .next()
                .is_none(),
            "the existing folder is untouched"
        );
        // A second bulk import into the same project adds collections and merges keys.
        let again = write(&into, &p).unwrap();
        assert_eq!(again.len(), 3);
        assert_eq!(
            rigel_model::fs::load_collection(&again[0])
                .unwrap()
                .environments
                .len(),
            2
        );
    }

    #[test]
    fn dump_file_with_v1_collection_and_global_array() {
        let t = tempfile::tempdir().unwrap();
        let dump = t.path().join("Backup.postman_dump.json");
        std::fs::write(
            &dump,
            format!(
                r#"{{"version":1,
                    "collections":[{},{{"id":"x","name":"Old","order":[],"requests":[]}}],
                    "environments":[{}],
                    "globals":[{{"key":"g","value":"1","enabled":true}},{{"key":"s","value":"hide","type":"secret"}}]}}"#,
                coll("New", "v2.1.0", "{{host}}/a"),
                env("Dev", &["host"])
            ),
        )
        .unwrap();
        let src = load(&[dump]).unwrap();
        assert_eq!(src.collections.len(), 1);
        assert!(
            src.warnings
                .iter()
                .any(|w| w.contains("Old") && w.contains("v1"))
        );
        assert_eq!(src.globals.len(), 2);
        assert!(
            src.globals
                .iter()
                .all(|g| g.key != "s" || g.value.is_empty())
        );
        let p = plan(src);
        assert_eq!(p.collections[0].environments, ["Dev"]);
        assert!(p.shared_environments.is_empty());
    }

    #[test]
    fn several_files_and_errors() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.json");
        let b = t.path().join("b.json");
        let e = t.path().join("e.json");
        let junk = t.path().join("junk.txt");
        std::fs::write(&a, coll("A", "v2.1.0", "https://a.test")).unwrap();
        std::fs::write(&b, coll("B", "v2.0.0", "https://b.test")).unwrap();
        std::fs::write(&e, env("Prod", &["nope"])).unwrap();
        std::fs::write(&junk, "hello").unwrap();
        let src = load(&[a, b, e, junk]).unwrap();
        assert_eq!(src.collections.len(), 2);
        assert_eq!(src.warnings.len(), 1, "{:?}", src.warnings);
        let p = plan(src);
        assert_eq!(p.shared_environments, ["Prod"]);
        assert!(p.collections.iter().all(|c| c.environments == ["Prod"]));
        assert!(load(&[t.path().join("missing.json")]).is_err());
    }

    #[test]
    fn duplicate_environment_names_stay_apart() {
        let mut src = BulkSource::default();
        let mut c = crate::empty_collection("C");
        c.environments.push(Environment {
            name: "Dev".into(),
            color: None,
            variables: vec![],
            hosts: Default::default(),
        });
        src.collections.push(Imported {
            variables: vec![],
            collection: c,
            warnings: vec![],
        });
        src.environments.push(Environment {
            name: "Dev".into(),
            color: None,
            variables: vec![],
            hosts: Default::default(),
        });
        let p = plan(src);
        assert_eq!(p.collections[0].environments, ["Dev 2"]);
    }

    #[test]
    fn finds_variable_references() {
        let imp = crate::import(&coll("A", "v2.1.0", "{{base}}/x?k={{ key }}"), None).unwrap();
        let r = referenced_vars(&imp.collection);
        assert!(r.contains("base") && r.contains("key"), "{r:?}");
    }
}
