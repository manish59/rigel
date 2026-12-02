//! The spec model: a parsed OpenAPI 3.0/3.1 or Swagger 2.0 document with
//! source positions, `$ref` resolution (local and directory-confined file
//! refs, never URLs) and cycle detection, plus typed views over the
//! operations, components and servers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::diag::SpecError;
use crate::source::{ParseError, SourceMap, parse_document, unescape};

/// The spec dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    /// Swagger 2.0.
    Swagger20,
    /// OpenAPI 3.0.x.
    Oas30,
    /// OpenAPI 3.1.x and later.
    Oas31,
}

impl Dialect {
    /// True for OpenAPI 3.x.
    pub fn is_oas3(self) -> bool {
        !matches!(self, Dialect::Swagger20)
    }
}

/// HTTP methods a path item may carry, in conventional order.
pub const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// Maximum size of one referenced file.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum number of distinct referenced files.
const MAX_EXTERNALS: usize = 256;

/// One parsed source file with its position index.
#[derive(Debug, Clone)]
pub struct Doc {
    /// The parsed value.
    pub value: Value,
    /// Pointer -> position index of the source text.
    pub map: SourceMap,
}

/// Why a `$ref` could not be followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefError {
    /// The reference is a URL; remote references are never fetched.
    Remote(String),
    /// The reference leaves the spec's directory.
    Escapes(String),
    /// The referenced file does not exist or cannot be read.
    FileNotFound(String),
    /// The referenced file is too large or too many files are referenced.
    TooBig(String),
    /// The referenced file does not parse.
    Parse(String),
    /// The pointer does not exist in the target document.
    Missing(String),
    /// The reference form is unsupported or malformed.
    Invalid(String),
    /// Aliases of aliases loop forever.
    AliasCycle(String),
    /// A file reference was used on text with no directory to resolve against.
    NoBase(String),
}

impl std::fmt::Display for RefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefError::Remote(r) => write!(f, "remote reference {r:?} is not fetched"),
            RefError::Escapes(r) => write!(f, "reference {r:?} leaves the spec directory"),
            RefError::FileNotFound(r) => write!(f, "referenced file {r:?} cannot be read"),
            RefError::TooBig(m) => write!(f, "{m}"),
            RefError::Parse(m) => write!(f, "referenced file does not parse: {m}"),
            RefError::Missing(r) => write!(f, "unknown $ref {r:?}"),
            RefError::Invalid(m) => write!(f, "{m}"),
            RefError::AliasCycle(r) => write!(f, "$ref {r:?} resolves to itself through aliases"),
            RefError::NoBase(r) => {
                write!(
                    f,
                    "file reference {r:?} cannot be resolved without a file path"
                )
            }
        }
    }
}

/// A resolved reference target.
#[derive(Debug, Clone)]
pub struct Resolved<'a> {
    /// File key of the target (`""` is the main document).
    pub file: String,
    /// JSON pointer of the target inside that file.
    pub pointer: String,
    /// The target value.
    pub value: &'a Value,
}

/// An occurrence of `$ref` in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefSite {
    /// Pointer of the object holding `$ref`.
    pub pointer: String,
    /// The reference string, or `None` when `$ref` is not a string.
    pub target: Option<String>,
}

/// A cycle of references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefCycle {
    /// The nodes on the cycle as `(file, pointer)`.
    pub nodes: Vec<(String, String)>,
    /// True when every node is a bare `{$ref}` alias, so the cycle can never resolve.
    pub alias: bool,
    /// File of the `$ref` that closes the cycle.
    pub file: String,
    /// Pointer of the `$ref` object that closes the cycle.
    pub pointer: String,
}

/// A named entry of `components` (or the Swagger 2.0 equivalents).
#[derive(Debug, Clone)]
pub struct Component<'a> {
    /// Section: `schemas`, `parameters`, `responses`, `requestBodies`, `headers`,
    /// `examples`, `securitySchemes`, `links`, `callbacks` or `pathItems`.
    pub section: &'static str,
    /// Entry name.
    pub name: &'a str,
    /// Pointer of the entry in the main document.
    pub pointer: String,
    /// The entry.
    pub value: &'a Value,
}

