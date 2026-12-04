//! Jinja-style expressions and blocks inside `{{ }}` / `{% %}`, powered by
//! `minijinja`.
//!
//! Plain `{{name}}`, `{{a.b}}` and `{{$dynamic}}` stay variable lookups (see
//! [`crate::vars`]). Anything else that looks like an expression, such as
//! `{{ "PLE" ~ random.int(1,9) ~ random.digits(6) }}`, is evaluated here.
//! `{% for %}` / `{% if %}` blocks render in bodies.
//!
//! The environment is sandboxed: no filesystem, environment or network
//! access, no includes, and a fuel limit bounds every evaluation.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use minijinja::value::{Object, Rest, Value};
use minijinja::{Environment, Error, ErrorKind, State, UndefinedBehavior};
use rigel_script::VariableScopes;
use sha2::{Digest, Sha256};

/// Maximum nesting of template evaluation (variables whose values hold templates).
const MAX_DEPTH: usize = 10;
/// Instruction budget for one evaluation.
const FUEL: u64 = 200_000;
/// Largest rendered output, matching the interpolation budget.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// Largest `n` accepted by `random.digits` / `random.string`.
const MAX_GENERATED_LEN: i64 = 1_000_000;
/// Names provided by the engine; variables with these names do not shadow them.
const RESERVED: &[&str] = &["random", "faker", "now", "seq"];

/// Settings for one templating session (a run, or one preview).
///
/// Clones share the random stream and the `seq()` counter, so pass the same
/// context to every call of a run to keep one continuous sequence.
#[derive(Debug, Clone, Default)]
pub struct TemplateCtx {
    /// Makes generated values reproducible. Set before first use.
    pub seed: Option<u64>,
    /// Fixed clock in Unix milliseconds for `now()`; `None` uses the system clock.
    pub now_ms: Option<i64>,
    rng: Arc<Mutex<Option<u64>>>,
    seq: Arc<AtomicU64>,
}

impl TemplateCtx {
    /// A context with a seed (`None` means random).
    pub fn with_seed(seed: Option<u64>) -> Self {
        Self {
            seed,
            ..Self::default()
        }
    }

    fn next_u64(&self) -> u64 {
        let mut guard = self.rng.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard.get_or_insert_with(|| {
            self.seed
                .unwrap_or_else(|| uuid::Uuid::new_v4().as_u128() as u64)
        });
        // splitmix64
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform value in `0..n` (`n > 0`).
    fn below(&self, n: u64) -> u64 {
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn now(&self) -> i64 {
        self.now_ms.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64)
        })
    }
}

/// A value produced by a template expression, for history and scripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    /// The source: the expression text, or the helper name inside a block.
    pub expression: String,
    /// The text it produced.
    pub value: String,
}

/// A template failed to compile or run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError {
    /// Human-readable cause.
    pub message: String,
    /// 1-based line in the input text.
    pub line: Option<usize>,
    /// Byte range in the input text, when known.
    pub range: Option<std::ops::Range<usize>>,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(l) => write!(f, "line {l}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for TemplateError {}

struct Session {
    ctx: TemplateCtx,
    trace: Vec<Generated>,
    block_mode: bool,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static FALLBACK: TemplateCtx = TemplateCtx::default();
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    /// Nested evaluations since the last top-level one; bounds fan-out.
    static NESTED: Cell<usize> = const { Cell::new(0) };
}

/// Maximum nested evaluations under one top-level evaluation.
const MAX_NESTED: usize = 200;

struct DepthGuard;

impl DepthGuard {
    fn enter() -> Option<Self> {
        if DEPTH.with(Cell::get) == 0 {
            NESTED.with(|n| n.set(0));
        } else if NESTED.with(|n| {
            n.set(n.get() + 1);
            n.get() > MAX_NESTED
        }) {
            return None;
        }
        DEPTH.with(|d| {
            if d.get() >= MAX_DEPTH {
                None
            } else {
                d.set(d.get() + 1);
                Some(DepthGuard)
            }
        })
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get() - 1));
    }
}

fn with_ctx<R>(f: impl FnOnce(&TemplateCtx) -> R) -> R {
    SESSION.with(|s| match s.borrow().as_ref() {
        Some(sess) => f(&sess.ctx),
        None => match RUN.try_with(|r| r.template.clone()) {
            Ok(ctx) => f(&ctx),
            Err(_) => FALLBACK.with(f),
        },
    })
}

/// State of the collection run that is executing the current task: the
/// seeded random stream behind `random.*`, `faker.*` and `{{$guid}}`, and the
/// run id behind `{{$runId}}`.
#[derive(Debug, Clone)]
pub struct RunContext {
    /// Seeded stream shared by every template evaluation of the run.
    pub template: TemplateCtx,
    /// Short unique id of the run.
    pub run_id: String,
}

