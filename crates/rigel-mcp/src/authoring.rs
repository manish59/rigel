//! Authoring for AI agents: a secret-blind project overview, item writes checked by the
//! validator, and cross-service tests (HTTP → database → message → Redis) generated as plain
//! files with Python scripts that pass values between the steps.
//!
//! Everything returned names things (files, items, variables, connections); no value of an
//! environment variable or connection is ever read into a result. Writes stay inside the
//! collection: folder and file names are checked segment by segment, symlinked folders are
//! refused, and the final path is checked against the collection root after canonicalizing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rigel_model::fs::{REQUEST_EXT, slugify};
use rigel_model::project::{self, CONNECTIONS_DIR};
use rigel_model::{
    Body, DbSpec, KeyValue, MessageMatch, MessageSpec, Request, RequestKind, Script, ScriptLang,
    Scripts, WaitSpec,
};
use rigel_workspace::validate::{self, Problem};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// The file-format guide for agents (`docs/file-format.md`).
pub const GUIDE: &str = include_str!("../../../docs/file-format.md");
/// URI of the guide as an MCP resource.
pub const GUIDE_URI: &str = "rigel://docs/file-format";

/// Items listed per collection in [`overview`].
const MAX_ITEMS: usize = 300;

/// The project a collection belongs to (the collection itself when it is in none).
pub fn project_root(collection: &Path) -> PathBuf {
    project::find_project(collection).unwrap_or_else(|| collection.to_path_buf())
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

// ------------------------------------------------------------------ overview

/// Names-only view of a project: environments (variable names), connections (name, kind,
/// family) and collections (folders and items). `served` marks collections the agent may
/// run; `mask` hides credential-looking text in item targets.
pub fn overview(project: &Path, served: &[PathBuf], mask: impl Fn(&str) -> String) -> Value {
    let meta = project::load_project(project).ok();
    let mut envs = Vec::new();
    if let Ok(files) = rigel_model::fs::environment_files(&project.join(rigel_model::fs::ENV_DIR)) {
        for (e, path) in files {
            let (secret, plain): (Vec<_>, Vec<_>) = e.variables.iter().partition(|v| v.secret);
            envs.push(json!({
                "name": e.name,
                "file": rel(project, &path),
                "production": rigel_model::env::is_production_env(&e),
                "variables": plain.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
                "secret_variables": secret.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            }));
        }
    }
    let mut conns = Vec::new();
    let croot = project.join(CONNECTIONS_DIR);
    for family in project::CONNECTION_FOLDERS {
        let dir = croot.join(family);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for p in files {
            let name = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let kind = std::fs::read_to_string(&p)
                .ok()
                .and_then(|t| t.parse::<toml::Table>().ok())
                .and_then(|t| t.get("kind").and_then(|k| k.as_str().map(str::to_owned)))
                .unwrap_or_else(|| {
                    if family == "messaging" {
                        name.clone()
                    } else {
                        String::new()
                    }
                });
            conns.push(
                json!({"name": name, "family": family, "kind": kind, "file": rel(project, &p)}),
            );
        }
    }
    let served_canon: Vec<PathBuf> = served
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut collections = Vec::new();
    for c in project::find_collections(project) {
        let canon = std::fs::canonicalize(&c).unwrap_or_else(|_| c.clone());
        let entry = match rigel_model::fs::load_collection(&c) {
            Ok(col) => {
                let flat = col.flatten();
                let items: Vec<Value> = flat
                    .iter()
                    .take(MAX_ITEMS)
                    .map(|(_, it)| item_summary(&it.path, &it.request, &mask))
                    .collect();
                let mut folders = BTreeSet::new();
                for (anc, _) in &flat {
                    if let Some(f) = anc.last()
                        && !f.path.is_empty()
                    {
                        folders.insert(f.path.clone());
                    }
                }
                json!({
                    "name": col.meta.name,
                    "path": rel(project, &c),
                    "served": served_canon.contains(&canon),
                    "folders": folders,
                    "items": items,
                    "items_total": flat.len(),
                })
            }
            Err(e) => json!({
                "path": rel(project, &c),
                "served": served_canon.contains(&canon),
                "error": load_error(&e),
            }),
        };
        collections.push(entry);
    }
    json!({
        "project": {
            "name": meta.as_ref().map(|m| m.name.clone()),
            "root": project.display().to_string(),
            "selected_environment": meta.as_ref().and_then(|m| m.environment.clone()),
        },
        "environments": envs,
        "connections": conns,
        "collections": collections,
        "guide": GUIDE_URI,
        "next": "Write items with create_item / create_cross_test, check them with validate, \
                 then run. Variable values are never shown; refer to them as {{name}}.",
    })
}

fn item_summary(path: &str, r: &Request, mask: &impl Fn(&str) -> String) -> Value {
    let mut v = json!({"path": path, "name": r.name, "kind": r.kind.as_str()});
    match r.kind {
        RequestKind::Db => {
            if let Some(db) = &r.db {
                v["connection"] = json!(db.connection);
            }
        }
        RequestKind::Message => {
            if let Some(m) = &r.message {
                v["source"] = json!(m.source);
                v["mode"] = json!(if m.publish.is_some() {
                    "publish"
                } else {
                    "wait"
                });
            }
        }
        RequestKind::Kafka => {
            if let Some(k) = &r.kafka {
                v["topic"] = json!(k.topic);
            }
        }
        _ => {
            v["method"] = json!(r.method.to_uppercase());
            v["url"] = json!(mask(&r.url));
        }
    }
    v
}

/// A load error without the file's content (paths and the parser's message only).
fn load_error(e: &rigel_model::fs::FsError) -> String {
    use rigel_model::fs::FsError;
    match e {
        FsError::Parse { path, source } => {
            format!("{}: {}", path.display(), source.message().trim())
        }
        other => other.to_string().lines().next().unwrap_or("").to_owned(),
    }
}

// ------------------------------------------------------------------ writing

/// Folder segments of a collection-relative folder: refused when one could leave the
/// collection or land in a reserved folder.
fn segments(folder: &str) -> Result<Vec<String>, String> {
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
fn no_symlinks(collection: &Path, segs: &[String]) -> Result<(), String> {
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

/// Path for a new item: `<collection>/<folder>/<stem>.req.toml`.
pub fn new_item_path(collection: &Path, folder: &str, stem: &str) -> Result<PathBuf, String> {
    let mut segs = segments(folder)?;
    let stem = slugify(stem.trim_end_matches(REQUEST_EXT).trim_end_matches(".toml"));
    if stem.is_empty() {
        return Err("the item needs a name (or `file`) made of letters or digits".into());
    }
    segs.push(format!("{stem}{REQUEST_EXT}"));
    no_symlinks(collection, &segs)?;
    Ok(segs.iter().fold(collection.to_path_buf(), |p, s| p.join(s)))
}

/// Path of an existing item given relative to the collection.
pub fn existing_item_path(collection: &Path, rel_path: &str) -> Result<PathBuf, String> {
    if !rel_path.ends_with(REQUEST_EXT) {
        return Err(format!(
            "`path` must name a {REQUEST_EXT} file (see project_overview)"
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

/// The TOML text of an item given as TOML or as a JSON object with the same keys.
pub fn item_text(toml_text: Option<&str>, item: Option<&Value>) -> Result<String, String> {
    match (toml_text, item) {
        (Some(t), None) => Ok(t.to_owned()),
        (None, Some(v)) => {
            if !v.is_object() {
                return Err("`item` must be a JSON object with the keys of an item file".into());
            }
            let t = toml::Value::try_from(v)
                .map_err(|e| format!("`item` cannot be written as TOML: {e}"))?;
            toml::to_string_pretty(&t).map_err(|e| e.to_string())
        }
        (Some(_), Some(_)) => Err("give `toml` or `item`, not both".into()),
        (None, None) => Err("give the item as `toml` (file text) or `item` (JSON)".into()),
    }
}

/// The item's `name` from its text, if it parses.
pub fn name_of(text: &str) -> Option<String> {
    toml::from_str::<Request>(text).ok().map(|r| r.name)
}

/// Check `files` (path, text) as new or changed items of `collection` and write them when
/// nothing blocks. Returns the result shown to the agent, or the blocking problems.
pub fn write_items(
    collection: &Path,
    files: &[(PathBuf, String)],
    extra: Option<(PathBuf, String)>,
) -> Result<Value, Value> {
    let project = project_root(collection);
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
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct Expect {
    /// Where to look: a path like `status`, `data.items[0].id`. HTTP: the JSON body. Database
    /// and Redis: the first row. Message: the JSON payload; `$key` and `$body` are the key and
    /// the raw body. Omit with `contains` to search the whole result.
    pub path: Option<String>,
    /// The value must equal this JSON value.
    pub equals: Option<Value>,
    /// The value must equal this run value (saved by an earlier step), compared as text.
    pub equals_var: Option<String>,
    /// The value (as text) must contain this text.
    pub contains: Option<String>,
    /// The value must exist and not be null.
    pub exists: Option<bool>,
}

/// A value saved from a step's result for later steps (`{{var}}` in items,
/// `pm.variables.get("var")` in scripts).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct Save {
    /// Run value name.
    pub var: String,
    /// Path into the result, as in [`Expect::path`].
    pub path: String,
}

/// Which message a message step waits for (any combination).
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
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
    /// SQL parameter values, e.g. `["{{order_id}}"]`.
    pub params: Option<Vec<String>>,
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
        let got = lookup(base, e.path.as_deref(), message);
        let label = e.path.clone().unwrap_or_else(|| "result".into());
        let (cond, desc) = if let Some(v) = &e.equals {
            let lit = py_lit(v);
            (format!("got == {lit}"), format!("{label} equals {v}"))
        } else if let Some(var) = &e.equals_var {
            (
                format!("str(got) == str(pm.variables.get({}))", py_str(var)),
                format!("{label} equals {{{{{var}}}}}"),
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
            "\n\ndef _check_{i}():\n    got = {got}\n    assert {cond}, {} + str(got)\n\n\npm.test({}, _check_{i})\n",
            py_str(&format!("{desc}: got ")),
            py_str(&format!("{}: {desc}", step.name)),
        ));
    }
    for (i, s) in step.save.iter().flatten().enumerate() {
        let got = lookup(base, Some(&s.path), message);
        out.push_str(&format!(
            "\n\ndef _save_{i}():\n    pm.environment.set({}, {got})\n\n\npm.test({}, _save_{i})\n",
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
            tests.push_str(
                "\n\ntry:\n    body = pm.response.json()\nexcept Exception:\n    body = None\n",
            );
            let (cond, desc) = match step.expect_status {
                Some(s) => (format!("pm.response.code == {s}"), format!("status is {s}")),
                None => (
                    "200 <= pm.response.code < 300".to_owned(),
                    "status is 2xx".to_owned(),
                ),
            };
            tests.push_str(&format!(
                "\n\ndef _status():\n    assert {cond}, \"status: got \" + str(pm.response.code)\n\n\npm.test({}, _status)\n",
                py_str(&format!("{}: {desc}", step.name))
            ));
            checks_py(step, "body", "pm.response.text()", false, &mut tests);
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
                (
                    step.sql.clone().ok_or_else(|| at("`sql` is required"))?,
                    step.params.clone().unwrap_or_default(),
                )
            };
            r.kind = RequestKind::Db;
            r.method = String::new();
            r.db = Some(DbSpec {
                connection,
                sql,
                params,
            });
            tests.push_str("\n\nimport json\n\nrows = pm.response.json().get(\"rows\") or []\nrow = rows[0] if rows else {}\n");
            if let Some(n_rows) = step.expect_rows {
                tests.push_str(&format!(
                    "\n\ndef _rows():\n    assert len(rows) == {n_rows}, \"rows: got \" + str(len(rows))\n\n\npm.test({}, _rows)\n",
                    py_str(&format!("{}: returns {n_rows} row(s)", step.name))
                ));
            } else if step.kind == "redis" {
                tests.push_str(&format!(
                    "\n\ndef _found():\n    assert len(rows) > 0 and rows[0] is not None, \"the key was not found\"\n\n\npm.test({}, _found)\n",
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
                }),
                ..Default::default()
            });
            tests.push_str(
                "\n\nmsgs = pm.response.json().get(\"messages\") or []\nmsg = msgs[0] if msgs else {}\npayload = msg.get(\"json\")\n",
            );
            tests.push_str(&format!(
                "\n\ndef _arrived():\n    assert len(msgs) > 0, \"no matching message arrived\"\n\n\npm.test({}, _arrived)\n",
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
            pre.push_str(&format!("pm.messages.listen({})\n", py_str(s)));
        }
        scripts.pre_request = python(pre);
    }
    r.scripts = scripts;
    Ok(r)
}

/// A file to write: its path and its text.
pub type FileText = (PathBuf, String);

/// Files of a cross-service test: `<folder>/folder.toml` and one numbered item per step.
pub fn cross_test_files(
    collection: &Path,
    folder: &str,
    name: &str,
    steps: &[Step],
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
        let item = step_item(n, step, if n == 1 { &listen } else { &[] })?;
        let stem = format!("{n:02}-{}", slugify(&step.name));
        let text = toml::to_string_pretty(&item).map_err(|e| e.to_string())?;
        files.push((dir.join(format!("{stem}{REQUEST_EXT}")), text));
    }
    let meta = rigel_model::FolderMeta {
        name: Some(name.to_owned()),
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
        for p in s.params.iter().flatten() {
            text.push_str(p);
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
            if let Some(v) = &e.equals_var {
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

    #[test]
    fn item_text_from_json_or_toml() {
        let t = item_text(
            None,
            Some(&json!({"name": "x", "method": "GET", "url": "{{u}}"})),
        )
        .unwrap();
        assert!(t.contains("name = \"x\""), "{t}");
        assert!(item_text(Some("name = \"x\""), Some(&json!({}))).is_err());
        assert!(item_text(None, Some(&json!([1]))).is_err());
    }
}
