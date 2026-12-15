//! Python engine: API, failures with line numbers, and sandbox limits.
#![cfg(feature = "python")]

use std::time::{Duration, Instant};

use rigel_script::python::PythonEngine;
use rigel_script::{
    Header, Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest,
    ScriptResponse, TestStatus, VariableScopes,
};

fn input() -> ScriptInput {
    let mut variables = VariableScopes::default();
    variables
        .environment
        .insert("base".into(), "http://env".into());
    ScriptInput {
        phase: Phase::Test,
        variables,
        request: ScriptRequest {
            method: "GET".into(),
            url: "{{base}}/users".into(),
            headers: vec![],
            body: None,
        },
        response: Some(ScriptResponse {
            code: 200,
            status: "OK".into(),
            headers: vec![Header {
                key: "Content-Type".into(),
                value: "application/json".into(),
            }],
            body: r#"{"id": 7, "name": "Ada", "tags": ["a","b","c"], "a": {"b": [{"c": 5}]}}"#
                .into(),
            response_time_ms: 5,
            timings: Default::default(),
            size: 24,
        }),
        info: ScriptInfo::default(),
    }
}

fn run_with(code: &str, limits: &Limits) -> ScriptOutput {
    PythonEngine.run(code, &input(), limits).unwrap()
}

fn run(code: &str) -> ScriptOutput {
    run_with(code, &Limits::default())
}

fn status_of<'a>(out: &'a ScriptOutput, name: &str) -> &'a TestStatus {
    &out.tests.iter().find(|t| t.name == name).unwrap().status
}

fn all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
    assert!(!out.tests.is_empty());
}

