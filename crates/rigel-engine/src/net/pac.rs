//! Proxy auto-config (PAC) files.
//!
//! `proxy.url = "pac+https://host/proxy.pac"` (or `pac+http://`,
//! `pac+file:///path`, `pac:relative/or/absolute/path`) selects a PAC script
//! instead of a fixed proxy. `FindProxyForURL` runs in the QuickJS sandbox of
//! `rigel-script` (no file, network or process access) with the standard PAC
//! helpers. DNS-dependent helpers (`dnsResolve`, `isResolvable`, `isInNet`)
//! see the request host, resolved before evaluation, and the machine's
//! address for `myIpAddress`; other hosts resolve to `null`.
//!
//! Results are cached per scheme and host, and a proxy that fails to connect
//! is skipped for a while so the next entry of the returned list is used.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rigel_model::ScriptLang;
use rigel_script::{
    Engines, Limits, Phase, ScriptInfo, ScriptInput, ScriptRequest, VariableScopes,
};

/// How long an evaluated answer is reused.
const ANSWER_TTL: Duration = Duration::from_secs(300);
/// How long a proxy that refused connections is avoided.
const DEAD_TTL: Duration = Duration::from_secs(60);

/// Where a PAC script comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// `http://` or `https://` URL.
    Url(String),
    /// A local file path (relative paths resolve against the collection).
    File(String),
}

/// The PAC source named by a proxy setting, if it names one.
pub(crate) fn parse_source(setting: &str) -> Option<Source> {
    let s = setting.trim();
    if let Some(rest) = s.strip_prefix("pac+") {
        if let Some(path) = rest.strip_prefix("file://") {
            return Some(Source::File(path.to_owned()));
        }
        if rest.starts_with("http://") || rest.starts_with("https://") {
            return Some(Source::Url(rest.to_owned()));
        }
        return None;
    }
    s.strip_prefix("pac:")
        .map(|p| Source::File(p.trim().to_owned()))
}

/// One entry of a `FindProxyForURL` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Candidate {
    /// Connect directly.
    Direct,
    /// Use this proxy URL (`http://`, `https://`, `socks5h://`, `socks4://`).
    Proxy(String),
}

impl Candidate {
    pub(crate) fn key(&self) -> String {
        match self {
            Candidate::Direct => "DIRECT".into(),
            Candidate::Proxy(u) => u.clone(),
        }
    }
}

/// Parse `"PROXY a:1; SOCKS b:2; DIRECT"`.
pub(crate) fn parse_answer(answer: &str) -> Result<Vec<Candidate>, String> {
    let mut out = Vec::new();
    for part in answer.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (kind, addr) = match part.split_once(char::is_whitespace) {
            Some((k, a)) => (k.to_ascii_uppercase(), a.trim()),
            None => (part.to_ascii_uppercase(), ""),
        };
        let scheme = match kind.as_str() {
            "DIRECT" => {
                out.push(Candidate::Direct);
                continue;
            }
            "PROXY" | "HTTP" => "http",
            "HTTPS" => "https",
            "SOCKS" | "SOCKS5" => "socks5h",
            "SOCKS4" => "socks4",
            other => return Err(format!("unknown PAC directive {other:?}")),
        };
        if addr.is_empty() || addr.contains(char::is_whitespace) {
            return Err(format!("PAC entry {part:?} has no host:port"));
        }
        out.push(Candidate::Proxy(format!("{scheme}://{addr}")));
    }
    if out.is_empty() {
        return Err("FindProxyForURL returned no usable entry".into());
    }
    Ok(out)
}

/// A loaded PAC script with its per-host answer cache and dead-proxy list.
pub(crate) struct Pac {
    script: String,
    needs_dns: bool,
    answers: Mutex<HashMap<String, (Vec<Candidate>, Instant)>>,
    dead: Mutex<HashMap<String, Instant>>,
}

impl Pac {
    pub(crate) fn new(script: String) -> Self {
        let needs_dns = ["dnsResolve", "isResolvable", "isInNet"]
            .iter()
            .any(|f| script.contains(f));
        Pac {
            script,
            needs_dns,
            answers: Mutex::default(),
            dead: Mutex::default(),
        }
    }

