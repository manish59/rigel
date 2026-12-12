//! OpenAPI-driven test generation (`rigel spec gen-tests`): positive,
//! missing-required-field, invalid-type, boundary, enum and missing-auth
//! cases, written as ordinary `*.req.toml` requests with test scripts, so
//! they stay editable and run with the normal engine.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rigel_model::{
    ApiKeyLocation, Auth, Body, KeyValue, Request, Script, ScriptLang, Scripts, fs as mfs,
};
use serde_json::{Map, Value, json};

use crate::diag::SpecError;
use crate::model::{Dialect, OperationRef, Spec};
use crate::sample::sample;

/// Kinds of generated cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CaseKind {
    /// Valid request; expects a documented 2xx and a conforming body.
    Positive,
    /// A required body property or parameter is left out; expects 4xx.
    MissingRequired,
    /// A value has the wrong type; expects 4xx.
    InvalidType,
    /// A value sits just outside `minimum`/`maximum`/length bounds; expects 4xx.
    Boundary,
    /// A value is not in the `enum`; expects 4xx.
    Enum,
    /// The credentials are removed from a secured operation; expects 401/403.
    AuthMissing,
}

impl CaseKind {
    /// Every kind.
    pub const ALL: [CaseKind; 6] = [
        CaseKind::Positive,
        CaseKind::MissingRequired,
        CaseKind::InvalidType,
        CaseKind::Boundary,
        CaseKind::Enum,
        CaseKind::AuthMissing,
    ];

    /// Stable id used on the command line and in the UI.
    pub fn id(self) -> &'static str {
        match self {
            CaseKind::Positive => "positive",
            CaseKind::MissingRequired => "missing-required",
            CaseKind::InvalidType => "invalid-type",
            CaseKind::Boundary => "boundary",
            CaseKind::Enum => "enum",
            CaseKind::AuthMissing => "auth-missing",
        }
    }

    /// Parse an [`id`](Self::id).
    pub fn parse(s: &str) -> Option<CaseKind> {
        CaseKind::ALL.into_iter().find(|k| k.id() == s)
    }

    /// Short label.
    pub fn label(self) -> &'static str {
        match self {
            CaseKind::Positive => "Positive",
            CaseKind::MissingRequired => "Missing required field",
            CaseKind::InvalidType => "Invalid type",
            CaseKind::Boundary => "Boundary values",
            CaseKind::Enum => "Invalid enum value",
            CaseKind::AuthMissing => "Missing authentication",
        }
    }
}

/// Generation settings.
#[derive(Debug, Clone)]
pub struct GenOptions {
    /// Which kinds to generate.
    pub kinds: BTreeSet<CaseKind>,
    /// Collection variable holding the server URL.
    pub base_url_var: String,
    /// Only operations with this tag (empty: all).
    pub tags: Vec<String>,
    /// Upper bound of generated cases per kind and operation.
    pub max_per_kind: usize,
}

impl Default for GenOptions {
    fn default() -> Self {
        GenOptions {
            kinds: CaseKind::ALL.into_iter().collect(),
            base_url_var: "base_url".into(),
            tags: Vec::new(),
            max_per_kind: 6,
        }
    }
}

/// One generated request and where it goes.
#[derive(Debug, Clone)]
pub struct GeneratedTest {
    /// Folder of the operation, relative to the target (`get-pets-id`).
    pub folder: String,
    /// Display name of the folder (`GET /pets/{id}`).
    pub folder_name: String,
    /// File name inside the folder (`01-positive.req.toml`).
    pub file: String,
    /// What the case checks.
    pub kind: CaseKind,
    /// The request, tests included.
    pub request: Request,
}

impl GeneratedTest {
    /// Path relative to the target, `/`-separated.
    pub fn rel_path(&self) -> String {
        format!("{}/{}", self.folder, self.file)
    }
}

