//! Cross-service test authoring shared by the MCP server (`create_cross_test`) and the
//! desktop's "New cross test" wizard: a structured spec (numbered `http` / `db` / `message`
//! / `redis` steps that `save` values and `expect` results) becomes a folder of plain item
//! files with Python test scripts, validated before anything is written.
//!
//! Writes stay inside the collection: folder and file names are checked segment by segment,
//! symlinked folders are refused, and the final path is checked against the collection root.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rigel_model::fs::{MANUAL_EXT, REQUEST_EXT, slugify};
use rigel_model::project::{self, CONNECTIONS_DIR};
use rigel_model::{
    Auth, Body, DbSpec, KeyValue, MessageMatch, MessageSpec, Request, RequestKind, Script,
    ScriptLang, Scripts, WaitSpec,
};
use rigel_workspace::validate::{self, Problem};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::summary::{self, Summary};

/// The project a collection belongs to (the collection itself when it is in none).
pub fn project_root(collection: &Path) -> PathBuf {
    project::find_project(collection).unwrap_or_else(|| collection.to_path_buf())
}

/// `p` relative to `base`, `/`-separated.
pub fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

// ------------------------------------------------------------------ writing

/// Folder segments of a collection-relative folder: refused when one could leave the
/// collection or land in a reserved folder.
pub fn segments(folder: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for s in folder.split(['/', '\\']).filter(|s| !s.is_empty()) {
        let bad = s == "."
            || s == ".."
            || s.starts_with('.')
            || s.contains(':')
            || s.chars().any(char::is_control)
            || s.len() > 100;
        if bad {
            return Err(format!(
                "invalid folder segment {s:?}: use plain names separated by `/` (no `..`, no \
                 leading dot)"
            ));
        }
        if out.is_empty()
            && [
                rigel_model::fs::ENV_DIR,
                CONNECTIONS_DIR,
                "data",
                "fixtures",
            ]
            .contains(&s)
        {
            return Err(format!("`{s}/` is reserved; put items in another folder"));
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

/// Refuse a path whose existing parts include a symlink (it could point outside).
pub fn no_symlinks(collection: &Path, segs: &[String]) -> Result<(), String> {
    let mut p = collection.to_path_buf();
    for s in segs {
        p.push(s);
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!(
                "`{s}` is a symbolic link; refusing to write through it"
            ));
        }
    }
    Ok(())
}

/// Set the position (`seq`) of a folder among its siblings in its `folder.toml` (the folder
/// is created when missing; other `folder.toml` settings are kept). Folders and items load
/// sorted by `seq`, then name, which is the order a protocol runs them in. Returns the
/// `folder.toml` path.
pub fn set_folder_seq(collection: &Path, folder: &str, seq: u32) -> Result<PathBuf, String> {
    let segs = segments(folder)?;
    if segs.is_empty() {
        return Err("`folder` is required".into());
    }
    no_symlinks(collection, &segs)?;
    let dir = segs.iter().fold(collection.to_path_buf(), |p, s| p.join(s));
    let path = dir.join(rigel_model::fs::FOLDER_FILE);
    let mut meta: rigel_model::FolderMeta = if path.is_file() {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        toml::from_str(&text)
            .map_err(|e| format!("{} is not valid: {}", rel(collection, &path), e.message()))?
    } else {
        rigel_model::FolderMeta::default()
    };
    meta.seq = seq;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if !rigel_model::portable::is_within(&dir, collection) {
        return Err("refusing to write outside the collection".into());
    }
    rigel_model::fs::save_folder_meta(&dir, &meta).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Path for a new item: `<collection>/<folder>/<stem>.req.toml`.
pub fn new_item_path(collection: &Path, folder: &str, stem: &str) -> Result<PathBuf, String> {
    item_path_with(collection, folder, stem, REQUEST_EXT)
}

/// Path for a new manual step: `<collection>/<folder>/<stem>.manual.toml`.
pub fn new_manual_path(collection: &Path, folder: &str, stem: &str) -> Result<PathBuf, String> {
    item_path_with(collection, folder, stem, MANUAL_EXT)
}

fn item_path_with(
    collection: &Path,
    folder: &str,
    stem: &str,
    ext: &str,
) -> Result<PathBuf, String> {
    let mut segs = segments(folder)?;
    let stem = slugify(
        stem.trim_end_matches(".toml")
            .trim_end_matches(".req")
            .trim_end_matches(".manual"),
    );
    if stem.is_empty() {
        return Err("the item needs a name (or `file`) made of letters or digits".into());
    }
    segs.push(format!("{stem}{ext}"));
    no_symlinks(collection, &segs)?;
    Ok(segs.iter().fold(collection.to_path_buf(), |p, s| p.join(s)))
}

/// Path of an existing item (`*.req.toml` or `*.manual.toml`) given relative to the collection.
pub fn existing_item_path(collection: &Path, rel_path: &str) -> Result<PathBuf, String> {
    if !rigel_model::fs::is_item_file(rel_path) {
        return Err(format!(
            "`path` must name a {REQUEST_EXT} or {MANUAL_EXT} file (see project_overview)"
        ));
    }
    let segs = segments(rel_path)?;
    no_symlinks(collection, &segs)?;
    let p = segs.iter().fold(collection.to_path_buf(), |p, s| p.join(s));
    if !p.is_file() {
        return Err(format!(
            "no item at `{rel_path}`; create it with create_item"
        ));
    }
    if !rigel_model::portable::is_within(&p, collection) {
        return Err("the item is outside the collection".into());
    }
    Ok(p)
}

/// Check `files` (path, text) as new or changed items of `collection` and write them when
/// nothing blocks. Returns the result shown to the agent, or the blocking problems.
pub fn write_items(
    collection: &Path,
    files: &[(PathBuf, String)],
    extra: Option<(PathBuf, String)>,
) -> Result<Value, Value> {
    let project = project_root(collection);
    // The reviewed "not a secret" overrides are a person's file, never an agent's (ADR 0048).
    let reserved = |p: &PathBuf| {
        p.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(validate::NOT_SECRET_FILE))
    };
    if files
        .iter()
        .map(|(p, _)| p)
        .chain(extra.iter().map(|(p, _)| p))
        .any(reserved)
    {
        return Err(json!({
            "written": false,
            "error": format!(
                "{} is written by a person in review, never by an agent: ask the user to add \
                 the override and explain why the field is not a secret",
                validate::NOT_SECRET_FILE
            ),
        }));
    }
    let problems = validate::check_items_text(collection, files);
    let blocking: Vec<&Problem> = problems
        .iter()
        .filter(|p| validate::blocks_write(p))
        .collect();
    if !blocking.is_empty() {
        return Err(json!({
            "written": false,
            "error": "not written: fix these problems and call again (nothing was changed)",
            "problems": blocking,
        }));
    }
    let mut written = Vec::new();
    for (path, text) in files.iter().chain(extra.iter()) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| json!({"error": e.to_string()}))?;
            if !rigel_model::portable::is_within(parent, collection) {
                return Err(json!({"error": "refusing to write outside the collection"}));
            }
        }
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(json!({"error": "refusing to write through a symbolic link"}));
        }
        rigel_model::fs::atomic_write(path, text.as_bytes())
            .map_err(|e| json!({"error": e.to_string()}))?;
        written.push(rel(&project, path));
    }
    Ok(json!({
        "written": true,
        "paths": written,
        "collection_paths": files.iter().map(|(p, _)| rel(collection, p)).collect::<Vec<_>>(),
        "problems": problems,
        "note": "The Rigel app shows new files when its window is focused again. Missing \
                 connections or variables are listed in `problems`: the user adds them.",
    }))
}

