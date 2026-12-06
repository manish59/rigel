//! OpenAPI 3.0 / 3.1 and Swagger 2.0 (JSON or YAML) → collection.
//!
//! SPEC: docs/tasks/batch5.md, task 2.
//!
//! Design notes:
//! - `$ref`s that point into other files are *bundled* up front: each
//!   external document is parsed once and stored under the private root key
//!   `x-rigel-ext`, and every `$ref` in it is rewritten to a local pointer.
//!   After that, all resolution is a plain JSON-pointer lookup on one tree.
//! - Examples are taken from the spec when present, else generated from the
//!   schema. Cyclic schemas stop after three nested visits of the same `$ref`.
//! - Every documented response becomes a saved [`Example`] on its request
//!   (spec `example`/`examples` first, else a body generated from the schema),
//!   so `rigel mock` can serve an imported spec directly. Success responses
//!   come first; generated response bodies keep `readOnly` and drop
//!   `writeOnly` properties (request bodies do the opposite).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use rigel_model::{
    ApiKeyLocation, Auth, Body, Example, Folder, Item, KeyValue, MultipartPart, OAuth2Auth,
    OAuth2Grant, Request, RequestItem, Scripts, Variable,
};
use serde_json::{Map, Value};

use crate::{ImportError, Imported, Importer, empty_collection};

/// Private root key under which externally referenced documents are stored.
const EXT: &str = "x-rigel-ext";
/// Upper bound on distinct external files followed from one import.
const MAX_EXTERNAL_FILES: usize = 256;
/// A `$ref` may appear this many times on the current schema path.
const MAX_REF_REPEATS: usize = 3;
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// Warning given when a spec has no `servers` (irrelevant when mocking it).
pub const NO_SERVERS_WARNING: &str = "no `servers` defined; baseUrl defaults to http://localhost";

/// Importer for OpenAPI 3.0 / 3.1 and Swagger 2.0 documents (JSON or YAML).
pub struct OpenApiImporter;

impl Importer for OpenApiImporter {
    fn id(&self) -> &'static str {
        "openapi"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(8192).collect();
        let head = head.trim_start();
        if head.starts_with('{') {
            return ["\"openapi\"", "\"swagger\""].iter().any(|k| {
                head.find(k)
                    .is_some_and(|i| head[i + k.len()..].trim_start().starts_with(':'))
            });
        }
        head.lines().any(|l| {
            ["openapi:", "swagger:", "\"openapi\":", "\"swagger\":"]
                .iter()
                .any(|k| l.starts_with(k))
        })
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        self.import_with_base(input, None)
    }
}

impl OpenApiImporter {
    /// Import `input`; relative-file `$ref`s resolve against `base_dir`.
    pub fn import_with_base(
        &self,
        input: &str,
        base_dir: Option<&Path>,
    ) -> Result<Imported, ImportError> {
        let mut root = parse_doc(input).map_err(invalid)?;
        let swagger2 = match &root {
            Value::Object(o) => {
                if o.get("openapi")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.starts_with("3."))
                {
                    false
                } else if o
                    .get("swagger")
                    .and_then(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .or_else(|| Some(v.to_string()))
                    })
                    .is_some_and(|v| v.starts_with('2'))
                {
                    true
                } else {
                    return Err(invalid(
                        "missing or unsupported `openapi` (3.x) / `swagger` (2.0) version",
                    ));
                }
            }
            _ => return Err(invalid("top-level value is not an object")),
        };
        let mut warnings = Vec::new();
        bundle(&mut root, base_dir, &mut warnings);
        let cx = Conv {
            root,
            swagger2,
            warnings: RefCell::new(warnings),
            vars: RefCell::new(Vec::new()),
            response_mode: Cell::new(false),
        };
        Ok(cx.convert())
    }

    /// Read and import a spec file; relative `$ref`s resolve next to it.
    pub fn import_file(&self, path: &Path) -> Result<Imported, ImportError> {
        let text = std::fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
        self.import_with_base(&text, path.parent())
    }
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "openapi",
        message: message.into(),
    }
}

fn parse_doc(input: &str) -> Result<Value, String> {
    let t = input.trim_start();
    if t.starts_with('{') {
        serde_json::from_str(t).map_err(|e| e.to_string())
    } else {
        serde_saphyr::from_str::<Value>(input).map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------
// External `$ref` bundling
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Bundler {
    ids: HashMap<PathBuf, usize>,
    queue: VecDeque<(usize, PathBuf)>,
    /// Canonical directory external `$ref`s must stay inside.
    root: Option<PathBuf>,
}

/// Largest single referenced file, and total across all of them.
const MAX_REF_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_REF_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// Read a regular file with a size cap; never reads devices or huge files.
fn read_capped(path: &Path, budget: &mut u64) -> Result<String, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let cap = MAX_REF_FILE_BYTES.min(*budget);
    let mut buf = Vec::new();
    f.take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > cap {
        return Err("file too large".into());
    }
    *budget -= buf.len() as u64;
    String::from_utf8(buf).map_err(|e| e.to_string())
}

fn bundle(root: &mut Value, base: Option<&Path>, warnings: &mut Vec<String>) {
    let mut b = Bundler {
        root: base.and_then(|d| d.canonicalize().ok()),
        ..Bundler::default()
    };
    let mut budget = MAX_REF_TOTAL_BYTES;
    rewrite_refs(root, "", base, &mut b, warnings);
    let mut loaded: Vec<Value> = vec![Value::Null; b.ids.len()];
    while let Some((id, path)) = b.queue.pop_front() {
        let doc = read_capped(&path, &mut budget).and_then(|t| parse_doc(&t));
        match doc {
            Ok(mut doc) => {
                let prefix = format!("/{EXT}/{id}");
                rewrite_refs(&mut doc, &prefix, path.parent(), &mut b, warnings);
                if loaded.len() < b.ids.len() {
                    loaded.resize(b.ids.len(), Value::Null);
                }
                loaded[id] = doc;
            }
            Err(e) => warnings.push(format!(
                "could not read referenced file {}: {e}",
                path.display()
            )),
        }
    }
    if loaded.len() < b.ids.len() {
        loaded.resize(b.ids.len(), Value::Null);
    }
    if !loaded.is_empty()
        && let Some(obj) = root.as_object_mut()
    {
        let ext: Map<String, Value> = loaded
            .into_iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect();
        obj.insert(EXT.to_owned(), Value::Object(ext));
    }
}

fn rewrite_refs(
    v: &mut Value,
    prefix: &str,
    dir: Option<&Path>,
    b: &mut Bundler,
    w: &mut Vec<String>,
) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(r)) = o.get_mut("$ref")
                && let Some(new) = new_ref(r, prefix, dir, b, w)
            {
                *r = new;
            }
            for (k, child) in o.iter_mut() {
                if k != "$ref" {
                    rewrite_refs(child, prefix, dir, b, w);
                }
            }
        }
        Value::Array(a) => {
            for child in a {
                rewrite_refs(child, prefix, dir, b, w);
            }
        }
        _ => {}
    }
}