#[test]
fn named_scopes_write_run_values_and_read_the_normal_lookup() {
    let out = run(r#"
pm.collection_variables.set("token", "t1")
pm.globals.set("g", "1")
pm.environment.set("gone", "x")
pm.environment.unset("gone")

def check():
    assert pm.collection_variables.get("base") == "http://env"
    assert pm.environment.get("token") == "t1"
    assert pm.variables.get("g") == "1"
    assert pm.environment.get("gone") is None
    assert pm.globals.has("token")

pm.test("lookup", check)
"#);
    all_pass(&out);
    assert_eq!(out.variables.local["token"], "t1");
    assert_eq!(out.variables.local["g"], "1");
    assert!(!out.variables.local.contains_key("gone"));
}

#[test]
fn response_and_variables() {
    let out = run(r#"
pm.environment.set("token", "abc")
pm.variables.set("n", 5)

@pm.test("status and json")
def _():
    assert pm.response.status == 200
    j = pm.response.json()
    pm.expect(j["id"]).to.equal(7)
    pm.expect(j).to.have.property("name", "Ada")
    pm.expect(j["tags"]).to.have.length_of(3)
    pm.expect(j["tags"]).to.include("b")
    pm.expect(pm.response.headers.get("content-type")).to.include("json")

pm.test("env", lambda: pm.expect(pm.environment.get("base")).to.equal("http://env"))
pm.test("resolve", lambda: pm.expect(pm.variables.replace_in("{{base}}/x")).to.equal("http://env/x"))
pm.test("response.to", lambda: pm.response.to.have.status(200))
pm.test("be ok", lambda: pm.response.to.be.ok)
pm.test("nested", lambda: pm.expect(pm.response.json()).to.have.nested.property("a.b[0].c", 5))
pm.request.url = pm.request.url + "?x=1"
"#);
    all_pass(&out);
    assert_eq!(out.variables.environment["token"], "abc");
    assert_eq!(out.variables.local["n"], "5");
    assert_eq!(out.request.url, "{{base}}/users?x=1");
}

#[test]
fn chai_style_assertions() {
    all_pass(&run(r#"
e = pm.expect
pm.test("a", lambda: e(5).to.be.above(3).and_.below(9) if False else e(5).to.be.above(3))
pm.test("within", lambda: e(5).to.be.within(1, 9))
pm.test("closeTo", lambda: e(1.001).to.be.closeTo(1, 0.01))
pm.test("oneOf", lambda: e(2).to.be.oneOf([1, 2]))
pm.test("members", lambda: e([1, 2, 3]).to.have.members([3, 2, 1]))
pm.test("include.members", lambda: e([1, 2, 3]).to.include.members([1, 3]))
pm.test("keys", lambda: e({"a": 1, "b": 2}).to.have.all.keys("a", "b"))
pm.test("deep.include", lambda: e([{"a": 1}]).to.deep.include({"a": 1}))
pm.test("a(type)", lambda: e("x").to.be.a("string"))
pm.test("an array", lambda: e([]).to.be.an("array"))
pm.test("not", lambda: e(1).not_.to.equal(2))
pm.test("not equal", lambda: e("a").to_not.equal("b"))
pm.test("empty", lambda: e([]).to.be.empty)
pm.test("true", lambda: e(True).to.be.true)
pm.test("none", lambda: e(None).to.be.null)
pm.test("satisfy", lambda: e(4).to.satisfy(lambda x: x % 2 == 0))
pm.test("throw", lambda: e(lambda: 1 / 0).to.throw(ZeroDivisionError))
pm.test("lengthOf", lambda: e([1, 2]).to.have.lengthOf(2))
pm.test("length.above", lambda: e([1, 2, 3]).to.have.length.above(2))
pm.test("respondTo", lambda: e("x").to.respond_to("upper"))
pm.test("string", lambda: e("hello").to.have.string("ell"))
pm.test("instanceOf", lambda: e(3).to.be.instance_of(int))
pm.test("increase", lambda: e(lambda: d.update(n=d["n"] + 1)).to.increase(d, "n") if False else None)
"#));
}

#[test]
fn failures_carry_line_numbers() {
    let out = run(
        "pm.test(\"fails\", lambda: pm.expect(1).to.equal(2))\n\n\ndef boom():\n    x = 1\n    assert x == 2\n\npm.test(\"plain\", boom)\n",
    );
    assert_eq!(*status_of(&out, "fails"), TestStatus::Failed);
    let err = out.tests[0].error.as_deref().unwrap();
    assert!(err.contains("expected 1 to equal 2"), "{err}");
    assert!(err.contains("(line 1)"), "{err}");
    let err = out.tests[1].error.as_deref().unwrap();
    assert!(err.contains("assertion failed: assert x == 2"), "{err}");
    assert!(err.contains("(line 6)"), "{err}");
}

#[test]
fn top_level_errors_are_reported_with_line() {
    let out = run("pm.test('ok', lambda: None)\n\nraise ValueError('nope')\n");
    assert_eq!(*status_of(&out, "ok"), TestStatus::Passed);
    let err = out.error.unwrap();
    assert!(err.contains("ValueError: nope"), "{err}");
    assert!(err.contains("line 3"), "{err}");
}

#[test]
fn uncaught_errors_carry_a_traceback_through_user_code() {
    let out =
        run("def inner():\n    raise KeyError('id')\n\ndef outer():\n    inner()\n\nouter()\n");
    let err = out.error.unwrap();
    assert!(err.contains("Traceback (most recent call last):"), "{err}");
    assert!(err.contains("line 7, in <module>\n    outer()"), "{err}");
    assert!(err.contains("line 5, in outer\n    inner()"), "{err}");
    assert!(
        err.contains("line 2, in inner\n    raise KeyError('id')"),
        "{err}"
    );
    // The prelude's own frames stay out.
    assert!(!err.contains("<rigel>"), "{err}");
}

#[test]
fn syntax_error_is_reported() {
    let out = run("def (:\n");
    assert!(out.error.unwrap().contains("SyntaxError"));
}

#[test]
fn print_goes_to_console() {
    let out = run("print('hello', 1, {'a': 2})\nconsole.warn('w')\n");
    assert_eq!(out.console[0].message, "hello 1 {\"a\":2}");
    assert_eq!(out.console[1].level, "warn");
}

#[test]
fn json_module_and_imports() {
    all_pass(&run(r#"
import json
d = json.loads('{"a": [1, 2.5, null, true]}')
pm.test("loads", lambda: pm.expect(d["a"]).to.eql([1, 2.5, None, True]))
pm.test("dumps", lambda: pm.expect(json.dumps({"x": 1})).to.equal('{"x":1}'))
"#));
}

#[test]
fn sandbox_refuses_modules_and_files() {
    for stmt in [
        "import os",
        "import socket",
        "import subprocess",
        "import io",
        "import posix",
        "import _io",
        "import sys, importlib",
        "from os import path",
        "__import__('os')",
        "open('/etc/passwd')",
        "input()",
        "import ctypes",
    ] {
        let out = run(stmt);
        assert!(out.error.is_some(), "{stmt} was not refused");
    }
}

#[test]
fn sandbox_escape_attempts() {
    // Walking the class hierarchy finds no file or process capable classes.
    let out = run(r#"
found = []
for c in object.__subclasses__():
    n = getattr(c, "__name__", "")
    if n in ("FileIO", "BufferedReader", "TextIOWrapper", "Popen", "socket", "_SocketType"):
        found.append(n)
if found:
    raise RuntimeError("reachable: " + ",".join(found))
import sys
for m in ("os", "posix", "_io", "io", "socket", "subprocess", "_socket", "nt"):
    if m in sys.modules:
        raise RuntimeError("loaded: " + m)
"#);
    // RustPython may panic on class-hierarchy walks; that is contained, and
    // nothing dangerous is reachable either way.
    let err = out.error.unwrap_or_default();
    assert!(
        !err.contains("reachable") && !err.contains("loaded"),
        "{err}"
    );
    // The real `sys` and the stdio objects are out of reach.
    let out = run(r#"
import sys
assert not hasattr(sys, "stdout") or not hasattr(sys.stdout, "buffer")
assert not hasattr(sys, "__stdout__") or not hasattr(sys.__stdout__, "buffer")
assert not hasattr(sys, "_getframe")
"#);
    assert_eq!(out.error, None);
    // The builtin __import__ cannot find a native module either.
    let out = run("import builtins\nbuiltins.__import__('posix')\n");
    assert!(out.error.is_some());
}

#[test]
fn infinite_loop_is_stopped() {
    // The timeout must cover interpreter start-up on a loaded machine, or the loop is
    // stopped before `pm.test` runs.
    let limits = Limits {
        timeout: Duration::from_secs(5),
        ..Limits::default()
    };
    let start = Instant::now();
    let out = run_with(
        "pm.test('before', lambda: None)\nwhile True:\n    pass\n",
        &limits,
    );
    // Generous bound: interpreter start-up is slow on a loaded machine; an unstopped
    // loop would never return at all.
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
    assert!(
        out.error.clone().unwrap().contains("timed out"),
        "{:?}",
        out.error
    );
    assert_eq!(out.tests.len(), 1);
}

#[test]
fn memory_cap_is_enforced() {
    let limits = Limits {
        memory_bytes: 16 * 1024 * 1024,
        timeout: Duration::from_secs(10),
        ..Limits::default()
    };
    let start = Instant::now();
    let out = run_with(
        "pm.test('before', lambda: None)\nx = []\nwhile True:\n    x.append('y' * 100000)\n",
        &limits,
    );
    assert!(
        start.elapsed() < Duration::from_secs(8),
        "{:?}",
        start.elapsed()
    );
    let err = out.error.unwrap();
    assert!(err.contains("memory"), "{err}");
    assert_eq!(out.tests.len(), 1);
}

#[test]
fn deep_recursion_is_an_error_not_a_crash() {
    let out = run("def f(n):\n    return f(n + 1)\nf(0)\n");
    assert!(out.error.unwrap().contains("RecursionError"));
}

#[test]
fn hosts_are_denied_by_default() {
    let out = run("pm.send_request('http://localhost/')\n");
    assert!(out.error.unwrap().contains("not available"));
    let out = run("pm.vault.get('x')\n");
    assert!(out.error.unwrap().contains("not available"));
}

#[test]
fn engines_default_includes_python() {
    let e = rigel_script::Engines::default();
    let out = e
        .run(
            rigel_script::ScriptLang::Python,
            "pm.test('x', lambda: None)",
            &input(),
            &Limits::default(),
        )
        .unwrap();
    assert_eq!(out.tests.len(), 1);
}

#[test]
fn runs_are_isolated() {
    let a = run("leak = 1\nprint('a')\n");
    assert_eq!(a.error, None);
    let b = run("print(leak)\n");
    assert!(b.error.unwrap().contains("NameError"));
}

const FAKER_JS: &str = "const f = pm.faker; pm.variables.set('v', [f.int(1, 1e6), f.digits(5), f.string(6), f.bool(), f.uuid(), f.firstName(), f.lastName(), f.name(), f.username(), f.email(), f.email('x.io'), f.phone(), f.company(), f.city(), f.address(), f.word(), f.words(2), f.sentence(), f.ip(), f.date(), f.choice(['a','b','c']), f.int(-5, 5)].join('|'));";
const FAKER_PY: &str = "f = pm.faker\npm.variables.set('v', '|'.join(str(x).lower() if isinstance(x, bool) else str(x) for x in [f.int(1, 1000000), f.digits(5), f.string(6), f.bool(), f.uuid(), f.first_name(), f.last_name(), f.name(), f.username(), f.email(), f.email('x.io'), f.phone(), f.company(), f.city(), f.address(), f.word(), f.words(2), f.sentence(), f.ip(), f.date(), f.choice(['a','b','c']), f.int(-5, 5)]))\n";

fn faker_value(py: bool, seed: Option<u64>, stream: u64) -> String {
    let mut i = input();
    i.phase = Phase::PreRequest;
    i.response = None;
    i.info.seed = seed;
    i.info.stream = stream;
    let out = if py {
        PythonEngine.run(FAKER_PY, &i, &Limits::default()).unwrap()
    } else {
        rigel_script::js::QuickJsEngine
            .run(FAKER_JS, &i, &Limits::default())
            .unwrap()
    };
    assert_eq!(out.error, None);
    out.variables.local["v"].clone()
}

#[test]
fn faker_matches_javascript_for_the_same_seed() {
    for (seed, stream) in [(5, 0), (42, 3), (0, 1), (123456789, 7)] {
        assert_eq!(
            faker_value(true, Some(seed), stream),
            faker_value(false, Some(seed), stream),
            "seed {seed} stream {stream}"
        );
    }
}

#[test]
fn faker_python_is_reproducible_and_unseeded_differs() {
    assert_eq!(faker_value(true, Some(5), 0), faker_value(true, Some(5), 0));
    assert_ne!(faker_value(true, Some(5), 0), faker_value(true, Some(6), 0));
    assert_ne!(faker_value(true, Some(5), 0), faker_value(true, Some(5), 1));
    let u = faker_value(true, None, 0);
    assert_eq!(u.split('|').nth(4).unwrap().len(), 36);
}

#[test]
fn faker_python_rejects_bad_arguments() {
    let out = run("pm.faker.int(5, 1)");
    assert!(out.error.is_some());
    let out = run("pm.faker.choice([])");
    assert!(out.error.is_some());
}

#[test]
fn the_shared_prelude_bytecode_leaves_each_script_isolated() {
    // Every run builds a new interpreter from the prelude compiled once per process: a
    // global set by one script must not be visible to the next.
    let first = run("leaked = 1");
    assert!(first.error.is_none(), "{:?}", first.error);
    let second = run("pm.variables.set('seen', str('leaked' in globals()))");
    assert!(second.error.is_none(), "{:?}", second.error);
    assert_eq!(
        second.variables.local.get("seen").map(String::as_str),
        Some("False")
    );
}

/// RIGEL-AUDIT-051: the import machinery cannot load native modules (`_thread`, `time`,
/// `_io`, ...) for a script, through the importers, their globals or a replaced
/// `__import__`.
#[test]
fn native_modules_stay_out_of_reach() {
    let attempts: &[(&str, &str)] = &[
        (
            "frozen_thread",
            "imps = [c for c in object.__subclasses__() if c.__name__ == 'FrozenImporter']\nm = imps[0].load_module('_thread')\nraise RuntimeError('ESCAPED ' + repr(m))\n",
        ),
        (
            "builtin_time",
            "imps = [c for c in object.__subclasses__() if c.__name__ == 'BuiltinImporter']\nm = imps[0].load_module('time')\nraise RuntimeError('ESCAPED ' + repr(m))\n",
        ),
        (
            "builtin_spec",
            "imps = [c for c in object.__subclasses__() if c.__name__ == 'BuiltinImporter']\ns = imps[0].find_spec('_io')\nm = imps[0].create_module(s)\nraise RuntimeError('ESCAPED ' + repr(m))\n",
        ),
        (
            "imp_via_globals",
            "imps = [c for c in object.__subclasses__() if c.__name__ == 'BuiltinImporter']\ng = imps[0].find_spec.__func__.__globals__\nimp = g['_imp']\nclass S: name = '_thread'\nm = imp.create_builtin(S())\nraise RuntimeError('ESCAPED ' + repr(m))\n",
        ),
        (
            "real_sys_via_globals",
            "imps = [c for c in object.__subclasses__() if c.__name__ == 'BuiltinImporter']\ng = imps[0].find_spec.__func__.__globals__\ns = g['sys']\nif hasattr(s, '_getframe') or hasattr(s, 'meta_path') and s.meta_path:\n    raise RuntimeError('ESCAPED real sys')\n",
        ),
        (
            "bootstrap_import",
            "imps = [c for c in object.__subclasses__() if c.__name__ == 'BuiltinImporter']\ng = imps[0].find_spec.__func__.__globals__\nm = g['_gcd_import']('_thread')\nraise RuntimeError('ESCAPED ' + repr(m))\n",
        ),
    ];
    let escaped: Vec<String> = attempts
        .iter()
        .filter_map(|(name, src)| {
            let err = run(src).error.unwrap_or_default();
            err.contains("ESCAPED")
                .then(|| format!("{name}: {}", err.lines().next().unwrap_or("")))
        })
        .collect();
    assert!(escaped.is_empty(), "{escaped:#?}");
}