tokio::task_local! {
    static RUN: RunContext;
}

/// Run `fut` with `ctx` as the current run: template helpers and dynamic
/// variables draw from its seeded stream. Survives `.await` and thread hops.
pub async fn scope_run<F: std::future::Future>(ctx: RunContext, fut: F) -> F::Output {
    RUN.scope(ctx, fut).await
}

/// Id of the current run, if the task is inside [`scope_run`].
pub(crate) fn current_run_id() -> Option<String> {
    RUN.try_with(|r| r.run_id.clone()).ok()
}

/// The clock dynamic variables use: the session's or run's fixed `now_ms`, else
/// the system clock.
pub(crate) fn current_now_ms() -> i64 {
    with_ctx(TemplateCtx::now)
}

/// 128 seeded random bits when a run context or session is active.
pub(crate) fn seeded_u128() -> Option<u128> {
    let draw = |ctx: &TemplateCtx| (u128::from(ctx.next_u64()) << 64) | u128::from(ctx.next_u64());
    SESSION.with(|s| match s.borrow().as_ref() {
        Some(sess) if sess.ctx.seed.is_some() => Some(draw(&sess.ctx)),
        Some(_) => None,
        None => RUN.try_with(|r| draw(&r.template)).ok(),
    })
}

fn record(expression: &str, value: &str, from_helper: bool) {
    SESSION.with(|s| {
        if let Some(sess) = s.borrow_mut().as_mut()
            && sess.block_mode == from_helper
        {
            sess.trace.push(Generated {
                expression: expression.to_owned(),
                value: value.to_owned(),
            });
        }
    });
}

fn set_block_mode(on: bool) -> bool {
    SESSION.with(|s| {
        s.borrow_mut()
            .as_mut()
            .is_some_and(|sess| std::mem::replace(&mut sess.block_mode, on))
    })
}

fn install(ctx: &TemplateCtx) -> Option<Session> {
    SESSION.with(|s| {
        s.borrow_mut().replace(Session {
            ctx: ctx.clone(),
            trace: Vec::new(),
            block_mode: false,
        })
    })
}

/// Remove the current session, restore `prev`, and return the removed trace.
fn uninstall(prev: Option<Session>) -> Vec<Generated> {
    SESSION.with(|s| {
        let mut slot = s.borrow_mut();
        let cur = std::mem::replace(&mut *slot, prev);
        cur.map(|c| c.trace).unwrap_or_default()
    })
}

/// Interpolate `text` like [`crate::interpolate`], also returning every value
/// the template expressions generated (for history and `pm.variables`).
pub fn interpolate_traced(
    text: &str,
    vars: &VariableScopes,
    ctx: &TemplateCtx,
) -> (String, Vec<Generated>) {
    let prev = install(ctx);
    let out = crate::vars::interpolate(text, vars);
    (out, uninstall(prev))
}

/// Fully render `text` for display, reporting the first template error with
/// its position. Unresolved plain variables are left literal, as in sending.
/// Use a fresh context with the same seed to reproduce a preview when sending.
pub fn preview(
    text: &str,
    vars: &VariableScopes,
    ctx: &TemplateCtx,
) -> Result<String, TemplateError> {
    let prev = install(ctx);
    let result = preview_inner(text, vars);
    uninstall(prev);
    result
}