/// Generate test requests for every operation of `spec`.
pub fn generate(spec: &Spec, opts: &GenOptions) -> Vec<GeneratedTest> {
    let mut out = Vec::new();
    let mut folders: BTreeSet<String> = BTreeSet::new();
    for op in spec.operations() {
        if !opts.tags.is_empty() && !tags_of(op.op).iter().any(|t| opts.tags.contains(t)) {
            continue;
        }
        let mut folder = folder_of(&op);
        let mut n = 2;
        while !folders.insert(folder.clone()) {
            folder = format!("{}-{n}", folder_of(&op));
            n += 1;
        }
        let cases = cases_of(spec, &op, opts);
        for (i, c) in cases.into_iter().enumerate() {
            let file = format!("{:02}-{}.req.toml", i + 1, mfs::slugify(&c.label));
            let mut req = c.request;
            req.seq = (i + 1) as u32;
            out.push(GeneratedTest {
                folder: folder.clone(),
                folder_name: format!("{} {}", op.method.to_uppercase(), op.path),
                file,
                kind: c.kind,
                request: req,
            });
        }
    }
    out
}

/// Write the generated tests under `target`: one folder per operation with a
/// `folder.toml`, plus `rigel.toml` when the target is not yet a collection. The base-URL
/// variable then goes into every environment of the project that lacks it (ADR 0030); a
/// target outside a project becomes one. Existing request files are overwritten; returns
/// the files written.
pub fn write(
    spec: &Spec,
    tests: &[GeneratedTest],
    opts: &GenOptions,
    target: &Path,
) -> Result<Vec<PathBuf>, SpecError> {
    let io = |p: &Path, e: std::io::Error| SpecError::Io {
        path: p.display().to_string(),
        source: e,
    };
    let fs_err = |e: mfs::FsError| SpecError::Invalid(e.to_string());
    std::fs::create_dir_all(target).map_err(|e| io(target, e))?;
    let mut written = Vec::new();
    let manifest = target.join(mfs::COLLECTION_FILE);
    if !manifest.exists() {
        let base = spec
            .servers()
            .first()
            .map(|s| s.url.clone())
            .unwrap_or_default();
        let title = spec.title().unwrap_or("Generated tests");
        let text = format!(
            "name = {}\nformat = 1\n",
            toml_str(&format!("{title} tests"))
        );
        let meta: rigel_model::CollectionMeta =
            toml::from_str(&text).map_err(|e| SpecError::Invalid(e.to_string()))?;
        mfs::save_collection_meta(target, &meta).map_err(fs_err)?;
        written.push(manifest);
        if rigel_model::project::find_project(target).is_none() {
            // The new project's `local` points at the spec's server (ADR 0033).
            let url = (opts.base_url_var == rigel_model::project::BASE_URL_KEY).then_some(&base);
            rigel_model::project::create_project_with(target, &meta.name, url.map(String::as_str))
                .map_err(fs_err)?;
        }
        let ctx = rigel_model::project::context_for(target).map_err(fs_err)?;
        let var = rigel_model::Variable {
            key: opts.base_url_var.clone(),
            value: base,
            enabled: true,
            ..Default::default()
        };
        let files = mfs::environment_files(&ctx.env_dir).map_err(fs_err)?;
        if files.is_empty() {
            let mut envs = Vec::new();
            rigel_model::project::fold_variables_into(&mut envs, std::slice::from_ref(&var));
            for env in &envs {
                written.push(mfs::save_environment_in(&ctx.env_dir, env).map_err(fs_err)?);
            }
        }
        for (env, path) in files {
            let mut one = vec![env];
            if !rigel_model::project::fold_variables_into(&mut one, std::slice::from_ref(&var))
                .is_empty()
            {
                mfs::save_environment_file(&path, &one[0]).map_err(fs_err)?;
                written.push(path);
            }
        }
    }
    written.extend(write_requests(tests, target)?);
    Ok(written)
}

