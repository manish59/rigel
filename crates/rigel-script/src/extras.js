// Lazy part of the Rigel prelude: loaded on first use of pm.sendRequest,
// pm.cookies or the pm.request.url helpers. Wrapped as a library by js.rs.
module.exports = function (env) {
  "use strict";
  const { req, toStr, replaceIn, makeResponse, nativeHost, jsonParse, jsonStringify, info, track } = env;
  // `pm.request.url`: a view over `req.url` whose mutators write back to it.
  const URL_RE = /^(?:([a-z][a-z0-9+.-]*):\/\/)?([^/?#]*)([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/i;
  function splitUrl() {
    const m = URL_RE.exec(req.url) || [];
    const auth = m[2] || "";
    const at = auth.lastIndexOf("@");
    const hostport = at >= 0 ? auth.slice(at + 1) : auth;
    const hp = /^(.*?)(?::(\d+))?$/.exec(hostport) || [];
    return { protocol: m[1], auth: at >= 0 ? auth.slice(0, at) : undefined, host: hp[1] || "", port: hp[2], path: m[3] || "", query: m[4], hash: m[5] };
  }
  function joinUrl(u) {
    const authority = (u.auth ? u.auth + "@" : "") + u.host + (u.port ? ":" + u.port : "");
    return (u.protocol ? u.protocol + "://" : "") + authority + u.path + (u.query ? "?" + u.query : "") + (u.hash !== undefined ? "#" + u.hash : "");
  }
  function parseQuery(q) {
    if (!q) return [];
    return q.split("&").filter((p) => p !== "").map((p) => {
      const i = p.indexOf("=");
      return i < 0 ? { key: p, value: null } : { key: p.slice(0, i), value: p.slice(i + 1) };
    });
  }
  function dec(s) { try { return decodeURIComponent(s.replace(/\+/g, " ")); } catch (_) { return s; } }
  function formatQuery(list) {
    return list.map((p) => (p.value === null || p.value === undefined ? p.key : p.key + "=" + p.value)).join("&");
  }
  function queryParams(arg) {
    if (typeof arg === "string") return parseQuery(arg.replace(/^\?/, ""));
    if (Array.isArray(arg)) return arg.map((p) => ({ key: String(p.key), value: p.value === null || p.value === undefined ? null : encodeURIComponent(toStr(p.value)) }));
    if (arg && typeof arg === "object") return Object.keys(arg).map((k) => ({ key: k, value: encodeURIComponent(toStr(arg[k])) }));
    return [];
  }
  function urlObject() {
    const u = splitUrl();
    const setQuery = (list) => {
      const cur = splitUrl();
      cur.query = list.length ? formatQuery(list) : undefined;
      req.url = joinUrl(cur);
    };
    const query = {
      all: () => parseQuery(u.query).map((p) => ({ key: dec(p.key), value: p.value === null ? null : dec(p.value) })),
      get: (k) => { const p = query.all().find((x) => x.key === k); return p ? p.value : undefined; },
      has: (k) => query.all().some((x) => x.key === k),
      toObject: () => { const o = {}; for (const p of query.all()) o[p.key] = p.value; return o; },
      each: (fn) => query.all().forEach(fn),
      count: () => query.all().length,
      add: (p) => setQuery(parseQuery(u.query).concat(queryParams([p]))),
      upsert: (p) => {
        const list = parseQuery(u.query);
        const e = list.find((x) => dec(x.key) === p.key);
        if (e) e.value = encodeURIComponent(toStr(p.value));
        else list.push(queryParams([p])[0]);
        setQuery(list);
      },
      remove: (k) => setQuery(parseQuery(u.query).filter((x) => dec(x.key) !== k)),
    };
    const pathStr = u.path || (u.protocol ? "/" : "");
    return {
      protocol: u.protocol,
      host: u.host ? u.host.split(".") : [],
      port: u.port,
      path: pathStr.split("/").filter((x) => x !== ""),
      hash: u.hash,
      query: query,
      toString: () => req.url,
      update: (x) => { req.url = String(x); },
      getHost: () => u.host,
      getPath: () => u.path || "/",
      getQueryString: () => u.query || "",
      getPathWithQuery: () => (u.path || "/") + (u.query ? "?" + u.query : ""),
      getRemote: () => u.host + ":" + (u.port || (u.protocol === "https" ? "443" : "80")),
      addQueryParams: (arg) => setQuery(parseQuery(u.query).concat(queryParams(arg))),
      removeQueryParams: (arg) => {
        const names = typeof arg === "string" ? [arg] : Array.isArray(arg) ? arg.map((a) => (typeof a === "string" ? a : a.key)) : [];
        setQuery(parseQuery(u.query).filter((x) => !names.includes(dec(x.key))));
      },
    };
  }
  // ------------------------------------------------------- host: sendRequest
  function hostCall(op, arg) {
    const r = jsonParse(nativeHost(op, jsonStringify(arg)));
    if (r.error !== undefined) throw new Error(r.error);
    return r.ok;
  }

  function normalizeSendRequest(r) {
    if (typeof r === "string") r = { url: r };
    if (!r || typeof r !== "object") throw new Error("pm.sendRequest: invalid request");
    let url = r.url;
    if (url && typeof url === "object") url = url.raw !== undefined ? url.raw : typeof url.toString === "function" ? url.toString() : "";
    const headers = [];
    const h = r.header !== undefined ? r.header : r.headers;
    if (Array.isArray(h)) {
      for (const x of h) {
        if (typeof x === "string") { const i = x.indexOf(":"); if (i > 0) headers.push({ key: x.slice(0, i).trim(), value: x.slice(i + 1).trim() }); }
        else if (x && x.disabled !== true) headers.push({ key: String(x.key), value: toStr(x.value) });
      }
    } else if (h && typeof h === "object") {
      for (const k of Object.keys(h)) headers.push({ key: k, value: toStr(h[k]) });
    }
    const hasHeader = (k) => headers.some((x) => x.key.toLowerCase() === k);
    let body;
    const b = r.body;
    if (typeof b === "string") body = b;
    else if (b && typeof b === "object") {
      const mode = b.mode || (b.raw !== undefined ? "raw" : b.urlencoded ? "urlencoded" : b.formdata ? "formdata" : "raw");
      if (mode === "raw") body = toStr(b.raw);
      else if (mode === "urlencoded") {
        const items = Array.isArray(b.urlencoded) ? b.urlencoded : Object.keys(b.urlencoded || {}).map((k) => ({ key: k, value: b.urlencoded[k] }));
        body = items.filter((x) => x.disabled !== true).map((x) => encodeURIComponent(x.key) + "=" + encodeURIComponent(toStr(x.value))).join("&");
        if (!hasHeader("content-type")) headers.push({ key: "Content-Type", value: "application/x-www-form-urlencoded" });
      } else if (mode === "formdata") {
        const boundary = "----RigelBoundary" + Math.random().toString(16).slice(2);
        const items = Array.isArray(b.formdata) ? b.formdata : [];
        body = items.filter((x) => x.disabled !== true).map((x) => `--${boundary}\r\nContent-Disposition: form-data; name="${String(x.key).replace(/["\r\n]/g, (c) => (c === '"' ? "%22" : c === "\r" ? "%0D" : "%0A"))}"\r\n\r\n${toStr(x.value)}\r\n`).join("") + `--${boundary}--\r\n`;
        if (!hasHeader("content-type")) headers.push({ key: "Content-Type", value: "multipart/form-data; boundary=" + boundary });
      } else if (mode === "graphql" && b.graphql) {
        body = jsonStringify({ query: b.graphql.query, variables: typeof b.graphql.variables === "string" ? jsonParse(b.graphql.variables || "{}") : b.graphql.variables });
        if (!hasHeader("content-type")) headers.push({ key: "Content-Type", value: "application/json" });
      }
    }
    const out = { method: String(r.method || "GET").toUpperCase(), url: String(url === undefined ? "" : url), headers: headers };
    if (body !== undefined) out.body = body;
    return out;
  }

  // Runs `fn` now (the host call is synchronous) but delivers its result the
  // way Postman does: asynchronously, to a callback or through a promise.
  function deliver(fn, cb) {
    let err = null, val;
    try { val = fn(); } catch (x) { err = x; }
    if (typeof cb === "function") {
      Promise.resolve().then(() => cb(err, err ? undefined : val));
      return undefined;
    }
    return err ? Promise.reject(err) : Promise.resolve(val);
  }

  function sendRequest(request, cb) {
    return deliver(() => makeResponse(hostCall("send", normalizeSendRequest(request))), cb);
  }


  // ------------------------------------------------------- pm.eventually
  function errText(e) {
    if (e && typeof e === "object" && e.message !== undefined) {
      const n = e.name && e.name !== "Error" ? e.name + ": " : "";
      return n + e.message;
    }
    return String(e);
  }
  function eventually(fn, opts) {
    if (typeof fn !== "function") throw new TypeError("pm.eventually: the first argument must be a function");
    opts = opts && typeof opts === "object" ? opts : {};
    const numOpt = (v, d) => (typeof v === "number" && isFinite(v) && v >= 0 ? v : d);
    const budget = hostCall("remaining", {});
    // Leave headroom so the failure is reported before the script limit hits.
    const timeout = Math.min(numOpt(opts.timeout, 5000), Math.max(0, budget - 100));
    const interval = Math.max(1, numOpt(opts.interval, 250));
    const start = Date.now();
    const entry = { handled: false, error: undefined, failed: false };
    const run = async () => {
      let attempts = 0, last, cancelled = false;
      for (;;) {
        attempts++;
        try { return await fn(attempts); } catch (e) { last = e; }
        const elapsed = Date.now() - start;
        if (elapsed >= timeout) break;
        try { hostCall("sleep", { ms: Math.min(interval, timeout - elapsed) }); } catch (_) { cancelled = true; break; }
      }
      const took = Date.now() - start;
      throw new Error(`pm.eventually: ${cancelled ? "cancelled" : "gave up"} after ${attempts} attempt${attempts === 1 ? "" : "s"} in ${took}ms (timeout ${timeout}ms). Last error: ${errText(last)}`);
    };
    const p = run();
    p.then(() => {}, (e) => { entry.failed = true; entry.error = errText(e); });
    track(entry);
    // Unawaited failures are reported as failed tests; awaiting marks it handled.
    return {
      then(a, b) { entry.handled = true; return p.then(a, b); },
      catch(b) { entry.handled = true; return p.catch(b); },
      finally(f) { entry.handled = true; return p.finally(f); },
    };
  }

  // ---------------------------------------------------------------- pm.otp
  function otpCall(kind, secret, o, extra) {
    o = o && typeof o === "object" ? o : {};
    const arg = Object.assign({ kind: kind, secret: String(secret), encoding: o.encoding || "base32", digits: o.digits === undefined ? 6 : Number(o.digits), algorithm: String(o.algorithm || "SHA1") }, extra);
    return hostCall("otp", arg);
  }
  const otp = {
    totp: (secret, o) => {
      o = o && typeof o === "object" ? o : {};
      const t = o.timestamp === undefined ? Date.now() : Number(o.timestamp);
      return otpCall("totp", secret, o, { timestamp_ms: Math.floor(t), period: o.period === undefined ? 30 : Number(o.period) });
    },
    hotp: (secret, counter, o) => otpCall("hotp", secret, o, { counter: String(counter) }),
  };

  // ------------------------------------------------------------ pm.fixtures
  const fixtures = {
    get: (name) => hostCall("fixture", { name: String(name) }),
    list: () => hostCall("fixtures", {}),
  };

  // ------------------------------------------------------------- pm.vault
  // A secret behind a reference such as `vault://kv/app#token`. The value is
  // registered for masking by the runner, so it never reaches logs or reports.
  const vault = {
    get: (name) => hostCall("vault", { name: String(name) }),
  };

  // -------------------------------------------------------------- pm.faker
  function hashSeed(str) {
    let h = 1779033703 ^ str.length;
    for (let i = 0; i < str.length; i++) {
      h = Math.imul(h ^ str.charCodeAt(i), 3432918353);
      h = (h << 13) | (h >>> 19);
    }
    h = Math.imul(h ^ (h >>> 16), 2246822507);
    h = Math.imul(h ^ (h >>> 13), 3266489909);
    return (h ^ (h >>> 16)) >>> 0;
  }
  function makeFaker() {
    let seedText = info.seed === null || info.seed === undefined ? "r" + Math.random() : String(info.seed);
    let a = hashSeed(seedText + ":" + (info.stream || 0));
    const next = () => { // mulberry32
      a = (a + 0x6D2B79F5) | 0;
      let t = Math.imul(a ^ (a >>> 15), 1 | a);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
    const int = (lo, hi) => {
      lo = Math.ceil(Number(lo)); hi = Math.floor(Number(hi));
      if (!(lo <= hi)) throw new Error("pm.faker.int: min is greater than max");
      return lo + Math.floor(next() * (hi - lo + 1));
    };
    const choice = (list) => {
      if (!Array.isArray(list) || list.length === 0) throw new Error("pm.faker.choice: expected a non-empty array");
      return list[int(0, list.length - 1)];
    };
    const FIRST = ["Ava", "Liam", "Noah", "Emma", "Olivia", "Mason", "Sophia", "Lucas", "Mia", "Ethan", "Amelia", "Aarav", "Priya", "Chen", "Yuki", "Omar", "Sofia", "Mateo", "Zara", "Ivan"];
    const LAST = ["Smith", "Johnson", "Brown", "Garcia", "Miller", "Davis", "Patel", "Kim", "Nguyen", "Rossi", "Tanaka", "Silva", "Khan", "Novak", "Larsen", "Ortiz", "Cohen", "Murphy", "Weber", "Ito"];
    const WORDS = ["alpha", "bravo", "cedar", "delta", "ember", "falcon", "garnet", "harbor", "indigo", "juniper", "kepler", "lumen", "meadow", "nimbus", "onyx", "prairie", "quartz", "rapids", "summit", "tundra"];
    const CITIES = ["Springfield", "Riverton", "Fairview", "Georgetown", "Madison", "Clinton", "Salem", "Ashland"];
    const CO_A = ["Acme", "Globex", "Initech", "Umbrella", "Hooli", "Stark", "Wayne", "Vandelay"];
    const CO_B = ["Systems", "Labs", "Industries", "Group", "Holdings", "Works", "Partners"];
    const ALNUM = "abcdefghijklmnopqrstuvwxyz0123456789";
    const hex = (n) => { let o = ""; for (let i = 0; i < n; i++) o += "0123456789abcdef"[int(0, 15)]; return o; };
    const digits = (n) => { let o = ""; for (let i = 0; i < n; i++) o += int(0, 9); return o; };
    const word = () => choice(WORDS);
    return {
      int: int,
      float: (lo, hi) => (lo === undefined ? 0 : Number(lo)) + next() * ((hi === undefined ? 1 : Number(hi)) - (lo === undefined ? 0 : Number(lo))),
      bool: () => next() < 0.5,
      choice: choice,
      digits: digits,
      string: (n) => { let o = ""; for (let i = 0; i < (n === undefined ? 8 : n); i++) o += ALNUM[int(0, ALNUM.length - 1)]; return o; },
      uuid: () => hex(8) + "-" + hex(4) + "-4" + hex(3) + "-" + "89ab"[int(0, 3)] + hex(3) + "-" + hex(12),
      firstName: () => choice(FIRST),
      lastName: () => choice(LAST),
      name: () => choice(FIRST) + " " + choice(LAST),
      username: () => (choice(FIRST) + "." + choice(LAST)).toLowerCase() + int(0, 99),
      email: (domain) => (choice(FIRST) + "." + choice(LAST)).toLowerCase() + int(0, 99) + "@" + (domain || "example.com"),
      phone: () => "+1-" + int(200, 999) + "-" + int(200, 999) + "-" + digits(4),
      company: () => choice(CO_A) + " " + choice(CO_B),
      city: () => choice(CITIES),
      address: () => int(1, 9999) + " " + choice(WORDS) + " St, " + choice(CITIES),
      word: word,
      words: (n) => { const o = []; for (let i = 0; i < (n === undefined ? 3 : n); i++) o.push(word()); return o.join(" "); },
      sentence: () => { const n = int(4, 9), o = []; for (let i = 0; i < n; i++) o.push(word()); const t = o.join(" "); return t[0].toUpperCase() + t.slice(1) + "."; },
      ip: () => int(1, 254) + "." + int(0, 255) + "." + int(0, 255) + "." + int(1, 254),
      // A date in 2000-2030 (a pure function of the seed, not the clock).
      date: () => new Date(Date.UTC(2000, 0, 1) + int(0, 30 * 365) * 86400000).toISOString().slice(0, 10),
    };
  }

  // ------------------------------------------------------------- pm.cookies
  const currentUrl = () => replaceIn(req.url);
  const urlOf = (u) => String(u && typeof u === "object" && u.toString ? u.toString() : u);
  function cookieList(url) {
    try { return hostCall("cookies", { url: url }); } catch (_) { return []; }
  }
  function hostOf(url) { const m = /^[a-z]+:\/\/([^/:?#]+)/i.exec(url); return m ? m[1] : ""; }
  function toCookie(c, url) { return { name: c.name, value: c.value, domain: hostOf(url), path: "/" }; }
  function setCookie(url, a, b) {
    const c = typeof a === "object" && a !== null ? a : { name: a, value: b };
    const bad = /[;\r\n]/;
    for (const f of [c.name, toStr(c.value), c.domain, c.path, c.expires instanceof Date ? "" : c.expires]) {
      if (f !== undefined && f !== null && bad.test(String(f))) throw new Error("invalid cookie: ';' and line breaks are not allowed in cookie fields");
    }
    let s = String(c.name) + "=" + toStr(c.value);
    s += "; Path=" + (c.path || "/");
    if (c.domain) s += "; Domain=" + c.domain;
    if (c.expires) s += "; Expires=" + (c.expires instanceof Date ? c.expires.toUTCString() : String(c.expires));
    if (c.maxAge !== undefined) s += "; Max-Age=" + c.maxAge;
    if (c.secure) s += "; Secure";
    if (c.httpOnly) s += "; HttpOnly";
    hostCall("set_cookie", { url: url, cookie: s });
  }
  const cookies = {
    get: (name) => { const c = cookieList(currentUrl()).find((x) => x.name === name); return c ? c.value : undefined; },
    has: (name) => cookieList(currentUrl()).some((x) => x.name === name),
    toObject: () => { const o = {}; for (const c of cookieList(currentUrl())) o[c.name] = c.value; return o; },
    jar: () => ({
      set: (url, a, b, cb) => {
        if (typeof a === "object" && typeof b === "function") cb = b;
        return deliver(() => { setCookie(urlOf(url), a, b); }, cb);
      },
      get: (url, name, cb) => deliver(() => { const u = urlOf(url); const c = cookieList(u).find((x) => x.name === name); return c ? toCookie(c, u) : undefined; }, cb),
      getAll: (url, cb) => deliver(() => { const u = urlOf(url); return cookieList(u).map((c) => toCookie(c, u)); }, cb),
      unset: (url, name, cb) => deliver(() => { hostCall("remove_cookie", { url: urlOf(url), name: String(name) }); }, cb),
      clear: (url, cb) => deliver(() => { const u = urlOf(url); for (const c of cookieList(u)) hostCall("remove_cookie", { url: u, name: c.name }); }, cb),
    }),
  };

  // --------------------------------------- capture servers: mail/webhook/sms
  function captureApi(channel) {
    const call = (op, filter, options) => hostCall("capture", { op: op, channel: channel, filter: filter || {}, options: options || {} });
    const decorate = (item) => {
      if (item && typeof item === "object" && !Array.isArray(item)) {
        Object.defineProperty(item, "code", {
          enumerable: false,
          value: (re) => {
            const rx = new RegExp(re === undefined ? "\\b\\d{4,8}\\b" : re);
            const texts = [item.text, item.body, item.html && String(item.html).replace(/<[^>]*>/g, " ")];
            for (const t of texts) {
              const m = typeof t === "string" ? t.match(rx) : null;
              if (m) return m[1] !== undefined ? m[1] : m[0];
            }
            return null;
          },
        });
      }
      return item;
    };
    return {
      waitFor: (filter, options) => deliver(() => decorate(call("wait", filter, options))),
      list: (filter) => deliver(() => call("list", filter).map(decorate)),
      clear: (filter) => deliver(() => { call("clear", filter); }),
    };
  }
  const mail = captureApi("mail");
  const webhook = captureApi("webhook");
  const sms = captureApi("sms");

  // ------------------------------------------------------------ pm.mock
  // Verify what the mock server received, and make it misbehave. `verify` rejects
  // (the test fails) with the expected and actual counts when the check does not hold.
  const mockCall = (op, spec) => {
    try { return hostCall("capture", { op: op, channel: "mock", spec: spec }); }
    catch (e) {
      if (/capture servers are not enabled|unknown capture channel/.test(String(e && e.message))) throw new Error("pm.mock is not enabled (use `rigel run --mock <dir>`)");
      throw e;
    }
  };
  const mock = {
    verify: (spec) => deliver(() => { mockCall("verify", spec); return true; }),
    verifyInOrder: (specs) => deliver(() => { mockCall("verifyOrder", specs); return true; }),
    calls: (filter) => deliver(() => mockCall("calls", filter)),
    clear: () => deliver(() => { mockCall("clear"); }),
    fault: (spec) => deliver(() => { mockCall("fault", spec); }),
    clearFaults: () => deliver(() => { mockCall("clearFaults"); }),
  };

  // ------------------------------------------------------------ pm.db
  // Rows come back as plain objects. `opts.timeout` is in milliseconds.
  const dbCall = (arg, opts) => {
    const o = opts || {};
    if (o.timeout !== undefined) arg.timeout_ms = Number(o.timeout);
    return hostCall("db", arg);
  };
  const dbParams = (p) => (p === undefined || p === null ? [] : p);
  const nosqlOpts = (o) => { const a = Object.assign({}, o || {}); delete a.timeout; return a; };
  const db = {
    query: (conn, sql, params, opts) => deliver(() => dbCall({ op: "query", conn: String(conn), sql: String(sql), params: dbParams(params) }, opts)),
    one: (conn, sql, params, opts) => deliver(() => dbCall({ op: "one", conn: String(conn), sql: String(sql), params: dbParams(params) }, opts)),
    exec: (conn, sql, params, opts) => deliver(() => dbCall({ op: "exec", conn: String(conn), sql: String(sql), params: dbParams(params) }, opts)),
    find: (conn, target, filter, opts) => deliver(() => dbCall({ op: "nosql", nosql_op: "find", conn: String(conn), target: String(target), args: Object.assign({ filter: filter || {} }, nosqlOpts(opts)) }, opts)),
    aggregate: (conn, target, pipeline, opts) => deliver(() => dbCall({ op: "nosql", nosql_op: "aggregate", conn: String(conn), target: String(target), args: { pipeline: pipeline || [] } }, opts)),
    get: (conn, target, key, opts) => deliver(() => dbCall({ op: "nosql", nosql_op: "get", conn: String(conn), target: String(target), args: { key: key === undefined ? null : key } }, opts)),
  };

  // ------------------------------------------------------- pm.messages
  const messages = {
    waitFor: (spec, options) => deliver(() => {
      const s = spec || {};
      const o = options || {};
      return hostCall("messages", { op: "wait", source: String(s.source || ""), profile: s.profile, match: s.match || {}, timeout_ms: o.timeout, from: s.from });
    }),
    // Publish a message: `{source, profile, key, value, headers, partition, schema}`.
    // `value` is a string or JSON-encoded; `schema: {subject|id}` uses the Schema Registry
    // (Kafka). Resolves to the broker receipt (`{partition, offset}` on Kafka).
    publish: (spec) => deliver(() => {
      const s = spec || {};
      return hostCall("messages", Object.assign({}, s, { op: "publish", source: String(s.source || "") }));
    }),
    // Start buffering a source now (call before the action that publishes).
    listen: (source, options) => deliver(() => {
      const s = typeof source === "object" && source !== null ? source : { source: source };
      hostCall("messages", { op: "listen", source: String(s.source || ""), profile: s.profile || (options && options.profile) });
    }),
  };

  // ------------------------------------------------ infrastructure probes
  // pm.dns.resolve / pm.tcp.check / pm.tls.inspect: results are plain objects
  // for Chai (`pm.expect(cert.days_left).to.be.above(14)`).
  const probe = (arg) => hostCall("probe", arg);
  const dns = {
    resolve: (name, type, options) => deliver(() => {
      const o = typeof type === "object" && type !== null ? type : (options || {});
      const t = typeof type === "string" ? type : (o.type || "A");
      return probe({ op: "dns", name: String(name), type: t, resolver: o.resolver, timeout_ms: o.timeout });
    }),
  };
  const tcp = {
    check: (host, port, options) => deliver(() => {
      const o = options || {};
      return probe({ op: "tcp", host: String(host), port: Number(port), timeout_ms: o.timeout });
    }),
  };
  const tls = {
    inspect: (host, port, options) => deliver(() => {
      const o = typeof port === "object" && port !== null ? port : (options || {});
      const p = typeof port === "number" || typeof port === "string" ? Number(port) : (o.port || 443);
      const r = probe({ op: "tls", host: String(host), port: p, sni: o.sni, timeout_ms: o.timeout });
      r.leaf = r.chain[0];
      return r;
    }),
  };

  // ------------------------------------------------------------- pm.jwt
  function b64urlDecode(s) {
    s = String(s).replace(/-/g, "+").replace(/_/g, "/");
    while (s.length % 4) s += "=";
    const bin = atob(s);
    let out = "";
    for (let i = 0; i < bin.length; i++) out += "%" + ("00" + bin.charCodeAt(i).toString(16)).slice(-2);
    try { return decodeURIComponent(out); } catch (_) { return bin; }
  }
  const jwtDecode = (token) => {
    let t = String(token).trim();
    if (/^bearer\s/i.test(t)) t = t.replace(/^bearer\s+/i, "");
    const parts = t.split(".");
    if (parts.length !== 3) throw new Error("not a JWT (expected three dot-separated segments)");
    let header, payload;
    try { header = jsonParse(b64urlDecode(parts[0])); payload = jsonParse(b64urlDecode(parts[1])); }
    catch (e) { throw new Error("not a JWT: " + (e && e.message ? e.message : e)); }
    return { header: header, payload: payload, signature: parts[2] };
  };
  const nowSec = () => Math.floor(Date.now() / 1000);
  const jwt = {
    decode: jwtDecode,
    claims: (token) => jwtDecode(token).payload,
    isExpired: (token, skew) => {
      const exp = jwtDecode(token).payload.exp;
      return typeof exp === "number" && exp <= nowSec() - (skew || 0);
    },
    expiresIn: (token) => {
      const exp = jwtDecode(token).payload.exp;
      return typeof exp === "number" ? exp - nowSec() : null;
    },
  };

  // ---------------------------------------- code-first tests (`rigel test`)
  // Used by the harness in codefirst.js; the host denies it outside `rigel test`.
  const rigelApi = (op, arg) => hostCall("rigel", Object.assign({ op: op }, arg || {}));

  return { vault, rigelApi, urlObject, sendRequest, cookies, mail, webhook, sms, mock, db, messages, eventually, otp, fixtures, makeFaker, dns, tcp, tls, jwt };
};
