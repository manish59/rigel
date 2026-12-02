// Code-first test harness for `rigel test`. Evaluated as a prefix of the
// user's test file inside the normal script sandbox: it defines the globals
// (`test`, `describe`, `expect`, hooks, `rigel`), the file body follows, and
// the driver started by the suffix runs the collected tests one at a time.
// Every result is recorded through `pm.test`, so reporters see ordinary tests.
const __rigelOpts = globalThis.__RIGEL_TEST_OPTS || {};
delete globalThis.__RIGEL_TEST_OPTS;
const __rigelHarness = (function () {
  "use strict";
  const chai = require("chai");
  const api = pm.__rigel;
  const NAME_SEP = " > ";

  // ------------------------------------------------------------- formatting
  function fmt(v) {
    if (v === undefined) return "undefined";
    if (typeof v === "function") return "[Function]";
    if (typeof v === "string") return JSON.stringify(v);
    try {
      const s = JSON.stringify(v);
      return s === undefined ? String(v) : s.length > 200 ? s.slice(0, 200) + "..." : s;
    } catch (e) {
      return String(v);
    }
  }
  function deepEq(a, b) {
    try { chai.expect(a).to.deep.equal(b); return true; } catch (e) { return false; }
  }
  function getPath(obj, path) {
    const parts = Array.isArray(path) ? path : String(path).replace(/\[(\d+)\]/g, ".$1").split(".").filter((p) => p !== "");
    let cur = obj;
    for (const p of parts) {
      if (cur === null || cur === undefined || !(p in Object(cur))) return { found: false };
      cur = cur[p];
    }
    return { found: true, value: cur };
  }
  function subset(actual, expected) {
    if (expected === null || typeof expected !== "object") return deepEq(actual, expected);
    if (actual === null || typeof actual !== "object") return false;
    if (Array.isArray(expected)) {
      return Array.isArray(actual) && actual.length === expected.length && expected.every((e, i) => subset(actual[i], e));
    }
    return Object.keys(expected).every((k) => k in actual && subset(actual[k], expected[k]));
  }

  // ----------------------------------------------------------------- expect
  function matchers(actual, neg) {
    const check = (pass, pos, negMsg) => {
      if (neg ? pass : !pass) throw new Error(neg ? negMsg : pos);
    };
    const a = fmt(actual);
    const m = {
      toBe: (e) => check(Object.is(actual, e), `expected ${a} to be ${fmt(e)}`, `expected ${a} not to be ${fmt(e)}`),
      toEqual: (e) => check(deepEq(actual, e), `expected ${a} to equal ${fmt(e)}`, `expected ${a} not to equal ${fmt(e)}`),
      toStrictEqual: (e) => check(deepEq(actual, e), `expected ${a} to strictly equal ${fmt(e)}`, `expected ${a} not to strictly equal ${fmt(e)}`),
      toBeTruthy: () => check(!!actual, `expected ${a} to be truthy`, `expected ${a} not to be truthy`),
      toBeFalsy: () => check(!actual, `expected ${a} to be falsy`, `expected ${a} not to be falsy`),
      toBeNull: () => check(actual === null, `expected ${a} to be null`, `expected ${a} not to be null`),
      toBeUndefined: () => check(actual === undefined, `expected ${a} to be undefined`, `expected ${a} not to be undefined`),
      toBeDefined: () => check(actual !== undefined, `expected ${a} to be defined`, `expected ${a} not to be defined`),
      toBeNaN: () => check(Number.isNaN(actual), `expected ${a} to be NaN`, `expected ${a} not to be NaN`),
      toBeGreaterThan: (e) => check(actual > e, `expected ${a} to be greater than ${fmt(e)}`, `expected ${a} not to be greater than ${fmt(e)}`),
      toBeGreaterThanOrEqual: (e) => check(actual >= e, `expected ${a} to be at least ${fmt(e)}`, `expected ${a} to be below ${fmt(e)}`),
      toBeLessThan: (e) => check(actual < e, `expected ${a} to be less than ${fmt(e)}`, `expected ${a} not to be less than ${fmt(e)}`),
      toBeLessThanOrEqual: (e) => check(actual <= e, `expected ${a} to be at most ${fmt(e)}`, `expected ${a} to be above ${fmt(e)}`),
      toBeCloseTo: (e, digits) => check(Math.abs(actual - e) < Math.pow(10, -(digits === undefined ? 2 : digits)) / 2, `expected ${a} to be close to ${fmt(e)}`, `expected ${a} not to be close to ${fmt(e)}`),
      toContain: (e) => check(
        typeof actual === "string" ? actual.includes(e) : actual != null && typeof actual.includes === "function" && actual.includes(e),
        `expected ${a} to contain ${fmt(e)}`, `expected ${a} not to contain ${fmt(e)}`),
      toContainEqual: (e) => check(Array.isArray(actual) && actual.some((x) => deepEq(x, e)), `expected ${a} to contain an item equal to ${fmt(e)}`, `expected ${a} not to contain an item equal to ${fmt(e)}`),
      toHaveLength: (n) => check(actual != null && actual.length === n, `expected ${a} to have length ${n}`, `expected ${a} not to have length ${n}`),
      toHaveProperty: (path, ...rest) => {
        const hit = getPath(actual, path);
        const ok = hit.found && (rest.length === 0 || deepEq(hit.value, rest[0]));
        const tail = rest.length ? " equal to " + fmt(rest[0]) : "";
        check(ok, `expected ${a} to have property ${fmt(path)}${tail}`, `expected ${a} not to have property ${fmt(path)}${tail}`);
      },
      toMatch: (re) => check(typeof actual === "string" && (re instanceof RegExp ? re.test(actual) : actual.includes(String(re))), `expected ${a} to match ${String(re)}`, `expected ${a} not to match ${String(re)}`),
      toMatchObject: (e) => check(subset(actual, e), `expected ${a} to match object ${fmt(e)}`, `expected ${a} not to match object ${fmt(e)}`),
      toBeInstanceOf: (C) => check(actual instanceof C, `expected ${a} to be an instance of ${C && C.name}`, `expected ${a} not to be an instance of ${C && C.name}`),
      toThrow: (e) => {
        let thrown, did = false;
        try { actual(); } catch (err) { did = true; thrown = err; }
        const msg = thrown && thrown.message !== undefined ? thrown.message : String(thrown);
        let ok = did;
        if (did && e !== undefined) ok = e instanceof RegExp ? e.test(msg) : typeof e === "string" ? msg.includes(e) : typeof e === "function" ? thrown instanceof e : true;
        check(ok, did ? `expected the thrown error ${fmt(msg)} to match ${String(e)}` : "expected the function to throw", `expected the function not to throw${did ? " (threw " + fmt(msg) + ")" : ""}`);
      },
      toHaveStatus: (n) => check(!!actual && actual.status === n, `expected status ${fmt(actual && actual.status)} to be ${n}`, `expected status not to be ${n}`),
      toBeOneOf: (list) => check(list.some((x) => Object.is(x, actual)), `expected ${a} to be one of ${fmt(list)}`, `expected ${a} not to be one of ${fmt(list)}`),
    };
    if (!neg) Object.defineProperty(m, "not", { get: () => matchers(actual, true) });
    return m;
  }
  function expect(actual) { return matchers(actual, false); }

  // ------------------------------------------------------------ the suite tree
  function makeSuite(name, parent) {
    return { name, parent, items: [], beforeAll: [], afterAll: [], beforeEach: [], afterEach: [], skip: false, only: false };
  }
  const root = makeSuite("", null);
  let current = root;
  let anyOnly = false;

  function addTest(name, fn, mode) {
    if (mode === "only") anyOnly = true;
    current.items.push({ kind: "test", name: String(name), fn, skip: mode === "skip" || mode === "todo", only: mode === "only" });
  }
  function format(name, args) {
    let i = 0;
    return String(name).replace(/%[sdifjo%]/g, (m) => (m === "%%" ? "%" : i < args.length ? (m === "%j" || m === "%o" ? fmt(args[i++]) : String(args[i++])) : m));
  }
  function define(mode) {
    const f = (name, fn) => addTest(name, fn, mode);
    f.each = (table) => (name, fn) => {
      for (const row of table) {
        const args = Array.isArray(row) ? row : [row];
        addTest(format(name, args), () => fn(...args), mode);
      }
    };
    return f;
  }
  const test = define("run");
  test.skip = define("skip");
  test.only = define("only");
  test.todo = (name) => addTest(name, null, "todo");
  function defineSuite(mode) {
    return (name, fn) => {
      const s = makeSuite(String(name), current);
      s.skip = mode === "skip";
      s.only = mode === "only";
      if (s.only) anyOnly = true;
      current.items.push({ kind: "suite", suite: s });
      const prev = current;
      current = s;
      try { fn(); } finally { current = prev; }
    };
  }
  const describe = defineSuite("run");
  describe.skip = defineSuite("skip");
  describe.only = defineSuite("only");

  // ------------------------------------------------------------------ driver
  const grep = (() => {
    if (!__rigelOpts.grep) return null;
    try { return new RegExp(__rigelOpts.grep, "i"); } catch (e) { return { test: (s) => s.toLowerCase().includes(String(__rigelOpts.grep).toLowerCase()) }; }
  })();
  function hasOnly(s) {
    return s.only || s.items.some((i) => (i.kind === "test" ? i.only : hasOnly(i.suite)));
  }
  function record(name, err) {
    if (err) {
      const msg = err && err.message !== undefined ? err.message : String(err);
      pm.test(name, () => { throw new Error(msg); });
    } else {
      pm.test(name, () => {});
    }
  }
  async function runAll(fns) {
    for (const f of fns) await f();
  }
  // Hooks of `s` and its ancestors, outermost first.
  function chain(s, key) {
    const list = [];
    for (let p = s; p; p = p.parent) list.unshift(p);
    const out = [];
    for (const p of list) out.push(...p[key]);
    return out;
  }

  async function runSuite(s, prefix, skipAll, onlyOk) {
    const path = s === root ? prefix : prefix.concat([s.name]);
    const skip = skipAll || s.skip;
    const only = onlyOk || s.only;
    if (anyOnly && !only && !hasOnly(s)) return;
    let setupError = null;
    if (!skip && s.items.length > 0) {
      try { await runAll(s.beforeAll); } catch (e) { setupError = e; record(path.concat(["beforeAll"]).join(NAME_SEP), e); }
    }
    for (const item of s.items) {
      if (item.kind === "suite") {
        await runSuite(item.suite, path, skip || !!setupError, only);
        continue;
      }
      if (anyOnly && !only && !item.only) continue;
      const full = path.concat([item.name]).join(NAME_SEP);
      if (grep && !grep.test(full)) continue;
      if (skip || item.skip || !item.fn) { pm.test.skip(full); continue; }
      if (setupError) { record(full, new Error("skipped: beforeAll failed")); continue; }
      let err = null;
      try {
        await runAll(chain(s, "beforeEach"));
        await item.fn();
      } catch (e) { err = e; }
      try { await runAll(chain(s, "afterEach").reverse()); } catch (e) { if (!err) err = e; }
      record(full, err);
    }
    if (!skip && s.items.length > 0) {
      try { await runAll(s.afterAll); } catch (e) { record(path.concat(["afterAll"]).join(NAME_SEP), e); }
    }
  }

  // ------------------------------------------------------------ rigel.* API
  function wrap(raw) {
    const headers = {};
    for (const h of raw.headers || []) {
      const k = h.key.toLowerCase();
      headers[k] = k in headers ? headers[k] + ", " + h.value : h.value;
    }
    let parsed, tried = false;
    const res = {
      status: raw.status,
      statusText: raw.status_text,
      ok: raw.status >= 200 && raw.status < 300,
      headers: headers,
      headerList: raw.headers || [],
      body: raw.body,
      text: raw.body,
      time: raw.time_ms,
      size: raw.size,
      url: raw.final_url,
      tests: raw.tests || [],
      header: (n) => headers[String(n).toLowerCase()],
    };
    Object.defineProperty(res, "json", {
      enumerable: true,
      get() {
        if (!tried) { tried = true; try { parsed = JSON.parse(raw.body); } catch (e) { parsed = undefined; } }
        return parsed;
      },
    });
    return res;
  }
  function prep(o) {
    o = Object.assign({}, o || {});
    if (o.json !== undefined) o.json = JSON.stringify(o.json);
    if (o.body !== undefined && typeof o.body !== "string") { o.json = JSON.stringify(o.body); delete o.body; }
    return o;
  }
  const rigel = {
    send: (path, o) => wrap(api("send", Object.assign({}, prep(o), { path: String(path) }))),
    request: (o) => {
      if (typeof o === "string") o = { url: o };
      return wrap(api("request", Object.assign({ method: "GET" }, prep(o))));
    },
    setVar: (k, v) => { api("set_var", { key: String(k), value: v === undefined || v === null ? "" : String(v) }); },
    getVar: (k) => api("get_var", { key: String(k) }),
  };

  const g = globalThis;
  Object.assign(g, {
    test, it: test, describe, expect, rigel,
    beforeAll: (f) => { current.beforeAll.push(f); },
    afterAll: (f) => { current.afterAll.push(f); },
    beforeEach: (f) => { current.beforeEach.push(f); },
    afterEach: (f) => { current.afterEach.push(f); },
    xtest: test.skip, xit: test.skip, xdescribe: describe.skip, context: describe,
  });

  return {
    loadFailed: (e) => record("load " + (__rigelOpts.file || "file"), e),
    start: () => runSuite(root, [], false, false).catch((e) => record("harness", e)),
  };
})();