fn preview_inner(text: &str, vars: &VariableScopes) -> Result<String, TemplateError> {
    if text.contains("{%") {
        return render_checked(text, vars);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut base = 0usize;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = crate::vars::find_close(after) else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let raw = &after[..end];
        let name = raw.trim();
        if name.is_empty() || name.contains("{{") || !crate::vars::braces_balanced(name) {
            out.push_str("{{");
            base += start + 2;
            rest = after;
            continue;
        }
        let whole = &rest[start..start + 2 + end + 2];
        let is_var = name.starts_with('$') || vars.resolve(name).is_some();
        if !is_var && looks_like_expression(name) {
            let offset = base + start + 2;
            let value = eval_checked(raw, vars).map_err(|e| e.shifted(text, offset))?;
            out.push_str(&value);
        } else {
            out.push_str(&crate::vars::interpolate(whole, vars));
        }
        base += start + 2 + end + 2;
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Check that `expr` (the text between `{{` and `}}`) compiles and runs,
/// without recording anything. Intended for editor diagnostics.
pub fn check_expression(expr: &str, vars: &VariableScopes) -> Result<(), TemplateError> {
    let prev = install(&TemplateCtx::with_seed(Some(0)));
    let r = eval_checked(expr, vars).map(|_| ());
    uninstall(prev);
    r
}

/// True when `name` (trimmed text inside `{{ }}`) should be tried as an
/// expression after variable lookup fails. Postman-style names never match.
pub fn looks_like_expression(name: &str) -> bool {
    name.contains(" - ")
        || name.chars().any(|c| {
            matches!(
                c,
                '(' | ')'
                    | '"'
                    | '\''
                    | '~'
                    | '|'
                    | '['
                    | ']'
                    | '%'
                    | '<'
                    | '>'
                    | '='
                    | '!'
                    | ','
                    | '+'
                    | '*'
                    | '/'
            )
        })
}

/// Hook for `{{ expr }}` when `expr` is not a variable. `None` leaves the
/// token literal (not an expression, or it failed to evaluate).
pub fn eval_expression(expr: &str, vars: &VariableScopes) -> Option<String> {
    let trimmed = expr.trim();
    if !looks_like_expression(trimmed) {
        return None;
    }
    let value = eval_checked(expr, vars).ok()?;
    record(trimmed, &value, false);
    Some(value)
}

/// Hook for text containing `{% %}` blocks. `None` means it did not render
/// (parse error, undefined variable, limit hit) and the caller should fall
/// back to plain interpolation.
pub fn render_blocks(text: &str, vars: &VariableScopes) -> Option<String> {
    render_checked(text, vars).ok()
}

fn eval_checked(expr: &str, vars: &VariableScopes) -> Result<String, TemplateError> {
    let _guard = DepthGuard::enter().ok_or_else(|| TemplateError::plain("nesting too deep"))?;
    let env = environment();
    let compiled = env.compile_expression(expr)?;
    let scope = build_scope(compiled.undeclared_variables(false), vars);
    let value = compiled.eval(scope)?;
    let out = value.to_string();
    if out.len() > MAX_OUTPUT_BYTES {
        return Err(TemplateError::plain("output too large"));
    }
    Ok(out)
}

fn render_checked(text: &str, vars: &VariableScopes) -> Result<String, TemplateError> {
    let _guard = DepthGuard::enter().ok_or_else(|| TemplateError::plain("nesting too deep"))?;
    let env = environment();
    let template = env.template_from_str(text)?;
    let scope = build_scope(template.undeclared_variables(false), vars);
    let was = set_block_mode(true);
    let result = template.render(scope);
    set_block_mode(was);
    let out = result?;
    if out.len() > MAX_OUTPUT_BYTES {
        return Err(TemplateError::plain("output too large"));
    }
    Ok(out)
}

impl TemplateError {
    fn plain(msg: &str) -> Self {
        Self {
            message: msg.to_owned(),
            line: None,
            range: None,
        }
    }

    /// Re-anchor an expression-relative error to the full text at `offset`.
    fn shifted(mut self, text: &str, offset: usize) -> Self {
        let rel = self.range.take().map_or(0, |r| r.start);
        let pos = (offset + rel).min(text.len());
        self.range = Some(pos..pos);
        self.line = Some(
            text.as_bytes()[..pos]
                .iter()
                .filter(|b| **b == b'\n')
                .count()
                + 1,
        );
        self
    }
}

impl From<Error> for TemplateError {
    fn from(e: Error) -> Self {
        Self {
            message: e
                .detail()
                .map_or_else(|| e.kind().to_string(), str::to_owned),
            line: e.line(),
            range: e.range(),
        }
    }
}

/// Variables the template references, as a context object. Integers stay
/// numeric so `{{ id + 1 }}` works; everything else is a string.
fn build_scope(names: HashSet<String>, vars: &VariableScopes) -> Value {
    let mut map = HashMap::new();
    for name in names {
        if RESERVED.contains(&name.as_str()) {
            continue;
        }
        let Some(raw) = vars.resolve(&name) else {
            continue;
        };
        let text = if raw.contains("{{") || raw.contains("{%") {
            crate::vars::interpolate(raw, vars)
        } else {
            raw.to_owned()
        };
        let value = match text.parse::<i64>() {
            Ok(n) if n.to_string() == text => Value::from(n),
            _ => Value::from(text),
        };
        map.insert(name, value);
    }
    Value::from_object(Scope(map))
}

#[derive(Debug)]
struct Scope(HashMap<String, Value>);

impl Object for Scope {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.0.get(key.as_str()?).cloned()
    }
}

fn environment() -> &'static Environment<'static> {
    static ENV: OnceLock<Environment<'static>> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        env.set_fuel(Some(FUEL));
        env.add_global("random", Value::from_object(Random));
        env.add_global("faker", Value::from_object(Faker));
        env.add_function("now", || {
            Value::from_object(Now(with_ctx(TemplateCtx::now)))
        });
        env.add_function("seq", || {
            let n = with_ctx(TemplateCtx::next_seq);
            record("seq", &n.to_string(), true);
            n
        });
        env.add_filter("base64", |v: &Value| {
            base64::engine::general_purpose::STANDARD.encode(v.to_string())
        });
        env.add_filter("sha256", |v: &Value| {
            hex::encode(Sha256::digest(v.to_string().as_bytes()))
        });
        // `now()|format("%Y-%m-%d")` is strftime; anything else is Jinja's
        // printf-style `"%s-%03d"|format(a, b)`.
        let printf = Value::from_function(minijinja::filters::format);
        env.add_filter(
            "format",
            move |state: &mut State<'_, '_>,
                  v: &Value,
                  args: Rest<Value>|
                  -> Result<Value, Error> {
                if let Some(now) = v.downcast_object_ref::<Now>() {
                    let fmt = args.first().and_then(Value::as_str).ok_or_else(|| {
                        bad("now()|format: expected a format string such as \"%Y-%m-%d\"")
                    })?;
                    return Ok(Value::from(strftime(now.0, fmt)));
                }
                let mut all = Vec::with_capacity(args.len() + 1);
                all.push(v.clone());
                all.extend(args.0);
                printf.call(state, &all)
            },
        );
        env.add_filter("tojson", |v: &Value| -> Result<String, Error> {
            serde_json::to_string(&to_json(v, 0)?).map_err(|e| bad(format!("tojson: {e}")))
        });
        env.add_filter("urlencode", |v: &Value| -> String {
            match v.as_str() {
                Some(s) => percent_encode(s),
                None => v
                    .try_iter()
                    .ok()
                    .filter(|_| v.kind() == minijinja::value::ValueKind::Map)
                    .map(|keys| {
                        keys.filter_map(|k| {
                            let val = v.get_item(&k).ok()?;
                            Some(format!(
                                "{}={}",
                                percent_encode(&k.to_string()),
                                percent_encode(&val.to_string())
                            ))
                        })
                        .collect::<Vec<_>>()
                        .join("&")
                    })
                    .unwrap_or_else(|| percent_encode(&v.to_string())),
            }
        });
        env
    })
}