// ------------------------------------------------------------------ cross-service tests

/// One check on a step's result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Expect {
    /// Where to look: a path like `status`, `data.items[0].id`. HTTP: the JSON body. Database
    /// and Redis: the first row. Message: the JSON payload; `$key` and `$body` are the key and
    /// the raw body. Omit with `contains` to search the whole result.
    pub path: Option<String>,
    /// The value must equal this JSON value.
    pub equals: Option<Value>,
    /// The value must equal this run value (saved by an earlier step), compared as text.
    pub equals_var: Option<String>,
    /// The value must differ from this JSON value.
    pub not_equals: Option<Value>,
    /// The value must differ from this run value (saved by an earlier step), compared as
    /// text: e.g. two order ids that must not be the same.
    pub not_equals_var: Option<String>,
    /// The value must differ from each of these run values (saved by earlier steps), compared
    /// as text. Fails when the value is missing or any listed run value is not set.
    pub distinct_from_vars: Option<Vec<String>>,
    /// At least two run values (saved by earlier steps) must all be different from each other,
    /// compared as text; needs no `path` and no response field, so a final step can check a
    /// set of saved ids (`all_distinct_vars: ["a", "b", "c", "d"]`). Fails when any is not set.
    pub all_distinct_vars: Option<Vec<String>>,
    /// The value (as text) must contain this text.
    pub contains: Option<String>,
    /// The value must exist and not be null.
    pub exists: Option<bool>,
}

/// A value saved from a step's result for later steps (`{{var}}` in items,
/// `rigel.variables.get("var")` in scripts).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Save {
    /// Run value name.
    pub var: String,
    /// Path into the result, as in [`Expect::path`].
    pub path: String,
}

/// Which message a message step waits for (any combination).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MatchSpec {
    /// Exact message key.
    pub key: Option<String>,
    /// The body contains this text.
    pub body_contains: Option<String>,
    /// JSON path in the payload, e.g. `$.order_id`.
    pub json_path: Option<String>,
    /// The value at `json_path` (JSON; a string with `{{order_id}}` is compared as a string).
    pub equals: Option<Value>,
    /// The value at `json_path` as raw JSON text, e.g. `{{order_id}}` to compare a number.
    pub json_value: Option<String>,
}