/// Write only the requests (one folder with a `folder.toml` per operation)
/// under `target`; for targets that are already inside a collection.
pub fn write_requests(tests: &[GeneratedTest], target: &Path) -> Result<Vec<PathBuf>, SpecError> {
    let io = |p: &Path, e: std::io::Error| SpecError::Io {
        path: p.display().to_string(),
        source: e,
    };
    let fs_err = |e: mfs::FsError| SpecError::Invalid(e.to_string());
    let mut written = Vec::new();
    let mut seen_folders = BTreeSet::new();
    for t in tests {
        let dir = target.join(&t.folder);
        std::fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
        if seen_folders.insert(t.folder.clone()) {
            let meta: rigel_model::FolderMeta =
                toml::from_str(&format!("name = {}\n", toml_str(&t.folder_name)))
                    .map_err(|e| SpecError::Invalid(e.to_string()))?;
            mfs::save_folder_meta(&dir, &meta).map_err(fs_err)?;
        }
        let path = dir.join(&t.file);
        mfs::save_request(&path, &t.request).map_err(fs_err)?;
        written.push(path);
    }
    Ok(written)
}

fn toml_str(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

fn tags_of(op: &Value) -> Vec<String> {
    op.get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn folder_of(op: &OperationRef<'_>) -> String {
    match op.op.get("operationId").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => mfs::slugify(id),
        _ => mfs::slugify(&format!("{} {}", op.method, op.path)),
    }
}

// ---------------------------------------------------------------- cases --

struct Case {
    kind: CaseKind,
    label: String,
    request: Request,
}

/// Everything needed to build requests for one operation.
struct Ctx<'a> {
    spec: &'a Spec,
    op: &'a OperationRef<'a>,
    params: Vec<Param>,
    body: Option<BodySpec>,
    ok_status: u16,
    schema: Option<Value>,
    auth: Option<Auth>,
    base: String,
    name: String,
}

#[derive(Clone)]
struct Param {
    name: String,
    loc: String,
    required: bool,
    schema: Value,
    value: Value,
}

struct BodySpec {
    schema: Value,
    sample: Value,
    content_type: String,
}

fn inline(
    spec: &Spec,
    file: &str,
    v: &Value,
    depth: usize,
    stack: &mut Vec<(String, String)>,
) -> Value {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(r)) = o.get("$ref") {
                if let Ok(res) = spec.resolve_deep(file, r) {
                    let node = (res.file.clone(), res.pointer.clone());
                    if depth < 10 && !stack.contains(&node) {
                        stack.push(node);
                        let out = inline(spec, &res.file, res.value, depth + 1, stack);
                        stack.pop();
                        return out;
                    }
                }
                return json!({});
            }
            Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), inline(spec, file, x, depth, stack)))
                    .collect::<Map<_, _>>(),
            )
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| inline(spec, file, x, depth, stack))
                .collect(),
        ),
        _ => v.clone(),
    }
}

fn cases_of(spec: &Spec, op: &OperationRef<'_>, opts: &GenOptions) -> Vec<Case> {
    let name = op
        .op
        .get("operationId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{} {}", op.method.to_uppercase(), op.path));
    let params: Vec<Param> = spec
        .parameters_of(op)
        .into_iter()
        .filter_map(|p| {
            let loc = p.get("in").and_then(Value::as_str)?.to_owned();
            if !matches!(loc.as_str(), "path" | "query" | "header") {
                return None;
            }
            let schema = match p.get("schema") {
                Some(s) => inline(spec, &op.file, s, 0, &mut Vec::new()),
                None => p.clone(),
            };
            let value = sample(spec, &op.file, &schema);
            Some(Param {
                name: p.get("name").and_then(Value::as_str)?.to_owned(),
                required: p.get("required").and_then(Value::as_bool) == Some(true) || loc == "path",
                loc,
                schema,
                value,
            })
        })
        .collect();
    let body = body_of(spec, op);
    let (ok_status, schema) = ok_response(spec, op);
    let ctx = Ctx {
        spec,
        op,
        params,
        body,
        ok_status,
        schema,
        auth: auth_of(spec, op),
        base: format!("{{{{{}}}}}", opts.base_url_var),
        name,
    };
    let mut cases = Vec::new();
    let cap = opts.max_per_kind.max(1);
    for kind in CaseKind::ALL {
        if !opts.kinds.contains(&kind) {
            continue;
        }
        let mut list = match kind {
            CaseKind::Positive => vec![positive(&ctx)],
            CaseKind::MissingRequired => missing_required(&ctx),
            CaseKind::InvalidType => invalid_type(&ctx),
            CaseKind::Boundary => boundary(&ctx),
            CaseKind::Enum => invalid_enum(&ctx),
            CaseKind::AuthMissing => auth_missing(&ctx).into_iter().collect(),
        };
        list.truncate(cap);
        cases.extend(list);
    }
    cases
}