/// A template value as JSON, for the `tojson` filter.
fn to_json(v: &Value, depth: usize) -> Result<serde_json::Value, Error> {
    use minijinja::value::ValueKind;
    use serde_json::Value as J;
    if depth > 64 {
        return Err(bad("tojson: value is nested too deeply"));
    }
    Ok(match v.kind() {
        ValueKind::Undefined | ValueKind::None => J::Null,
        ValueKind::Bool => J::Bool(v.is_true()),
        ValueKind::Number => match v.as_i64() {
            Some(n) => J::from(n),
            None => f64::try_from(v.clone())
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map_or(J::Null, J::Number),
        },
        ValueKind::Seq | ValueKind::Iterable => J::Array(
            v.try_iter()?
                .map(|x| to_json(&x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        ValueKind::Map => {
            let mut map = serde_json::Map::new();
            for k in v.try_iter()? {
                let val = v.get_item(&k)?;
                map.insert(k.to_string(), to_json(&val, depth + 1)?);
            }
            J::Object(map)
        }
        _ => J::String(v.to_string()),
    })
}

/// Percent-encode everything but RFC 3986 unreserved characters and `/`.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn bad(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidOperation, msg.into())
}

fn int_arg(args: &[Value], i: usize, what: &str) -> Result<i64, Error> {
    args.get(i)
        .and_then(Value::as_i64)
        .ok_or_else(|| bad(format!("{what}: argument {} must be an integer", i + 1)))
}

fn len_arg(args: &[Value], what: &str) -> Result<usize, Error> {
    let n = int_arg(args, 0, what)?;
    if !(0..=MAX_GENERATED_LEN).contains(&n) {
        return Err(bad(format!(
            "{what}: length must be 0..={MAX_GENERATED_LEN}"
        )));
    }
    Ok(n as usize)
}

fn pick<'a>(ctx: &TemplateCtx, list: &'a [&'a str]) -> &'a str {
    list[ctx.below(list.len() as u64) as usize]
}

#[derive(Debug)]
struct Random;

impl Object for Random {
    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        let out: Value = with_ctx(|ctx| -> Result<Value, Error> {
            Ok(match method {
                "int" => {
                    let a = int_arg(args, 0, "random.int")?;
                    let b = int_arg(args, 1, "random.int")?;
                    if a > b {
                        return Err(bad("random.int: min is greater than max"));
                    }
                    let span = (i128::from(b) - i128::from(a) + 1) as u128;
                    let r = if span > u128::from(u64::MAX) {
                        u128::from(ctx.next_u64())
                    } else {
                        u128::from(ctx.below(span as u64))
                    };
                    Value::from((i128::from(a) + r as i128) as i64)
                }
                "digits" => {
                    let n = len_arg(args, "random.digits")?;
                    Value::from(
                        (0..n)
                            .map(|_| char::from(b'0' + ctx.below(10) as u8))
                            .collect::<String>(),
                    )
                }
                "string" => {
                    const CHARS: &[u8] =
                        b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
                    let n = len_arg(args, "random.string")?;
                    Value::from(
                        (0..n)
                            .map(|_| char::from(CHARS[ctx.below(CHARS.len() as u64) as usize]))
                            .collect::<String>(),
                    )
                }
                "choice" => {
                    let items: Vec<Value> = args
                        .first()
                        .ok_or_else(|| bad("random.choice: expected a list"))?
                        .try_iter()?
                        .collect();
                    if items.is_empty() {
                        return Err(bad("random.choice: list is empty"));
                    }
                    items[ctx.below(items.len() as u64) as usize].clone()
                }
                "uuid" => {
                    let mut bytes = [0u8; 16];
                    bytes[..8].copy_from_slice(&ctx.next_u64().to_le_bytes());
                    bytes[8..].copy_from_slice(&ctx.next_u64().to_le_bytes());
                    Value::from(
                        uuid::Builder::from_random_bytes(bytes)
                            .into_uuid()
                            .to_string(),
                    )
                }
                _ => return Err(Error::from(ErrorKind::UnknownMethod)),
            })
        })?;
        record(&format!("random.{method}"), &out.to_string(), true);
        Ok(out)
    }
}

const FIRST: &[&str] = &[
    "Ava", "Liam", "Noah", "Emma", "Olivia", "Mason", "Sophia", "Lucas", "Mia", "Ethan", "Amelia",
    "Aarav", "Priya", "Chen", "Yuki", "Omar", "Sofia", "Mateo", "Zara", "Ivan",
];
const LAST: &[&str] = &[
    "Smith", "Johnson", "Brown", "Garcia", "Miller", "Davis", "Patel", "Kim", "Nguyen", "Rossi",
    "Tanaka", "Silva", "Khan", "Novak", "Larsen", "Ortiz", "Cohen", "Murphy", "Weber", "Ito",
];
const STREETS: &[&str] = &[
    "Maple", "Oak", "Cedar", "Pine", "Elm", "Lake", "Hill", "Park", "River", "Sunset",
];
const STREET_KINDS: &[&str] = &["St", "Ave", "Rd", "Blvd", "Ln", "Way"];
const CITIES: &[&str] = &[
    "Springfield",
    "Riverton",
    "Fairview",
    "Georgetown",
    "Madison",
    "Clinton",
    "Salem",
    "Ashland",
];
const COMPANY_A: &[&str] = &[
    "Acme", "Globex", "Initech", "Umbrella", "Hooli", "Stark", "Wayne", "Vandelay",
];
const COMPANY_B: &[&str] = &[
    "Systems",
    "Labs",
    "Industries",
    "Group",
    "Holdings",
    "Works",
    "Partners",
];
const DOMAINS: &[&str] = &["example.com", "example.org", "example.net"];

#[derive(Debug)]
struct Faker;

impl Object for Faker {
    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        _args: &[Value],
    ) -> Result<Value, Error> {
        let out = with_ctx(|ctx| -> Result<String, Error> {
            Ok(match method {
                "first_name" => pick(ctx, FIRST).to_owned(),
                "last_name" => pick(ctx, LAST).to_owned(),
                "name" => format!("{} {}", pick(ctx, FIRST), pick(ctx, LAST)),
                "email" => format!(
                    "{}.{}{}@{}",
                    pick(ctx, FIRST).to_lowercase(),
                    pick(ctx, LAST).to_lowercase(),
                    ctx.below(100),
                    pick(ctx, DOMAINS)
                ),
                "address" => format!(
                    "{} {} {}, {} {:05}",
                    1 + ctx.below(9999),
                    pick(ctx, STREETS),
                    pick(ctx, STREET_KINDS),
                    pick(ctx, CITIES),
                    ctx.below(100_000)
                ),
                "phone" => format!(
                    "+1-{}-{}-{:04}",
                    200 + ctx.below(800),
                    200 + ctx.below(800),
                    ctx.below(10_000)
                ),
                "company" => format!("{} {}", pick(ctx, COMPANY_A), pick(ctx, COMPANY_B)),
                // Every `{{$randomXyz}}` is also `faker.xyz()` / `faker.xyz_abc()`.
                other => crate::vars::generate_dynamic(
                    &dynamic_name(other),
                    &mut CtxDraw(ctx),
                    ctx.now(),
                )
                .ok_or_else(|| Error::from(ErrorKind::UnknownMethod))?,
            })
        })?;
        record(&format!("faker.{method}"), &out, true);
        Ok(Value::from(out))
    }
}

/// `job_title` / `jobTitle` -> `randomJobTitle`; `ip` -> `randomIP` (case is
/// matched loosely against [`crate::vars::DYNAMIC_NAMES`]).
fn dynamic_name(method: &str) -> String {
    let name = camel_name(method);
    crate::vars::DYNAMIC_NAMES
        .iter()
        .find(|n| n.eq_ignore_ascii_case(&name))
        .map_or(name, |n| (*n).to_owned())
}

fn camel_name(method: &str) -> String {
    let mut out = String::with_capacity(method.len() + 6);
    out.push_str("random");
    let mut upper = true;
    for c in method.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Draws from a template context's stream.
struct CtxDraw<'a>(&'a TemplateCtx);

impl crate::vars::Draw for CtxDraw<'_> {
    fn below(&mut self, n: u64) -> u64 {
        self.0.below(n)
    }
}