/// One operation of a path item.
#[derive(Debug, Clone)]
pub struct OperationRef<'a> {
    /// File key holding the operation (path items may be `$ref`s to other files).
    pub file: String,
    /// Path template, e.g. `/pets/{id}`.
    pub path: &'a str,
    /// Lower-case method.
    pub method: &'static str,
    /// Pointer of the operation in `file`.
    pub pointer: String,
    /// Pointer of the path item in `file`.
    pub path_pointer: String,
    /// The operation object.
    pub op: &'a Value,
    /// The path item object.
    pub path_item: &'a Value,
}

/// A server (Swagger 2.0 `host`/`basePath` are folded into URLs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// URL with server variables substituted by their defaults.
    pub url: String,
    /// Description, if any.
    pub description: Option<String>,
}

/// A loaded spec.
#[derive(Debug, Clone)]
pub struct Spec {
    /// The dialect (defaults to 3.0 when the version field is unusable).
    pub dialect: Dialect,
    /// The raw `openapi`/`swagger` field when it is a string.
    pub version: Option<String>,
    /// The main document.
    pub main: Doc,
    externals: BTreeMap<String, Doc>,
    failed_files: HashMap<String, RefError>,
    base_dir: Option<PathBuf>,
}

impl Spec {
    /// Parse `text`. File `$ref`s are only followed when `base_dir` is given,
    /// and never outside it.
    pub fn from_text(text: &str, base_dir: Option<&Path>) -> Result<Spec, ParseError> {
        let value = parse_document(text)?;
        Ok(Spec::from_parts(value, text.to_owned(), base_dir))
    }

    /// Read and parse `path`, following confined relative file refs.
    pub fn load(path: &Path) -> Result<Spec, SpecError> {
        let text = std::fs::read_to_string(path).map_err(|e| SpecError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        let dir = dir.unwrap_or(Path::new("."));
        Spec::from_text(&text, Some(dir)).map_err(|e| {
            SpecError::Invalid(format!(
                "{}:{}:{}: {}",
                path.display(),
                e.pos.line,
                e.pos.column,
                e.message
            ))
        })
    }

    fn from_parts(value: Value, text: String, base_dir: Option<&Path>) -> Spec {
        let (dialect, version) = detect_dialect(&value);
        let mut spec = Spec {
            dialect,
            version,
            main: Doc {
                map: SourceMap::scan(text),
                value,
            },
            externals: BTreeMap::new(),
            failed_files: HashMap::new(),
            base_dir: base_dir.map(Path::to_path_buf),
        };
        spec.load_externals();
        spec
    }

    /// Keys of the loaded referenced files (relative to the spec directory).
    pub fn external_files(&self) -> impl Iterator<Item = &str> {
        self.externals.keys().map(String::as_str)
    }

    /// The document for a file key (`""` is the main document).
    pub fn doc(&self, file: &str) -> Option<&Doc> {
        if file.is_empty() {
            Some(&self.main)
        } else {
            self.externals.get(file)
        }
    }

    fn load_externals(&mut self) {
        let Some(base) = self.base_dir.clone() else {
            return;
        };
        let Ok(canon_base) = std::fs::canonicalize(&base) else {
            return;
        };
        let mut queue = vec![String::new()];
        while let Some(key) = queue.pop() {
            let sites = match self.doc(&key) {
                Some(d) => collect_refs(&d.value),
                None => continue,
            };
            for site in sites {
                let Some(target) = site.target else { continue };
                let (file_part, _) = split_ref(&target);
                if file_part.is_empty() {
                    continue;
                }
                let Ok(fkey) = ref_target_key(&key, file_part) else {
                    continue;
                };
                if self.externals.contains_key(&fkey) || self.failed_files.contains_key(&fkey) {
                    continue;
                }
                if self.externals.len() >= MAX_EXTERNALS {
                    self.failed_files.insert(
                        fkey,
                        RefError::TooBig(format!("more than {MAX_EXTERNALS} files are referenced")),
                    );
                    continue;
                }
                match read_confined(&canon_base, &fkey) {
                    Ok(doc) => {
                        self.externals.insert(fkey.clone(), doc);
                        queue.push(fkey);
                    }
                    Err(e) => {
                        self.failed_files.insert(fkey, e);
                    }
                }
            }
        }
    }

    /// Follow one `$ref` string found in file `from`.
    pub fn resolve(&self, from: &str, reference: &str) -> Result<Resolved<'_>, RefError> {
        let (file_part, frag) = split_ref(reference);
        let file_key = if file_part.is_empty() {
            from.to_owned()
        } else {
            if self.base_dir.is_none() {
                // Still refuse URLs with the right message.
                ref_target_key(from, file_part)?;
                return Err(RefError::NoBase(reference.to_owned()));
            }
            let k = ref_target_key(from, file_part)?;
            if let Some(e) = self.failed_files.get(&k) {
                return Err(e.clone());
            }
            k
        };
        let doc = self
            .doc(&file_key)
            .ok_or_else(|| RefError::FileNotFound(reference.to_owned()))?;
        let frag = percent_decode(frag);
        if !frag.is_empty() && !frag.starts_with('/') {
            return Err(RefError::Invalid(format!(
                "$ref {reference:?}: only JSON-pointer fragments are supported"
            )));
        }
        match get_pointer(&doc.value, &frag) {
            Some(value) => Ok(Resolved {
                file: file_key,
                pointer: frag,
                value,
            }),
            None => Err(RefError::Missing(reference.to_owned())),
        }
    }