fn body_of(spec: &Spec, op: &OperationRef<'_>) -> Option<BodySpec> {
    if spec.dialect == Dialect::Swagger20 {
        let p = spec
            .parameters_of(op)
            .into_iter()
            .find(|p| p.get("in").and_then(Value::as_str) == Some("body"))?;
        let schema = inline(spec, &op.file, p.get("schema")?, 0, &mut Vec::new());
        return Some(BodySpec {
            sample: sample(spec, &op.file, &schema),
            schema,
            content_type: "application/json".into(),
        });
    }
    let (f, rb) = spec.deref(&op.file, op.op.get("requestBody")?).ok()?;
    let content = rb.get("content")?.as_object()?;
    let (mt, media) = content
        .iter()
        .find(|(m, _)| m.contains("json"))
        .or_else(|| content.iter().next())?;
    if !mt.contains("json") {
        return None;
    }
    let schema = inline(spec, &f, media.get("schema")?, 0, &mut Vec::new());
    Some(BodySpec {
        sample: media
            .get("example")
            .cloned()
            .unwrap_or_else(|| sample(spec, &f, &schema)),
        schema,
        content_type: mt.clone(),
    })
}

fn ok_response(spec: &Spec, op: &OperationRef<'_>) -> (u16, Option<Value>) {
    let Some(rs) = op.op.get("responses").and_then(Value::as_object) else {
        return (200, None);
    };
    let mut codes: Vec<(u16, &Value)> = rs
        .iter()
        .filter_map(|(c, v)| {
            c.parse::<u16>()
                .ok()
                .filter(|c| (200..300).contains(c))
                .map(|c| (c, v))
        })
        .collect();
    codes.sort_by_key(|(c, _)| *c);
    let Some((code, r)) = codes.first().copied() else {
        return (200, None);
    };
    let Ok((f, r)) = spec.deref(&op.file, r) else {
        return (code, None);
    };
    let schema = if spec.dialect == Dialect::Swagger20 {
        r.get("schema").cloned()
    } else {
        r.get("content").and_then(Value::as_object).and_then(|c| {
            c.iter()
                .find(|(m, _)| m.contains("json"))
                .and_then(|(_, m)| m.get("schema").cloned())
        })
    };
    (
        code,
        schema.map(|s| inline(spec, &f, &s, 0, &mut Vec::new())),
    )
}

fn auth_of(spec: &Spec, op: &OperationRef<'_>) -> Option<Auth> {
    let sec = op
        .op
        .get("security")
        .or_else(|| spec.main.value.get("security"))?;
    let name = sec
        .as_array()?
        .iter()
        .find_map(|a| a.as_object()?.keys().next().cloned())?;
    let pointer = if spec.dialect == Dialect::Swagger20 {
        "/securityDefinitions"
    } else {
        "/components/securitySchemes"
    };
    let def = crate::model::get_pointer(&spec.main.value, pointer)?.get(&name)?;
    let ty = def.get("type").and_then(Value::as_str).unwrap_or("");
    if ty == "apiKey" {
        let location = if def.get("in").and_then(Value::as_str) == Some("query") {
            ApiKeyLocation::Query
        } else {
            ApiKeyLocation::Header
        };
        return Some(Auth::ApiKey {
            key: def
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("X-API-Key")
                .to_owned(),
            value: "{{api_key}}".into(),
            location,
        });
    }
    if ty == "http" && def.get("scheme").and_then(Value::as_str) == Some("basic") {
        return Some(Auth::Basic {
            username: "{{username}}".into(),
            password: "{{password}}".into(),
        });
    }
    Some(Auth::Bearer {
        token: "{{token}}".into(),
    })
}