    /// The list `FindProxyForURL` gives for `url` (cached per scheme and host).
    pub(crate) async fn candidates(&self, url: &url::Url) -> Result<Vec<Candidate>, String> {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let key = format!("{}://{host}", url.scheme());
        if let Some((list, at)) = self
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            && at.elapsed() < ANSWER_TTL
        {
            return Ok(list.clone());
        }
        let resolved = if self.needs_dns && !host.is_empty() {
            tokio::net::lookup_host((host.as_str(), 0))
                .await
                .ok()
                .and_then(|mut it| it.find(|a| a.is_ipv4()))
                .map(|a| a.ip().to_string())
        } else {
            None
        };
        let my_ip = if self.needs_dns {
            my_ip_address().await
        } else {
            "127.0.0.1".into()
        };
        let code = wrap(
            &self.script,
            url.as_str(),
            &host,
            resolved.as_deref(),
            &my_ip,
        );
        let answer = tokio::task::spawn_blocking(move || eval(&code))
            .await
            .map_err(|e| format!("PAC evaluation failed: {e}"))??;
        let list = parse_answer(&answer)?;
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (list.clone(), Instant::now()));
        Ok(list)
    }

    /// The first entry not yet `tried` and not recently dead. When every
    /// untried entry is dead, the first untried one is used anyway.
    pub(crate) fn pick(&self, list: &[Candidate], tried: &[String]) -> Option<Candidate> {
        let dead = self.dead.lock().unwrap_or_else(|e| e.into_inner());
        let untried = || list.iter().filter(|c| !tried.contains(&c.key()));
        untried()
            .find(|c| dead.get(&c.key()).is_none_or(|t| t.elapsed() > DEAD_TTL))
            .or_else(|| untried().next())
            .cloned()
    }

    /// Avoid this entry for a while.
    pub(crate) fn mark_dead(&self, c: &Candidate) {
        self.dead
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(c.key(), Instant::now());
    }

    /// The cached answer's staleness is not tracked per script version, so
    /// a changed PAC file produces a new `Pac` (see the client's PAC cache).
    #[cfg(test)]
    pub(crate) fn clear_answers(&self) {
        self.answers.lock().unwrap().clear();
    }
}

