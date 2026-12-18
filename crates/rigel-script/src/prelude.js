// Rigel JavaScript prelude: a Postman-compatible `pm` API built on the
// language-neutral JSON contract (`__rigel_input` in, `__rigel_finish()` out).
// A future Python engine implements the same contract with its own wrapper.
const finish = (function () {
  "use strict";
  const input = JSON.parse(globalThis.__rigel_input);
  delete globalThis.__rigel_input;
  // Native hooks, captured before user code runs and removed from the global.
  const nativeHost = globalThis.__rigel_host;
  const nativeLib = globalThis.__rigel_lib;
  const nativeRandom = globalThis.__rigel_random;
  delete globalThis.__rigel_host;
  delete globalThis.__rigel_lib;
  delete globalThis.__rigel_random;
  const jsonParse = JSON.parse;

  // Intrinsics captured before any user code runs; the finish step uses only
  // these so a script cannot hijack result collection.
  const jsonStringify = JSON.stringify;
  const objectKeys = Object.keys;
  const isArray = Array.isArray;

  const state = {
    vars: input.variables,
    request: input.request,
    tests: [],
    console: [],
    skip: false,
    next: undefined,
    viz: undefined,
    published: {},
    eventually: [],
  };

  // ---------------------------------------------------------------- helpers
  function toStr(v) {
    if (v === undefined || v === null) return "";
    if (typeof v === "string") return v;
    if (typeof v === "object") return jsonStringify(v);
    return String(v);
  }

  // Conversion used by the finish step: never calls user toString, and
  // serializes objects with the captured stringify (bounded by the deadline).
  function safeStr(v) {
    if (v === undefined || v === null) return "";
    if (typeof v === "string") return v;
    if (typeof v === "object") {
      try {
        const s = jsonStringify(v);
        return typeof s === "string" ? s : "[object]";
      } catch (_) {
        return "[object]";
      }
    }
    if (typeof v === "number" || typeof v === "boolean" || typeof v === "bigint") return String(v);
    return "[object]";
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
    if (typeof v === "object") return Object.prototype.toString.call(v).slice(8, -1).toLowerCase();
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

  // Precedence, highest first: run values (local) > data > environment (ADR 0030).
  function resolveVar(key) {
    for (const scope of ["local", "data", "environment"]) {
      const s = state.vars[scope];
      if (Object.prototype.hasOwnProperty.call(s, key)) return s[key];
    }
    return undefined;
  }

  // Through the host when there is one: dynamic variables (`{{$guid}}`),
  // expressions and nesting then resolve exactly as in a request.
  function replaceIn(text) {
    const str = String(text);
    if (str.indexOf("{{") >= 0 || str.indexOf("{%") >= 0) {
      try {
        const r = jsonParse(nativeHost("interpolate", jsonStringify({ text: str, vars: state.vars })));
        if (r && typeof r.ok === "string") return r.ok;
      } catch (_) {
        // Fall back to plain lookup below.
      }
    }
    return str.replace(VAR_RE, (m, k) => {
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
      clear: () => { const o = state.vars[name]; for (const k of Object.keys(o)) delete o[k]; },
      toObject: () => Object.assign({}, state.vars[name]),
      replaceIn: replaceIn,
    };
  }

  // `pm.environment`, `pm.collectionVariables` and `pm.globals` (ADR 0030): `get`/`has` use
  // the normal lookup; `set`/`unset`/`clear` act on run values (`local`), which win over
  // everything for the rest of the run and are never written to a file. `own` holds what was
  // set through this object (its `toObject`/`clear`); for `pm.environment` that is the
  // environment scope, so hosts that show "what the script set" still see it. The other two
  // are aliases kept for imported Postman scripts.
  function runScope(own) {
    const s = {
      get: (k) => resolveVar(k),
      has: (k) => resolveVar(k) !== undefined,
      set: (k, v) => { const val = toStr(v); state.vars.local[k] = val; own[k] = val; },
      unset: (k) => { delete state.vars.local[k]; delete own[k]; },
      clear: () => { for (const k of Object.keys(own)) { delete own[k]; delete state.vars.local[k]; } },
      toObject: () => Object.assign({}, own),
      replaceIn: replaceIn,
    };
    return s;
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

  const CHAINS = ["to", "be", "been", "is", "that", "which", "and", "has", "have", "with", "at", "of", "same", "but", "does", "still", "also", "it"];

  function Assertion(obj, flags) {
    this._obj = obj;
    this._neg = false;
    this._deep = false;
    this._any = false;
    this._include = false;
    this._nested = false;
    this._len = false;
    this._msg = undefined;
    if (flags) Object.assign(this, flags);
  }

  for (const c of CHAINS) {
    Object.defineProperty(Assertion.prototype, c, { get() { return this; } });
  }
  Object.defineProperty(Assertion.prototype, "not", { get() { this._neg = !this._neg; return this; } });
  Object.defineProperty(Assertion.prototype, "deep", { get() { this._deep = true; return this; } });
  Object.defineProperty(Assertion.prototype, "any", { get() { this._any = true; return this; } });
  Object.defineProperty(Assertion.prototype, "nested", { get() { this._nested = true; return this; } });
  Object.defineProperty(Assertion.prototype, "all", { get() { this._any = false; return this; } });
  Object.defineProperty(Assertion.prototype, "ordered", { get() { this._ordered = true; return this; } });
  Object.defineProperty(Assertion.prototype, "own", { get() { this._own = true; return this; } });
  Object.defineProperty(Assertion.prototype, "itself", { get() { this._itself = true; return this; } });

  Assertion.prototype._assert = function (cond, msg, negMsg) {
    const pass = this._neg ? !cond : !!cond;
    if (!pass) {
      const text = this._neg ? negMsg : msg;
      throw new AssertionError(this._msg ? this._msg + ": " + text : text);
    }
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

  function lenOf(o) { return o == null ? undefined : o instanceof Set || o instanceof Map ? o.size : o.length; }
  function numOf(a) { return a._len ? lenOf(a._obj) : a._obj; }
  function above(n) { return this._assert(numOf(this) > n, `expected ${e(numOf(this))} to be above ${e(n)}`, `expected ${e(numOf(this))} to be at most ${e(n)}`); }
  function below(n) { return this._assert(numOf(this) < n, `expected ${e(numOf(this))} to be below ${e(n)}`, `expected ${e(numOf(this))} to be at least ${e(n)}`); }
  function least(n) { return this._assert(numOf(this) >= n, `expected ${e(numOf(this))} to be at least ${e(n)}`, `expected ${e(numOf(this))} to be below ${e(n)}`); }
  function most(n) { return this._assert(numOf(this) <= n, `expected ${e(numOf(this))} to be at most ${e(n)}`, `expected ${e(numOf(this))} to be above ${e(n)}`); }
  P.above = P.gt = P.greaterThan = above;
  P.below = P.lt = P.lessThan = below;
  P.least = P.gte = P.greaterThanOrEqual = least;
  P.most = P.lte = P.lessThanOrEqual = most;
  P.within = function (a, b) {
    const o = numOf(this);
    return this._assert(o >= a && o <= b, `expected ${e(o)} to be within ${a}..${b}`, `expected ${e(o)} to not be within ${a}..${b}`);
  };
  P.closeTo = P.approximately = function (v, delta) {
    const o = this._obj;
    return this._assert(Math.abs(o - v) <= delta, `expected ${e(o)} to be close to ${v} ±${delta}`, `expected ${e(o)} to not be close to ${v} ±${delta}`);
  };

  function aFn(type) {
    const t = typeOf(this._obj);
    const want = String(type).toLowerCase();
    return this._assert(t === want, `expected ${e(this._obj)} to be a ${want} but got ${t}`, `expected ${e(this._obj)} to not be a ${want}`);
  }
  for (const n of ["a", "an"]) Object.defineProperty(P, n, { get() { return callable(this, aFn); } });

  function include(v) {
    const o = this._obj;
    let ok;
    if (typeof o === "string") ok = o.includes(v);
    else if (Array.isArray(o)) ok = o.some((x) => (typeof v === "object" ? deepEqual(x, v) : x === v));
    else if (o instanceof Set) ok = o.has(v) || (this._deep && [...o].some((x) => deepEqual(x, v)));
    else if (o instanceof Map) ok = [...o.values()].some((x) => x === v || (this._deep && deepEqual(x, v)));
    else if (o && typeof o === "object" && v && typeof v === "object") {
      ok = Object.keys(v).every((k) => {
        if (this._nested) { const r = nestedGet(o, k); return r.has && deepEqual(r.val, v[k]); }
        return deepEqual(o[k], v[k]);
      });
    }
    else ok = false;
    return this._assert(ok, `expected ${e(o)} to include ${e(v)}`, `expected ${e(o)} to not include ${e(v)}`);
  }
  // A callable view of the assertion: `to.include(x)` and `to.include.keys(...)`.
  function callable(self, fn) {
    const f = function () { return fn.apply(self, arguments); };
    delete f.length;
    delete f.name;
    Object.setPrototypeOf(f, self);
    return f;
  }
  for (const n of ["include", "includes", "contain", "contains"]) {
    Object.defineProperty(P, n, { get() { this._include = true; return callable(this, include); } });
  }

  function nestedGet(o, name) {
    const parts = String(name).replace(/\[(\d+)\]/g, ".$1").split(".");
    let cur = o;
    for (const part of parts) {
      if (cur === null || cur === undefined || !(part in Object(cur))) return { has: false, val: undefined };
      cur = cur[part];
    }
    return { has: true, val: cur };
  }
  P.property = function (name, value) {
    const o = this._obj;
    let has, val;
    if (this._nested) {
      const r = nestedGet(o, name);
      has = r.has;
      val = r.val;
    } else {
      has = o !== null && o !== undefined && (this._own ? Object.prototype.hasOwnProperty.call(o, name) : name in Object(o));
      val = has ? o[name] : undefined;
    }
    if (arguments.length > 1) {
      const ok = has && (this._deep ? deepEqual(val, value) : val === value);
      this._assert(ok, `expected ${e(o)} to have property ${e(name)} of ${e(value)}`, `expected ${e(o)} to not have property ${e(name)} of ${e(value)}`);
    } else {
      this._assert(has, `expected ${e(o)} to have property ${e(name)}`, `expected ${e(o)} to not have property ${e(name)}`);
    }
    if (!this._neg && has) return new Assertion(val, { _msg: this._msg, _deep: this._deep });
    return this;
  };
  P.ownProperty = P.haveOwnProperty = function (name) {
    const o = this._obj;
    const has = o !== null && o !== undefined && Object.prototype.hasOwnProperty.call(o, name);
    return this._assert(has, `expected ${e(o)} to have own property ${e(name)}`, `expected ${e(o)} to not have own property ${e(name)}`);
  };

  function lengthOf(n) {
    const len = lenOf(this._obj);
    return this._assert(len === n, `expected ${e(this._obj)} to have length ${n} but got ${len}`, `expected ${e(this._obj)} to not have length ${n}`);
  }
  for (const n of ["length", "lengthOf"]) Object.defineProperty(P, n, { get() { this._len = true; return callable(this, lengthOf); } });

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
      : this._include
        ? want.every((k) => have.includes(k))
        : want.length === have.length && want.every((k) => have.includes(k));
    return this._assert(ok, `expected ${e(this._obj)} to have ${this._any ? "any of" : "keys"} ${e(want)}`, `expected ${e(this._obj)} to not have keys ${e(want)}`);
  };

  P.oneOf = function (list) {
    return this._assert(list.some((x) => deepEqual(x, this._obj)), `expected ${e(this._obj)} to be one of ${e(list)}`, `expected ${e(this._obj)} to not be one of ${e(list)}`);
  };

  P.members = function (list) {
    const o = this._obj;
    let ok = Array.isArray(o);
    if (ok && this._ordered) {
      ok = this._include ? list.length <= o.length && list.every((x, i) => deepEqual(o[i], x)) : o.length === list.length && list.every((x, i) => deepEqual(o[i], x));
    } else if (ok) {
      ok = list.every((x) => o.some((y) => deepEqual(x, y))) && (this._include || (o.length === list.length && o.every((y) => list.some((x) => deepEqual(x, y)))));
    }
    return this._assert(ok, `expected ${e(o)} to have ${this._include ? "members including" : "the same members as"} ${e(list)}`, `expected ${e(o)} to not have the same members as ${e(list)}`);
  };

  P.satisfy = P.satisfies = function (fn) {
    return this._assert(fn(this._obj), `expected ${e(this._obj)} to satisfy ${fn}`, `expected ${e(this._obj)} to not satisfy ${fn}`);
  };

  P.respondTo = P.respondsTo = function (m) {
    const o = this._obj;
    const target = this._itself || typeof o !== "function" ? o : o.prototype;
    return this._assert(target != null && typeof target[m] === "function", `expected ${e(o)} to respond to ${e(m)}`, `expected ${e(o)} to not respond to ${e(m)}`);
  };

  // increase / decrease / change (+ .by): `expect(fn).to.increase(obj, "prop")`.
  function changeAssert(word, test) {
    return function (subject, prop) {
      const read = typeof subject === "function" && prop === undefined ? subject : () => subject[prop];
      const before = read();
      this._obj();
      const after = read();
      this._delta = Math.abs(after - before);
      this._byOk = true;
      return this._assert(test(before, after), `expected the value to ${word} (${e(before)} -> ${e(after)})`, `expected the value to not ${word} (${e(before)} -> ${e(after)})`);
    };
  }
  P.increase = P.increases = changeAssert("increase", (a, b) => b > a);
  P.decrease = P.decreases = changeAssert("decrease", (a, b) => b < a);
  P.change = P.changes = changeAssert("change", (a, b) => a !== b);
  P.by = function (n) {
    return this._assert(this._delta === n, `expected the change to be by ${e(n)} but it was ${e(this._delta)}`, `expected the change to not be by ${e(n)}`);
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

  function validateSchema(data, schema, opts) {
    const Ajv = requireLib("ajv");
    const ajv = new Ajv(Object.assign({ logger: false, allErrors: true }, opts));
    const ok = ajv.validate(schema, data);
    return { ok: !!ok, errors: ok ? "" : ajv.errorsText() };
  }
  P.jsonSchema = function (schema, opts) {
    const v = validateSchema(this._obj, schema, opts);
    return this._assert(v.ok, `expected ${e(this._obj)} to satisfy the JSON schema: ${v.errors}`, `expected ${e(this._obj)} to not satisfy the JSON schema`);
  };

  function expect(v, message) {
    return new Assertion(v, message ? { _msg: String(message) } : undefined);
  }

  // ---------------------------------------------------------------- response
  function makeResponse(r) {
    if (!r) return undefined;
    let parsed, hasParsed = false;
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
    const itemsOf = (k) => {
      try {
        if (!hasParsed) { parsed = JSON.parse(r.body); hasParsed = true; }
        return parsed && isArray(parsed[k]) ? parsed[k] : [];
      } catch (_) { return []; }
    };
    const res = {
      code: r.code,
      status: r.status,
      responseTime: r.response_time_ms,
      timings: r.timings || null,
      responseSize: r.size,
      headers: headerList(r.headers, true),
      // Non-HTTP items (websocket, grpc, kafka, message, db) expose their
      // received messages / rows; the body is `{ messages: [...] }` or `{ rows: [...] }`.
      get messages() { return itemsOf("messages"); },
      get rows() { return itemsOf("rows"); },
      text: () => r.body,
      json: () => {
        if (!hasParsed) { parsed = JSON.parse(r.body); hasParsed = true; }
        return parsed;
      },
      reason: () => r.status,
      // SOAP 1.1/1.2 envelope -> { fault, body } (namespace prefixes stripped).
      soap: () => {
        let root;
        const strip = (n) => String(n).replace(/^.*:/, "");
        requireLib("xml2js").parseString(r.body, { explicitArray: false, async: false, trim: true, tagNameProcessors: [strip], attrNameProcessors: [(n) => (/^xmlns(:|$)/.test(n) ? n : strip(n))] }, (err, res) => { if (err) throw err; root = res; });
        const clean = (v) => {
          if (v === null || typeof v !== "object") return v;
          if (isArray(v)) return v.map(clean);
          const o = {};
          for (const k of objectKeys(v)) {
            if (k !== "$") { o[k] = clean(v[k]); continue; }
            for (const a of objectKeys(v.$)) if (!/^xmlns(:|$)/.test(a)) o["@" + a] = v.$[a];
          }
          const ks = objectKeys(o);
          return ks.length === 1 && ks[0] === "_" ? o._ : o;
        };
        root = clean(root);
        const env = root && root.Envelope;
        if (!env || env.Body === undefined) throw new Error("response is not a SOAP envelope");
        const body = env.Body === "" ? {} : env.Body;
        const txt = (v) => (v !== null && typeof v === "object" ? (v._ !== undefined ? v._ : "") : v === undefined ? "" : v);
        let fault = null;
        const f = body.Fault;
        if (f !== undefined) {
          const v12 = f.Code !== undefined || f.Reason !== undefined;
          fault = v12
            ? { faultcode: txt(f.Code && f.Code.Value), faultstring: txt(f.Reason && f.Reason.Text), faultactor: f.Role === undefined ? null : txt(f.Role), detail: f.Detail === undefined ? null : f.Detail }
            : { faultcode: txt(f.faultcode), faultstring: txt(f.faultstring), faultactor: f.faultactor === undefined ? null : txt(f.faultactor), detail: f.detail === undefined ? null : f.detail };
        }
        return { fault: fault, body: body };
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
          jsonSchema: (schema, opts) => {
            let body;
            try { body = JSON.parse(r.body); } catch (_) { throw new AssertionError("expected response body to be valid JSON"); }
            const v = validateSchema(body, schema, opts);
            if (!v.ok) throw new AssertionError("expected response body to satisfy the JSON schema: " + v.errors);
            return true;
          },
          responseTime: { below: (ms) => { if (!(r.response_time_ms < ms)) throw new AssertionError(`expected response time ${r.response_time_ms}ms to be below ${ms}ms`); return true; } },
        },
        be: be,
      },
    };
    res.to.be.have = res.to.have;
    // `pm.response.to.matchSchema(schema)`: alias of `have.jsonSchema`.
    res.to.matchSchema = (schema, opts) => res.to.have.jsonSchema(schema, opts);
    // `to.not.*`: run the positive check and invert it.
    const invert = (name, fn) => function () {
      let failed = false;
      try { fn.apply(this, arguments); } catch (err) {
        if (!(err instanceof AssertionError)) throw err;
        failed = true;
      }
      if (!failed) throw new AssertionError(`expected response to not ${name}`);
      return true;
    };
    const notHave = {};
    for (const k of Object.keys(res.to.have)) {
      const f = res.to.have[k];
      if (typeof f === "function") notHave[k] = invert("have " + k, f);
      else {
        notHave[k] = {};
        for (const k2 of Object.keys(f)) notHave[k][k2] = invert("have " + k + "." + k2, f[k2]);
      }
    }
    const notBe = {};
    for (const k of Object.getOwnPropertyNames(be)) {
      if (k === "have") continue;
      Object.defineProperty(notBe, k, { get: invert("be " + k, () => be[k]) });
    }
    res.to.not = { have: notHave, be: notBe };
    notBe.have = notHave;
    return res;
  }

  // ----------------------------------------------------------------- request
  const req = state.request;

  // Rarely used helpers (URL object, sendRequest, cookies) live in a second
  // precompiled module that is only loaded when a script touches them.
  let extrasApi;
  function extras() {
    if (extrasApi === undefined) {
      const m = { exports: {} };
      nativeLib("rigel:extras").call(m.exports, m, m.exports);
      extrasApi = m.exports({
        req: req, toStr: toStr, replaceIn: replaceIn, makeResponse: makeResponse,
        nativeHost: nativeHost, jsonParse: jsonParse, jsonStringify: jsonStringify,
        info: input.info, track: (e) => { state.eventually.push(e); },
      });
    }
    return extrasApi;
  }

  const request = {
    get method() { return req.method; },
    set method(m) { req.method = String(m).toUpperCase(); },
    get url() { return extras().urlObject(); },
    set url(u) { req.url = String(u); },
    headers: headerList(req.headers, false),
    body: {
      mode: "raw",
      get raw() { return req.body; },
      set raw(b) { req.body = toStr(b); },
      toString: () => req.body || "",
      update: (b) => { req.body = typeof b === "object" && b !== null && b.raw !== undefined ? toStr(b.raw) : toStr(b); },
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
  variables.toObject = () => Object.assign({}, state.vars.environment, state.vars.data, state.vars.local);

  // ---------------------------------------------------------------- require
  const ALIASES = { "csv-parse": "csv-parse/lib/sync", "cryptojs": "crypto-js" };
  const libCache = {};
  // Collection script library: `require("./lib/x")` reads `scripts/lib/x.js`
  // through the host (confined to the collection), cached per run.
  function requireLocal(name, fromDir) {
    const parts = [];
    for (const seg of (fromDir ? fromDir + "/" + name : name).split("/")) {
      if (seg === "" || seg === ".") continue;
      if (seg === "..") {
        if (!parts.length) throw new Error(`module '${name}' is outside the collection's script library`);
        parts.pop();
      } else parts.push(seg);
    }
    let path = parts.join("/");
    if (!/\.js$/.test(path)) path += ".js";
    const key = "@" + path;
    const hit = libCache[key];
    if (hit) return hit.exports;
    const r = jsonParse(nativeHost("library", jsonStringify({ path: path })));
    if (r.error !== undefined) throw new Error(r.error);
    const dir = path.split("/").slice(0, -1).join("/");
    const m = { exports: {} };
    libCache[key] = m;
    const req = (n) => (/^\.{1,2}\//.test(String(n)) ? requireLocal(String(n), dir) : requireLib(n));
    try {
      new Function("module", "exports", "require", r.ok).call(m.exports, m, m.exports, req);
    } catch (err) {
      delete libCache[key];
      throw err;
    }
    return m.exports;
  }

  function requireLib(name) {
    name = String(name);
    if (/^\.{1,2}\//.test(name) || name.startsWith("lib/")) return requireLocal(name, "");
    if (name.startsWith("rigel:")) throw new Error(`module '${name}' is not available in Rigel's script sandbox`);
    if (name === "atob") return globalThis.atob;
    if (name === "btoa") return globalThis.btoa;
    const key = ALIASES[name] || name;
    const hit = libCache[key];
    if (hit) return hit.exports;
    const fn = nativeLib(key);
    if (!fn) throw new Error(`module '${name}' is not available in Rigel's script sandbox. Available libraries: lodash, moment, crypto-js, uuid, chai, ajv, tv4, xml2js, csv-parse, cheerio, atob, btoa, and your own ./lib/*.js files. For random values use Math.random(), rigel.faker (rigel.faker.int(lo, hi), .string(n), .digits(n), .uuid(), .choice(list)) or {{$randomInt}} / {{$guid}} in request fields.`);
    const m = { exports: {} };
    libCache[key] = m;
    try {
      fn.call(m.exports, m, m.exports, requireLib, globalThis, undefined, undefined, undefined);
    } catch (err) {
      delete libCache[key];
      throw err;
    }
    return m.exports;
  }

  let fakerApi;
  let oauthApi;
  function setNext(name) { state.next = name === null || name === undefined ? null : String(name); }

  // What `pm.globals.set` wrote (the legacy `globals` object reads it).
  const aliasGlobals = {};
  const pm = {
    environment: Object.assign(runScope(state.vars.environment), { name: input.info.environment_name || "" }),
    globals: runScope(aliasGlobals),
    collectionVariables: runScope({}),
    variables: variables,
    iterationData: Object.assign(scope("data"), { set: undefined, unset: undefined, clear: undefined, toJSON: () => Object.assign({}, state.vars.data) }),
    get cookies() { return extras().cookies; },
    sendRequest: (r, cb) => extras().sendRequest(r, cb),
    get __rigel() { return extras().rigelApi; },
    // Rigel extensions (no Postman `pm.*` uses these names). `pm.rigel` is the
    // code-first client; its `send`/`setVar`/`getVar` are also reachable here,
    // so `rigel.send(...)` works on the top-level `rigel` (=== pm).
    get rigel() { return extras().rigelClient; },
    send: (path, o) => extras().rigelClient.send(path, o),
    setVar: (k, v) => extras().rigelClient.setVar(k, v),
    getVar: (k) => extras().rigelClient.getVar(k),
    get mail() { return extras().mail; },
    get vault() { return extras().vault; },
    get dns() { return extras().dns; },
    get tcp() { return extras().tcp; },
    get tls() { return extras().tls; },
    get jwt() { return extras().jwt; },
    get db() { return extras().db; },
    get redis() { return extras().redis; },
    get messages() { return extras().messages; },
    get storage() { return extras().storage; },
    get logs() { return extras().logs; },
    get traces() { return extras().traces; },
    get browser() { return extras().browser; },
    get webhook() { return extras().webhook; },
    get sms() { return extras().sms; },
    get mock() { return extras().mock; },
    get oauth() { return oauthApi || (oauthApi = extras().makeOauth((k, v) => pm.globals.set(k, v))); },
    eventually: (fn, o) => extras().eventually(fn, o),
    get otp() { return extras().otp; },
    get fixtures() { return extras().fixtures; },
    get faker() { return fakerApi || (fakerApi = extras().makeFaker()); },
    run: {
      id: input.info.run_id || "",
      seed: input.info.seed === null || input.info.seed === undefined ? undefined : input.info.seed,
      // Namespaced test data: `run-<id>+<label>@test.local`.
      email: (label) => "run-" + (input.info.run_id || "local") + "+" + String(label === undefined ? "user" : label) + "@test.local",
      name: (label) => String(label) + "-" + (input.info.run_id || "local"),
    },
    evidence: {
      // ADR 0045: a JSON value for this step's evidence record (the engine re-checks both).
      publish: (key, value) => {
        const k = String(key);
        if (!/^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$/.test(k)) {
          throw new TypeError("rigel.evidence.publish: invalid key " + jsonStringify(k) + " (1-64 characters of A-Z a-z 0-9 _ . -)");
        }
        const text = jsonStringify(value === undefined ? null : value);
        if (text === undefined) throw new TypeError("rigel.evidence.publish: the value is not JSON");
        let size = k.length + text.length;
        const keys = objectKeys(state.published);
        for (let i = 0; i < keys.length; i++) {
          if (keys[i] !== k) size += keys[i].length + jsonStringify(state.published[keys[i]]).length;
        }
        if (size > 256 * 1024) throw new RangeError("rigel.evidence.publish: more than 256 KiB published for this step");
        state.published[k] = jsonParse(text);
      },
    },
    visualizer: {
      set: (template, data, options) => {
        state.viz = { template: toStr(template), data: data === undefined ? null : data };
        void options;
      },
    },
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
    require: requireLib,
  };

  // ----------------------------------------------------- legacy Postman API
  // `rigel` is Rigel's own name for the scripting API; `pm` is the same
  // object, kept for Postman compatibility (`rigel === pm`).
  globalThis.pm = pm;
  globalThis.rigel = pm;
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
  globalThis.globals = aliasGlobals;
  globalThis.data = state.vars.data;
  if (input.response) {
    globalThis.responseBody = input.response.body;
    globalThis.responseCode = { code: input.response.code, name: input.response.status, detail: input.response.status };
    globalThis.responseTime = input.response.response_time_ms;
    globalThis.responseHeaders = headerList(input.response.headers, true).toObject();
  }
  globalThis.require = pm.require;
  globalThis.crypto = {
    getRandomValues: function (arr) {
      const bytes = nativeRandom(arr.byteLength);
      new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength).set(bytes);
      return arr;
    },
  };
  // Postman's legacy library globals, loaded on first touch.
  function lazyGlobal(name, load) {
    const plain = (v) => Object.defineProperty(globalThis, name, { value: v, writable: true, configurable: true, enumerable: false });
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() { const v = load(); plain(v); return v; },
      set(v) { plain(v); },
    });
  }
  lazyGlobal("_", () => requireLib("lodash"));
  lazyGlobal("CryptoJS", () => requireLib("crypto-js"));
  lazyGlobal("tv4", () => requireLib("tv4"));
  lazyGlobal("cheerio", () => requireLib("cheerio"));
  lazyGlobal("xml2Json", () => (xml) => {
    let out;
    requireLib("xml2js").parseString(String(xml), { explicitArray: false, async: false, trim: true }, (err, res) => { if (err) throw err; out = res; });
    return out;
  });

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
  // Serializer that never consults `toJSON` (a script could define it on
  // Object/Array prototypes to forge the result); only primitives go through
  // the captured JSON.stringify.
  function ser(v) {
    if (v === null || typeof v !== "object") {
      const s = jsonStringify(v);
      return s === undefined ? "null" : s;
    }
    if (isArray(v)) {
      let r = "[";
      for (let i = 0; i < v.length; i++) r += (i ? "," : "") + ser(v[i]);
      return r + "]";
    }
    const keys = objectKeys(v);
    let r = "{", first = true;
    for (let i = 0; i < keys.length; i++) {
      const x = v[keys[i]];
      if (x === undefined || typeof x === "function") continue;
      r += (first ? "" : ",") + jsonStringify(keys[i]) + ":" + ser(x);
      first = false;
    }
    return r + "}";
  }
  return function () {
    const tests = state.tests;
    const legacy = globalThis.tests;
    if (legacy !== null && typeof legacy === "object") {
      const names = objectKeys(legacy);
      for (let i = 0; i < names.length; i++) {
        const ok = !!legacy[names[i]];
        tests[tests.length] = { name: names[i], status: ok ? "passed" : "failed", error: ok ? undefined : "legacy test evaluated to false" };
      }
    }
    for (let i = 0; i < state.eventually.length; i++) {
      const e = state.eventually[i];
      if (!e.handled && e.failed) tests[tests.length] = { name: "pm.eventually", status: "failed", error: e.error };
    }
    const scopes = ["environment", "data", "local"];
    const variables = {};
    for (let i = 0; i < scopes.length; i++) {
      const src = state.vars[scopes[i]];
      const dst = {};
      const keys = objectKeys(src);
      for (let j = 0; j < keys.length; j++) dst[keys[j]] = safeStr(src[keys[j]]);
      variables[scopes[i]] = dst;
    }
    const outTests = [];
    for (let i = 0; i < tests.length; i++) {
      const t = tests[i];
      const pending = t.pending;
      outTests[i] = {
        name: safeStr(t.name),
        status: pending ? "failed" : t.status,
        error: pending ? "async test never settled" : t.error === undefined ? undefined : safeStr(t.error),
      };
    }
    const headers = [];
    const rh = req.headers;
    if (isArray(rh)) {
      for (let i = 0; i < rh.length; i++) headers[i] = { key: safeStr(rh[i].key), value: safeStr(rh[i].value) };
    }
    const request = { method: safeStr(req.method), url: safeStr(req.url), headers: headers };
    if (req.body !== undefined && req.body !== null) request.body = safeStr(req.body);
    const consoleOut = [];
    for (let i = 0; i < state.console.length; i++) {
      consoleOut[i] = { level: state.console[i].level, message: safeStr(state.console[i].message) };
    }
    const out = {
      variables: variables,
      request: request,
      tests: outTests,
      console: consoleOut,
      skip_request: !!state.skip,
    };
    if (state.viz !== undefined) {
      try {
        const data = jsonStringify(state.viz.data);
        out.visualizer = { template: safeStr(state.viz.template), data: data === undefined ? null : jsonParse(data) };
      } catch (_) { /* unserializable data: drop the visualizer */ }
    }
    if (objectKeys(state.published).length > 0) out.published = state.published;
    if (state.next !== undefined) out.next_request = { name: state.next === null ? null : safeStr(state.next) };
    return ser(out);
  };
})();
export { finish };
