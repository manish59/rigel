// Lazy part of the Rigel prelude: loaded on first use of pm.sendRequest,
// pm.cookies or the pm.request.url helpers. Wrapped as a library by js.rs.
module.exports = function (env) {
  "use strict";
  const { req, toStr, replaceIn, makeResponse, nativeHost, jsonParse, jsonStringify } = env;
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

  return { urlObject, sendRequest, cookies, mail, webhook, sms, dns, tcp, tls, jwt };
};
