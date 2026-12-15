//! JavaScript engine on QuickJS.
//!
//! A QuickJS runtime is cached per thread and each run gets a fresh context,
//! so scripts cannot leak state into each other. The prelude is compiled to
//! bytecode once per process; a runtime that hit a limit is discarded. The sandbox exposes no file system,
//! network or process APIs; CPU time and memory are capped by [`Limits`].

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rquickjs::{
    Context, Ctx, Function, Module, Runtime, Value, convert::Coerced, module::WriteOptions,
};

use crate::{
    HostRef, HostRequest, Limits, ScriptEngine, ScriptError, ScriptInput, ScriptLang, ScriptOutput,
};

const PRELUDE: &str = include_str!("prelude.js");
/// Leftover heap in a cached runtime that triggers a GC before reuse.
const GC_LEFTOVER_BYTES: usize = 512 * 1024;
/// Extra time granted to result collection after the script deadline.
const FINISH_GRACE: Duration = Duration::from_millis(250);
const STACK_BYTES: usize = 1024 * 1024;

pub struct QuickJsEngine;

fn describe_value(v: &Value<'_>) -> String {
    if let Some(ex) = v.as_exception() {
        let msg = ex.message().unwrap_or_default();
        let name: Option<Coerced<String>> = ex.get("name").ok();
        return match name {
            Some(n) if !n.0.is_empty() && n.0 != "Error" => format!("{}: {msg}", n.0),
            _ => msg,
        };
    }
    v.get::<Coerced<String>>()
        .map(|s| s.0)
        .unwrap_or_else(|_| format!("{v:?}"))
}

/// What a request script may `require()`, for error messages.
const REQUIRE_LIBS: &str = "lodash, moment, crypto-js, uuid, chai, ajv, tv4, xml2js, csv-parse, cheerio, atob, btoa, and your own ./lib/*.js files";

/// Hint for a script that uses ES `import` or Python-style `import random`.
fn import_hint() -> String {
    format!(
        "ES `import` is not supported in request scripts. Use require(), for example `const uuid = require('uuid')`. \
         Available libraries: {REQUIRE_LIBS}. For random values use Math.random(), rigel.faker (rigel.faker.int(lo, hi), .string(n), .digits(n), .uuid(), .choice(list)) or {{{{$randomInt}}}} / {{{{$guid}}}} in request fields."
    )
}

/// True when `code` has an `import` statement (not a dynamic `import(...)`
/// call) at the start of a line, outside comments, strings and template literals.
fn has_import_statement(code: &str) -> bool {
    #[derive(PartialEq)]
    enum S {
        Code,
        Line,
        Block,
        Quote(char),
    }
    let mut state = S::Code;
    let mut line_start = true;
    let mut chars = code.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match state {
            S::Line => {
                if c == '\n' {
                    state = S::Code;
                    line_start = true;
                }
            }
            S::Block => {
                if c == '*' && chars.peek().is_some_and(|(_, n)| *n == '/') {
                    chars.next();
                    state = S::Code;
                }
            }
            S::Quote(q) => {
                if c == '\\' {
                    chars.next();
                } else if c == q || (c == '\n' && q != '`') {
                    state = S::Code;
                }
            }
            S::Code => {
                if c == '\n' {
                    line_start = true;
                } else if c.is_whitespace() {
                } else if c == '/' && chars.peek().is_some_and(|(_, n)| *n == '/') {
                    state = S::Line;
                } else if c == '/' && chars.peek().is_some_and(|(_, n)| *n == '*') {
                    chars.next();
                    state = S::Block;
                    line_start = false;
                } else if matches!(c, '"' | '\'' | '`') {
                    state = S::Quote(c);
                    line_start = false;
                } else {
                    if line_start
                        && code[i..].strip_prefix("import").is_some_and(|rest| {
                            rest.starts_with(|c: char| {
                                c.is_whitespace() || matches!(c, '{' | '*' | '"' | '\'')
                            })
                        })
                    {
                        return true;
                    }
                    line_start = false;
                }
            }
        }
    }
    false
}

/// Add the import hint to a script error caused by `import` (a syntax error
/// or a failed dynamic `import()`).
fn explain_error(code: &str, msg: String) -> String {
    let load_failure = msg.contains("could not load module") && code.contains("import(");
    let syntax = msg.starts_with("SyntaxError") && has_import_statement(code);
    if load_failure || syntax {
        format!("{msg}. {}", import_hint())
    } else {
        msg
    }
}

fn describe(ctx: &Ctx<'_>, err: rquickjs::Error) -> String {
    match err {
        rquickjs::Error::Exception => describe_value(&ctx.catch()),
        other => other.to_string(),
    }
}

impl ScriptEngine for QuickJsEngine {
    fn lang(&self) -> ScriptLang {
        ScriptLang::Js
    }

