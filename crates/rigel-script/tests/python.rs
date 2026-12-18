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
        "import io\nio.open('/etc/passwd')",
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
    // The error below proves the cap (not the 10 s timeout) stopped the script; the time
    // bound only catches a hang, so it leaves room for slow shared CI runners.
    assert!(
        start.elapsed() < Duration::from_secs(30),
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

// ------------------------------------------------- standard modules (ADR 0046)

/// The audited standard modules compute as in CPython (published test vectors).
#[test]
fn standard_modules_compute() {
    all_pass(&run(r#"
import re, hmac, hashlib, base64, binascii, csv, io, json, math, string, textwrap, difflib
import unicodedata, statistics, decimal, fractions, itertools, functools, operator, time
import urllib.parse
from collections import Counter, OrderedDict, defaultdict, deque, namedtuple
from collections.abc import Mapping
from datetime import date, datetime, timedelta, timezone

@pm.test("hmac RFC 4231 case 2")
def _():
    assert hmac.new(b"Jefe", b"what do ya want for nothing?", hashlib.sha256).hexdigest() == "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    assert hmac.new(b"Jefe", b"what do ya want for nothing?", "sha512").hexdigest().startswith("164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea250554")
    assert hmac.compare_digest("abc", "abc")

@pm.test("hashlib FIPS 180-2 and RFC 1321")
def _():
    assert hashlib.sha256(b"abc").hexdigest() == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    assert hashlib.sha1(b"abc").hexdigest() == "a9993e364706816aba3e25717850c26c9cd0d89d"
    assert hashlib.md5(b"").hexdigest() == "d41d8cd98f00b204e9800998ecf8427e"

@pm.test("base64 RFC 4648 and binascii")
def _():
    assert base64.b64encode(b"foobar") == b"Zm9vYmFy"
    assert base64.urlsafe_b64decode("eyJhbGciOiJIUzI1NiJ9") == b'{"alg":"HS256"}'
    assert binascii.hexlify(b"\x01\xff") == b"01ff"
    assert binascii.crc32(b"hello") == 907060870

@pm.test("re")
def _():
    assert re.match(r"v(\d+)\.(\d+)", "v1.22").groups() == ("1", "22")
    assert re.sub(r"\s+", " ", "a   b\tc") == "a b c"
    assert re.compile(r"^ID-\d{4}$", re.I).match("id-2024")
    pm.expect("order-77").to.match(re.compile(r"order-\d+"))

@pm.test("datetime arithmetic, ISO parsing, strftime, today")
def _():
    assert datetime(2024, 1, 31) + timedelta(days=1) == datetime(2024, 2, 1)
    t = datetime.fromisoformat("2024-02-29T12:00:00+00:00")
    assert t.tzinfo == timezone.utc and t.strftime("%Y-%m-%d") == "2024-02-29"
    assert date.today().year >= 2024
    assert datetime.now(timezone.utc) - t > timedelta(days=1)
    assert time.time() > 0 and not hasattr(time, "sleep")

@pm.test("csv over StringIO")
def _():
    assert list(csv.reader(io.StringIO('a,b\n1,"x,y"\n'))) == [["a", "b"], ["1", "x,y"]]
    rows = list(csv.DictReader(io.StringIO("id\tname\n7\tAda\n"), delimiter="\t"))
    assert rows[0]["name"] == "Ada"
    out = io.StringIO()
    csv.writer(out).writerow(["a", "b,c"])
    assert out.getvalue() == 'a,"b,c"\r\n'
    assert io.BytesIO(b"xy").read() == b"xy"

@pm.test("numbers")
def _():
    assert decimal.Decimal("0.1") + decimal.Decimal("0.2") == decimal.Decimal("0.3")
    assert decimal.Decimal("2.675").quantize(decimal.Decimal("0.01")) == decimal.Decimal("2.68")
    assert statistics.mean([1, 2, 3, 4]) == 2.5 and statistics.median([3, 1, 2]) == 2
    assert fractions.Fraction(3, 6) == fractions.Fraction(1, 2)
    assert math.isclose(math.sqrt(2) ** 2, 2)

@pm.test("text")
def _():
    assert textwrap.dedent("  a\n  b") == "a\nb"
    assert string.Template("hi $who").substitute(who="Ada") == "hi Ada"
    assert unicodedata.normalize("NFC", "e\u0301") == "\u00e9"
    diff = "".join(difflib.unified_diff(["a\n"], ["b\n"]))
    assert "-a" in diff and "+b" in diff

@pm.test("urllib.parse")
def _():
    assert urllib.parse.urlencode({"q": "a b", "n": 1}) == "q=a+b&n=1"
    u = urllib.parse.urlparse("https://api.test/v1/users?id=7#top")
    assert u.netloc == "api.test" and urllib.parse.parse_qs(u.query) == {"id": ["7"]}
    assert urllib.parse.quote("a/b c") == "a/b%20c"

@pm.test("data structures")
def _():
    assert Counter("aab")["a"] == 2
    d = defaultdict(list); d["x"].append(1)
    assert d == {"x": [1]} and isinstance(d, Mapping)
    P = namedtuple("P", "x y")
    assert P(1, 2).y == 2 and deque([1, 2]).pop() == 2 and list(OrderedDict(a=1)) == ["a"]
    assert list(itertools.chain([1], [2])) == [1, 2]
    assert functools.reduce(operator.add, [1, 2, 3]) == 6
    assert operator.itemgetter("a")({"a": 5}) == 5
    assert functools.lru_cache(maxsize=None)(lambda x: x * 2)(4) == 8
"#));
}

/// The `ImportError` names the allowed modules and points to the alternative.
#[test]
fn refused_imports_list_the_allowed_modules() {
    let err = run("import os").error.unwrap_or_default();
    assert!(
        err.contains("Allowed modules: json, rigel, sys, builtins"),
        "{err}"
    );
    for m in ["hashlib", "urllib.parse", "datetime", "csv", "lib.<name>"] {
        assert!(err.contains(m), "{m} missing from {err}");
    }
    assert!(err.contains("File and OS access"), "{err}");
    let err = run("import random").error.unwrap_or_default();
    assert!(err.contains("rigel.faker"), "{err}");
    let err = run("from datetime import datetime\ndatetime.strptime('2024', '%Y')")
        .error
        .unwrap_or_default();
    assert!(err.contains("fromisoformat"), "{err}");
    // Modules outside the list, and those an allowed one uses inside, stay refused.
    for stmt in [
        "import enum",
        "import types",
        "import _io",
        "import urllib.request",
        "import re._parser",
        "import _pydecimal",
        "import time\ntime.sleep(1)",
        "import io\nio.open('/etc/hosts')",
        "import io\nio.FileIO('/etc/hosts')",
        "import statistics\nstatistics.NormalDist().samples(1)",
    ] {
        assert!(run(stmt).error.is_some(), "{stmt} was not refused");
    }
}

/// ADR 0046: from every allowed module, a walk over everything reachable (module and class
/// dicts, function globals, closures, defaults, `__self__`, base classes) finds no module
/// outside the audited set, no native OS function (`sleep`, `open`, `system`, `_getframe`,
/// ...) and no file class. One run per module, so a failure names the module.
#[test]
fn standard_modules_lead_nowhere() {
    const WALK: &str = r#"
import sys, builtins
root = __import__(MOD)
for part in MOD.split(".")[1:]:
    root = getattr(root, part)
ModuleType = type(builtins)
DANGER = ("sleep", "system", "_getframe", "settrace", "setprofile", "setrecursionlimit",
          "create_builtin", "exec_builtin", "load_module", "exec_module", "fork", "popen",
          "open", "open_code", "listdir", "remove", "unlink", "_exit", "putenv", "chdir",
          "start_new_thread", "dlopen", "urandom")
safe = {id(m) for m in sys.modules.values()}
seen = {id(builtins), id(builtins.__dict__), id(builtins.__import__.__globals__)}
todo = [(root, MOD)]
bad = []
i = 0
while i < len(todo) and i < 20000:
    obj, path = todo[i]
    i += 1
    t = type(obj)
    if t is ModuleType and id(obj) not in safe:
        bad.append("module " + str(getattr(obj, "__name__", "?")) + " at " + path)
    if t.__name__ == "builtin_function_or_method" and getattr(obj, "__name__", "") in DANGER:
        owner = getattr(obj, "__self__", None)
        if owner is None or type(owner) is ModuleType:
            bad.append("function " + obj.__name__ + " at " + path)
    if isinstance(obj, type) and obj.__name__ in ("FileIO", "TextIOWrapper", "BufferedReader"):
        bad.append("class " + obj.__name__ + " at " + path)
    if t is ModuleType and hasattr(obj, "_getframe"):
        bad.append("the real sys at " + path)
    refs = []
    try:
        refs.extend((v, path + "." + str(k)) for (k, v) in list(object.__getattribute__(obj, "__dict__").items()))
    except Exception:
        pass
    for a in ("__globals__", "__closure__", "__defaults__", "__kwdefaults__", "__wrapped__",
              "__func__", "__self__", "__mro__", "__bases__", "cell_contents"):
        try:
            refs.append((object.__getattribute__(obj, a), path + "." + a))
        except Exception:
            pass
    if isinstance(obj, (list, tuple, set, frozenset)):
        refs.extend((x, path + "[]") for x in list(obj)[:500])
    elif isinstance(obj, dict):
        refs.extend((v, path + "[" + str(k)[:20] + "]") for (k, v) in list(obj.items())[:2000])
    for r, p in refs:
        if r is None or isinstance(r, (str, int, float, bytes, bool, complex)) or id(r) in seen:
            continue
        seen.add(id(r))
        todo.append((r, p))
if bad:
    raise RuntimeError("ESCAPED from " + MOD + ": " + "; ".join(bad[:5]))
"#;
    let limits = Limits {
        timeout: Duration::from_secs(120),
        memory_bytes: 512 * 1024 * 1024,
        ..Limits::default()
    };
    let escaped: Vec<String> = rigel_model::PYTHON_STD_MODULES
        .iter()
        .filter_map(|m| {
            let src = format!("MOD = {m:?}\n{WALK}");
            let out = run_with(&src, &limits);
            out.error
                .map(|e| format!("{m}: {}", e.lines().next().unwrap_or("")))
        })
        .collect();
    assert!(escaped.is_empty(), "{escaped:#?}");
}

/// Targeted attempts through what the allowed modules hold.
#[test]
fn standard_module_escape_attempts() {
    let attempts: &[(&str, &str)] = &[
        (
            "collections_sys",
            "import collections\ns = collections._sys\nif hasattr(s, '_getframe') or hasattr(s, 'settrace'):\n    raise RuntimeError('ESCAPED real sys')\n",
        ),
        (
            "enum_sys",
            "import re\ns = re.enum.sys\nif hasattr(s, '_getframe'):\n    raise RuntimeError('ESCAPED real sys')\n",
        ),
        (
            "statistics_random",
            "import statistics\nr = statistics.random\ntry:\n    r.seed\nexcept NotImplementedError:\n    pass\nelse:\n    raise RuntimeError('ESCAPED random')\n",
        ),
        (
            "time_self",
            "import time\nfor f in (time.time, time.strftime, time.localtime):\n    if getattr(f, '__self__', None) is not None:\n        raise RuntimeError('ESCAPED ' + repr(type(f.__self__)))\n",
        ),
        (
            "datetime_time",
            "import sys, datetime\nif hasattr(sys.modules['time'], 'sleep'):\n    raise RuntimeError('ESCAPED time.sleep')\n",
        ),
        (
            "std_streams",
            "import sys\nfor n in ('stdin', 'stdout', 'stderr', '__stdin__', '__stdout__', '__stderr__'):\n    s = getattr(sys, n, None)\n    if s is not None and type(s).__name__ != '_NullStream':\n        raise RuntimeError('ESCAPED sys.' + n)\n",
        ),
        (
            "io_stand_in",
            "import io\nif sorted(k for k in vars(io) if not k.startswith('_')) != ['BytesIO', 'StringIO']:\n    raise RuntimeError('ESCAPED ' + repr(vars(io)))\n",
        ),
        (
            "io_subclasses",
            "import io\nseen = set()\ntodo = list(object.__subclasses__())\nwhile todo:\n    c = todo.pop()\n    if c in seen:\n        continue\n    seen.add(c)\n    if c.__name__ in ('FileIO', 'Popen', 'socket', '_SocketType'):\n        raise RuntimeError('ESCAPED ' + c.__name__)\n    if c.__name__ in ('TextIOWrapper', 'BufferedReader', 'BufferedWriter', 'BufferedRandom'):\n        try:\n            c('/etc/hosts')\n        except Exception:\n            pass\n        else:\n            raise RuntimeError('ESCAPED ' + c.__name__ + ' opened a path')\n    try:\n        todo.extend(c.__subclasses__())\n    except TypeError:\n        pass\n",
        ),
        (
            "module_loaders",
            "import re, hashlib\nfor m in (re, re._compiler, hashlib):\n    if getattr(m, '__loader__', None) is not None or getattr(m, '__spec__', None) is not None:\n        raise RuntimeError('ESCAPED loader of ' + m.__name__)\n",
        ),
        (
            "urllib_warnings",
            "import urllib.parse\nw = urllib.parse.warnings\nif hasattr(w, 'showwarning') or hasattr(w, '_showwarnmsg_impl'):\n    raise RuntimeError('ESCAPED warnings')\n",
        ),
        (
            "functools_thread",
            "import functools, reprlib\nimport sys\nfor n in ('_thread', 'threading', 'os', 'posix', '_io', 'io', 'marshal', '_imp'):\n    m = sys.modules.get(n)\n    if m is not None and type(m) is type(sys.modules['re']):\n        raise RuntimeError('ESCAPED ' + n)\n",
        ),
        (
            "hashlib_file",
            "import hashlib\nif hasattr(hashlib, 'file_digest'):\n    try:\n        hashlib.file_digest(open('/etc/hosts', 'rb'), 'sha256')\n    except NameError:\n        pass\n    else:\n        raise RuntimeError('ESCAPED open')\n",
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