fn render_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Request for the case: valid by default, then adjusted by `tweak`.
fn build(
    ctx: &Ctx<'_>,
    label: &str,
    params: &[Param],
    body: Option<&Value>,
    with_auth: bool,
    tests: String,
) -> Request {
    let mut url = format!("{}{}", ctx.base, ctx.op.path);
    let mut req = Request::new(
        format!("{}: {label}", ctx.name),
        ctx.op.method.to_uppercase(),
        String::new(),
    );
    for p in params {
        match p.loc.as_str() {
            "path" => {
                url = url.replace(&format!("{{{}}}", p.name), &render_value(&p.value));
            }
            "query" if !p.value.is_null() => req
                .params
                .push(KeyValue::new(&p.name, render_value(&p.value))),
            "header" if !p.value.is_null() => req
                .headers
                .push(KeyValue::new(&p.name, render_value(&p.value))),
            _ => {}
        }
    }
    req.url = url;
    if let (Some(b), Some(spec)) = (body, &ctx.body) {
        req.body = Body::Json {
            text: serde_json::to_string_pretty(b).unwrap_or_default(),
        };
        if spec.content_type != "application/json" {
            req.headers
                .push(KeyValue::new("Content-Type", &spec.content_type));
        }
    }
    req.auth = if !with_auth {
        Auth::None
    } else {
        ctx.auth.clone().unwrap_or(Auth::Inherit)
    };
    req.scripts = Scripts {
        tests: Some(Script {
            lang: ScriptLang::Js,
            code: tests,
        }),
        ..Scripts::default()
    };
    req.docs = Some(format!(
        "Generated by `rigel spec gen-tests` from `{} {}`. Edit freely.",
        ctx.op.method.to_uppercase(),
        ctx.op.path
    ));
    let _ = ctx.spec;
    req
}