fn new_ref(
    r: &str,
    prefix: &str,
    dir: Option<&Path>,
    b: &mut Bundler,
    w: &mut Vec<String>,
) -> Option<String> {
    if let Some(rest) = r.strip_prefix('#') {
        return (!prefix.is_empty()).then(|| format!("#{prefix}{rest}"));
    }
    if r.contains("://") {
        push_unique(w, format!("remote $ref `{r}` is not fetched"));
        return None;
    }
    let (file, frag) = r.split_once('#').unwrap_or((r, ""));
    let Some(dir) = dir else {
        push_unique(
            w,
            format!("relative $ref `{r}` needs a file path; import the spec from a file"),
        );
        return None;
    };
    let path = match dir.join(percent_decode(file)).canonicalize() {
        Ok(p) => p,
        Err(_) => {
            push_unique(w, format!("referenced file `{file}` not found"));
            return None;
        }
    };
    if !b.root.as_ref().is_some_and(|root| path.starts_with(root)) {
        push_unique(
            w,
            format!("referenced file `{file}` is outside the spec directory; skipped"),
        );
        return None;
    }
    let id = match b.ids.get(&path) {
        Some(id) => *id,
        None => {
            if b.ids.len() >= MAX_EXTERNAL_FILES {
                push_unique(w, format!("too many referenced files; `{file}` skipped"));
                return None;
            }
            let id = b.ids.len();
            b.ids.insert(path.clone(), id);
            b.queue.push_back((id, path));
            id
        }
    };
    Some(format!("#/{EXT}/{id}{frag}"))
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn push_unique(w: &mut Vec<String>, msg: String) {
    if !w.contains(&msg) {
        w.push(msg);
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Percent-encode everything except RFC 3986 unreserved characters.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

/// A JSON value as a plain string (arrays join with commas).
fn scalar(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(scalar).collect::<Vec<_>>().join(","),
        Value::Object(_) => v.to_string(),
        other => other.to_string(),
    }
}

fn is_json_mime(m: &str) -> bool {
    let m = m.split(';').next().unwrap_or(m).trim();
    m == "application/json" || m.ends_with("+json") || m == "text/json"
}

fn is_xml_mime(m: &str) -> bool {
    let m = m.split(';').next().unwrap_or(m).trim();
    m.ends_with("/xml") || m.ends_with("+xml")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// ---------------------------------------------------------------------------
// Conversion
// ---------------------------------------------------------------------------

struct Conv {
    root: Value,
    swagger2: bool,
    warnings: RefCell<Vec<String>>,
    /// Placeholder variables referenced by auth (`name`, `secret`).
    vars: RefCell<Vec<(&'static str, bool)>>,
    /// Generating a response body: skip `writeOnly` instead of `readOnly`.
    response_mode: Cell<bool>,
}

struct Server {
    url: String,
}

impl Conv {
    fn warn(&self, msg: impl Into<String>) {
        push_unique(&mut self.warnings.borrow_mut(), msg.into());
    }

    fn use_var(&self, name: &'static str, secret: bool) -> String {
        let mut vars = self.vars.borrow_mut();
        if !vars.iter().any(|(n, _)| *n == name) {
            vars.push((name, secret));
        }
        format!("{{{{{name}}}}}")
    }

    // ----- $ref handling --------------------------------------------------

    fn lookup(&self, r: &str) -> Option<&Value> {
        let p = r.strip_prefix('#')?;
        self.root.pointer(&percent_decode(p))
    }

    /// Follow `$ref` chains; warns (once) when a reference cannot be resolved.
    fn deref<'a>(&'a self, mut v: &'a Value) -> Option<&'a Value> {
        for _ in 0..32 {
            let Some(r) = v.get("$ref").and_then(Value::as_str) else {
                return Some(v);
            };
            match self.lookup(r) {
                Some(t) => v = t,
                None => {
                    self.warn(format!("unresolved $ref `{r}`"));
                    return None;
                }
            }
        }
        self.warn("$ref chain too long (cycle?)");
        None
    }

    // ----- schema example generation --------------------------------------

    fn example_of(&self, schema: &Value) -> Option<Value> {
        self.gen_schema(schema, &mut Vec::new(), 0)
    }

    fn gen_schema<'a>(
        &'a self,
        schema: &'a Value,
        stack: &mut Vec<&'a str>,
        depth: usize,
    ) -> Option<Value> {
        if depth > 24 {
            return None;
        }
        let base = stack.len();
        let mut s = schema;
        let mut result = None;
        let mut ok = true;
        for _ in 0..32 {
            let Some(r) = s.get("$ref").and_then(Value::as_str) else {
                break;
            };
            if stack.iter().filter(|x| **x == r).count() >= MAX_REF_REPEATS {
                ok = false;
                break;
            }
            match self.lookup(r) {
                Some(t) => {
                    stack.push(r);
                    s = t;
                }
                None => {
                    self.warn(format!("unresolved $ref `{r}`"));
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            result = self.gen_inner(s, stack, depth);
        }
        stack.truncate(base);
        result
    }

    fn gen_inner<'a>(
        &'a self,
        s: &'a Value,
        stack: &mut Vec<&'a str>,
        depth: usize,
    ) -> Option<Value> {
        if !s.is_object() {
            return None;
        }
        if let Some(v) = s.get("example").or_else(|| s.get("x-example")) {
            return Some(v.clone());
        }
        if let Some(v) = s
            .get("examples")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            return Some(v.clone());
        }
        if let Some(v) = s.get("default").or_else(|| s.get("const")) {
            return Some(v.clone());
        }
        if let Some(v) = s
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            return Some(v.clone());
        }

        // Composition: merge allOf parts (and our own properties); first branch
        // of oneOf / anyOf.
        let mut parts: Vec<Value> = Vec::new();
        if let Some(all) = s.get("allOf").and_then(Value::as_array) {
            for p in all {
                if let Some(v) = self.gen_schema(p, stack, depth + 1) {
                    parts.push(v);
                }
            }
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(first) = s.get(key).and_then(Value::as_array).and_then(|a| a.first())
                && let Some(v) = self.gen_schema(first, stack, depth + 1)
            {
                parts.push(v);
            }
        }
        let own = self.gen_typed(s, stack, depth);
        if !parts.is_empty() {
            if let Some(o) = own
                && o.is_object()
            {
                parts.push(o);
            }
            return Some(merge_parts(parts));
        }
        own
    }

    fn gen_typed<'a>(
        &'a self,
        s: &'a Value,
        stack: &mut Vec<&'a str>,
        depth: usize,
    ) -> Option<Value> {
        let ty = match s.get("type") {
            Some(Value::String(t)) => Some(t.as_str()),
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .find(|t| *t != "null")
                .or(Some("null")),
            _ => None,
        }
        .or_else(|| {
            if s.get("properties").is_some() || s.get("additionalProperties").is_some() {
                Some("object")
            } else if s.get("items").is_some() || s.get("prefixItems").is_some() {
                Some("array")
            } else {
                None
            }
        })?;
        match ty {
            "string" => Some(Value::String(string_example(s))),
            "integer" => Some(
                s.get("minimum")
                    .filter(|v| v.is_i64() || v.is_u64())
                    .cloned()
                    .unwrap_or(Value::from(0)),
            ),
            "number" => Some(
                s.get("minimum")
                    .filter(|v| v.is_number())
                    .cloned()
                    .unwrap_or(Value::from(0)),
            ),
            "boolean" => Some(Value::Bool(true)),
            "null" => Some(Value::Null),
            "file" => Some(Value::String(String::new())),
            "array" => {
                if let Some(prefix) = s.get("prefixItems").and_then(Value::as_array) {
                    let items = prefix
                        .iter()
                        .filter_map(|p| self.gen_schema(p, stack, depth + 1))
                        .collect();
                    return Some(Value::Array(items));
                }
                let item = s
                    .get("items")
                    .and_then(|i| self.gen_schema(i, stack, depth + 1));
                Some(Value::Array(item.into_iter().collect()))
            }
            "object" => {
                let mut out = Map::new();
                let props = s.get("properties").and_then(Value::as_object);
                if let Some(props) = props {
                    let required: Vec<&str> = s
                        .get("required")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let ordered = required
                        .iter()
                        .filter_map(|k| props.get_key_value(*k))
                        .chain(
                            props
                                .iter()
                                .filter(|(k, _)| !required.contains(&k.as_str())),
                        );
                    for (k, p) in ordered {
                        let hidden = if self.response_mode.get() {
                            "writeOnly"
                        } else {
                            "readOnly"
                        };
                        if self.deref(p).is_some_and(|d| flag(d, hidden)) {
                            continue;
                        }
                        if let Some(v) = self.gen_schema(p, stack, depth + 1) {
                            out.insert(k.clone(), v);
                        }
                    }
                } else if let Some(ap) = s.get("additionalProperties").filter(|v| v.is_object())
                    && let Some(v) = self.gen_schema(ap, stack, depth + 1)
                {
                    out.insert("additionalProp1".into(), v);
                }
                Some(Value::Object(out))
            }
            _ => None,
        }
    }

    // ----- top level ------------------------------------------------------

    fn convert(self) -> Imported {
        let root = &self.root;
        let info = root.get("info");
        let title = info
            .and_then(|i| text(i, "title"))
            .unwrap_or_else(|| "Untitled".into());
        let mut collection = empty_collection(title);
        collection.meta.description = info.and_then(|i| {
            let mut d = text(i, "description").unwrap_or_default();
            if let Some(v) = text(i, "version") {
                if !d.is_empty() {
                    d.push_str("\n\n");
                }
                d.push_str(&format!("Version: {v}"));
            }
            (!d.is_empty()).then_some(d)
        });

        let (_servers, base_var) = self.base_url();
        let mut variables = vec![Variable {
            description: Default::default(),
            key: "baseUrl".into(),
            value: base_var,
            secret: false,
            enabled: true,
            ..Default::default()
        }];

        // Collection-level security.
        let global_auth = match root.get("security") {
            Some(sec) => self
                .security_auth(sec, "the collection")
                .unwrap_or(Auth::None),
            None => Auth::None,
        };
        collection.meta.auth = global_auth.clone();
        collection.root.auth = global_auth.clone();

        let mut items: Vec<Item> = Vec::new();
        if let Some(paths) = root.get("paths").and_then(Value::as_object) {
            for (path, item) in paths {
                if path.starts_with("x-") {
                    continue;
                }
                let Some(item) = self.deref(item) else {
                    continue;
                };
                self.convert_path(path, item, &global_auth, &mut items);
            }
        } else {
            self.warn("document has no `paths`");
        }
        if let Some(hooks) = root.get("webhooks").and_then(Value::as_object)
            && !hooks.is_empty()
        {
            let names: Vec<&str> = hooks.keys().map(String::as_str).collect();
            self.warn(format!(
                "{} webhook(s) not imported (webhooks are incoming calls): {}",
                hooks.len(),
                names.join(", ")
            ));
        }
        number_items(&mut items);
        collection.root.items = items;

        for (name, secret) in self.vars.borrow().iter() {
            variables.push(Variable {
                description: Default::default(),
                key: (*name).into(),
                value: String::new(),
                secret: *secret,
                enabled: true,
                ..Default::default()
            });
        }
        Imported {
            collection,
            warnings: self.warnings.into_inner(),
            variables,
        }
    }

    /// The collection `baseUrl` value, plus the server list for overrides.
    fn base_url(&self) -> (Vec<Server>, String) {
        let root = &self.root;
        if self.swagger2 {
            let host = text(root, "host");
            let base_path = text(root, "basePath").unwrap_or_default();
            let url = match host {
                Some(h) => {
                    let scheme = root
                        .get("schemes")
                        .and_then(Value::as_array)
                        .and_then(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .find(|s| *s == "https")
                                .or_else(|| a.iter().find_map(Value::as_str))
                        })
                        .unwrap_or("https");
                    format!("{scheme}://{h}{base_path}")
                }
                None => {
                    self.warn("no `host` defined; set the `baseUrl` variable");
                    base_path
                }
            };
            let url = url.trim_end_matches('/').to_owned();
            return (vec![], url);
        }
        let servers = self.servers_of(root);
        match servers.first() {
            Some(s) => {
                let url = s.url.trim_end_matches('/').to_owned();
                if !url.contains("://") {
                    self.warn(format!(
                        "server URL `{}` is relative; set the `baseUrl` variable",
                        s.url
                    ));
                }
                if servers.len() > 1 {
                    self.warn(format!(
                        "{} additional server(s) ignored (only servers[0] is used as baseUrl)",
                        servers.len() - 1
                    ));
                }
                (servers, url)
            }
            None => {
                self.warn(NO_SERVERS_WARNING);
                (servers, "http://localhost".into())
            }
        }
    }

    /// `servers` of a node with `{variable}`s replaced by their defaults.
    fn servers_of(&self, node: &Value) -> Vec<Server> {
        let Some(list) = node.get("servers").and_then(Value::as_array) else {
            return vec![];
        };
        list.iter()
            .filter_map(|s| {
                let mut url = text(s, "url")?;
                if let Some(vars) = s.get("variables").and_then(Value::as_object) {
                    for (k, v) in vars {
                        let default = v
                            .get("default")
                            .map(scalar)
                            .or_else(|| {
                                v.get("enum")
                                    .and_then(Value::as_array)
                                    .and_then(|a| a.first())
                                    .map(scalar)
                            })
                            .unwrap_or_default();
                        url = url.replace(&format!("{{{k}}}"), &default);
                    }
                }
                Some(Server { url })
            })
            .collect()
    }

    fn convert_path(&self, path: &str, item: &Value, global_auth: &Auth, out: &mut Vec<Item>) {
        let path_servers = self.servers_of(item);
        let path_params: Vec<&Value> = item
            .get("parameters")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let Some(obj) = item.as_object() else {
            return;
        };
        for (method, op) in obj {
            if !METHODS.contains(&method.as_str()) {
                continue;
            }
            let Some(op) = self.deref(op) else { continue };
            let servers = if !self.servers_of(op).is_empty() {
                self.servers_of(op)
            } else {
                path_servers
                    .iter()
                    .map(|s| Server { url: s.url.clone() })
                    .collect()
            };
            let request = self.convert_op(path, method, op, &path_params, &servers, global_auth);
            let folder = self.folder_of(op, path);
            place(out, folder, request);
        }
    }

    fn folder_of(&self, op: &Value, path: &str) -> Option<String> {
        if let Some(tag) = op
            .get("tags")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            return Some(tag.to_owned());
        }
        path.split('/')
            .find(|s| !s.is_empty())
            .filter(|s| !s.contains('{'))
            .map(str::to_owned)
    }

    fn convert_op(
        &self,
        path: &str,
        method: &str,
        op: &Value,
        path_params: &[&Value],
        servers: &[Server],
        global_auth: &Auth,
    ) -> Request {
        let upper = method.to_uppercase();
        let summary = text(op, "summary");
        let name = summary
            .clone()
            .or_else(|| text(op, "operationId"))
            .unwrap_or_else(|| format!("{upper} {path}"));
        let ctx = format!("{upper} {path}");

        // URL.
        let base = match servers.first() {
            Some(s) => s.url.trim_end_matches('/').to_owned(),
            None => "{{baseUrl}}".to_owned(),
        };
        let url = format!("{base}{}", colon_path(path));
        let mut req = Request::new(name.clone(), upper.clone(), url);

        // Parameters: operation level overrides path level by (name, in).
        let mut params: Vec<&Value> = Vec::new();
        let op_params = op
            .get("parameters")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect::<Vec<_>>())
            .unwrap_or_default();
        for p in path_params.iter().chain(op_params.iter()) {
            let Some(p) = self.deref(p) else { continue };
            let key = (text(p, "name"), text(p, "in"));
            if let Some(slot) = params
                .iter_mut()
                .find(|q| (text(q, "name"), text(q, "in")) == key)
            {
                *slot = p;
            } else {
                params.push(p);
            }
        }
        let mut cookies: Vec<(String, String, bool)> = Vec::new();
        let mut form_params: Vec<&Value> = Vec::new();
        let mut body_param: Option<&Value> = None;
        for p in &params {
            let Some(pname) = text(p, "name") else {
                continue;
            };
            let loc = text(p, "in").unwrap_or_default();
            let required = flag(p, "required") || loc == "path";
            let value = self.param_value(p);
            let description = text(p, "description");
            match loc.as_str() {
                "path" => req.path_vars.push(KeyValue {
                    key: pname,
                    value,
                    enabled: true,
                    description,
                }),
                "query" => req.params.push(KeyValue {
                    key: encode(&pname),
                    value: encode(&value),
                    enabled: required,
                    description,
                }),
                "header" => {
                    if !["content-type", "accept", "authorization"]
                        .contains(&pname.to_ascii_lowercase().as_str())
                    {
                        req.headers.push(KeyValue {
                            key: pname,
                            value,
                            enabled: required,
                            description,
                        });
                    }
                }
                "cookie" => cookies.push((pname, value, required)),
                "formData" => form_params.push(p),
                "body" => body_param = Some(p),
                other => self.warn(format!("{ctx}: parameter `{pname}` in `{other}` ignored")),
            }
        }
        // Path variables referenced in the URL but never declared.
        for seg in path.split('/') {
            if let Some(n) = seg
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .filter(|n| !req.path_vars.iter().any(|v| v.key == *n))
            {
                req.path_vars.push(KeyValue::new(n, ""));
            }
        }
        if !cookies.is_empty() {
            req.headers.push(KeyValue {
                key: "Cookie".into(),
                value: cookies
                    .iter()
                    .map(|(k, v, _)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("; "),
                enabled: cookies.iter().any(|c| c.2),
                description: None,
            });
        }

        // Body.
        req.body = if self.swagger2 {
            self.swagger2_body(op, body_param, &form_params, &ctx)
        } else {
            self.oas3_body(op, &ctx)
        };

        // Responses become saved examples (what the mock serves).
        req.examples = self.response_examples(op, &ctx);

        // Callbacks are outgoing-from-server; not representable.
        if let Some(cb) = op.get("callbacks").and_then(Value::as_object)
            && !cb.is_empty()
        {
            self.warn(format!("{ctx}: {} callback(s) not imported", cb.len()));
        }

        // Auth.
        if let Some(sec) = op.get("security") {
            let auth = self.security_auth(sec, &ctx).unwrap_or(Auth::None);
            req.auth = if auth == *global_auth {
                Auth::Inherit
            } else {
                auth
            };
        }

        // Docs.
        let mut docs: Vec<String> = Vec::new();
        if flag(op, "deprecated") {
            docs.push("**Deprecated**".into());
        }
        if let Some(s) = &summary
            && *s != name
        {
            docs.push(s.clone());
        }
        if let Some(d) = text(op, "description") {
            docs.push(d);
        }
        if !docs.is_empty() {
            req.docs = Some(docs.join("\n\n"));
        }
        req
    }

    /// Value for a parameter: example, default, enum, then a generated one.
    fn param_value(&self, p: &Value) -> String {
        if let Some(v) = p.get("example").or_else(|| p.get("x-example")) {
            return scalar(v);
        }
        if let Some(v) = p.get("examples").and_then(Value::as_object).and_then(|m| {
            m.values()
                .next()
                .and_then(|e| self.deref(e).and_then(|e| e.get("value").map(scalar)))
        }) {
            return v;
        }
        let schema = if self.swagger2 || p.get("schema").is_none() {
            Some(p)
        } else {
            p.get("schema")
        };
        schema
            .and_then(|s| self.example_of(s))
            .map(|v| scalar(&v))
            .unwrap_or_default()
    }

    // ----- bodies ---------------------------------------------------------

    fn oas3_body(&self, op: &Value, ctx: &str) -> Body {
        let Some(rb) = op.get("requestBody").and_then(|r| self.deref(r)) else {
            return Body::None;
        };
        let Some(content) = rb.get("content").and_then(Value::as_object) else {
            return Body::None;
        };
        let pick = content
            .keys()
            .find(|k| is_json_mime(k))
            .or_else(|| {
                content
                    .keys()
                    .find(|k| k.starts_with("application/x-www-form-urlencoded"))
            })
            .or_else(|| content.keys().find(|k| k.starts_with("multipart/")))
            .or_else(|| content.keys().find(|k| is_xml_mime(k)))
            .or_else(|| content.keys().next());
        let Some(mime) = pick else {
            return Body::None;
        };
        let mt = &content[mime];
        let schema = mt.get("schema");
        let example = self.media_example(mt, ctx);
        self.build_body(mime, example, schema, ctx)
    }

    fn media_example(&self, mt: &Value, ctx: &str) -> Option<Value> {
        if let Some(v) = mt.get("example") {
            return Some(v.clone());
        }
        if let Some(exs) = mt.get("examples").and_then(Value::as_object)
            && let Some(first) = exs.values().next().and_then(|e| self.deref(e))
        {
            if let Some(v) = first.get("value") {
                return Some(v.clone());
            }
            if first.get("externalValue").is_some() {
                self.warn(format!("{ctx}: `externalValue` example not fetched"));
            }
        }
        mt.get("schema").and_then(|s| self.example_of(s))
    }

    fn swagger2_body(
        &self,
        op: &Value,
        body_param: Option<&Value>,
        form_params: &[&Value],
        ctx: &str,
    ) -> Body {
        let consumes: Vec<&str> = op
            .get("consumes")
            .or_else(|| self.root.get("consumes"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(bp) = body_param {
            let mime = consumes
                .iter()
                .find(|m| is_json_mime(m))
                .or(consumes.first())
                .copied()
                .unwrap_or("application/json");
            let schema = bp.get("schema");
            let example = bp
                .get("x-example")
                .cloned()
                .or_else(|| schema.and_then(|s| self.example_of(s)));
            return self.build_body(mime, example, schema, ctx);
        }
        if !form_params.is_empty() {
            let multipart = consumes.iter().any(|m| m.starts_with("multipart/"))
                || form_params
                    .iter()
                    .any(|p| text(p, "type").as_deref() == Some("file"));
            if multipart {
                let parts = form_params
                    .iter()
                    .filter_map(|p| {
                        let key = text(p, "name")?;
                        let required = flag(p, "required");
                        let file = text(p, "type").as_deref() == Some("file");
                        Some(MultipartPart {
                            key,
                            value: if file {
                                String::new()
                            } else {
                                self.param_value(p)
                            },
                            file: file.then(String::new),
                            enabled: required,
                            ..MultipartPart::text("", "")
                        })
                    })
                    .collect();
                return Body::Multipart { parts };
            }
            let fields = form_params
                .iter()
                .filter_map(|p| {
                    Some(KeyValue {
                        key: text(p, "name")?,
                        value: self.param_value(p),
                        enabled: flag(p, "required"),
                        description: text(p, "description"),
                    })
                })
                .collect();
            return Body::FormUrlencoded { fields };
        }
        Body::None
    }

    fn build_body(
        &self,
        mime: &str,
        example: Option<Value>,
        schema: Option<&Value>,
        ctx: &str,
    ) -> Body {
        let base_mime = mime.split(';').next().unwrap_or(mime).trim();
        if is_json_mime(base_mime) {
            let text = match example {
                Some(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                None => String::new(),
            };
            return Body::Json { text };
        }
        if base_mime == "application/x-www-form-urlencoded" || base_mime.starts_with("multipart/") {
            let resolved = schema.and_then(|s| self.deref(s));
            let required: Option<Vec<&str>> = resolved
                .and_then(|s| s.get("required"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect());
            let props = resolved
                .and_then(|s| s.get("properties"))
                .and_then(Value::as_object);
            let obj = match &example {
                Some(Value::Object(o)) => o.clone(),
                _ => Map::new(),
            };
            let enabled = |k: &str| required.as_ref().is_none_or(|r| r.contains(&k));
            if base_mime.starts_with("multipart/") {
                let parts = obj
                    .iter()
                    .map(|(k, v)| {
                        let is_file = props
                            .and_then(|p| p.get(k))
                            .and_then(|p| self.deref(p))
                            .is_some_and(|p| {
                                text(p, "format").as_deref() == Some("binary")
                                    || p.get("contentMediaType").is_some()
                                    || text(p, "contentEncoding").is_some_and(|e| e == "binary")
                            });
                        MultipartPart {
                            key: k.clone(),
                            value: if is_file { String::new() } else { scalar(v) },
                            file: is_file.then(String::new),
                            enabled: enabled(k),
                            ..MultipartPart::text("", "")
                        }
                    })
                    .collect();
                return Body::Multipart { parts };
            }
            let fields = obj
                .iter()
                .map(|(k, v)| KeyValue {
                    key: k.clone(),
                    value: scalar(v),
                    enabled: enabled(k),
                    description: None,
                })
                .collect();
            return Body::FormUrlencoded { fields };
        }
        if is_xml_mime(base_mime) {
            let text = match example {
                Some(Value::String(s)) => s,
                Some(v) => {
                    let name = schema
                        .and_then(|s| self.deref(s))
                        .and_then(|s| s.get("xml"))
                        .and_then(|x| text(x, "name"))
                        .unwrap_or_else(|| "root".into());
                    let mut out = String::new();
                    xml_from_value(&name, &v, &mut out, 0);
                    out
                }
                None => String::new(),
            };
            return Body::Raw {
                text,
                content_type: Some(mime.to_owned()),
            };
        }
        if base_mime.starts_with("text/") {
            let text = match example {
                Some(Value::String(s)) => s,
                Some(v) => scalar(&v),
                None => String::new(),
            };
            return Body::Raw {
                text,
                content_type: Some(mime.to_owned()),
            };
        }
        self.warn(format!(
            "{ctx}: request body `{mime}` imported as an empty raw body"
        ));
        Body::Raw {
            text: String::new(),
            content_type: Some(mime.to_owned()),
        }
    }

    // ----- responses -> examples -------------------------------------------

    /// One example per documented response (and per named example); 2xx first.
    fn response_examples(&self, op: &Value, ctx: &str) -> Vec<Example> {
        let Some(responses) = op.get("responses").and_then(Value::as_object) else {
            return Vec::new();
        };
        let only_default = responses
            .keys()
            .all(|k| k == "default" || k.starts_with("x-"));
        let mut out = Vec::new();
        for (key, resp) in responses {
            let status = match status_of(key) {
                Some(s) => s,
                None if key == "default" && only_default => 200,
                None => continue,
            };
            let Some(resp) = self.deref(resp) else {
                continue;
            };
            self.response_mode.set(true);
            if self.swagger2 {
                self.swagger2_response(op, status, resp, &mut out);
            } else {
                self.oas3_response(status, resp, ctx, &mut out);
            }
            self.response_mode.set(false);
        }
        // Stable: success responses first, spec order otherwise.
        out.sort_by_key(|e| !(200..300).contains(&e.status));
        out
    }

    /// Response headers with example values (`Content-Type` comes from the media type).
    fn response_headers(&self, resp: &Value) -> Vec<KeyValue> {
        let Some(h) = resp.get("headers").and_then(Value::as_object) else {
            return Vec::new();
        };
        h.iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("content-type"))
            .filter_map(|(k, def)| {
                let def = self.deref(def)?;
                Some(KeyValue::new(k.clone(), self.param_value(def)))
            })
            .collect()
    }

    fn oas3_response(&self, status: u16, resp: &Value, ctx: &str, out: &mut Vec<Example>) {
        let headers = self.response_headers(resp);
        let ex = |name: String, ct: Option<&str>, body: String| Example {
            name,
            status,
            headers: headers.clone(),
            body,
            content_type: ct.map(str::to_owned),
            ..Default::default()
        };
        let content = resp
            .get("content")
            .and_then(Value::as_object)
            .filter(|c| !c.is_empty());
        let Some(content) = content else {
            out.push(ex(status.to_string(), None, String::new()));
            return;
        };
        let Some(mime) = content
            .keys()
            .find(|k| is_json_mime(k))
            .or_else(|| content.keys().next())
        else {
            return;
        };
        let mt = &content[mime];
        let schema = mt.get("schema");
        if let Some(v) = mt.get("example") {
            let body = self.response_body(mime, v, schema);
            out.push(ex(status.to_string(), Some(mime), body));
            return;
        }
        let before = out.len();
        if let Some(exs) = mt.get("examples").and_then(Value::as_object) {
            for (key, e) in exs {
                let Some(e) = self.deref(e) else { continue };
                if let Some(v) = e.get("value") {
                    let body = self.response_body(mime, v, schema);
                    out.push(ex(format!("{status} {key}"), Some(mime), body));
                } else if e.get("externalValue").is_some() {
                    self.warn(format!("{ctx}: `externalValue` example not fetched"));
                }
            }
        }
        if out.len() > before {
            return;
        }
        let body = schema
            .and_then(|s| self.example_of(s))
            .map(|v| self.response_body(mime, &v, schema))
            .unwrap_or_default();
        out.push(ex(status.to_string(), Some(mime), body));
    }

    fn swagger2_response(&self, op: &Value, status: u16, resp: &Value, out: &mut Vec<Example>) {
        let produces: Vec<&str> = op
            .get("produces")
            .or_else(|| self.root.get("produces"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let schema = resp.get("schema");
        let examples = resp.get("examples").and_then(Value::as_object);
        let mime = examples
            .and_then(|e| {
                e.keys()
                    .find(|k| is_json_mime(k))
                    .or_else(|| e.keys().next())
                    .map(String::as_str)
            })
            .or_else(|| produces.iter().find(|m| is_json_mime(m)).copied())
            .or_else(|| produces.first().copied())
            .or_else(|| schema.map(|_| "application/json"));
        let value = match (mime, examples) {
            (Some(m), Some(e)) if e.contains_key(m) => e.get(m).cloned(),
            _ => schema.and_then(|s| self.example_of(s)),
        };
        let body = match (mime, &value) {
            (Some(m), Some(v)) => self.response_body(m, v, schema),
            _ => String::new(),
        };
        out.push(Example {
            name: status.to_string(),
            status,
            headers: self.response_headers(resp),
            body,
            content_type: mime.filter(|_| value.is_some()).map(str::to_owned),
            ..Default::default()
        });
    }

    /// Render an example value as body text for `mime`.
    fn response_body(&self, mime: &str, v: &Value, schema: Option<&Value>) -> String {
        if is_xml_mime(mime) {
            if let Value::String(s) = v {
                return s.clone();
            }
            let name = schema
                .and_then(|s| self.deref(s))
                .and_then(|s| s.get("xml"))
                .and_then(|x| text(x, "name"))
                .unwrap_or_else(|| "root".into());
            let mut out = String::new();
            xml_from_value(&name, v, &mut out, 0);
            return out;
        }
        match v {
            Value::String(s) if !is_json_mime(mime) => s.clone(),
            _ if is_json_mime(mime) => serde_json::to_string_pretty(v).unwrap_or_default(),
            other => scalar(other),
        }
    }

    // ----- security -------------------------------------------------------

    /// Auth for a `security` array. `None` means the field is not meaningful.
    fn security_auth(&self, sec: &Value, ctx: &str) -> Option<Auth> {
        let reqs = sec.as_array()?;
        if reqs.is_empty() {
            return Some(Auth::None);
        }
        let non_empty: Vec<&Map<String, Value>> = reqs
            .iter()
            .filter_map(Value::as_object)
            .filter(|o| !o.is_empty())
            .collect();
        let first = non_empty.first()?;
        if non_empty.len() > 1 {
            self.warn(format!(
                "{ctx}: {} alternative security requirements; using the first",
                non_empty.len()
            ));
        }
        if first.len() > 1 {
            self.warn(format!(
                "{ctx}: security requirement combines {} schemes; only the first is used",
                first.len()
            ));
        }
        let (name, scopes) = first.iter().next()?;
        let scopes: Vec<&str> = scopes
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        Some(self.scheme_auth(name, &scopes))
    }

    fn scheme_auth(&self, name: &str, req_scopes: &[&str]) -> Auth {
        let schemes = if self.swagger2 {
            self.root.get("securityDefinitions")
        } else {
            self.root
                .get("components")
                .and_then(|c| c.get("securitySchemes"))
        };
        let Some(scheme) = schemes
            .and_then(|s| s.get(name))
            .and_then(|s| self.deref(s))
        else {
            self.warn(format!("security scheme `{name}` is not defined"));
            return Auth::Inherit;
        };
        let ty = text(scheme, "type").unwrap_or_default();
        match ty.as_str() {
            "basic" => self.basic(),
            "http" => match text(scheme, "scheme")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "basic" => self.basic(),
                "bearer" => Auth::Bearer {
                    token: self.use_var("token", true),
                },
                other => {
                    self.warn(format!(
                        "security scheme `{name}`: http scheme `{other}` is not supported"
                    ));
                    Auth::None
                }
            },
            "apiKey" => {
                let key = text(scheme, "name").unwrap_or_default();
                match text(scheme, "in").as_deref() {
                    Some("header") => Auth::ApiKey {
                        key,
                        value: self.use_var("apiKey", true),
                        location: ApiKeyLocation::Header,
                    },
                    Some("query") => Auth::ApiKey {
                        key,
                        value: self.use_var("apiKey", true),
                        location: ApiKeyLocation::Query,
                    },
                    other => {
                        self.warn(format!(
                            "security scheme `{name}`: apiKey in `{}` is not supported \
                             (add a Cookie header manually)",
                            other.unwrap_or("?")
                        ));
                        Auth::None
                    }
                }
            }
            "oauth2" => self.oauth2(name, scheme, req_scopes),
            "openIdConnect" => {
                let url = text(scheme, "openIdConnectUrl").unwrap_or_default();
                self.warn(format!(
                    "security scheme `{name}`: OpenID Connect discovery (`{url}`) is not \
                     resolved; imported as an authorization-code grant, fill in the \
                     endpoints"
                ));
                Auth::OAuth2(OAuth2Auth {
                    grant: OAuth2Grant::AuthorizationCode,
                    client_id: self.use_var("clientId", false),
                    client_secret: self.use_var("clientSecret", true),
                    scope: (!req_scopes.is_empty()).then(|| req_scopes.join(" ")),
                    ..OAuth2Auth::default()
                })
            }
            "mutualTLS" => {
                self.warn(format!(
                    "security scheme `{name}`: mutualTLS is configured via client certificates, \
                     not imported"
                ));
                Auth::None
            }
            other => {
                self.warn(format!(
                    "security scheme `{name}`: unknown type `{other}` ignored"
                ));
                Auth::None
            }
        }
    }

    fn basic(&self) -> Auth {
        Auth::Basic {
            username: self.use_var("username", false),
            password: self.use_var("password", true),
        }
    }

    fn oauth2(&self, name: &str, scheme: &Value, req_scopes: &[&str]) -> Auth {
        // (grant, flow object)
        let mut flows: Vec<(OAuth2Grant, &Value)> = Vec::new();
        if self.swagger2 {
            let grant = match text(scheme, "flow").as_deref() {
                Some("application") => Some(OAuth2Grant::ClientCredentials),
                Some("password") => Some(OAuth2Grant::Password),
                Some("accessCode") => Some(OAuth2Grant::AuthorizationCode),
                Some("implicit") => Some(OAuth2Grant::Implicit),
                _ => None,
            };
            if let Some(g) = grant {
                flows.push((g, scheme));
            }
        } else if let Some(f) = scheme.get("flows") {
            for (key, grant) in [
                ("clientCredentials", OAuth2Grant::ClientCredentials),
                ("authorizationCode", OAuth2Grant::AuthorizationCode),
                ("password", OAuth2Grant::Password),
                ("implicit", OAuth2Grant::Implicit),
                ("deviceAuthorization", OAuth2Grant::DeviceCode),
            ] {
                if let Some(flow) = f.get(key) {
                    flows.push((grant, flow));
                }
            }
        }
        let Some(&(grant, flow)) = flows.first() else {
            self.warn(format!(
                "security scheme `{name}`: oauth2 has no usable flow"
            ));
            return Auth::None;
        };
        if flows.len() > 1 {
            self.warn(format!(
                "security scheme `{name}`: {} oauth2 flows defined; using {:?}",
                flows.len(),
                grant
            ));
        }
        let scope = if !req_scopes.is_empty() {
            Some(req_scopes.join(" "))
        } else {
            flow.get("scopes")
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty())
                .map(|m| m.keys().cloned().collect::<Vec<_>>().join(" "))
        };
        let mut a = OAuth2Auth {
            grant,
            token_url: text(flow, "tokenUrl").unwrap_or_default(),
            client_id: self.use_var("clientId", false),
            client_secret: self.use_var("clientSecret", true),
            scope,
            auth_url: text(flow, "authorizationUrl"),
            device_auth_url: text(flow, "deviceAuthorizationUrl"),
            ..OAuth2Auth::default()
        };
        if grant == OAuth2Grant::Password {
            a.username = Some(self.use_var("username", false));
            a.password = Some(self.use_var("password", true));
        }
        Auth::OAuth2(a)
    }
}

/// `200` -> 200, `2XX` -> 200; anything else (`default`, `x-...`) -> `None`.
fn status_of(key: &str) -> Option<u16> {
    if let Ok(n) = key.parse::<u16>() {
        return (100..=599).contains(&n).then_some(n);
    }
    let b = key.as_bytes();
    if b.len() == 3 && b[1..].eq_ignore_ascii_case(b"XX") && (b'1'..=b'5').contains(&b[0]) {
        return Some(u16::from(b[0] - b'0') * 100);
    }
    None
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// `/pets/{id}` → `/pets/:id`.
fn colon_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(i) = rest.find('{') {
        match rest[i..].find('}') {
            Some(j) => {
                out.push_str(&rest[..i]);
                out.push(':');
                out.push_str(&rest[i + 1..i + j]);
                rest = &rest[i + j + 1..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

fn string_example(s: &Value) -> String {
    let fmt = s.get("format").and_then(Value::as_str).unwrap_or("");
    match fmt {
        "date-time" => "2024-01-01T00:00:00Z",
        "date" => "2024-01-01",
        "time" => "00:00:00Z",
        "email" | "idn-email" => "user@example.com",
        "uuid" => "00000000-0000-0000-0000-000000000000",
        "uri" | "url" | "iri" => "https://example.com",
        "hostname" | "idn-hostname" => "example.com",
        "ipv4" => "192.0.2.1",
        "ipv6" => "2001:db8::1",
        "byte" => "c3RyaW5n",
        "binary" => "",
        _ => "string",
    }
    .to_owned()
}

fn merge_parts(parts: Vec<Value>) -> Value {
    let mut merged = Map::new();
    let mut any_object = false;
    let mut first = None;
    for p in parts {
        match p {
            Value::Object(o) => {
                any_object = true;
                for (k, v) in o {
                    merged.entry(k).or_insert(v);
                }
            }
            other => {
                first.get_or_insert(other);
            }
        }
    }
    if any_object {
        Value::Object(merged)
    } else {
        first.unwrap_or(Value::Null)
    }
}

fn xml_from_value(name: &str, v: &Value, out: &mut String, depth: usize) {
    let pad = "  ".repeat(depth);
    match v {
        Value::Object(o) => {
            out.push_str(&format!("{pad}<{name}>\n"));
            for (k, child) in o {
                xml_from_value(k, child, out, depth + 1);
            }
            out.push_str(&format!("{pad}</{name}>\n"));
        }
        Value::Array(a) => {
            for child in a {
                xml_from_value(name, child, out, depth);
            }
        }
        other => out.push_str(&format!(
            "{pad}<{name}>{}</{name}>\n",
            xml_escape(&scalar(other))
        )),
    }
}

/// Put `req` in the folder `folder` (created on first use), or at the root.
fn place(items: &mut Vec<Item>, folder: Option<String>, req: Request) {
    let item = Item::Request(RequestItem {
        path: String::new(),
        request: req,
    });
    let Some(name) = folder else {
        items.push(item);
        return;
    };
    let pos = items
        .iter()
        .position(|i| matches!(i, Item::Folder(f) if f.name == name));
    match pos {
        Some(p) => {
            if let Item::Folder(f) = &mut items[p] {
                f.items.push(item);
            }
        }
        None => items.push(Item::Folder(Folder {
            name,
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items: vec![item],
        })),
    }
}

fn number_items(items: &mut [Item]) {
    for (i, item) in items.iter_mut().enumerate() {
        let seq = i as u32;
        match item {
            Item::Folder(f) => {
                f.seq = seq;
                number_items(&mut f.items);
            }
            Item::Request(r) => r.request.seq = seq,
        }
    }
}