    /// Follow a chain of `$ref`s to the first value that is not itself a bare reference.
    pub fn resolve_deep(&self, from: &str, reference: &str) -> Result<Resolved<'_>, RefError> {
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut cur = self.resolve(from, reference)?;
        loop {
            if !seen.insert((cur.file.clone(), cur.pointer.clone())) {
                return Err(RefError::AliasCycle(reference.to_owned()));
            }
            let next = match cur.value.as_object().and_then(|o| o.get("$ref")) {
                Some(Value::String(r)) if seen.len() < 64 => r.clone(),
                _ => return Ok(cur),
            };
            cur = self.resolve(&cur.file.clone(), &next)?;
        }
    }

    /// Resolve `v` if it is a `{"$ref": ..}` object, else return it as is.
    pub fn deref<'a>(&'a self, file: &str, v: &'a Value) -> Result<(String, &'a Value), RefError> {
        match v.as_object().and_then(|o| o.get("$ref")) {
            Some(Value::String(r)) => {
                let res = self.resolve_deep(file, r)?;
                Ok((res.file, res.value))
            }
            _ => Ok((file.to_owned(), v)),
        }
    }

    /// Cycles formed by `$ref`s. Recursive schemas are legal (`alias == false`);
    /// alias-only cycles can never resolve.
    pub fn ref_cycles(&self) -> Vec<RefCycle> {
        let mut c = CycleFinder {
            spec: self,
            visited: HashSet::new(),
            stack: Vec::new(),
            out: Vec::new(),
            seen_cycles: HashSet::new(),
        };
        for comp in self.components() {
            let node = (String::new(), comp.pointer.clone());
            if c.visited.insert(node.clone()) {
                c.stack.push(node);
                c.walk("", &comp.pointer, comp.value, 0);
                c.stack.pop();
            }
        }
        c.walk("", "", &self.main.value, 0);
        let keys: Vec<String> = self.externals.keys().cloned().collect();
        for k in keys {
            if let Some(d) = self.externals.get(&k) {
                let node = (k.clone(), String::new());
                if c.visited.insert(node.clone()) {
                    c.stack.push(node);
                    c.walk(&k, "", &d.value, 0);
                    c.stack.pop();
                }
            }
        }
        c.out
    }

    // ------------------------------------------------------ typed views --

    /// The `info` object.
    pub fn info(&self) -> Option<&Map<String, Value>> {
        self.main.value.get("info").and_then(Value::as_object)
    }

    /// Title from `info`.
    pub fn title(&self) -> Option<&str> {
        self.info()?.get("title")?.as_str()
    }

    /// Declared servers. Swagger 2.0 `host`/`basePath`/`schemes` are folded in.
    pub fn servers(&self) -> Vec<Server> {
        let root = &self.main.value;
        if self.dialect == Dialect::Swagger20 {
            let host = root.get("host").and_then(Value::as_str).unwrap_or("");
            if host.is_empty() {
                return Vec::new();
            }
            let base = root.get("basePath").and_then(Value::as_str).unwrap_or("");
            let schemes: Vec<&str> = root
                .get("schemes")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .filter(|v: &Vec<&str>| !v.is_empty())
                .unwrap_or_else(|| vec!["https"]);
            return schemes
                .into_iter()
                .map(|s| Server {
                    url: format!("{s}://{host}{base}"),
                    description: None,
                })
                .collect();
        }
        root.get("servers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_object)
                    .filter_map(|s| {
                        let mut url = s.get("url")?.as_str()?.to_owned();
                        if let Some(vars) = s.get("variables").and_then(Value::as_object) {
                            for (k, v) in vars {
                                if let Some(d) = v.get("default").and_then(Value::as_str) {
                                    url = url.replace(&format!("{{{k}}}"), d);
                                }
                            }
                        }
                        Some(Server {
                            url,
                            description: s
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Operations of every path item (path items that are `$ref`s are followed).
    pub fn operations(&self) -> Vec<OperationRef<'_>> {
        let mut out = Vec::new();
        let Some(paths) = self.main.value.get("paths").and_then(Value::as_object) else {
            return out;
        };
        for (path, item) in paths {
            let mut file = String::new();
            let mut item_ptr = format!("/paths/{}", crate::source::escape(path));
            let mut item_v = item;
            if let Some(Value::String(r)) = item.as_object().and_then(|o| o.get("$ref"))
                && let Ok(res) = self.resolve_deep("", r)
            {
                file = res.file;
                item_ptr = res.pointer;
                item_v = res.value;
            }
            let Some(obj) = item_v.as_object() else {
                continue;
            };
            for m in METHODS {
                if let Some(op) = obj.get(m)
                    && op.is_object()
                {
                    out.push(OperationRef {
                        file: file.clone(),
                        path,
                        method: m,
                        pointer: format!("{item_ptr}/{m}"),
                        path_pointer: item_ptr.clone(),
                        op,
                        path_item: item_v,
                    });
                }
            }
        }
        out
    }

    /// `(section, pointer prefix)` of the component maps in this dialect.
    pub fn component_sections(&self) -> Vec<(&'static str, &'static str)> {
        if self.dialect == Dialect::Swagger20 {
            vec![
                ("schemas", "/definitions"),
                ("parameters", "/parameters"),
                ("responses", "/responses"),
                ("securitySchemes", "/securityDefinitions"),
            ]
        } else {
            vec![
                ("schemas", "/components/schemas"),
                ("responses", "/components/responses"),
                ("parameters", "/components/parameters"),
                ("examples", "/components/examples"),
                ("requestBodies", "/components/requestBodies"),
                ("headers", "/components/headers"),
                ("securitySchemes", "/components/securitySchemes"),
                ("links", "/components/links"),
                ("callbacks", "/components/callbacks"),
                ("pathItems", "/components/pathItems"),
            ]
        }
    }

    /// Named entries of the component maps of the main document.
    pub fn components(&self) -> Vec<Component<'_>> {
        let mut out = Vec::new();
        for (section, prefix) in self.component_sections() {
            if let Some(map) = get_pointer(&self.main.value, prefix).and_then(Value::as_object) {
                for (name, value) in map {
                    out.push(Component {
                        section,
                        name,
                        pointer: format!("{prefix}/{}", crate::source::escape(name)),
                        value,
                    });
                }
            }
        }
        out
    }

    /// Effective parameters of an operation: path-level then operation-level,
    /// with `$ref`s followed. Unresolvable entries are skipped.
    pub fn parameters_of<'a>(&'a self, op: &OperationRef<'a>) -> Vec<&'a Value> {
        let mut out: Vec<&Value> = Vec::new();
        for list in [op.path_item.get("parameters"), op.op.get("parameters")] {
            let Some(arr) = list.and_then(Value::as_array) else {
                continue;
            };
            for p in arr {
                if let Ok((_, v)) = self.deref(&op.file, p)
                    && v.is_object()
                {
                    out.push(v);
                }
            }
        }
        out
    }
}

fn detect_dialect(root: &Value) -> (Dialect, Option<String>) {
    if let Some(Value::String(s)) = root.get("swagger") {
        return (Dialect::Swagger20, Some(s.clone()));
    }
    if let Some(Value::String(s)) = root.get("openapi") {
        let minor = s
            .strip_prefix("3.")
            .and_then(|r| r.split('.').next())
            .and_then(|m| m.parse::<u32>().ok());
        let d = match minor {
            Some(0) | None => Dialect::Oas30,
            Some(_) => Dialect::Oas31,
        };
        return (d, Some(s.clone()));
    }
    (Dialect::Oas30, None)
}

// ----------------------------------------------------------- ref helpers --

/// Split `file#fragment`.
pub fn split_ref(r: &str) -> (&str, &str) {
    match r.split_once('#') {
        Some((f, frag)) => (f, frag),
        None => (r, ""),
    }
}

/// Look up a JSON pointer.
pub fn get_pointer<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    if pointer.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for seg in pointer.strip_prefix('/')?.split('/') {
        let seg = unescape(seg);
        cur = match cur {
            Value::Object(m) => m.get(&seg)?,
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

pub(crate) fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(h) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(h, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The file key a reference's file part points at, relative to the spec
/// directory. Refuses URLs and anything that leaves the directory.
pub fn ref_target_key(from_key: &str, file_part: &str) -> Result<String, RefError> {
    let decoded = percent_decode(file_part);
    if decoded.starts_with("//") {
        return Err(RefError::Remote(file_part.to_owned()));
    }
    if let Some(i) = decoded.find(':') {
        let scheme = &decoded[..i];
        if !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return Err(RefError::Remote(file_part.to_owned()));
        }
    }
    if decoded.contains('\\') || decoded.contains('\0') || decoded.starts_with('/') {
        return Err(RefError::Escapes(file_part.to_owned()));
    }
    let mut parts: Vec<&str> = match from_key.rsplit_once('/') {
        Some((dir, _)) => dir.split('/').collect(),
        None => Vec::new(),
    };
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(RefError::Escapes(file_part.to_owned()));
                }
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(RefError::FileNotFound(file_part.to_owned()));
    }
    Ok(parts.join("/"))
}

pub(crate) fn read_confined(canon_base: &Path, key: &str) -> Result<Doc, RefError> {
    let joined = canon_base.join(key);
    let canon =
        std::fs::canonicalize(&joined).map_err(|_| RefError::FileNotFound(key.to_owned()))?;
    if !canon.starts_with(canon_base) {
        return Err(RefError::Escapes(key.to_owned()));
    }
    let meta = std::fs::metadata(&canon).map_err(|_| RefError::FileNotFound(key.to_owned()))?;
    if !meta.is_file() {
        return Err(RefError::FileNotFound(key.to_owned()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(RefError::TooBig(format!(
            "referenced file {key:?} is larger than {} MB",
            MAX_FILE_BYTES / 1024 / 1024
        )));
    }
    let text =
        std::fs::read_to_string(&canon).map_err(|_| RefError::FileNotFound(key.to_owned()))?;
    let value = parse_document(&text).map_err(|e| {
        RefError::Parse(format!(
            "{key}:{}:{}: {}",
            e.pos.line, e.pos.column, e.message
        ))
    })?;
    Ok(Doc {
        map: SourceMap::scan(text),
        value,
    })
}

// ---------------------------------------------------------- ref walking --

/// Keys whose value is a map of *names* (children are not keywords).
const NAME_MAPS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "schemas",
    "responses",
    "parameters",
    "headers",
    "content",
    "links",
    "callbacks",
    "examples",
    "requestBodies",
    "securitySchemes",
    "securityDefinitions",
    "paths",
    "mapping",
    "variables",
    "scopes",
    "encoding",
    "pathItems",
    "webhooks",
    "dependentSchemas",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Keywords,
    Names,
    ExampleNames,
}

/// Every `$ref` object of `root` (skipping example/default/enum data).
pub fn collect_refs(root: &Value) -> Vec<RefSite> {
    let mut out = Vec::new();
    let mut ptr = String::new();
    walk_refs(root, &mut ptr, Mode::Keywords, false, &mut out);
    out
}

fn walk_refs(v: &Value, ptr: &mut String, mode: Mode, skip_value: bool, out: &mut Vec<RefSite>) {
    match v {
        Value::Object(m) => {
            if mode == Mode::Keywords
                && let Some(r) = m.get("$ref")
            {
                out.push(RefSite {
                    pointer: ptr.clone(),
                    target: r.as_str().map(str::to_owned),
                });
            }
            for (k, child) in m {
                if !child.is_object() && !child.is_array() {
                    continue;
                }
                let child_mode = match mode {
                    Mode::Keywords => {
                        if k.starts_with("x-")
                            || matches!(
                                k.as_str(),
                                "example" | "default" | "enum" | "const" | "security"
                            )
                        {
                            continue;
                        }
                        if skip_value && k == "value" {
                            continue;
                        }
                        if k == "examples" {
                            if child.is_array() {
                                continue;
                            }
                            Mode::ExampleNames
                        } else if NAME_MAPS.contains(&k.as_str()) && child.is_object() {
                            Mode::Names
                        } else {
                            Mode::Keywords
                        }
                    }
                    Mode::Names | Mode::ExampleNames => Mode::Keywords,
                };
                let len = ptr.len();
                ptr.push('/');
                ptr.push_str(&crate::source::escape(k));
                walk_refs(child, ptr, child_mode, mode == Mode::ExampleNames, out);
                ptr.truncate(len);
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                if !child.is_object() && !child.is_array() {
                    continue;
                }
                let len = ptr.len();
                ptr.push('/');
                ptr.push_str(&i.to_string());
                walk_refs(child, ptr, Mode::Keywords, false, out);
                ptr.truncate(len);
            }
        }
        _ => {}
    }
}

struct CycleFinder<'a> {
    spec: &'a Spec,
    visited: HashSet<(String, String)>,
    stack: Vec<(String, String)>,
    out: Vec<RefCycle>,
    seen_cycles: HashSet<(String, String)>,
}

fn is_alias(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$ref").is_some_and(Value::is_string))
}

impl CycleFinder<'_> {
    fn walk(&mut self, file: &str, base_ptr: &str, root: &Value, depth: usize) {
        if depth > 600 {
            return;
        }
        for site in collect_refs(root) {
            let Some(target) = site.target else { continue };
            let Ok(res) = self.spec.resolve(file, &target) else {
                continue;
            };
            let node = (res.file.clone(), res.pointer.clone());
            if let Some(at) = self.stack.iter().position(|n| *n == node) {
                let nodes: Vec<(String, String)> = self.stack[at..].to_vec();
                let alias = nodes.iter().all(|(f, p)| {
                    self.spec
                        .doc(f)
                        .and_then(|d| get_pointer(&d.value, p))
                        .is_some_and(is_alias)
                });
                let site_ptr = format!("{base_ptr}{}", site.pointer);
                if self.seen_cycles.insert((file.to_owned(), site_ptr.clone())) {
                    self.out.push(RefCycle {
                        nodes,
                        alias,
                        file: file.to_owned(),
                        pointer: site_ptr,
                    });
                }
                continue;
            }
            if !self.visited.insert(node.clone()) {
                continue;
            }
            self.stack.push(node.clone());
            self.walk(&res.file, &res.pointer, res.value, depth + 1);
            self.stack.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_keys_are_confined() {
        assert_eq!(ref_target_key("", "a/b.yaml").unwrap(), "a/b.yaml");
        assert_eq!(ref_target_key("a/b.yaml", "../c.yaml").unwrap(), "c.yaml");
        assert!(matches!(
            ref_target_key("", "../c.yaml"),
            Err(RefError::Escapes(_))
        ));
        assert!(matches!(
            ref_target_key("", "/etc/passwd"),
            Err(RefError::Escapes(_))
        ));
        assert!(matches!(
            ref_target_key("", "https://x.test/a.yaml"),
            Err(RefError::Remote(_))
        ));
        assert!(matches!(
            ref_target_key("", "file:///etc/passwd"),
            Err(RefError::Remote(_))
        ));
    }

    #[test]
    fn resolves_local_refs_and_alias_cycles() {
        let s = Spec::from_text(
            r##"{"openapi":"3.0.0","components":{"schemas":{
                "A":{"$ref":"#/components/schemas/B"},
                "B":{"$ref":"#/components/schemas/A"},
                "C":{"type":"object","properties":{"c":{"$ref":"#/components/schemas/C"}}},
                "D":{"type":"string"}}}}"##,
            None,
        )
        .unwrap();
        assert!(s.resolve("", "#/components/schemas/D").is_ok());
        assert!(matches!(
            s.resolve("", "#/components/schemas/Nope"),
            Err(RefError::Missing(_))
        ));
        assert!(matches!(
            s.resolve_deep("", "#/components/schemas/A"),
            Err(RefError::AliasCycle(_))
        ));
        let cycles = s.ref_cycles();
        assert!(cycles.iter().any(|c| c.alias));
        assert!(cycles.iter().any(|c| !c.alias));
    }

    #[test]
    fn ref_walker_skips_data() {
        let v: Value = serde_json::from_str(
            r##"{"properties":{"default":{"$ref":"#/a"},"example":{"type":"string"}},
                 "example":{"$ref":"#/data"},"x-ext":{"$ref":"#/ext"}}"##,
        )
        .unwrap();
        let sites = collect_refs(&v);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].pointer, "/properties/default");
    }
}