    fn run(
        &self,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
    ) -> Result<ScriptOutput, ScriptError> {
        self.run_with_host(code, input, limits, None)
    }

    fn run_with_host(
        &self,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
        host: Option<HostRef>,
    ) -> Result<ScriptOutput, ScriptError> {
        let internal = |e: rquickjs::Error| ScriptError::Internal(e.to_string());
        let input_json =
            serde_json::to_string(input).map_err(|e| ScriptError::Internal(e.to_string()))?;

        let rt = take_runtime().map_err(internal)?;
        rt.set_memory_limit(limits.memory_bytes);
        rt.set_max_stack_size(STACK_BYTES);

        // The deadline (ns since `base`) stays armed for the whole run; result
        // collection gets a short grace period instead of running unbounded.
        let base = Instant::now();
        let deadline = Arc::new(AtomicU64::new(nanos(limits.timeout)));
        let fired = Arc::new(AtomicBool::new(false));
        {
            let (deadline, fired) = (deadline.clone(), fired.clone());
            rt.set_interrupt_handler(Some(Box::new(move || {
                if nanos(base.elapsed()) >= deadline.load(Ordering::Relaxed) {
                    fired.store(true, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            })));
        }
        // Promises rejected with no handler: (tag, description). A later handler removes the entry.
        let rejections: Arc<std::sync::Mutex<Vec<(u64, String)>>> = Arc::default();
        {
            let rejections = rejections.clone();
            let next_tag = std::sync::atomic::AtomicU64::new(0);
            rt.set_host_promise_rejection_tracker(Some(Box::new(
                move |_ctx, promise, reason, is_handled| {
                    const TAG: &str = "__rigel_rejection_tag";
                    let Ok(mut list) = rejections.lock() else {
                        return;
                    };
                    let Some(obj) = promise.as_object() else {
                        return;
                    };
                    if is_handled {
                        if let Ok(tag) = obj.get::<_, u64>(TAG) {
                            list.retain(|(t, _)| *t != tag);
                        }
                    } else {
                        let tag = next_tag.fetch_add(1, Ordering::Relaxed) + 1;
                        if obj.set(TAG, tag).is_ok() {
                            list.push((tag, describe_value(&reason)));
                        }
                    }
                },
            )));
        }
        // Cleared whenever a run hits a limit or an engine error.
        let mut healthy = true;

        let ctx = Context::full(&rt).map_err(internal)?;
        let result = ctx.with(|ctx| {
            let globals = ctx.globals();
            globals.set("__rigel_input", input_json).map_err(internal)?;
            install_natives(&ctx, host, limits, base, deadline.clone()).map_err(internal)?;
            let finish = match load_prelude(&ctx) {
                Ok(f) => f,
                Err(e) => {
                    healthy = false;
                    return Err(ScriptError::Internal(format!(
                        "prelude failed: {}",
                        describe(&ctx, e)
                    )));
                }
            };

            // Scripts that use `await` run with top-level await allowed: the
            // eval returns a promise, settled by draining the job queue below.
            let mut top_level: Option<rquickjs::Promise> = None;
            let mut error = if code.contains("await") {
                match ctx.eval_promise(code) {
                    Ok(p) => {
                        top_level = Some(p);
                        None
                    }
                    Err(e) => Some(explain_error(code, describe(&ctx, e))),
                }
            } else {
                match ctx.eval::<(), _>(code) {
                    Ok(()) => None,
                    Err(e) => Some(explain_error(code, describe(&ctx, e))),
                }
            };
            // Always drain the whole queue (even after a throw) so no job can
            // leak into the next script; keep going past failing jobs and
            // report the first failure.
            loop {
                match ctx.drain_jobs() {
                    Ok(()) => break,
                    Err(job) => {
                        let msg = match job.into_value(&ctx) {
                            Ok(v) => describe_value(&v),
                            Err(_) => "job failed".to_string(),
                        };
                        if error.is_none() {
                            error = Some(explain_error(code, msg));
                        }
                        if fired.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                }
            }
            if let Some(p) = top_level.take()
                && error.is_none()
                && !fired.load(Ordering::Relaxed)
            {
                error = match p.result::<Value>() {
                    Some(Ok(_)) => None,
                    Some(Err(e)) => Some(explain_error(code, describe(&ctx, e))),
                    None => Some("top-level await never finished".to_owned()),
                };
            }
            if error.is_none()
                && let Ok(list) = rejections.lock()
                && let Some((_, msg)) = list.first()
            {
                error = Some(explain_error(
                    code,
                    format!("unhandled promise rejection: {msg}"),
                ));
            }
            if fired.load(Ordering::Relaxed) {
                healthy = false;
                error = Some(format!(
                    "script timed out after {} ms",
                    limits.timeout.as_millis()
                ));
            }

            // Collect state even after a timeout so recorded tests survive.
            // `finish` is the prelude's module export, which scripts cannot reach
            // or replace; it still gets only a short grace period.
            fired.store(false, Ordering::Relaxed);
            deadline.store(nanos(base.elapsed() + FINISH_GRACE), Ordering::Relaxed);
            let out = match finish.call::<_, String>(()) {
                Ok(json) => {
                    let mut out: ScriptOutput = serde_json::from_str(&json)
                        .map_err(|e| ScriptError::Internal(e.to_string()))?;
                    out.error = error;
                    out
                }
                // e.g. out of memory: nothing reliable to collect.
                Err(e) => {
                    healthy = false;
                    let finish_err = if fired.load(Ordering::Relaxed) {
                        "script timed out while collecting results".to_string()
                    } else {
                        describe(&ctx, e)
                    };
                    ScriptOutput::unchanged(input, error.unwrap_or(finish_err))
                }
            };
            Ok(out)
        });
        drop(ctx);
        rt.set_interrupt_handler(None);
        rt.set_host_promise_rejection_tracker(None);
        // Jobs left queued (drain cut short by a limit) must not reach the
        // next script on this cached runtime.
        if rt.is_job_pending() {
            healthy = false;
        }
        // Dropping the context frees its heap by refcount. Cyclic garbage is
        // collected only when leftovers grow, since a full GC costs about as
        // much as a whole script run. A runtime that hit a limit, errored, or
        // keeps too much memory after GC is discarded, so a run never starts
        // with a meaningful part of its budget already used.
        if healthy {
            let used = |rt: &Runtime| rt.memory_usage().memory_used_size.max(0) as usize;
            let mut keep = used(&rt) < GC_LEFTOVER_BYTES;
            if !keep {
                rt.run_gc();
                keep = used(&rt) < (limits.memory_bytes / 16).max(GC_LEFTOVER_BYTES);
            }
            if keep {
                return_runtime(rt);
            }
        }
        result
    }
}

/// Sandbox libraries available through `require()`: (names, source, and
/// whether the source leaves its exports in `__m`).
struct Lib {
    names: &'static [&'static str],
    src: &'static str,
    exports_var: bool,
}

const LIBS: &[Lib] = &[
    Lib {
        names: &["rigel:extras"],
        src: include_str!("extras.js"),
        exports_var: false,
    },
    Lib {
        names: &["lodash"],
        src: include_str!("../vendor/lodash.js"),
        exports_var: false,
    },
    Lib {
        names: &["moment"],
        src: include_str!("../vendor/moment.js"),
        exports_var: false,
    },
    Lib {
        names: &["crypto-js"],
        src: include_str!("../vendor/crypto-js.js"),
        exports_var: true,
    },
    Lib {
        names: &["uuid"],
        src: include_str!("../vendor/uuid.js"),
        exports_var: false,
    },
    Lib {
        names: &["chai"],
        src: include_str!("../vendor/chai.js"),
        exports_var: false,
    },
    Lib {
        names: &["ajv"],
        src: include_str!("../vendor/ajv.js"),
        exports_var: false,
    },
    Lib {
        names: &["tv4"],
        src: include_str!("../vendor/tv4.js"),
        exports_var: false,
    },
    Lib {
        names: &["xml2js"],
        src: include_str!("../vendor/xml2js.js"),
        exports_var: true,
    },
    Lib {
        names: &["csv-parse/lib/sync", "csv-parse/sync"],
        src: include_str!("../vendor/csv-parse-sync.js"),
        exports_var: true,
    },
    Lib {
        names: &["cheerio"],
        src: include_str!("../vendor/cheerio.js"),
        exports_var: true,
    },
];

type LibCode = OnceLock<Result<Vec<u8>, String>>;
static LIB_CODE: [LibCode; LIBS.len()] = [const { OnceLock::new() }; LIBS.len()];

/// Bytecode of library `idx`, compiled on first use and shared afterwards.
fn lib_bytecode(idx: usize) -> Result<&'static [u8], String> {
    LIB_CODE[idx]
        .get_or_init(|| {
            let lib = &LIBS[idx];
            let tail = if lib.exports_var {
                "\n;module.exports=__m;"
            } else {
                "\n"
            };
            let source = format!(
                "export default function(module,exports,require,global,define,self,window){{{}{tail}}}",
                lib.src
            );
            let rt = Runtime::new().map_err(|e| e.to_string())?;
            let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
            ctx.with(|ctx| {
                let module = match Module::declare(ctx.clone(), lib.names[0], source) {
                    Ok(m) => m,
                    Err(e) => return Err(describe(&ctx, e)),
                };
                module
                    .write(WriteOptions::default())
                    .map_err(|e| e.to_string())
            })
        })
        .as_ref()
        .map(Vec::as_slice)
        .map_err(Clone::clone)
}

/// Instantiate a library's wrapper function in `ctx`; `None` for unknown names.
fn load_lib<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<Option<Function<'js>>> {
    let Some(idx) = LIBS.iter().position(|l| l.names.contains(&name)) else {
        return Ok(None);
    };
    let bytes = lib_bytecode(idx)
        .map_err(|e| rquickjs::Error::new_from_js_message("library", "bytecode", e))?;
    // SAFETY: the bytes came from `Module::write` in this same process.
    let module = unsafe { Module::load(ctx.clone(), bytes)? };
    let (module, promise) = module.eval()?;
    promise.finish::<()>()?;
    module.get("default").map(Some)
}