/// One step of a cross-service test.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Step {
    /// `http`, `db`, `message` or `redis`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Step name (shown in the app and in reports).
    pub name: String,
    /// HTTP method (default GET).
    pub method: Option<String>,
    /// HTTP URL, e.g. `{{base_url}}/orders`.
    pub url: Option<String>,
    /// HTTP headers; credentials as `{{variables}}` only.
    pub headers: Option<BTreeMap<String, String>>,
    /// HTTP JSON body.
    pub json: Option<Value>,
    /// HTTP raw text body (when not JSON).
    pub body: Option<String>,
    /// Expected HTTP status (default: any 2xx).
    pub expect_status: Option<u16>,
    /// Database / Redis / message connection name (file name in connections/).
    pub connection: Option<String>,
    /// SQL statement with placeholders (`$1`, `?`, `@P1`); values go in `params`.
    pub sql: Option<String>,
    /// `db` steps: SQL parameter values, e.g. `["{{order_id}}"]`. `http` steps: query
    /// parameters as `[{"key": "page", "value": "2"}]` (written as `[[params]]`; credentials
    /// as `{{variables}}` only).
    pub params: Option<StepParams>,
    /// `http` steps: authentication, the same object as an item's `[auth]`, e.g.
    /// `{"type": "bearer", "token": "{{api_token}}"}` or
    /// `{"type": "basic", "username": "{{user}}", "password": "{{password}}"}`. Literal
    /// secrets are refused, as in items. Omit to inherit the folder's or collection's auth.
    pub auth: Option<Value>,
    /// Redis key to GET, e.g. `order:{{order_id}}`.
    pub key: Option<String>,
    /// Number of rows the query must return.
    pub expect_rows: Option<usize>,
    /// Message source `kind:target`, e.g. `kafka:order-events`.
    pub source: Option<String>,
    /// Which message to wait for.
    #[serde(rename = "match")]
    pub matcher: Option<MatchSpec>,
    /// Message wait timeout in milliseconds (default 10000).
    pub timeout_ms: Option<u64>,
    /// Checks on the result.
    pub expect: Option<Vec<Expect>>,
    /// Values saved for later steps.
    pub save: Option<Vec<Save>>,
}

/// `params` of a step: SQL values for `db`, query parameters for `http`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum StepParams {
    /// SQL parameter values (`db` steps).
    Sql(Vec<String>),
    /// Query parameters (`http` steps).
    Query(Vec<QueryParam>),
}

/// One query parameter of an `http` step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryParam {
    /// Parameter name.
    pub key: String,
    /// Value; `{{variables}}` allowed.
    pub value: String,
}

impl StepParams {
    /// Every value (and query key), for finding the `{{variables}}` a step uses.
    fn texts(&self) -> Vec<&str> {
        match self {
            StepParams::Sql(v) => v.iter().map(String::as_str).collect(),
            StepParams::Query(q) => q
                .iter()
                .flat_map(|p| [p.key.as_str(), p.value.as_str()])
                .collect(),
        }
    }
}

const AT_HELPER: &str = r#"def _at(value, path):
    """Walk `a.b[0].c` into JSON-like data (KeyError/IndexError when it is not there)."""
    for part in path.replace("[", ".").replace("]", "").split("."):
        if part == "":
            continue
        if isinstance(value, list):
            value = value[int(part)]
        else:
            value = value[part]
    return value
"#;

fn py_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// A Python list of string literals.
fn py_list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| py_str(s))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn py_lit(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_lit).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}: {}", py_str(k), py_lit(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python for one value lookup: `base` with `path` (message steps know `$key` / `$body`).
fn lookup(base: &str, path: Option<&str>, message: bool) -> String {
    match path.map(str::trim).filter(|p| !p.is_empty()) {
        None => base.to_owned(),
        Some("$key") if message => "msg.get(\"key\")".into(),
        Some("$body") if message => "msg.get(\"body\")".into(),
        Some(p) => format!("_at({base}, {})", py_str(p.trim_start_matches("$."))),
    }
}