/// The address the machine would use to reach the internet (no packet is sent).
async fn my_ip_address() -> String {
    let probe = async {
        let s = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
        s.connect("192.0.2.1:9").await.ok()?;
        s.local_addr().ok().map(|a| a.ip().to_string())
    };
    probe.await.unwrap_or_else(|| "127.0.0.1".into())
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn wrap(script: &str, url: &str, host: &str, resolved: Option<&str>, my_ip: &str) -> String {
    let dns = match resolved {
        Some(ip) => format!("{{{}:{}}}", js_str(host), js_str(ip)),
        None => "{}".into(),
    };
    format!(
        "var __dns = {dns}; var __myip = {my}; {helpers}\n{script}\n\
         pm.variables.set(\"__pac\", String(FindProxyForURL({url}, {host})));",
        my = js_str(my_ip),
        helpers = HELPERS,
        url = js_str(url),
        host = js_str(host),
    )
}

fn eval(code: &str) -> Result<String, String> {
    let input = ScriptInput {
        phase: Phase::PreRequest,
        variables: VariableScopes::default(),
        request: ScriptRequest::default(),
        response: None,
        info: ScriptInfo::default(),
    };
    let limits = Limits {
        timeout: Duration::from_secs(2),
        memory_bytes: 32 * 1024 * 1024,
        max_sends: 0,
    };
    let out = Engines::default()
        .run(ScriptLang::Js, code, &input, &limits)
        .map_err(|e| format!("PAC engine failure: {e}"))?;
    if let Some(e) = out.error {
        return Err(format!("PAC script error: {e}"));
    }
    out.variables
        .local
        .get("__pac")
        .cloned()
        .ok_or_else(|| "PAC script did not produce an answer".to_owned())
}

/// The standard Netscape PAC helper functions.
const HELPERS: &str = r#"
function isPlainHostName(host) { return host.indexOf(".") === -1; }
function dnsDomainIs(host, domain) {
  return host.length >= domain.length && host.substring(host.length - domain.length) === domain;
}
function localHostOrDomainIs(host, hostdom) {
  return host === hostdom || (host.indexOf(".") === -1 && hostdom.indexOf(host + ".") === 0);
}
function dnsResolve(host) {
  var h = String(host).toLowerCase();
  if (/^\d+\.\d+\.\d+\.\d+$/.test(h)) return h;
  return Object.prototype.hasOwnProperty.call(__dns, h) ? __dns[h] : null;
}
function isResolvable(host) { return dnsResolve(host) !== null; }
function myIpAddress() { return __myip; }
function dnsDomainLevels(host) { return host.split(".").length - 1; }
function __ip(s) {
  var m = /^(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(s);
  if (!m) return null;
  return (((+m[1] * 256 + +m[2]) * 256 + +m[3]) * 256 + +m[4]);
}
function isInNet(host, pattern, mask) {
  var ip = __ip(dnsResolve(host) || ""), p = __ip(pattern), m = __ip(mask);
  if (ip === null || p === null || m === null) return false;
  for (var i = 0, bit = 1; i < 32; i++, bit *= 2) {
    var mb = Math.floor(m / bit) % 2;
    if (mb && Math.floor(ip / bit) % 2 !== Math.floor(p / bit) % 2) return false;
  }
  return true;
}
function shExpMatch(str, shexp) {
  var re = String(shexp).replace(/[.+^${}()|\\\[\]]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".");
  return new RegExp("^" + re + "$").test(str);
}
var __days = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
var __months = ["JAN","FEB","MAR","APR","MAY","JUN","JUL","AUG","SEP","OCT","NOV","DEC"];
function weekdayRange(a, b, c) {
  var gmt = (c === "GMT" || b === "GMT");
  var now = new Date();
  var d = gmt ? now.getUTCDay() : now.getDay();
  var s = __days.indexOf(a);
  var e = (b !== undefined && b !== "GMT") ? __days.indexOf(b) : s;
  return s <= e ? (d >= s && d <= e) : (d >= s || d <= e);
}
function timeRange() {
  var args = Array.prototype.slice.call(arguments);
  var gmt = args[args.length - 1] === "GMT";
  if (gmt) args.pop();
  var now = new Date();
  var h = gmt ? now.getUTCHours() : now.getHours();
  var mi = gmt ? now.getUTCMinutes() : now.getMinutes();
  var s = gmt ? now.getUTCSeconds() : now.getSeconds();
  var t = h * 3600 + mi * 60 + s;
  if (args.length === 1) return h === args[0];
  if (args.length === 2) return h >= args[0] && h < args[1];
  if (args.length === 4) return t >= args[0] * 3600 + args[1] * 60 && t <= args[2] * 3600 + args[3] * 60;
  if (args.length === 6) return t >= args[0] * 3600 + args[1] * 60 + args[2] && t <= args[3] * 3600 + args[4] * 60 + args[5];
  return false;
}
function dateRange() {
  var args = Array.prototype.slice.call(arguments);
  var gmt = args[args.length - 1] === "GMT";
  if (gmt) args.pop();
  var now = new Date();
  var day = gmt ? now.getUTCDate() : now.getDate();
  var mon = gmt ? now.getUTCMonth() : now.getMonth();
  var year = gmt ? now.getUTCFullYear() : now.getFullYear();
  function isMon(x) { return typeof x === "string" && __months.indexOf(x) >= 0; }
  if (args.length === 1) {
    if (isMon(args[0])) return mon === __months.indexOf(args[0]);
    return args[0] > 31 ? year === args[0] : day === args[0];
  }
  if (args.length === 2) {
    if (isMon(args[0])) { var a = __months.indexOf(args[0]), b = __months.indexOf(args[1]); return a <= b ? (mon >= a && mon <= b) : (mon >= a || mon <= b); }
    if (args[0] > 31) return year >= args[0] && year <= args[1];
    return day >= args[0] && day <= args[1];
  }
  return false;
}
function alert() {}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn pac(script: &str) -> Pac {
        Pac::new(script.to_owned())
    }

    async fn ask(p: &Pac, url: &str) -> Vec<Candidate> {
        p.candidates(&url::Url::parse(url).unwrap()).await.unwrap()
    }

    fn proxy(u: &str) -> Candidate {
        Candidate::Proxy(u.to_owned())
    }

    #[test]
    fn source_forms() {
        assert_eq!(
            parse_source("pac+https://h/p.pac"),
            Some(Source::Url("https://h/p.pac".into()))
        );
        assert_eq!(
            parse_source("pac+file:///etc/p.pac"),
            Some(Source::File("/etc/p.pac".into()))
        );
        assert_eq!(
            parse_source("pac:./p.pac"),
            Some(Source::File("./p.pac".into()))
        );
        assert_eq!(parse_source("http://proxy:3128"), None);
        assert_eq!(parse_source("pac+ftp://h/p.pac"), None);
    }

    #[test]
    fn answer_lists() {
        assert_eq!(
            parse_answer("PROXY a:1; SOCKS b:2; SOCKS4 c:3; HTTPS d:4; DIRECT").unwrap(),
            vec![
                proxy("http://a:1"),
                proxy("socks5h://b:2"),
                proxy("socks4://c:3"),
                proxy("https://d:4"),
                Candidate::Direct,
            ]
        );
        assert!(parse_answer("").is_err());
        assert!(parse_answer("BOGUS x:1").is_err());
        assert!(parse_answer("PROXY").is_err());
    }

    #[test]
    fn reqwest_accepts_every_scheme_we_emit() {
        for u in ["http://a:1", "https://a:1", "socks5h://a:1", "socks4://a:1"] {
            reqwest::Proxy::all(u).unwrap_or_else(|e| panic!("{u}: {e}"));
        }
    }

    #[tokio::test]
    async fn standard_helpers() {
        let p = pac(include_str!("../../tests/fixtures/corp.pac"));
        let d = |u| ask(&p, u);
        assert_eq!(d("http://intranet/x").await, vec![Candidate::Direct]);
        assert_eq!(
            d("http://wiki.corp.example/").await,
            vec![Candidate::Direct]
        );
        assert_eq!(d("http://10.1.2.3/").await, vec![Candidate::Direct]);
        assert_eq!(
            d("https://api.example.com/v1").await,
            vec![
                proxy("http://proxy1.corp:3128"),
                proxy("http://proxy2.corp:3128"),
                Candidate::Direct
            ]
        );
        assert_eq!(
            d("http://files.cdn.net/").await,
            vec![proxy("socks5h://socks.corp:1080")]
        );
        assert_eq!(
            d("ws://other.test/").await,
            vec![proxy("http://proxy1.corp:3128")]
        );
    }

    #[tokio::test]
    async fn dns_helpers_see_the_request_host() {
        let p = pac("function FindProxyForURL(url, host) {\n\
             if (isInNet(dnsResolve(host), \"127.0.0.0\", \"255.0.0.0\")) return \"DIRECT\";\n\
             if (!isResolvable(host)) return \"PROXY unresolved:1\";\n\
             return \"PROXY other:2\"; }");
        assert_eq!(ask(&p, "http://localhost/").await, vec![Candidate::Direct]);
        assert_eq!(
            ask(&p, "http://nonexistent.invalid/").await,
            vec![proxy("http://unresolved:1")]
        );
    }

    #[tokio::test]
    async fn broken_scripts_are_errors_not_direct() {
        let p = pac("function FindProxyForURL(u, h) { throw new Error('boom'); }");
        let e = p
            .candidates(&url::Url::parse("http://a/").unwrap())
            .await
            .unwrap_err();
        assert!(e.contains("boom"), "{e}");
        let p = pac("function FindProxyForURL(u, h) { while (true) {} }");
        let e = p
            .candidates(&url::Url::parse("http://a/").unwrap())
            .await
            .unwrap_err();
        assert!(e.contains("PAC"), "{e}");
        let p = pac("var nothing = 1;");
        assert!(
            p.candidates(&url::Url::parse("http://a/").unwrap())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn answers_are_cached_per_host() {
        let p = pac(
            "function FindProxyForURL(u, h) { return 'PROXY p' + Math.floor(Math.random() * 1e12) + ':1'; }",
        );
        let a = ask(&p, "http://h1/a").await;
        assert_eq!(
            ask(&p, "http://h1/b").await,
            a,
            "same host reuses the answer"
        );
        p.clear_answers();
        assert_ne!(
            ask(&p, "http://h1/").await,
            a,
            "a cleared cache re-evaluates"
        );
    }

    #[test]
    fn failover_skips_tried_and_dead() {
        let p = pac("");
        let list = vec![proxy("http://a:1"), proxy("http://b:1"), Candidate::Direct];
        assert_eq!(p.pick(&list, &[]), Some(proxy("http://a:1")));
        p.mark_dead(&proxy("http://a:1"));
        assert_eq!(p.pick(&list, &[]), Some(proxy("http://b:1")));
        assert_eq!(
            p.pick(&list, &["http://b:1".into()]),
            Some(Candidate::Direct)
        );
        let tried: Vec<String> = vec!["http://a:1".into(), "http://b:1".into(), "DIRECT".into()];
        assert_eq!(p.pick(&list, &tried), None);
        // Everything dead: still try the first untried entry.
        p.mark_dead(&proxy("http://b:1"));
        p.mark_dead(&Candidate::Direct);
        assert_eq!(p.pick(&list, &[]), Some(proxy("http://a:1")));
    }
}