/// Register the host-facing natives. The prelude captures and deletes them
/// before user code runs.
fn install_natives<'js>(
    ctx: &Ctx<'js>,
    host: Option<HostRef>,
    limits: &Limits,
    base: Instant,
    deadline: Arc<AtomicU64>,
) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    let max_sends = limits.max_sends;
    let sends = Cell::new(0usize);
    // Time added to the deadline for explicit waits, at most MAX_EXPLICIT_WAIT per run.
    let extended = Cell::new(Duration::ZERO);
    globals.set(
        "__rigel_host",
        Function::new(ctx.clone(), move |op: String, arg: String| -> String {
            let started = base.elapsed();
            let remaining =
                Duration::from_nanos(deadline.load(Ordering::Relaxed)).saturating_sub(started);
            // An explicit wait (`{timeout: 15000}`) gets its full time: the
            // time spent blocked in it does not count against the script limit.
            let allowance = MAX_EXPLICIT_WAIT.saturating_sub(extended.get());
            let Some(wait) = requested_wait(&op, &arg)
                .filter(|w| *w > remaining)
                .map(|w| w.min(remaining + allowance))
            else {
                return host_call(host.as_deref(), &sends, max_sends, remaining, &op, &arg);
            };
            let reply = host_call(host.as_deref(), &sends, max_sends, wait, &op, &arg);
            let blocked = base
                .elapsed()
                .saturating_sub(started)
                .min(wait)
                .min(allowance);
            extended.set(extended.get() + blocked);
            deadline.fetch_add(nanos(blocked), Ordering::Relaxed);
            reply
        })?,
    )?;
    globals.set(
        "__rigel_lib",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, name: String| -> rquickjs::Result<Option<Function<'js>>> {
                load_lib(&ctx, &name)
            },
        )?,
    )?;
    globals.set(
        "__rigel_random",
        Function::new(ctx.clone(), |n: usize| -> Vec<u8> {
            let mut buf = vec![0u8; n.min(65_536)];
            // A failing OS RNG leaves zeros; callers cannot do better.
            let _ = getrandom::fill(&mut buf);
            buf
        })?,
    )?;
    Ok(())
}