/// Python checks and saves for a step whose result is `base` (and `whole` for `contains`
/// without a path).
fn checks_py(step: &Step, base: &str, whole: &str, message: bool, out: &mut String) {
    for (i, e) in step.expect.iter().flatten().enumerate() {
        if let Some(vars) = &e.all_distinct_vars {
            let names = py_list(vars);
            let shown = vars
                .iter()
                .map(|v| format!("{{{{{v}}}}}"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "\n\ndef _check_{i}():\n    names = {names}\n    vals = [rigel.variables.get(n) for n in names]\n    \
                 missing = [n for n, v in zip(names, vals) if v is None or str(v) == \"\"]\n    \
                 assert not missing, \"not set: \" + \", \".join(missing)\n    \
                 texts = [str(v) for v in vals]\n    \
                 same = [names[k] for k in range(len(texts)) if texts.index(texts[k]) != k]\n    \
                 assert not same, \"same value as an earlier one: \" + \", \".join(same)\n\n\n\
                 rigel.test({}, _check_{i})\n",
                py_str(&format!("{}: {shown} are all different", step.name)),
            ));
            continue;
        }
        let got = lookup(base, e.path.as_deref(), message);
        let label = e.path.clone().unwrap_or_else(|| "result".into());
        let (cond, desc) = if let Some(v) = &e.equals {
            let lit = py_lit(v);
            (format!("got == {lit}"), format!("{label} equals {v}"))
        } else if let Some(var) = &e.equals_var {
            (
                format!("str(got) == str(rigel.variables.get({}))", py_str(var)),
                format!("{label} equals {{{{{var}}}}}"),
            )
        } else if let Some(v) = &e.not_equals {
            let lit = py_lit(v);
            (
                format!("got is not None and got != {lit}"),
                format!("{label} differs from {v}"),
            )
        } else if let Some(var) = &e.not_equals_var {
            (
                format!(
                    "got is not None and rigel.variables.get({v}) is not None and str(got) != str(rigel.variables.get({v}))",
                    v = py_str(var)
                ),
                format!("{label} differs from {{{{{var}}}}}"),
            )
        } else if let Some(vars) = &e.distinct_from_vars {
            let shown = vars
                .iter()
                .map(|v| format!("{{{{{v}}}}}"))
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(
                    "got is not None and str(got) != \"\" and all(rigel.variables.get(v) not in (None, \"\") and str(got) != str(rigel.variables.get(v)) for v in {})",
                    py_list(vars)
                ),
                format!("{label} differs from {shown}"),
            )
        } else if let Some(c) = &e.contains {
            let hay = if e.path.is_some() {
                "str(got)".to_owned()
            } else {
                whole.to_owned()
            };
            (
                format!("{} in {hay}", py_str(c)),
                format!("{label} contains {c:?}"),
            )
        } else {
            ("got is not None".to_owned(), format!("{label} exists"))
        };
        out.push_str(&format!(
            "\n\ndef _check_{i}():\n    got = {got}\n    assert {cond}, {} + str(got)\n\n\nrigel.test({}, _check_{i})\n",
            py_str(&format!("{desc}: got ")),
            py_str(&format!("{}: {desc}", step.name)),
        ));
    }
    for (i, s) in step.save.iter().flatten().enumerate() {
        let got = lookup(base, Some(&s.path), message);
        out.push_str(&format!(
            "\n\ndef _save_{i}():\n    rigel.environment.set({}, {got})\n\n\nrigel.test({}, _save_{i})\n",
            py_str(&s.var),
            py_str(&format!("{}: saves {} from {}", step.name, s.var, s.path)),
        ));
    }
}

fn python(code: String) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Python,
        code,
    })
}

const HEADER: &str = "# Generated by Rigel (create_cross_test); edit freely.\n";

