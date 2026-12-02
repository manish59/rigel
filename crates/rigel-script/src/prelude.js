// Rigel JavaScript prelude: a Postman-compatible `pm` API built on the
// language-neutral JSON contract (`__rigel_input` in, `__rigel_finish()` out).
// A future Python engine implements the same contract with its own wrapper.
(function () {
  "use strict";
  const input = JSON.parse(globalThis.__rigel_input);
  delete globalThis.__rigel_input;

  const state = {
    vars: input.variables,
    request: input.request,
    tests: [],
    console: [],
    skip: false,
    next: undefined,
  };

  // ---------------------------------------------------------------- helpers
  function toStr(v) {
    if (v === undefined || v === null) return "";
    if (typeof v === "string") return v;
    if (typeof v === "object") return JSON.stringify(v);
    return String(v);
  }

  function inspect(v) {
    if (typeof v === "string") return JSON.stringify(v);
    if (v === undefined) return "undefined";
    if (typeof v === "function") return "[Function]";
    if (typeof v === "number" && isNaN(v)) return "NaN";
    try {
      const s = JSON.stringify(v);
      return s === undefined ? String(v) : s.length > 200 ? s.slice(0, 200) + "…" : s;
    } catch (_) {
      return String(v);
    }
  }

  function typeOf(v) {
    if (v === null) return "null";
    if (Array.isArray(v)) return "array";
    if (v instanceof RegExp) return "regexp";
    if (v instanceof Date) return "date";
    return typeof v;
  }

  function deepEqual(a, b) {
    if (a === b) return true;
    if (typeof a === "number" && typeof b === "number") return isNaN(a) && isNaN(b);
    if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
    if (Array.isArray(a) !== Array.isArray(b)) return false;
    const ka = Object.keys(a), kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (const k of ka) {
      if (!Object.prototype.hasOwnProperty.call(b, k) || !deepEqual(a[k], b[k])) return false;
    }
    return true;
  }

  const VAR_RE = /\{\{([^{}]+)\}\}/g;

  // Precedence, highest first: local > data > environment > collection > globals.
  function resolveVar(key) {
    for (const scope of ["local", "data", "environment", "collection", "globals"]) {
      const s = state.vars[scope];
      if (Object.prototype.hasOwnProperty.call(s, key)) return s[key];
    }
    return undefined;
  }

  function replaceIn(text) {
    return String(text).replace(VAR_RE, (m, k) => {
      const v = resolveVar(k.trim());
      return v === undefined ? m : v;
    });
  }

  // ------------------------------------------------------------- variables
  function scope(name) {
    return {
      get: (k) => state.vars[name][k],
      set: (k, v) => { state.vars[name][k] = toStr(v); },
      unset: (k) => { delete state.vars[name][k]; },
      has: (k) => Object.prototype.hasOwnProperty.call(state.vars[name], k),
      clear: () => { state.vars[name] = {}; },
      toObject: () => Object.assign({}, state.vars[name]),
      replaceIn: replaceIn,
    };
  }

  // ---------------------------------------------------------------- headers
  function headerList(arr, readonly) {
    const find = (k) => arr.find((h) => h.key.toLowerCase() === String(k).toLowerCase());
    const api = {
      get: (k) => { const h = find(k); return h ? h.value : undefined; },
      has: (k, v) => { const h = find(k); return !!h && (v === undefined || h.value === String(v)); },
      toObject: () => { const o = {}; for (const h of arr) o[h.key] = h.value; return o; },
      all: () => arr.map((h) => ({ key: h.key, value: h.value })),
      each: (fn) => arr.forEach((h) => fn({ key: h.key, value: h.value })),
      count: () => arr.length,
    };
    if (!readonly) {
      api.add = (h) => { arr.push({ key: String(h.key), value: toStr(h.value) }); };
      api.upsert = (h) => {
        const e = find(h.key);
        if (e) e.value = toStr(h.value);
        else arr.push({ key: String(h.key), value: toStr(h.value) });
      };
      api.remove = (k) => {
        for (let i = arr.length - 1; i >= 0; i--) {
          if (arr[i].key.toLowerCase() === String(k).toLowerCase()) arr.splice(i, 1);
        }
      };
    }
    return api;
  }

  // -------------------------------------------------------------- assertions
  class AssertionError extends Error {
    constructor(message) {
      super(message);
      this.name = "AssertionError";
    }
  }

  const CHAINS = ["to", "be", "been", "is", "that", "which", "and", "has", "have", "with", "at", "of", "same", "but", "does", "still"];

  function Assertion(obj, flags) {
    this._obj = obj;
    this._neg = false;
    this._deep = false;
    this._any = false;
    if (flags) Object.assign(this, flags);
  }

  for (const c of CHAINS) {
    Object.defineProperty(Assertion.prototype, c, { get() { return this; } });
  }
  Object.defineProperty(Assertion.prototype, "not", { get() { this._neg = !this._neg; return this; } });
  Object.defineProperty(Assertion.prototype, "deep", { get() { this._deep = true; return this; } });
  Object.defineProperty(Assertion.prototype, "any", { get() { this._any = true; return this; } });
  Object.defineProperty(Assertion.prototype, "all", { get() { this._any = false; return this; } });

  Assertion.prototype._assert = function (cond, msg, negMsg) {
    const pass = this._neg ? !cond : !!cond;
    if (!pass) throw new AssertionError(this._neg ? negMsg : msg);
    return this;
  };

  const P = Assertion.prototype;
  function e(v) { return inspect(v); }

  function equal(v) {
    const o = this._obj;
    const ok = this._deep ? deepEqual(o, v) : o === v;
    return this._assert(ok, `expected ${e(o)} to ${this._deep ? "deeply " : ""}equal ${e(v)}`,
      `expected ${e(o)} to not ${this._deep ? "deeply " : ""}equal ${e(v)}`);
  }
  P.equal = P.equals = P.eq = equal;
  P.eql = P.eqls = function (v) {
    return this._assert(deepEqual(this._obj, v), `expected ${e(this._obj)} to deeply equal ${e(v)}`,
      `expected ${e(this._obj)} to not deeply equal ${e(v)}`);
  };

  function above(n) { return this._assert(this._obj > n, `expected ${e(this._obj)} to be above ${e(n)}`, `expected ${e(this._obj)} to be at most ${e(n)}`); }
  function below(n) { return this._assert(this._obj < n, `expected ${e(this._obj)} to be below ${e(n)}`, `expected ${e(this._obj)} to be at least ${e(n)}`); }
  function least(n) { return this._assert(this._obj >= n, `expected ${e(this._obj)} to be at least ${e(n)}`, `expected ${e(this._obj)} to be below ${e(n)}`); }
  function most(n) { return this._assert(this._obj <= n, `expected ${e(this._obj)} to be at most ${e(n)}`, `expected ${e(this._obj)} to be above ${e(n)}`); }
  P.above = P.gt = P.greaterThan = above;
  P.below = P.lt = P.lessThan = below;
  P.least = P.gte = P.greaterThanOrEqual = least;
  P.most = P.lte = P.lessThanOrEqual = most;
  P.within = function (a, b) {
    const o = this._obj;
    return this._assert(o >= a && o <= b, `expected ${e(o)} to be within ${a}..${b}`, `expected ${e(o)} to not be within ${a}..${b}`);
  };
  P.closeTo = P.approximately = function (v, delta) {
    const o = this._obj;
    return this._assert(Math.abs(o - v) <= delta, `expected ${e(o)} to be close to ${v} ±${delta}`, `expected ${e(o)} to not be close to ${v} ±${delta}`);
  };

  P.a = P.an = function (type) {
    const t = typeOf(this._obj);
    const want = String(type).toLowerCase();
    return this._assert(t === want, `expected ${e(this._obj)} to be a ${want} but got ${t}`, `expected ${e(this._obj)} to not be a ${want}`);
  };

  function include(v) {
    const o = this._obj;
    let ok;
    if (typeof o === "string") ok = o.includes(v);
    else if (Array.isArray(o)) ok = o.some((x) => (typeof v === "object" ? deepEqual(x, v) : x === v));
    else if (o && typeof o === "object" && v && typeof v === "object") ok = Object.keys(v).every((k) => deepEqual(o[k], v[k]));
    else ok = false;
    return this._assert(ok, `expected ${e(o)} to include ${e(v)}`, `expected ${e(o)} to not include ${e(v)}`);
  }
  P.include = P.includes = P.contain = P.contains = include;

  P.property = function (name, value) {
    const o = this._obj;
    const has = o !== null && o !== undefined && name in Object(o);
    if (arguments.length > 1) {
      const ok = has && (this._deep ? deepEqual(o[name], value) : o[name] === value);
      this._assert(ok, `expected ${e(o)} to have property ${e(name)} of ${e(value)}`, `expected ${e(o)} to not have property ${e(name)} of ${e(value)}`);
    } else {
      this._assert(has, `expected ${e(o)} to have property ${e(name)}`, `expected ${e(o)} to not have property ${e(name)}`);
    }
    if (!this._neg && has) return new Assertion(o[name]);
    return this;
  };
  P.ownProperty = P.haveOwnProperty = function (name) {
    const o = this._obj;
    const has = o !== null && o !== undefined && Object.prototype.hasOwnProperty.call(o, name);
    return this._assert(has, `expected ${e(o)} to have own property ${e(name)}`, `expected ${e(o)} to not have own property ${e(name)}`);
  };

  P.lengthOf = function (n) {
    const len = this._obj == null ? undefined : this._obj.length;
    return this._assert(len === n, `expected ${e(this._obj)} to have length ${n} but got ${len}`, `expected ${e(this._obj)} to not have length ${n}`);
  };

  P.match = P.matches = function (re) {
    return this._assert(re.test(String(this._obj)), `expected ${e(this._obj)} to match ${re}`, `expected ${e(this._obj)} not to match ${re}`);
  };
  P.string = function (s) {
    return this._assert(String(this._obj).includes(s), `expected ${e(this._obj)} to contain ${e(s)}`, `expected ${e(this._obj)} to not contain ${e(s)}`);
  };

  P.keys = P.key = function () {
    let want = arguments.length === 1 && Array.isArray(arguments[0]) ? arguments[0] : Array.from(arguments);
    if (arguments.length === 1 && arguments[0] && typeof arguments[0] === "object" && !Array.isArray(arguments[0])) want = Object.keys(arguments[0]);
    const have = Object.keys(Object(this._obj));
    const ok = this._any
      ? want.some((k) => have.includes(k))
      : want.length === have.length && want.every((k) => have.includes(k));
    return this._assert(ok, `expected ${e(this._obj)} to have ${this._any ? "any of" : "keys"} ${e(want)}`, `expected ${e(this._obj)} to not have keys ${e(want)}`);
  };

  P.oneOf = function (list) {
    return this._assert(list.some((x) => deepEqual(x, this._obj)), `expected ${e(this._obj)} to be one of ${e(list)}`, `expected ${e(this._obj)} to not be one of ${e(list)}`);
  };

  P.members = function (list) {
    const o = this._obj;
    const ok = Array.isArray(o) && o.length === list.length && list.every((x) => o.some((y) => deepEqual(x, y)));
    return this._assert(ok, `expected ${e(o)} to have the same members as ${e(list)}`, `expected ${e(o)} to not have the same members as ${e(list)}`);
  };

  P.satisfy = P.satisfies = function (fn) {
    return this._assert(fn(this._obj), `expected ${e(this._obj)} to satisfy ${fn}`, `expected ${e(this._obj)} to not satisfy ${fn}`);
  };

  P.instanceOf = P.instanceof = function (ctor) {
    return this._assert(this._obj instanceof ctor, `expected ${e(this._obj)} to be an instance of ${ctor.name}`, `expected ${e(this._obj)} to not be an instance of ${ctor.name}`);
  };

  P.throw = P.throws = P.Throw = function (match) {
    let threw = false, err;
    try { this._obj(); } catch (x) { threw = true; err = x; }
    let ok = threw;
    if (threw && match !== undefined) {
      const msg = err && err.message !== undefined ? err.message : String(err);
      ok = match instanceof RegExp ? match.test(msg) : typeof match === "string" ? msg.includes(match) : err instanceof match;
    }
    return this._assert(ok, `expected function to throw${match ? " " + match : ""}`, `expected function to not throw`);
  };

  const PROPS = {
    ok: [(o) => !!o, "truthy"],
    true: [(o) => o === true, "true"],
    false: [(o) => o === false, "false"],
    null: [(o) => o === null, "null"],
    undefined: [(o) => o === undefined, "undefined"],
    NaN: [(o) => typeof o === "number" && isNaN(o), "NaN"],
    exist: [(o) => o !== null && o !== undefined, "exist"],
    empty: [(o) => {
      if (typeof o === "string" || Array.isArray(o)) return o.length === 0;
      if (o && typeof o === "object") return Object.keys(o).length === 0;
      return false;
    }, "empty"],
  };
  for (const [name, [check, word]] of Object.entries(PROPS)) {
    Object.defineProperty(P, name, {
      get() {
        return this._assert(check(this._obj), `expected ${e(this._obj)} to ${name === "exist" ? "" : "be "}${word}`,
          `expected ${e(this._obj)} to not ${name === "exist" ? "" : "be "}${word}`);
      },
    });
  }

  function expect(v, message) {
    const a = new Assertion(v);
    if (message) {
      const orig = a._assert;
      a._assert = function (cond, msg, negMsg) {
        try { return orig.call(this, cond, msg, negMsg); }
        catch (err) { throw new AssertionError(message + ": " + err.message); }
      };
    }
    return a;
  }

  // ---------------------------------------------------------------- response
  function makeResponse(r) {
    if (!r) return undefined;
    let parsed;
    const status = (c, word) => ({ get() { const res = this; void res; return assertStatus(c, word); } });
    function assertStatus(test, word) {
      if (!test(r.code)) throw new AssertionError(`expected response to be ${word} but got ${r.code} ${r.status}`);
      return true;
    }
    const be = {};
    Object.defineProperties(be, {
      ok: status((c) => c === 200, "200 OK"),
      success: status((c) => c >= 200 && c < 300, "2xx"),
      info: status((c) => c >= 100 && c < 200, "1xx"),
      redirection: status((c) => c >= 300 && c < 400, "3xx"),
      clientError: status((c) => c >= 400 && c < 500, "4xx"),
      serverError: status((c) => c >= 500, "5xx"),
      error: status((c) => c >= 400, "4xx or 5xx"),
      notFound: status((c) => c === 404, "404"),
      unauthorized: status((c) => c === 401, "401"),
      forbidden: status((c) => c === 403, "403"),
      badRequest: status((c) => c === 400, "400"),
      accepted: status((c) => c === 202, "202"),
      created: status((c) => c === 201, "201"),
      withBody: { get() { if (!r.body) throw new AssertionError("expected response to have a body"); return true; } },
      json: { get() { try { JSON.parse(r.body); } catch (_) { throw new AssertionError("expected response body to be valid JSON"); } return true; } },
    });
    const res = {
      code: r.code,
      status: r.status,
      responseTime: r.response_time_ms,
      responseSize: r.size,
      headers: headerList(r.headers, true),
      text: () => r.body,
      json: () => {
        if (parsed === undefined) parsed = JSON.parse(r.body);
        return parsed;
      },
      to: {
        have: {
          status: (s) => {
            const ok = typeof s === "number" ? r.code === s : r.status === s;
            if (!ok) throw new AssertionError(`expected response to have status ${inspect(s)} but got ${r.code} ${r.status}`);
            return true;
          },
          header: (k, v) => {
            const h = headerList(r.headers, true);
            if (!h.has(k)) throw new AssertionError(`expected response to have header ${inspect(k)}`);
            if (v !== undefined && h.get(k) !== String(v)) throw new AssertionError(`expected header ${inspect(k)} to be ${inspect(v)} but got ${inspect(h.get(k))}`);
            return true;
          },
          body: (b) => {
            const ok = b === undefined ? !!r.body : b instanceof RegExp ? b.test(r.body) : r.body === String(b);
            if (!ok) throw new AssertionError(`expected response body to ${b === undefined ? "exist" : "match " + inspect(b)}`);
            return true;
          },
          jsonBody: (path, value) => {
            let body;
            try { body = JSON.parse(r.body); } catch (_) { throw new AssertionError("expected response body to be valid JSON"); }
            if (path === undefined) return true;
            if (typeof path === "object") {
              if (!deepEqual(body, path)) throw new AssertionError(`expected JSON body to deeply equal ${inspect(path)}`);
              return true;
            }
            let cur = body;
            for (const part of String(path).split(".")) {
              if (cur === null || typeof cur !== "object" || !(part in cur)) throw new AssertionError(`expected JSON body to have path ${inspect(path)}`);
              cur = cur[part];
            }
            if (value !== undefined && !deepEqual(cur, value)) throw new AssertionError(`expected JSON path ${inspect(path)} to be ${inspect(value)} but got ${inspect(cur)}`);
            return true;
          },
          responseTime: { below: (ms) => { if (!(r.response_time_ms < ms)) throw new AssertionError(`expected response time ${r.response_time_ms}ms to be below ${ms}ms`); return true; } },
        },
        be: be,
      },
    };
    res.to.be.have = res.to.have;
    return res;
  }

  // ----------------------------------------------------------------- request
  const req = state.request;
  const request = {
    get method() { return req.method; },
    set method(m) { req.method = String(m).toUpperCase(); },
    get url() {
      return {
        toString: () => req.url,
        update: (u) => { req.url = String(u); },
        getHost: () => { const m = /^[a-z]+:\/\/([^/:?#]+)/i.exec(req.url); return m ? m[1] : ""; },
        getPath: () => { const m = /^[a-z]+:\/\/[^/?#]*([^?#]*)/i.exec(req.url); return m && m[1] ? m[1] : "/"; },
      };
    },
    set url(u) { req.url = String(u); },
    headers: headerList(req.headers, false),
    get body() {
      return { mode: "raw", raw: req.body, toString: () => req.body || "", update: (b) => { req.body = toStr(b); } };
    },
    addHeader: (h) => { req.headers.push({ key: String(h.key), value: toStr(h.value) }); },
    removeHeader: (k) => { request.headers.remove(k); },
  };

  // --------------------------------------------------------------------- pm
  function test(name, fn) {
    try {
      const out = fn();
      if (out && typeof out.then === "function") {
        state.tests.push({ name: String(name), status: "passed", pending: true });
        const idx = state.tests.length - 1;
        out.then(
          () => { delete state.tests[idx].pending; },
          (err) => { state.tests[idx] = { name: String(name), status: "failed", error: err && err.message ? err.message : String(err) }; }
        );
      } else {
        state.tests.push({ name: String(name), status: "passed" });
      }
    } catch (err) {
      state.tests.push({ name: String(name), status: "failed", error: err && err.message !== undefined ? err.message : String(err) });
    }
  }
  test.skip = (name) => { state.tests.push({ name: String(name), status: "skipped" }); };

  const variables = scope("local");
  variables.get = (k) => resolveVar(k);
  variables.has = (k) => resolveVar(k) !== undefined;
  variables.toObject = () => Object.assign({}, state.vars.globals, state.vars.collection, state.vars.environment, state.vars.data, state.vars.local);

  function setNext(name) { state.next = name === null || name === undefined ? null : String(name); }

  const pm = {
    environment: Object.assign(scope("environment"), { name: input.info.environment_name || "" }),
    globals: scope("globals"),
    collectionVariables: scope("collection"),
    variables: variables,
    iterationData: Object.assign(scope("data"), { set: undefined, unset: undefined, clear: undefined }),
    request: request,
    response: makeResponse(input.response),
    info: {
      eventName: input.phase === "pre_request" ? "prerequest" : "test",
      requestName: input.info.request_name,
      requestId: input.info.request_path,
      iteration: input.info.iteration,
      iterationCount: input.info.iteration_count,
    },
    test: test,
    expect: expect,
    execution: {
      skipRequest: () => { state.skip = true; },
      setNextRequest: setNext,
    },
    require: (name) => { throw new Error(`module '${name}' is not available yet in Rigel's script sandbox`); },
  };

  // ----------------------------------------------------- legacy Postman API
  globalThis.pm = pm;
  globalThis.tests = {};
  globalThis.postman = {
    setEnvironmentVariable: (k, v) => pm.environment.set(k, v),
    getEnvironmentVariable: (k) => pm.environment.get(k),
    clearEnvironmentVariable: (k) => pm.environment.unset(k),
    setGlobalVariable: (k, v) => pm.globals.set(k, v),
    getGlobalVariable: (k) => pm.globals.get(k),
    clearGlobalVariable: (k) => pm.globals.unset(k),
    setNextRequest: setNext,
  };
  globalThis.environment = state.vars.environment;
  globalThis.globals = state.vars.globals;
  globalThis.data = state.vars.data;
  if (input.response) {
    globalThis.responseBody = input.response.body;
    globalThis.responseCode = { code: input.response.code, name: input.response.status, detail: input.response.status };
    globalThis.responseTime = input.response.response_time_ms;
    globalThis.responseHeaders = headerList(input.response.headers, true).toObject();
  }
  globalThis.require = pm.require;

  // ----------------------------------------------------------------- console
  function log(level) {
    return function () {
      state.console.push({ level: level, message: Array.from(arguments).map((a) => (typeof a === "string" ? a : inspect(a))).join(" ") });
    };
  }
  globalThis.console = { log: log("log"), info: log("info"), warn: log("warn"), error: log("error"), debug: log("debug") };

  // ------------------------------------------------------------ base64 utils
  const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  globalThis.btoa = function (s) {
    s = String(s);
    let out = "";
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
      if (a > 255 || b > 255 || c > 255) throw new Error("btoa: string contains characters outside Latin1");
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (isNaN(b) ? "=" : B64[(n >> 6) & 63]) + (isNaN(c) ? "=" : B64[n & 63]);
    }
    return out;
  };
  globalThis.atob = function (s) {
    s = String(s).replace(/[\s=]+/g, "");
    let out = "";
    let buf = 0, bits = 0;
    for (const ch of s) {
      const v = B64.indexOf(ch);
      if (v < 0) throw new Error("atob: invalid base64");
      buf = (buf << 6) | v;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out += String.fromCharCode((buf >> bits) & 255);
      }
    }
    return out;
  };

  // ------------------------------------------------------------------ finish
  globalThis.__rigel_finish = function () {
    for (const [name, value] of Object.entries(globalThis.tests || {})) {
      state.tests.push({ name: name, status: value ? "passed" : "failed", error: value ? undefined : "legacy test evaluated to false" });
    }
    for (const s of Object.keys(state.vars)) {
      for (const k of Object.keys(state.vars[s])) state.vars[s][k] = toStr(state.vars[s][k]);
    }
    for (const t of state.tests) {
      if (t.pending) { t.status = "failed"; t.error = "async test never settled"; }
    }
    const out = {
      variables: state.vars,
      request: state.request,
      tests: state.tests.map((t) => ({ name: t.name, status: t.status, error: t.error })),
      console: state.console,
      skip_request: state.skip,
    };
    if (state.next !== undefined) out.next_request = { name: state.next };
    return JSON.stringify(out);
  };
})();