/// Most time explicit waits can add to one script run beyond its own limit.
pub(crate) const MAX_EXPLICIT_WAIT: Duration = Duration::from_secs(300);

/// The wait a blocking host operation asks for with `timeout_ms` (at the top
/// level or in `spec`) or `options.timeout` (capture waits), capped at
/// [`MAX_EXPLICIT_WAIT`]. `None` for operations that do not wait or set no timeout.
pub(crate) fn requested_wait(op: &str, arg: &str) -> Option<Duration> {
    use serde_json::Value;
    if !matches!(
        op,
        "messages" | "db" | "capture" | "storage" | "logs" | "traces" | "browser" | "probe"
    ) || !arg.contains("timeout")
    {
        return None;
    }
    let arg: Value = serde_json::from_str(arg).ok()?;
    let ms = arg
        .get("timeout_ms")
        .or_else(|| arg.get("spec").and_then(|s| s.get("timeout_ms")))
        .or_else(|| arg.get("options").and_then(|o| o.get("timeout")))
        .and_then(Value::as_f64)
        .filter(|ms| ms.is_finite() && *ms > 0.0)?;
    Some(Duration::from_millis(ms as u64).min(MAX_EXPLICIT_WAIT))
}

/// Dispatch one host operation; the reply is `{"ok": ...}` or `{"error": "..."}`.
pub(crate) fn host_call(
    host: Option<&dyn crate::ScriptHost>,
    sends: &Cell<usize>,
    max_sends: usize,
    remaining: Duration,
    op: &str,
    arg: &str,
) -> String {
    use serde_json::{Value, json};
    let run = || -> Result<Value, String> {
        let arg: Value = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        // Operations that work without a host.
        match op {
            "remaining" => return Ok(json!(remaining.as_millis() as u64)),
            "sleep" => {
                // Never sleeps past the script's own deadline.
                let ms = arg.get("ms").and_then(Value::as_u64).unwrap_or(0);
                let d = Duration::from_millis(ms).min(remaining);
                match host {
                    Some(h) => h.sleep(d)?,
                    None => std::thread::sleep(d),
                }
                return Ok(Value::Null);
            }
            "otp" => return crate::otp::compute(&arg).map(Value::from),
            _ => {}
        }
        let host = host.ok_or("not available in this context")?;
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        match op {
            "send" => {
                if sends.get() >= max_sends {
                    return Err(format!(
                        "pm.sendRequest limit exceeded ({max_sends} per script)"
                    ));
                }
                sends.set(sends.get() + 1);
                let req: HostRequest = serde_json::from_value(arg).map_err(|e| e.to_string())?;
                let res = host.send(req, remaining.max(Duration::from_millis(1)))?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }
            "cookies" => {
                let list = host.cookies(&text("url"))?;
                serde_json::to_value(list).map_err(|e| e.to_string())
            }
            "set_cookie" => host
                .set_cookie(&text("url"), &text("cookie"))
                .map(|()| Value::Null),
            "fixture" => host.fixture(&text("name")),
            "fixtures" => host.fixtures().map(|v| json!(v)),
            "remove_cookie" => host
                .remove_cookie(&text("url"), &text("name"))
                .map(|()| Value::Null),
            "probe" => host.probe(arg, remaining.max(Duration::from_millis(1))),
            "rigel" => host.rigel(arg, remaining.max(Duration::from_millis(1))),
            "capture" => host.capture(arg, remaining.max(Duration::from_millis(1))),
            "vault" => host.vault(&text("name")).map(Value::from),
            "library" => host.library(&text("path")).map(Value::from),
            "interpolate" => {
                let vars: crate::VariableScopes =
                    serde_json::from_value(arg.get("vars").cloned().unwrap_or_default())
                        .map_err(|e| e.to_string())?;
                host.interpolate(&text("text"), &vars)
                    .map(Value::from)
                    .ok_or_else(|| "interpolation is not available here".to_owned())
            }
            "db" => host.db(arg, remaining.max(Duration::from_millis(1))),
            "messages" => host.messages(arg, remaining.max(Duration::from_millis(1))),
            "storage" | "logs" | "traces" | "browser" => {
                host.integration(op, arg, remaining.max(Duration::from_millis(1)))
            }
            _ => Err(format!("unknown host operation {op:?}")),
        }
    };
    match run() {
        Ok(v) => json!({ "ok": v }),
        Err(e) => json!({ "error": e }),
    }
    .to_string()
}