/// The item for one step. `listen` holds message sources to start buffering before this
/// step (the first step listens for every later message step).
fn step_item(n: usize, step: &Step, listen: &[String]) -> Result<Request, String> {
    let at = |what: &str| format!("step {n} ({}): {what}", step.name);
    if step.name.trim().is_empty() {
        return Err(format!("step {n}: `name` is required"));
    }
    for e in step.expect.iter().flatten() {
        let conditions = [
            e.equals.is_some(),
            e.equals_var.is_some(),
            e.not_equals.is_some(),
            e.not_equals_var.is_some(),
            e.distinct_from_vars.is_some(),
            e.all_distinct_vars.is_some(),
            e.contains.is_some(),
            e.exists.is_some(),
        ]
        .into_iter()
        .filter(|b| *b)
        .count();
        if conditions > 1 {
            return Err(at(
                "an `expect` entry takes one condition (equals, equals_var, not_equals, \
                 not_equals_var, distinct_from_vars, all_distinct_vars, contains or exists); \
                 use one entry per condition",
            ));
        }
        if e.all_distinct_vars.is_some() && e.path.is_some() {
            return Err(at(
                "`all_distinct_vars` compares saved variables and takes no `path`",
            ));
        }
        if let Some(v) = &e.all_distinct_vars
            && (v.len() < 2 || v.iter().any(|x| x.trim().is_empty()))
        {
            return Err(at("`all_distinct_vars` needs at least two variable names"));
        }
        if let Some(v) = &e.distinct_from_vars
            && (v.is_empty() || v.iter().any(|x| x.trim().is_empty()))
        {
            return Err(at("`distinct_from_vars` needs at least one variable name"));
        }
    }
    if step.auth.is_some() && step.kind != "http" {
        return Err(at("`auth` applies to http steps only"));
    }
    if step.params.is_some() && !matches!(step.kind.as_str(), "http" | "db") {
        return Err(at("`params` applies to http and db steps only"));
    }
    let mut r = Request::new(step.name.clone(), "GET", "");
    r.seq = n as u32;
    let mut tests = String::from(HEADER);
    tests.push_str(AT_HELPER);
    match step.kind.as_str() {
        "http" => {
            let url = step.url.clone().ok_or_else(|| at("`url` is required"))?;
            r.method = step
                .method
                .clone()
                .unwrap_or_else(|| "GET".into())
                .to_uppercase();
            r.url = url;
            r.headers = step
                .headers
                .iter()
                .flatten()
                .map(|(k, v)| KeyValue::new(k, v))
                .collect();
            r.body = match (&step.json, &step.body) {
                (Some(j), _) => Body::Json {
                    text: serde_json::to_string_pretty(j).map_err(|e| e.to_string())?,
                },
                (None, Some(t)) => Body::Raw {
                    text: t.clone(),
                    content_type: None,
                },
                (None, None) => Body::None,
            };
            r.params = match &step.params {
                None => Vec::new(),
                Some(StepParams::Query(q)) => {
                    q.iter().map(|p| KeyValue::new(&p.key, &p.value)).collect()
                }
                Some(StepParams::Sql(v)) if v.is_empty() => Vec::new(),
                Some(StepParams::Sql(_)) => {
                    return Err(at("`params` of an http step are query parameters: \
                         [{\"key\": \"page\", \"value\": \"2\"}]"));
                }
            };
            if let Some(a) = &step.auth {
                r.auth = serde_json::from_value::<Auth>(a.clone()).map_err(|e| {
                    at(&format!(
                        "`auth` is not a valid auth object ({e}); use the item [auth] shape, \
                         e.g. {{\"type\": \"bearer\", \"token\": \"{{{{api_token}}}}\"}}"
                    ))
                })?;
            }
            tests.push_str(
                "\n\ntry:\n    body = rigel.response.json()\nexcept Exception:\n    body = None\n",
            );
            let (cond, desc) = match step.expect_status {
                Some(s) => (
                    format!("rigel.response.code == {s}"),
                    format!("status is {s}"),
                ),
                None => (
                    "200 <= rigel.response.code < 300".to_owned(),
                    "status is 2xx".to_owned(),
                ),
            };
            tests.push_str(&format!(
                "\n\ndef _status():\n    assert {cond}, \"status: got \" + str(rigel.response.code)\n\n\nrigel.test({}, _status)\n",
                py_str(&format!("{}: {desc}", step.name))
            ));
            checks_py(step, "body", "rigel.response.text()", false, &mut tests);
        }
        "db" | "redis" => {
            let connection = step
                .connection
                .clone()
                .ok_or_else(|| at("`connection` is required"))?;
            let (sql, params) = if step.kind == "redis" {
                let key = step.key.clone().ok_or_else(|| at("`key` is required"))?;
                let stmt = json!({"op": "get", "target": key});
                (format!("SELECT {stmt}"), Vec::new())
            } else {
                let params = match &step.params {
                    None => Vec::new(),
                    Some(StepParams::Sql(v)) => v.clone(),
                    Some(StepParams::Query(_)) => {
                        return Err(at(
                            "`params` of a db step are SQL values: [\"{{order_id}}\"]",
                        ));
                    }
                };
                (
                    step.sql.clone().ok_or_else(|| at("`sql` is required"))?,
                    params,
                )
            };
            r.kind = RequestKind::Db;
            r.method = String::new();
            r.db = Some(DbSpec {
                connection,
                sql,
                params,
            });
            tests.push_str("\n\nimport json\n\nrows = rigel.response.json().get(\"rows\") or []\nrow = rows[0] if rows else {}\n");
            if let Some(n_rows) = step.expect_rows {
                tests.push_str(&format!(
                    "\n\ndef _rows():\n    assert len(rows) == {n_rows}, \"rows: got \" + str(len(rows))\n\n\nrigel.test({}, _rows)\n",
                    py_str(&format!("{}: returns {n_rows} row(s)", step.name))
                ));
            } else if step.kind == "redis" {
                tests.push_str(&format!(
                    "\n\ndef _found():\n    assert len(rows) > 0 and rows[0] is not None, \"the key was not found\"\n\n\nrigel.test({}, _found)\n",
                    py_str(&format!("{}: key exists", step.name))
                ));
            }
            checks_py(step, "row", "json.dumps(rows)", false, &mut tests);
        }
        "message" => {
            let source = step
                .source
                .clone()
                .ok_or_else(|| at("`source` is required (e.g. kafka:order-events)"))?;
            let m = step.matcher.clone().unwrap_or_default();
            let json_value = match (&m.equals, &m.json_value) {
                (Some(v), _) => Some(v.to_string()),
                (None, Some(raw)) => Some(raw.clone()),
                (None, None) => None,
            };
            let filter = MessageMatch {
                key: m.key.clone(),
                body_contains: m.body_contains.clone(),
                json_path: m.json_path.clone(),
                json_value,
                ..Default::default()
            };
            let empty = filter == MessageMatch::default();
            r.kind = RequestKind::Message;
            r.method = String::new();
            r.message = Some(MessageSpec {
                source: source.clone(),
                connection: step.connection.clone().unwrap_or_default(),
                wait: Some(WaitSpec {
                    from: if source.starts_with("kafka:") {
                        "earliest".into()
                    } else {
                        String::new()
                    },
                    filter: (!empty).then_some(filter),
                    timeout_ms: step.timeout_ms.unwrap_or(10_000),
                    ..Default::default()
                }),
                ..Default::default()
            });
            tests.push_str(
                "\n\nmsgs = rigel.response.json().get(\"messages\") or []\nmsg = msgs[0] if msgs else {}\npayload = msg.get(\"json\")\n",
            );
            tests.push_str(&format!(
                "\n\ndef _arrived():\n    assert len(msgs) > 0, \"no matching message arrived\"\n\n\nrigel.test({}, _arrived)\n",
                py_str(&format!("{}: the message arrived", step.name))
            ));
            checks_py(step, "payload", "str(msg.get(\"body\"))", true, &mut tests);
        }
        other => {
            return Err(format!(
                "step {n}: unknown type {other:?} (http, db, message or redis)"
            ));
        }
    }
    let mut scripts = Scripts {
        tests: python(tests),
        ..Default::default()
    };
    if !listen.is_empty() {
        let mut pre = String::from(HEADER);
        pre.push_str("# Start buffering the events later steps wait for, before this step runs.\n");
        for s in listen {
            pre.push_str(&format!("rigel.messages.listen({})\n", py_str(s)));
        }
        scripts.pre_request = python(pre);
    }
    r.scripts = scripts;
    Ok(r)
}