/// The value of `now()`: renders as ISO-8601, formats with `|format("...")`.
#[derive(Debug)]
struct Now(i64);

impl Object for Now {
    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result
    where
        Self: Sized + 'static,
    {
        f.write_str(&strftime(self.0, "%Y-%m-%dT%H:%M:%S.%fZ"))
    }
}

/// `(year, month, day)` for days since the Unix epoch (Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn day_of_year(y: i64, m: i64, d: i64) -> i64 {
    const CUM: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    CUM[(m - 1) as usize] + d + i64::from(leap && m > 2)
}

/// Format Unix milliseconds (UTC) with a strftime subset:
/// `%Y %y %m %d %H %M %S %f %j %b %B %a %A %s %z %%`.
fn strftime(ms: i64, fmt: &str) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let wd = (days + 4).rem_euclid(7) as usize;
    let mut out = String::with_capacity(fmt.len() + 8);
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        match spec {
            'Y' => out.push_str(&format!("{y:04}")),
            'y' => out.push_str(&format!("{:02}", y.rem_euclid(100))),
            'm' => out.push_str(&format!("{m:02}")),
            'd' => out.push_str(&format!("{d:02}")),
            'H' => out.push_str(&format!("{:02}", sod / 3600)),
            'M' => out.push_str(&format!("{:02}", (sod % 3600) / 60)),
            'S' => out.push_str(&format!("{:02}", sod % 60)),
            'f' => out.push_str(&format!("{:03}", ms.rem_euclid(1000))),
            'j' => out.push_str(&format!("{:03}", day_of_year(y, m, d))),
            'b' => out.push_str(&MONTHS[(m - 1) as usize][..3]),
            'B' => out.push_str(MONTHS[(m - 1) as usize]),
            'a' => out.push_str(&DAYS[wd][..3]),
            'A' => out.push_str(DAYS[wd]),
            's' => out.push_str(&secs.to_string()),
            'z' => out.push_str("+0000"),
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpolate;

    fn vars() -> VariableScopes {
        let mut v = VariableScopes::default();
        v.environment.insert("host".into(), "api.example".into());
        v.environment.insert("id".into(), "41".into());
        v.environment.insert("my-var".into(), "dashed".into());
        v.local.insert("name".into(), "Ada".into());
        v
    }

    fn seeded(seed: u64) -> TemplateCtx {
        TemplateCtx::with_seed(Some(seed))
    }

    fn run(text: &str, seed: u64) -> String {
        interpolate_traced(text, &vars(), &seeded(seed)).0
    }

    fn ple_ok(s: &str) -> bool {
        s.len() == 10 && s.starts_with("PLE") && s[3..].bytes().all(|b| b.is_ascii_digit())
    }

    #[test]
    fn plain_names_stay_lookups() {
        let v = vars();
        assert_eq!(
            interpolate("{{host}} {{ my-var }} {{missing}}", &v),
            "api.example dashed {{missing}}"
        );
        assert_eq!(
            interpolate("{{a.b}} {{ spaced name }}", &v),
            "{{a.b}} {{ spaced name }}"
        );
    }

    #[test]
    fn ple_example_matches_shape() {
        let t = r#"{{ "PLE" ~ random.int(1,9) ~ random.digits(6) }}"#;
        for seed in 0..50 {
            let out = run(t, seed);
            assert!(ple_ok(&out), "{out}");
        }
        // No session at all (plain interpolate) works too.
        assert!(ple_ok(&interpolate(t, &vars())));
    }

    #[test]
    fn seed_is_deterministic() {
        let t = "{{ random.uuid() }} {{ faker.name() }} {{ faker.email() }} {{ random.string(8) }} {{ random.choice([1,2,3,4,5,6]) }}";
        assert_eq!(run(t, 7), run(t, 7));
        assert_ne!(run(t, 7), run(t, 8));
    }

    #[test]
    fn uuid_is_v4_shaped() {
        let out = run("{{ random.uuid() }}", 1);
        let u = uuid::Uuid::parse_str(&out).unwrap();
        assert_eq!(u.get_version_num(), 4);
    }

    #[test]
    fn string_filters_and_defaults() {
        assert_eq!(run(r#"{{ "ord-%05d"|format(id) }}"#, 1), "ord-00041");
        assert_eq!(
            run(r#"{{ "%s/%s"|format(name, host) }}"#, 1),
            "Ada/api.example"
        );
        assert_eq!(
            run(
                r#"{{ dict(name=name, tags=["a", "b\"c"], n=id)|tojson }}"#,
                1
            ),
            r#"{"n":41,"name":"Ada","tags":["a","b\"c"]}"#
        );
        assert_eq!(run(r#"{{ 'say "hi"'|tojson }}"#, 1), r#""say \"hi\"""#);
        assert_eq!(run(r#"{{ "a b&c/d"|urlencode }}"#, 1), "a%20b%26c/d");
        assert_eq!(
            run(r#"{{ dict(q="x y", n=1)|urlencode }}"#, 1),
            "n=1&q=x%20y"
        );
        assert_eq!(run(r#"{{ nope|default("fallback") }}"#, 1), "fallback");
        assert_eq!(run(r#"{{ "yes" if id > 40 else "no" }}"#, 1), "yes");
        assert_eq!(run(r#"{{ (id / 2)|round|int }}"#, 1), "20");
        assert!(check_expression(r#"now()|format(1)"#, &vars()).is_err());
    }

    #[test]
    fn unseeded_differs() {
        let a = interpolate("{{ random.string(16) }}", &vars());
        let b = interpolate("{{ random.string(16) }}", &vars());
        assert_ne!(a, b);
    }

    #[test]
    fn variables_in_expressions() {
        assert_eq!(run("{{ id + 1 }}", 1), "42");
        assert_eq!(
            run(r#"{{ name ~ "-" ~ host|upper }}"#, 1),
            "Ada-API.EXAMPLE"
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(run(r#"{{ "hello"|base64 }}"#, 1), "aGVsbG8=");
        assert_eq!(
            run(r#"{{ "abc"|sha256 }}"#, 1),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let ctx = TemplateCtx {
            now_ms: Some(1_709_210_096_789),
            ..seeded(1)
        };
        let (out, _) = interpolate_traced(
            r#"{{ now()|format("%Y-%m-%d %H:%M:%S.%f %b %a %j") }}"#,
            &vars(),
            &ctx,
        );
        assert_eq!(out, "2024-02-29 12:34:56.789 Feb Thu 060");
        let (out, _) = interpolate_traced("{{ now() }}", &vars(), &ctx);
        assert_eq!(out, "2024-02-29T12:34:56.789Z");
    }

    #[test]
    fn seq_counts_across_calls() {
        let ctx = seeded(1);
        let v = vars();
        assert_eq!(interpolate_traced("{{ seq() }}", &v, &ctx).0, "1");
        assert_eq!(
            interpolate_traced("{{ seq() }}-{{ seq() }}", &v, &ctx).0,
            "2-3"
        );
    }

    #[test]
    fn faker_shapes() {
        let out = run("{{ faker.email() }}", 3);
        assert!(out.contains('@') && out.contains("example."), "{out}");
        for m in [
            "name",
            "first_name",
            "last_name",
            "address",
            "phone",
            "company",
        ] {
            assert!(!run(&format!("{{{{ faker.{m}() }}}}"), 3).is_empty());
        }
    }

    #[test]
    fn faker_covers_the_dynamic_set() {
        let a = run(
            "{{ faker.job_title() }}|{{ faker.jobTitle() }}|{{ faker.city() }}|{{ faker.ip() }}",
            4,
        );
        assert_eq!(
            a,
            run(
                "{{ faker.job_title() }}|{{ faker.jobTitle() }}|{{ faker.city() }}|{{ faker.ip() }}",
                4
            )
        );
        let parts: Vec<&str> = a.split('|').collect();
        assert_eq!(parts[0].split(' ').count(), 3, "{a}");
        assert!(parts[3].parse::<std::net::Ipv4Addr>().is_ok(), "{a}");
        assert!(check_expression("faker.nope()", &vars()).is_err());
    }

    #[test]
    fn seeded_dynamic_variables_repeat() {
        let t = "{{$randomFirstName}} {{$randomEmail}} {{$randomInt}} {{$guid}} {{$randomCity}}";
        assert_eq!(run(t, 11), run(t, 11));
        assert_ne!(run(t, 11), run(t, 12));
        let ctx = TemplateCtx {
            now_ms: Some(1_709_210_096_789),
            ..seeded(1)
        };
        let (out, _) = interpolate_traced("{{$timestamp}} {{$isoTimestamp}}", &vars(), &ctx);
        assert_eq!(out, "1709210096 2024-02-29T12:34:56.789Z");
        // Every listed name resolves (runId needs a run).
        for name in crate::vars::DYNAMIC_NAMES {
            let out = run(&format!("{{{{${name}}}}}"), 3);
            if *name == "runId" {
                continue;
            }
            assert!(!out.starts_with("{{"), "{name}: {out}");
        }
    }

    #[test]
    fn loops_and_ifs_in_bodies() {
        let t = "[{% for i in range(3) %}{{ i }}{% if not loop.last %},{% endif %}{% endfor %}]";
        assert_eq!(run(t, 1), "[0,1,2]");
        let t = r#"{% for i in range(2) %}{"id":{{ id + i }},"n":"{{ name }}"}{% endfor %}"#;
        assert_eq!(run(t, 1), r#"{"id":41,"n":"Ada"}{"id":42,"n":"Ada"}"#);
    }

    #[test]
    fn trace_records_expressions_and_block_helpers() {
        let (out, trace) =
            interpolate_traced("{{ random.int(5,5) }} {{host}}", &vars(), &seeded(1));
        assert_eq!(out, "5 api.example");
        assert_eq!(
            trace,
            vec![Generated {
                expression: "random.int(5,5)".into(),
                value: "5".into()
            }]
        );
        let (_, trace) = interpolate_traced(
            "{% for i in range(2) %}{{ random.int(1,1) }}{% endfor %}",
            &vars(),
            &seeded(1),
        );
        assert_eq!(trace.len(), 2);
        assert_eq!(trace[0].expression, "random.int");
    }

    #[test]
    fn bad_expressions_left_literal() {
        let v = vars();
        assert_eq!(interpolate("{{ nope(1) }}", &v), "{{ nope(1) }}");
        assert_eq!(
            interpolate("{{ undefined_var ~ 'x' }}", &v),
            "{{ undefined_var ~ 'x' }}"
        );
        assert_eq!(interpolate("{{ 1 + }}", &v), "{{ 1 + }}");
        // A broken block falls back to plain interpolation.
        assert_eq!(
            interpolate("{% for %} {{host}}", &v),
            "{% for %} api.example"
        );
    }

    #[test]
    fn sandbox_limits() {
        let v = vars();
        let start = std::time::Instant::now();
        let t = "{% for i in range(100000) %}{% for j in range(100000) %}x{% endfor %}{% endfor %}";
        let out = interpolate(t, &v);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(out, t, "fuel exhaustion falls back to the literal text");
        assert_eq!(
            interpolate("{{ random.digits(2000000) }}", &v),
            "{{ random.digits(2000000) }}"
        );
        // No filesystem / include access.
        assert_eq!(interpolate("{% include 'x' %}", &v), "{% include 'x' %}");
        assert_eq!(interpolate("{{ env }}", &v), "{{ env }}");
    }

    #[test]
    fn self_referential_variable_terminates() {
        let mut v = VariableScopes::default();
        v.local.insert("a".into(), "{{ a ~ 'x' }}".into());
        let start = std::time::Instant::now();
        let _ = interpolate("{{ a ~ 'y' }}", &v);
        v.local
            .insert("b".into(), "{% if b %}{{ b }}{% endif %}".into());
        let _ = interpolate("{% if b %}{{ b }}{% endif %}", &v);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn preview_ok_and_error_positions() {
        let v = vars();
        let ctx = seeded(9);
        assert_eq!(
            preview("a {{host}} b {{ random.int(2,2) }}", &v, &ctx).unwrap(),
            "a api.example b 2"
        );
        assert_eq!(preview("{{missing}}", &v, &ctx).unwrap(), "{{missing}}");

        let err = preview("line1\nx {{ random.nope() }}", &v, &ctx).unwrap_err();
        assert_eq!(err.line, Some(2));
        assert!(err.range.is_some());

        let err = preview("ok\n{{ 1 + }}", &v, &ctx).unwrap_err();
        assert_eq!(err.line, Some(2));

        let err = preview("a\nb\n{% for %}", &v, &ctx).unwrap_err();
        assert_eq!(err.line, Some(3));
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn preview_matches_seeded_send() {
        let t = r#"{{ "PLE" ~ random.digits(6) }}"#;
        let p = preview(t, &vars(), &seeded(5)).unwrap();
        let s = interpolate_traced(t, &vars(), &seeded(5)).0;
        assert_eq!(p, s);
    }

    #[test]
    fn check_expression_reports() {
        let v = vars();
        assert!(check_expression(" random.int(1,2) ", &v).is_ok());
        assert!(check_expression(" random.int(1, ", &v).is_err());
        assert!(check_expression(" nope() ", &v).is_err());
    }
}
