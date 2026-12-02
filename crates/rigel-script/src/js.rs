//! JavaScript engine on QuickJS.
//!
//! Each run gets a fresh runtime (sub-millisecond to create), so scripts
//! cannot leak state into each other. The sandbox exposes no file system,
//! network or process APIs; CPU time and memory are capped by [`Limits`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rquickjs::{Context, Ctx, Runtime, Value, convert::Coerced};

use crate::{Limits, ScriptEngine, ScriptError, ScriptInput, ScriptLang, ScriptOutput};

const PRELUDE: &str = include_str!("prelude.js");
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
        let internal = |e: rquickjs::Error| ScriptError::Internal(e.to_string());
        let input_json =
            serde_json::to_string(input).map_err(|e| ScriptError::Internal(e.to_string()))?;

        let rt = Runtime::new().map_err(internal)?;
        rt.set_memory_limit(limits.memory_bytes);
        rt.set_max_stack_size(STACK_BYTES);

        let deadline = Instant::now() + limits.timeout;
        let armed = Arc::new(AtomicBool::new(true));
        let fired = Arc::new(AtomicBool::new(false));
        {
            let (armed, fired) = (armed.clone(), fired.clone());
            rt.set_interrupt_handler(Some(Box::new(move || {
                if armed.load(Ordering::Relaxed) && Instant::now() >= deadline {
                    fired.store(true, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            })));
        }

        let ctx = Context::full(&rt).map_err(internal)?;
        ctx.with(|ctx| {
            ctx.globals()
                .set("__rigel_input", input_json)
                .map_err(internal)?;
            if let Err(e) = ctx.eval::<(), _>(PRELUDE) {
                return Err(ScriptError::Internal(format!(
                    "prelude failed: {}",
                    describe(&ctx, e)
                )));
            }

            let mut error = match ctx.eval::<(), _>(code) {
                Ok(()) => None,
                Err(e) => Some(describe(&ctx, e)),
            };
            if error.is_none()
                && let Err(job) = ctx.drain_jobs()
            {
                error = Some(match job.into_value(&ctx) {
                    Ok(v) => format!("unhandled promise rejection: {}", describe_value(&v)),
                    Err(_) => job.to_string(),
                });
            }
            if fired.load(Ordering::Relaxed) {
                error = Some(format!(
                    "script timed out after {} ms",
                    limits.timeout.as_millis()
                ));
            }

            // Collect state even after a timeout so recorded tests survive.
            armed.store(false, Ordering::Relaxed);
            let out = match ctx.eval::<String, _>("__rigel_finish()") {
                Ok(json) => {
                    let mut out: ScriptOutput = serde_json::from_str(&json)
                        .map_err(|e| ScriptError::Internal(e.to_string()))?;
                    out.error = error;
                    out
                }
                // e.g. out of memory: nothing reliable to collect.
                Err(e) => {
                    let finish_err = describe(&ctx, e);
                    ScriptOutput::unchanged(input, error.unwrap_or(finish_err))
                }
            };
            Ok(out)
        })
    }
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
        variables
            .globals
            .insert("base".into(), "http://global".into());
        variables.collection.insert("token".into(), "abc".into());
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
            size: 64,
        }
    }

    fn run(code: &str, input: &ScriptInput) -> ScriptOutput {
        QuickJsEngine.run(code, input, &Limits::default()).unwrap()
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
        assert!(!out.variables.collection.contains_key("token"));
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
    fn python_is_reported_unsupported() {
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
}