/// A file to write: its path and its text.
pub type FileText = (PathBuf, String);

/// Extras of a cross-service test beyond its steps.
#[derive(Debug, Clone, Default)]
pub struct CrossExtras {
    /// `[validation]` table written into every step (the test verifies requirements).
    pub validation: Option<rigel_model::Validation>,
    /// Position of the test folder among its siblings (`seq` in `folder.toml`).
    pub folder_seq: Option<u32>,
}

/// True when a slug starts with its own number or id (`01-...`, `pq-01-...`, `req-001`): a
/// digit run, or `iq`/`oq`/`pq`/`req`/`tc` followed by digits.
fn has_id_prefix(slug: &str) -> bool {
    let mut parts = slug.split('-');
    let first = parts.next().unwrap_or("");
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    digits(first)
        || (["iq", "oq", "pq", "req", "tc"].contains(&first) && parts.next().is_some_and(digits))
}

/// File stem of step `n`: `NN-name`, but just `name` when the name already starts with a
/// number or id (so no `01-pq-01-...`). Never equal to a stem already used (`-2`, `-3`...);
/// `seq` keeps the order.
fn step_stem(n: usize, name: &str, files: &[FileText], dir: &Path) -> String {
    let slug = slugify(name);
    let base = if has_id_prefix(&slug) {
        slug
    } else {
        format!("{n:02}-{slug}")
    };
    let taken = |stem: &str| {
        files
            .iter()
            .any(|(p, _)| p == &dir.join(format!("{stem}{REQUEST_EXT}")))
    };
    let mut stem = base.clone();
    let mut k = 2;
    while taken(&stem) {
        stem = format!("{base}-{k}");
        k += 1;
    }
    stem
}

/// Files of a cross-service test: `<folder>/folder.toml` and one numbered item per step.
pub fn cross_test_files(
    collection: &Path,
    folder: &str,
    name: &str,
    steps: &[Step],
) -> Result<(Vec<FileText>, FileText), String> {
    cross_test_files_with(collection, folder, name, steps, &CrossExtras::default())
}