fn js(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

fn positive(ctx: &Ctx<'_>) -> Case {
    let mut t = format!(
        "rigel.test(\"returns {}\", () => rigel.response.to.have.status({}));\n",
        ctx.ok_status, ctx.ok_status
    );
    if let Some(s) = &ctx.schema
        && ctx.ok_status != 204
    {
        t.push_str(&format!(
            "rigel.test(\"body matches the response schema\", () => rigel.response.to.have.jsonSchema({}, {{ strict: false }}));\n",
            js(s)
        ));
    }
    Case {
        kind: CaseKind::Positive,
        label: "positive".into(),
        request: build(
            ctx,
            "positive",
            &ctx.params,
            ctx.body.as_ref().map(|b| &b.sample),
            true,
            t,
        ),
    }
}

const REJECTED: &str = "rigel.test(\"is rejected with a 4xx\", () => {\n  rigel.expect(rigel.response.code).to.be.within(400, 499);\n});\n";

fn rejected_case(
    ctx: &Ctx<'_>,
    kind: CaseKind,
    label: String,
    params: &[Param],
    body: Option<&Value>,
) -> Case {
    Case {
        kind,
        request: build(ctx, &label, params, body, true, REJECTED.to_owned()),
        label,
    }
}

fn missing_required(ctx: &Ctx<'_>) -> Vec<Case> {
    let mut out = Vec::new();
    if let Some(b) = &ctx.body
        && let Some(req) = required_props(&b.schema)
    {
        for k in req {
            let mut body = b.sample.clone();
            if let Some(o) = body.as_object_mut()
                && o.remove(&k).is_some()
            {
                out.push(rejected_case(
                    ctx,
                    CaseKind::MissingRequired,
                    format!("missing {k}"),
                    &ctx.params,
                    Some(&body),
                ));
            }
        }
    }
    for (i, p) in ctx.params.iter().enumerate() {
        if p.required && p.loc != "path" {
            let mut ps = ctx.params.clone();
            ps[i].value = Value::Null;
            out.push(rejected_case(
                ctx,
                CaseKind::MissingRequired,
                format!("missing {} {}", p.loc, p.name),
                &ps,
                ctx.body.as_ref().map(|b| &b.sample),
            ));
        }
    }
    out
}

fn required_props(schema: &Value) -> Option<Vec<String>> {
    let mut out = Vec::new();
    collect_required(schema, &mut out, 0);
    (!out.is_empty()).then_some(out)
}

fn collect_required(s: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    if let Some(Value::Array(r)) = s.get("required") {
        out.extend(r.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    if let Some(Value::Array(all)) = s.get("allOf") {
        for p in all {
            collect_required(p, out, depth + 1);
        }
    }
}

fn props_of(schema: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    fn go(s: &Value, out: &mut Vec<(String, Value)>, d: usize) {
        if d > 4 {
            return;
        }
        if let Some(Value::Object(p)) = s.get("properties") {
            out.extend(p.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        if let Some(Value::Array(all)) = s.get("allOf") {
            for p in all {
                go(p, out, d + 1);
            }
        }
    }
    go(schema, &mut out, 0);
    out
}

fn type_of(s: &Value) -> Option<&str> {
    s.get("type").and_then(Value::as_str)
}

fn wrong_value(s: &Value) -> Option<Value> {
    match type_of(s)? {
        "integer" | "number" | "boolean" => Some(json!("not-a-value")),
        "string" => Some(json!(12345)),
        "array" => Some(json!("not-an-array")),
        "object" => Some(json!("not-an-object")),
        _ => None,
    }
}

fn invalid_type(ctx: &Ctx<'_>) -> Vec<Case> {
    let mut out = Vec::new();
    if let Some(b) = &ctx.body {
        for (k, s) in props_of(&b.schema) {
            if let Some(w) = wrong_value(&s)
                && let Some(o) = b.sample.as_object()
                && o.contains_key(&k)
            {
                let mut body = b.sample.clone();
                body[&k] = w;
                out.push(rejected_case(
                    ctx,
                    CaseKind::InvalidType,
                    format!("{k} has the wrong type"),
                    &ctx.params,
                    Some(&body),
                ));
            }
        }
    }
    for (i, p) in ctx.params.iter().enumerate() {
        if matches!(type_of(&p.schema), Some("integer" | "number" | "boolean")) && p.loc != "header"
        {
            let mut ps = ctx.params.clone();
            ps[i].value = json!("not-a-value");
            out.push(rejected_case(
                ctx,
                CaseKind::InvalidType,
                format!("{} {} has the wrong type", p.loc, p.name),
                &ps,
                ctx.body.as_ref().map(|b| &b.sample),
            ));
        }
    }
    out
}

/// (label, replacement) pairs just outside the bounds of `s`.
fn out_of_bounds(s: &Value) -> Vec<(&'static str, Value)> {
    let mut v = Vec::new();
    let num = |k: &str| s.get(k).and_then(Value::as_f64);
    match type_of(s) {
        Some("integer") => {
            if let Some(m) = num("minimum") {
                v.push(("below the minimum", json!(m as i64 - 1)));
            }
            if let Some(m) = num("maximum") {
                v.push(("above the maximum", json!(m as i64 + 1)));
            }
        }
        Some("number") => {
            if let Some(m) = num("minimum") {
                v.push(("below the minimum", json!(m - 1.0)));
            }
            if let Some(m) = num("maximum") {
                v.push(("above the maximum", json!(m + 1.0)));
            }
        }
        Some("string") => {
            if let Some(m) = num("minLength").filter(|m| *m >= 1.0) {
                v.push(("shorter than minLength", json!("x".repeat(m as usize - 1))));
            }
            if let Some(m) = num("maxLength").filter(|m| *m < 10_000.0) {
                v.push(("longer than maxLength", json!("x".repeat(m as usize + 1))));
            }
        }
        _ => {}
    }
    v
}

fn boundary(ctx: &Ctx<'_>) -> Vec<Case> {
    let mut out = Vec::new();
    if let Some(b) = &ctx.body {
        for (k, s) in props_of(&b.schema) {
            for (what, val) in out_of_bounds(&s) {
                if b.sample.as_object().is_some_and(|o| o.contains_key(&k)) {
                    let mut body = b.sample.clone();
                    body[&k] = val;
                    out.push(rejected_case(
                        ctx,
                        CaseKind::Boundary,
                        format!("{k} {what}"),
                        &ctx.params,
                        Some(&body),
                    ));
                }
            }
        }
    }
    for (i, p) in ctx.params.iter().enumerate() {
        for (what, val) in out_of_bounds(&p.schema) {
            let mut ps = ctx.params.clone();
            ps[i].value = val;
            out.push(rejected_case(
                ctx,
                CaseKind::Boundary,
                format!("{} {} {what}", p.loc, p.name),
                &ps,
                ctx.body.as_ref().map(|b| &b.sample),
            ));
        }
    }
    out
}

fn invalid_enum(ctx: &Ctx<'_>) -> Vec<Case> {
    let mut out = Vec::new();
    let bad = json!("not-in-the-enum");
    if let Some(b) = &ctx.body {
        for (k, s) in props_of(&b.schema) {
            if s.get("enum").is_some() && b.sample.as_object().is_some_and(|o| o.contains_key(&k)) {
                let mut body = b.sample.clone();
                body[&k] = bad.clone();
                out.push(rejected_case(
                    ctx,
                    CaseKind::Enum,
                    format!("{k} not in enum"),
                    &ctx.params,
                    Some(&body),
                ));
            }
        }
    }
    for (i, p) in ctx.params.iter().enumerate() {
        if p.schema.get("enum").is_some() && p.loc != "path" {
            let mut ps = ctx.params.clone();
            ps[i].value = bad.clone();
            out.push(rejected_case(
                ctx,
                CaseKind::Enum,
                format!("{} {} not in enum", p.loc, p.name),
                &ps,
                ctx.body.as_ref().map(|b| &b.sample),
            ));
        }
    }
    out
}

fn auth_missing(ctx: &Ctx<'_>) -> Option<Case> {
    ctx.auth.as_ref()?;
    let t = "rigel.test(\"is rejected without credentials\", () => {\n  rigel.expect(rigel.response.code).to.be.oneOf([401, 403]);\n});\n";
    Some(Case {
        kind: CaseKind::AuthMissing,
        label: "no credentials".into(),
        request: build(
            ctx,
            "no credentials",
            &ctx.params,
            ctx.body.as_ref().map(|b| &b.sample),
            false,
            t.to_owned(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r##"
openapi: 3.0.3
info: {title: Pets, version: '1'}
servers: [{url: 'http://pets.test/v1'}]
security: [{key: []}]
paths:
  /pets/{id}:
    get:
      operationId: getPet
      parameters:
        - {name: id, in: path, required: true, schema: {type: integer, minimum: 1}}
        - {name: view, in: query, schema: {type: string, enum: [short, full]}}
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Pet'}
  /pets:
    post:
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema: {$ref: '#/components/schemas/NewPet'}
      responses:
        '201': {description: created}
components:
  securitySchemes:
    key: {type: apiKey, in: header, name: X-Key}
  schemas:
    Pet:
      type: object
      required: [id, name]
      properties: {id: {type: integer}, name: {type: string}}
    NewPet:
      type: object
      required: [name, age]
      properties:
        name: {type: string, minLength: 2, maxLength: 10}
        age: {type: integer, minimum: 0, maximum: 30}
        kind: {type: string, enum: [dog, cat]}
"##;

    fn make(opts: &GenOptions) -> Vec<GeneratedTest> {
        generate(&Spec::from_text(SPEC, None).unwrap(), opts)
    }

    #[test]
    fn generates_every_kind_for_a_body_operation() {
        let all = make(&GenOptions::default());
        let create: Vec<&GeneratedTest> = all.iter().filter(|t| t.folder == "createpet").collect();
        let kinds: BTreeSet<CaseKind> = create.iter().map(|t| t.kind).collect();
        assert_eq!(kinds.len(), 6, "{kinds:?}");
        let names: Vec<&str> = create.iter().map(|t| t.request.name.as_str()).collect();
        assert!(names.contains(&"createPet: missing name"), "{names:?}");
        assert!(
            names.contains(&"createPet: age above the maximum"),
            "{names:?}"
        );
        let pos = create
            .iter()
            .find(|t| t.kind == CaseKind::Positive)
            .unwrap();
        assert_eq!(pos.request.method, "POST");
        assert_eq!(pos.request.url, "{{base_url}}/pets");
        assert!(matches!(&pos.request.auth, Auth::ApiKey { key, .. } if key == "X-Key"));
        let anon = create
            .iter()
            .find(|t| t.kind == CaseKind::AuthMissing)
            .unwrap();
        assert!(matches!(anon.request.auth, Auth::None));
    }

    #[test]
    fn path_and_query_parameters_are_used() {
        let all = make(&GenOptions::default());
        let get: Vec<&GeneratedTest> = all.iter().filter(|t| t.folder == "getpet").collect();
        let pos = get.iter().find(|t| t.kind == CaseKind::Positive).unwrap();
        assert!(pos.request.url.starts_with("{{base_url}}/pets/"));
        assert!(!pos.request.url.contains('{') || pos.request.url.starts_with("{{base_url}}"));
        let code = &pos.request.scripts.tests.as_ref().unwrap().code;
        assert!(code.contains("jsonSchema") && code.contains("status(200)"));
        assert!(
            get.iter()
                .any(|t| t.request.name.contains("path id below the minimum"))
        );
        assert!(
            get.iter()
                .any(|t| t.request.name.contains("query view not in enum"))
        );
    }

    #[test]
    fn kinds_and_caps_filter() {
        let opts = GenOptions {
            kinds: [CaseKind::Positive].into_iter().collect(),
            ..GenOptions::default()
        };
        let all = make(&opts);
        assert_eq!(all.len(), 2);
        let opts = GenOptions {
            tags: vec!["nope".into()],
            ..GenOptions::default()
        };
        assert!(make(&opts).is_empty());
        assert_eq!(CaseKind::parse("boundary"), Some(CaseKind::Boundary));
    }

    #[test]
    fn writes_loadable_collection_files() {
        let spec = Spec::from_text(SPEC, None).unwrap();
        let opts = GenOptions::default();
        let tests = generate(&spec, &opts);
        let dir = tempfile::tempdir().unwrap();
        let files = write(&spec, &tests, &opts, dir.path()).unwrap();
        assert!(files.len() > tests.len());
        let c = rigel_model::fs::load_collection(dir.path()).unwrap();
        let base = &c.environments[0].variables[0];
        assert_eq!(base.key, "base_url");
        assert_eq!(base.value, "http://pets.test/v1");
        let n: usize = c
            .root
            .items
            .iter()
            .map(|i| match i {
                rigel_model::Item::Folder(f) => f.items.len(),
                _ => 1,
            })
            .sum();
        assert_eq!(n, tests.len());
    }
}