/// Prelude bytecode, compiled once per process.
fn prelude_bytecode() -> Result<&'static [u8], String> {
    static CODE: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
    CODE.get_or_init(|| {
        let rt = Runtime::new().map_err(|e| e.to_string())?;
        let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
        ctx.with(|ctx| {
            let module = match Module::declare(ctx.clone(), "prelude", PRELUDE) {
                Ok(m) => m,
                Err(e) => return Err(describe(&ctx, e)),
            };
            module
                .write(WriteOptions::default())
                .map_err(|e| e.to_string())
        })
    })
    .as_ref()
    .map(Vec::as_slice)
    .map_err(Clone::clone)
}

/// Run the precompiled prelude in `ctx` (no parsing).
fn load_prelude<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    let bytes = prelude_bytecode()
        .map_err(|e| rquickjs::Error::new_from_js_message("prelude", "bytecode", e))?;
    // SAFETY: the bytes came from `Module::write` in this same process.
    let module = unsafe { Module::load(ctx.clone(), bytes)? };
    let (module, promise) = module.eval()?;
    promise.finish::<()>()?;
    module.get("finish")
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

thread_local! {
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

/// Take this thread's cached runtime, or create one.
fn take_runtime() -> rquickjs::Result<Runtime> {
    match RUNTIME.with(|r| r.borrow_mut().take()) {
        Some(rt) => Ok(rt),
        None => Runtime::new(),
    }
}

fn return_runtime(rt: Runtime) {
    RUNTIME.with(|r| *r.borrow_mut() = Some(rt));
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{
        Header, Phase, ScriptInfo, ScriptRequest, ScriptResponse, TestStatus, VariableScopes,
    };

    fn input(phase: Phase, response: Option<ScriptResponse>) -> ScriptInput {
        let mut variables = VariableScopes::default();
        variables
            .environment
            .insert("base".into(), "http://env".into());
        variables.environment.insert("token".into(), "abc".into());
        ScriptInput {
            phase,
            variables,
            request: ScriptRequest {
                method: "GET".into(),
                url: "{{base}}/users".into(),
                headers: vec![Header {
                    key: "Accept".into(),
                    value: "application/json".into(),
                }],
                body: None,
            },
            response,
            info: ScriptInfo {
                request_name: "List users".into(),
                iteration_count: 1,
                ..Default::default()
            },
        }
    }

    fn response() -> ScriptResponse {
        ScriptResponse {
            code: 200,
            status: "OK".into(),
            headers: vec![Header {
                key: "Content-Type".into(),
                value: "application/json".into(),
            }],
            body: r#"{"id": 7, "name": "Ada", "tags": ["a", "b"], "nested": {"ok": true}}"#.into(),
            response_time_ms: 42,
            timings: Default::default(),
            size: 64,
        }
    }

    fn run(code: &str, input: &ScriptInput) -> ScriptOutput {
        QuickJsEngine.run(code, input, &Limits::default()).unwrap()
    }

    #[test]
    fn require_libs_text_names_every_library() {
        for lib in LIBS
            .iter()
            .flat_map(|l| l.names)
            .filter(|n| !n.starts_with("rigel:"))
        {
            let short = lib.split('/').next().unwrap_or(lib);
            assert!(
                REQUIRE_LIBS.contains(short),
                "{short} missing from REQUIRE_LIBS"
            );
        }
        assert!(has_import_statement("import x from 'y'"));
        assert!(!has_import_statement("await import('x')"));
        assert!(!has_import_statement("const importer = 1;"));
        assert!(!has_import_statement("/*\nimport x\n*/ const y = ;"));
        assert!(!has_import_statement(
            "const t = `\nimport x\n`; const y = ;"
        ));
        assert!(!has_import_statement("// import x\nconst a = 1;"));
        assert!(has_import_statement("/* c */\nimport x from 'y'"));
        {
            let text = include_str!("prelude.js");
            assert!(
                text.contains(REQUIRE_LIBS),
                "prelude.js library list drifted"
            );
        }
    }

    #[test]
    fn response_timings_are_exposed() {
        let mut r = response();
        r.timings = serde_json::json!({"dns": 1.5, "tls": 2.0, "reused": false});
        let out = run(
            r#"pm.test("t", () => {
                pm.expect(pm.response.timings.dns).to.equal(1.5);
                pm.expect(pm.response.timings.reused).to.equal(false);
            });"#,
            &input(Phase::Test, Some(r)),
        );
        assert_eq!(out.error, None);
        assert_eq!(out.tests[0].status, TestStatus::Passed, "{:?}", out.tests);
    }

    #[test]
    fn top_level_await_runs() {
        let out = run(
            r#"
            const v = await Promise.resolve(41);
            pm.environment.set("v", v + 1);
            pm.test("after await", () => pm.expect(v).to.equal(41));
            "#,
            &input(Phase::PreRequest, None),
        );
        assert_eq!(out.error, None);
        assert_eq!(out.variables.environment["v"], "42");
        assert_eq!(out.tests[0].status, TestStatus::Passed, "{:?}", out.tests);
    }

    #[test]
    fn top_level_await_errors_are_reported() {
        let out = run(
            r#"await Promise.resolve(1); throw new TypeError("boom");"#,
            &input(Phase::PreRequest, None),
        );
        assert_eq!(out.error.as_deref(), Some("TypeError: boom"));
        let out = run(
            r#"await Promise.reject(new Error("nope"));"#,
            &input(Phase::PreRequest, None),
        );
        assert_eq!(out.error.as_deref(), Some("nope"));
        let out = run("await (", &input(Phase::PreRequest, None));
        assert!(out.error.is_some());
    }

    #[test]
    fn pre_request_mutates_vars_and_request() {
        let out = run(
            r#"
            pm.environment.set("ts", 123);
            pm.variables.set("local", "x");
            pm.collectionVariables.unset("token");
            pm.request.headers.upsert({ key: "X-Base", value: pm.variables.get("base") });
            pm.request.headers.remove("accept");
            pm.request.url = pm.request.url.toString() + "?page=2";
            pm.request.method = "post";
            console.log("resolved", pm.variables.replaceIn("{{base}}/x"), { a: 1 });
            "#,
            &input(Phase::PreRequest, None),
        );
        assert_eq!(out.error, None);
        assert_eq!(out.variables.environment["ts"], "123");
        assert_eq!(out.variables.local["local"], "x");
        assert!(!out.variables.local.contains_key("token"));
        assert_eq!(
            out.request.headers,
            vec![Header {
                key: "X-Base".into(),
                value: "http://env".into()
            }]
        );
        assert_eq!(out.request.url, "{{base}}/users?page=2");
        assert_eq!(out.request.method, "POST");
        assert_eq!(out.console[0].message, r#"resolved http://env/x {"a":1}"#);
    }

    #[test]
    fn tests_and_assertions() {
        let out = run(
            r#"
            pm.test("status", () => pm.response.to.have.status(200));
            pm.test("be ok", () => { pm.response.to.be.ok; pm.response.to.be.success; });
            pm.test("json", () => {
                const j = pm.response.json();
                pm.expect(j.id).to.equal(7);
                pm.expect(j).to.have.property("name", "Ada");
                pm.expect(j).to.have.property("nested").that.deep.equals({ ok: true });
                pm.expect(j.tags).to.have.lengthOf(2).and.include("b");
                pm.expect(j).to.include({ name: "Ada" });
                pm.expect(j).to.have.all.keys("id", "name", "tags", "nested");
                pm.expect(j.name).to.be.a("string").and.match(/^A/);
                pm.expect(j.tags).to.have.members(["b", "a"]);
                pm.expect(null).to.not.exist;
                pm.expect([]).to.be.empty;
                pm.expect(5).to.be.within(1, 10).and.above(4);
                pm.expect(j.id).to.be.oneOf([1, 7]);
            });
            pm.test("header", () => pm.response.to.have.header("content-type", "application/json"));
            pm.test("jsonBody", () => pm.response.to.have.jsonBody("nested.ok", true));
            pm.test("time", () => pm.expect(pm.response.responseTime).to.be.below(100));
            pm.test("fails", () => pm.expect(pm.response.code).to.equal(201));
            pm.test("custom message", () => pm.expect(1, "ids match").to.equal(2));
            pm.test.skip("later");
            tests["legacy"] = responseCode.code === 200;
            pm.environment.set("user_id", pm.response.json().id);
            "#,
            &input(Phase::Test, Some(response())),
        );
        assert_eq!(out.error, None);
        let by_name = |n: &str| out.tests.iter().find(|t| t.name == n).unwrap();
        for n in [
            "status", "be ok", "json", "header", "jsonBody", "time", "legacy",
        ] {
            assert_eq!(
                by_name(n).status,
                TestStatus::Passed,
                "{n}: {:?}",
                by_name(n).error
            );
        }
        assert_eq!(by_name("fails").status, TestStatus::Failed);
        assert_eq!(
            by_name("fails").error.as_deref(),
            Some("expected 200 to equal 201")
        );
        assert_eq!(
            by_name("custom message").error.as_deref(),
            Some("ids match: expected 1 to equal 2")
        );
        assert_eq!(by_name("later").status, TestStatus::Skipped);
        assert_eq!(out.variables.environment["user_id"], "7");
    }

    #[test]
    fn uncaught_error_keeps_earlier_tests() {
        let out = run(
            r#"pm.test("first", () => {}); undefinedFunction();"#,
            &input(Phase::Test, Some(response())),
        );
        assert_eq!(out.tests.len(), 1);
        assert!(out.error.unwrap().contains("undefinedFunction"));
    }

    #[test]
    fn infinite_loop_times_out() {
        let limits = Limits {
            timeout: Duration::from_millis(100),
            ..Default::default()
        };
        let start = Instant::now();
        let out = QuickJsEngine
            .run(
                r#"pm.test("before", () => {}); while (true) {}"#,
                &input(Phase::PreRequest, None),
                &limits,
            )
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(out.error.as_deref(), Some("script timed out after 100 ms"));
        assert_eq!(out.tests.len(), 1);
    }

    #[test]
    fn memory_is_capped() {
        let limits = Limits {
            memory_bytes: 8 * 1024 * 1024,
            ..Default::default()
        };
        let out = QuickJsEngine
            .run(
                r#"const a = []; while (true) a.push("x".repeat(1024));"#,
                &input(Phase::PreRequest, None),
                &limits,
            )
            .unwrap();
        assert!(out.error.is_some());
    }

    #[test]
    fn sandbox_has_no_host_access() {
        let out = run(
            r#"pm.test("no require", () => pm.expect(() => require("fs")).to.throw("not available"));
               pm.test("no std", () => pm.expect(typeof globalThis.std).to.equal("undefined"));
               pm.test("b64", () => pm.expect(atob(btoa("user:pass"))).to.equal("user:pass"));"#,
            &input(Phase::Test, Some(response())),
        );
        assert!(
            out.tests.iter().all(|t| t.status == TestStatus::Passed),
            "{:?}",
            out.tests
        );
    }

    #[test]
    fn flow_control() {
        let out = run(
            "pm.execution.skipRequest(); postman.setNextRequest(null);",
            &input(Phase::PreRequest, None),
        );
        assert!(out.skip_request);
        assert_eq!(out.next_request, Some(crate::NextRequest { name: None }));
        let out = run(
            "pm.execution.setNextRequest('Login');",
            &input(Phase::Test, Some(response())),
        );
        assert_eq!(
            out.next_request,
            Some(crate::NextRequest {
                name: Some("Login".into())
            })
        );
    }

    #[test]
    fn async_tests_settle() {
        let out = run(
            r#"pm.test("async ok", async () => { await Promise.resolve(1); });
               pm.test("async fail", async () => { await null; pm.expect(1).to.equal(2); });"#,
            &input(Phase::Test, Some(response())),
        );
        assert_eq!(out.tests[0].status, TestStatus::Passed);
        assert_eq!(out.tests[1].status, TestStatus::Failed);
    }

    #[test]
    #[cfg(not(feature = "python"))]
    fn python_is_reported_unsupported_without_the_feature() {
        let engines = crate::Engines::default();
        let err = engines.run(
            ScriptLang::Python,
            "x = 1",
            &input(Phase::PreRequest, None),
            &Limits::default(),
        );
        assert!(matches!(
            err,
            Err(ScriptError::Unsupported(ScriptLang::Python))
        ));
    }

    #[test]
    fn otp_matches_rfc_vectors() {
        let out = run(
            r#"
            pm.test("hotp rfc4226", () => {
                const b32 = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
                pm.expect(pm.otp.hotp(b32, 0)).to.equal("755224");
                pm.expect(pm.otp.hotp(b32, 9)).to.equal("520489");
                pm.expect(pm.otp.hotp("12345678901234567890", 1, { encoding: "ascii" })).to.equal("287082");
            });
            pm.test("totp rfc6238", () => {
                const o = (algorithm, t) => ({ encoding: "ascii", digits: 8, algorithm, timestamp: t });
                pm.expect(pm.otp.totp("12345678901234567890", o("SHA1", 59000))).to.equal("94287082");
                pm.expect(pm.otp.totp("12345678901234567890123456789012", o("SHA256", 1111111109000))).to.equal("68084774");
                pm.expect(pm.otp.totp("1234567890123456789012345678901234567890123456789012345678901234", o("SHA512", 20000000000000))).to.equal("47863826");
                // Default: 6 digits, 30 s period, now.
                pm.expect(pm.otp.totp("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ")).to.match(/^\d{6}$/);
            });
            pm.test("bad input throws", () => {
                pm.expect(() => pm.otp.totp("!!!")).to.throw(/base32/);
                pm.expect(() => pm.otp.totp("GEZDGNBV", { digits: 0 })).to.throw(/digits/);
            });
            "#,
            &input(Phase::PreRequest, None),
        );
        assert_eq!(out.error, None);
        for t in &out.tests {
            assert_eq!(t.status, TestStatus::Passed, "{t:?}");
        }
        assert_eq!(out.tests.len(), 3);
    }

    #[test]
    fn faker_is_seeded_per_script_stream() {
        let code = "pm.variables.set('v', [pm.faker.email(), pm.faker.int(1, 1e6), pm.faker.uuid(), pm.faker.name(), pm.faker.date()].join('|'));";
        let with = |seed: Option<u64>, stream: u64| {
            let mut i = input(Phase::PreRequest, None);
            i.info.seed = seed;
            i.info.stream = stream;
            run(code, &i).variables.local["v"].clone()
        };
        assert_eq!(with(Some(5), 0), with(Some(5), 0));
        assert_ne!(with(Some(5), 0), with(Some(6), 0));
        assert_ne!(with(Some(5), 0), with(Some(5), 1));
        assert_ne!(with(None, 0), with(None, 0), "unseeded draws differ");
        let uuid = with(Some(5), 0).split('|').nth(2).unwrap().to_owned();
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[14..15], "4");
    }

    #[test]
    fn run_info_and_eventually_without_a_host() {
        let mut i = input(Phase::Test, Some(response()));
        i.info.run_id = "ab12cd34".into();
        let out = run(
            r#"
            pm.variables.set("id", pm.run.id);
            pm.variables.set("mail", pm.run.email("bob"));
            pm.test("retries a sync callback", async () => {
                let n = 0;
                const got = await pm.eventually(() => { if (++n < 3) throw new Error("not yet " + n); return n; },
                    { timeout: 2000, interval: 5 });
                pm.expect(got).to.equal(3);
            });
            pm.test("reports attempts and the last error", async () => {
                await pm.eventually(() => { throw new Error("still no"); }, { timeout: 40, interval: 10 });
            });
            "#,
            &i,
        );
        assert_eq!(out.variables.local["id"], "ab12cd34");
        assert_eq!(out.variables.local["mail"], "run-ab12cd34+bob@test.local");
        assert_eq!(
            out.tests[0].status,
            TestStatus::Passed,
            "{:?}",
            out.tests[0]
        );
        assert_eq!(out.tests[1].status, TestStatus::Failed);
        let e = out.tests[1].error.as_deref().unwrap();
        assert!(
            e.contains("gave up after") && e.contains("attempts") && e.contains("still no"),
            "{e}"
        );
    }
}