/// [`cross_test_files`] with a `[validation]` table on every step and a folder position.
pub fn cross_test_files_with(
    collection: &Path,
    folder: &str,
    name: &str,
    steps: &[Step],
    extras: &CrossExtras,
) -> Result<(Vec<FileText>, FileText), String> {
    if steps.is_empty() {
        return Err("give at least one step".into());
    }
    if steps.len() > 50 {
        return Err("at most 50 steps per test".into());
    }
    let segs = segments(folder)?;
    if segs.is_empty() {
        return Err("`folder` is required (the test gets a folder of its own)".into());
    }
    no_symlinks(collection, &segs)?;
    let dir = segs.iter().fold(collection.to_path_buf(), |p, s| p.join(s));
    if dir.join(rigel_model::fs::FOLDER_FILE).exists()
        || std::fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some())
    {
        return Err(format!(
            "folder `{folder}` already exists; pick a new folder or use update_item"
        ));
    }
    // Saved values must be produced before they are used.
    let mut listen = Vec::new();
    for s in steps.iter().filter(|s| s.kind == "message") {
        if let Some(src) = &s.source
            && !listen.contains(src)
        {
            listen.push(src.clone());
        }
    }
    let mut files = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        let mut item = step_item(n, step, if n == 1 { &listen } else { &[] })?;
        item.validation = extras.validation.clone();
        let stem = step_stem(n, &step.name, &files, &dir);
        let text = toml::to_string_pretty(&item).map_err(|e| e.to_string())?;
        files.push((dir.join(format!("{stem}{REQUEST_EXT}")), text));
    }
    let meta = rigel_model::FolderMeta {
        name: Some(name.to_owned()),
        seq: extras.folder_seq.unwrap_or(0),
        ..Default::default()
    };
    let folder_text = toml::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    Ok((files, (dir.join(rigel_model::fs::FOLDER_FILE), folder_text)))
}

/// Variables each step uses that neither the environments nor an earlier step provide:
/// `(step, variable)`.
pub fn unset_before_use(collection: &Path, steps: &[Step]) -> Vec<(usize, String)> {
    let project = project_root(collection);
    let mut known: BTreeSet<String> =
        rigel_model::fs::environment_files(&project.join(rigel_model::fs::ENV_DIR))
            .unwrap_or_default()
            .into_iter()
            .flat_map(|(e, _)| e.variables.into_iter().map(|v| v.key))
            .collect();
    let mut out = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        let mut used = BTreeSet::new();
        let mut text = String::new();
        for t in [&s.url, &s.sql, &s.key, &s.source, &s.connection]
            .into_iter()
            .flatten()
        {
            text.push_str(t);
            text.push('\n');
        }
        for p in s.params.iter().flat_map(StepParams::texts) {
            text.push_str(p);
            text.push('\n');
        }
        if let Some(a) = &s.auth {
            text.push_str(&a.to_string());
            text.push('\n');
        }
        for (k, v) in s.headers.iter().flatten() {
            text.push_str(k);
            text.push_str(v);
            text.push('\n');
        }
        if let Some(j) = &s.json {
            text.push_str(&j.to_string());
        }
        if let Some(m) = &s.matcher {
            for t in [&m.key, &m.body_contains, &m.json_value]
                .into_iter()
                .flatten()
            {
                text.push_str(t);
                text.push('\n');
            }
            if let Some(v) = &m.equals {
                text.push_str(&v.to_string());
            }
        }
        rigel_model::env::placeholders(&text, &mut used);
        for e in s.expect.iter().flatten() {
            for v in [&e.equals_var, &e.not_equals_var].into_iter().flatten() {
                used.insert(v.clone());
            }
            for v in [&e.distinct_from_vars, &e.all_distinct_vars]
                .into_iter()
                .flatten()
                .flatten()
            {
                used.insert(v.clone());
            }
        }
        for v in used {
            if !known.contains(&v) {
                out.push((i + 1, v));
            }
        }
        known.extend(s.save.iter().flatten().map(|x| x.var.clone()));
    }
    out
}

/// A whole cross-service test: where it goes and its steps (the `create_cross_test` input).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CrossTestSpec {
    /// New folder for the test inside the collection, e.g. `checkout-flow`.
    pub folder: String,
    /// Display name of the test folder (default: the folder name).
    pub name: Option<String>,
    /// Ordered steps. Values saved by a step (`save`) are `{{var}}` in later steps.
    pub steps: Vec<Step>,
}

impl CrossTestSpec {
    /// The folder's display name.
    pub fn display_name(&self) -> String {
        self.name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| self.folder.clone())
    }
}

/// The plain-English summary of the test `spec` would write (nothing is written).
pub fn preview(collection: &Path, spec: &CrossTestSpec) -> Result<Summary, String> {
    let (files, _) = cross_test_files(collection, &spec.folder, &spec.display_name(), &spec.steps)?;
    summary_of_files(collection, &spec.display_name(), &spec.folder, &files)
}

/// Summary of generated item files (parsed back, so it shows exactly what was written).
fn summary_of_files(
    collection: &Path,
    title: &str,
    folder: &str,
    files: &[FileText],
) -> Result<Summary, String> {
    let mut steps = Vec::new();
    for (i, (path, text)) in files.iter().enumerate() {
        let r: Request = toml::from_str(text).map_err(|e| e.to_string())?;
        steps.push(summary::step(i + 1, &rel(collection, path), &r, &[]));
    }
    let count = |k: summary::LineKind| {
        steps
            .iter()
            .flat_map(|s: &summary::StepSummary| &s.lines)
            .filter(|l| l.kind == k)
            .count()
    };
    Ok(Summary {
        title: title.to_owned(),
        scope: folder.to_owned(),
        checks: count(summary::LineKind::Check),
        custom: count(summary::LineKind::Custom),
        unchecked_steps: steps.iter().filter(|s| s.no_check).count(),
        steps,
    })
}

/// Validate and write the test `spec` describes into `collection` (the one implementation
/// behind MCP `create_cross_test` and the desktop wizard). `Ok` holds the written paths,
/// non-blocking problems, variables used before anything sets them, and the summary; `Err`
/// holds `{"error": ...}` or the blocking problems (nothing was written).
pub fn create_cross_test(collection: &Path, spec: &CrossTestSpec) -> Result<Value, Value> {
    create_cross_test_with(collection, spec, &CrossExtras::default())
}

/// [`create_cross_test`] with validation links and a folder position.
pub fn create_cross_test_with(
    collection: &Path,
    spec: &CrossTestSpec,
    extras: &CrossExtras,
) -> Result<Value, Value> {
    let name = spec.display_name();
    let (files, folder_file) =
        cross_test_files_with(collection, &spec.folder, &name, &spec.steps, extras)
            .map_err(|e| json!({"written": false, "error": e}))?;
    let summary = summary_of_files(collection, &name, &spec.folder, &files).ok();
    let unset = unset_before_use(collection, &spec.steps);
    let mut out = write_items(collection, &files, Some(folder_file))?;
    if !unset.is_empty() {
        out["unset_variables"] = json!(
            unset
                .iter()
                .map(|(step, var)| json!({"step": step, "variable": var,
                "hint": format!("add `{var}` to every environment, or `save` it in an earlier step")}))
                .collect::<Vec<_>>()
        );
    }
    if let Some(s) = summary {
        out["summary"] = json!(s.lines());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_segments_are_guarded() {
        assert_eq!(segments("a/b").unwrap(), ["a", "b"]);
        assert!(segments("").unwrap().is_empty());
        for bad in [
            "../x",
            "a/../../x",
            ".rigel",
            "a/.git",
            "c:/x",
            "environments",
            "connections/db",
        ] {
            assert!(segments(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn distinct_checks_fail_closed_in_the_generated_python() {
        let mut out = String::new();
        let step = Step {
            name: "Last".into(),
            expect: Some(vec![
                Expect {
                    path: Some("id".into()),
                    distinct_from_vars: Some(vec!["a".into(), "b\"x".into()]),
                    ..Default::default()
                },
                Expect {
                    all_distinct_vars: Some(vec!["a".into(), "b".into(), "c".into()]),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        };
        checks_py(&step, "body", "rigel.response.text()", false, &mut out);
        // Names are escaped by py_str; an unset variable or missing field fails.
        assert!(out.contains(r#"["a", "b\"x"]"#), "{out}");
        assert!(
            out.contains("rigel.variables.get(v) not in (None, \"\")"),
            "{out}"
        );
        assert!(out.contains(r#"names = ["a", "b", "c"]"#), "{out}");
        assert!(out.contains("not set: "), "{out}");
        assert!(out.contains("same value as an earlier one"), "{out}");
    }

    #[test]
    fn an_expect_takes_one_condition() {
        let step = |e: Expect| Step {
            kind: "http".into(),
            name: "s".into(),
            url: Some("http://x".into()),
            expect: Some(vec![e]),
            ..Default::default()
        };
        let two = Expect {
            path: Some("id".into()),
            equals: Some(json!(1)),
            exists: Some(true),
            ..Default::default()
        };
        assert!(step_item(1, &step(two), &[]).is_err());
        let with_path = Expect {
            path: Some("id".into()),
            all_distinct_vars: Some(vec!["a".into(), "b".into()]),
            ..Default::default()
        };
        assert!(step_item(1, &step(with_path), &[]).is_err());
    }

    #[test]
    fn distinct_lists_are_validated() {
        let mk = |e: Expect| Step {
            kind: "http".into(),
            name: "s".into(),
            url: Some("http://x".into()),
            expect: Some(vec![e]),
            ..Default::default()
        };
        let one = Expect {
            all_distinct_vars: Some(vec!["a".into()]),
            ..Default::default()
        };
        assert!(step_item(1, &mk(one), &[]).is_err());
        let none = Expect {
            distinct_from_vars: Some(vec![]),
            ..Default::default()
        };
        assert!(step_item(1, &mk(none), &[]).is_err());
        let ok = Expect {
            all_distinct_vars: Some(vec!["a".into(), "b".into()]),
            ..Default::default()
        };
        assert!(step_item(1, &mk(ok), &[]).is_ok());
    }

    #[test]
    fn python_literals() {
        assert_eq!(
            py_lit(&json!({"a": [1, true, null, "x\"y"]})),
            r#"{"a": [1, True, None, "x\"y"]}"#
        );
        assert_eq!(
            lookup("payload", Some("$.order_id"), true),
            "_at(payload, \"order_id\")"
        );
        assert_eq!(lookup("payload", Some("$key"), true), "msg.get(\"key\")");
    }
}
